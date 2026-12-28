//! compio 传输装配与目标连接。
//!
//! 本模块把「目标地址 → compio 流 → buffex 环 → smux 握手 → `MuxConnection`」封装成
//! [`Connection`]，并直接复用 `rpc_core_v1::ClientConfig` 提供的客户端配置与 ring
//! 准备工厂接入 `mptp_client` 的插件客户端。连接内部的 smux 循环由 compio 的本地
//! 执行体驱动；CLI 不需要自己写读写循环。
//!
//! # `connection`: compio transport assembly
//!
//! The module turns a target into a compio stream, wraps it with buffex rings, performs
//! the smux handshake and builds a shared `MuxConnection` compatible with `mptp_client`.
//! Client configuration and ring preparation come from `rpc_core_v1` instead of being
//! reimplemented here.

use std::{
    alloc::Global,
    net::{Ipv4Addr, Ipv6Addr},
    path::PathBuf,
    sync::Arc,
};

use buffex_compio_adapt::{BuffRead, BuffWrite, DefaultAllocConfig};
use compio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpStream, UnixStream},
};
use mptp_client::{
    AuthChallengePolicy, DEFAULT_REDIRECT_LIMIT, HeaderRules, MptpLoginRequestProvider,
    MptpPlugins, MptpTokenCredentialsPlugin, PluggableMptpClient, RedirectPolicy,
};
use mptp_smux::{
    DefaultBump,
    client::MptpClient,
    x_deps::{abs_mm::CoreAlloc, mm_ptr::Shared},
};
use smux_core::{
    connection::{DefaultConnCfg, Dock, MuxConnection},
    flow_ctrl::DefaultPolicy,
    handshake::{
        agent::{AcceptAllEntries, HandshakeAgent},
        opts::BasicOpts,
    },
    metrics::NoMetrics,
    x_deps::abs_art_facade::{self, RuntimeTag, TrAsyncRuntime, TrRtCurrent},
};

use crate::{
    auth_::CliLoginExecutor_,
    cli::Method,
    cookies_::CookieStore_,
    error::CliError,
    target::{TargetSpec, format_host_port_},
};

pub use mptp_client::HeaderRule;

/// 连接级环容量（字节）；与 `rpc_core_v1` 测试夹具保持同一量级。
const K_RING_CAP_: usize = 64usize * 1024usize;

/// 一条已经完成 smux 握手的客户端连接类型。
///
/// 泛型 `S` 是底层 compio 流（`TcpStream` 或 `UnixStream`）。
pub type ClientConn<S> = MuxConnection<
    DefaultConnCfg<BuffWrite<S>, BuffRead<S>, NoMetrics, DefaultPolicy, abs_art_facade::Runtime>,
>;

/// 把 compio 流拆成可分别交给读/写适配器的两个半边。
///
/// Split a compio stream into two halves for the buffered read/write adapters.
trait CompioStream: AsyncRead + AsyncWrite + 'static {
    /// 拆分两个拥有型半边（`TcpStream` / `UnixStream` 的 `into_split`）。
    fn split_(self) -> (Self, Self)
    where
        Self: Sized;
}

impl CompioStream for TcpStream {
    fn split_(self) -> (Self, Self) {
        self.into_split()
    }
}

impl CompioStream for UnixStream {
    fn split_(self) -> (Self, Self) {
        self.into_split()
    }
}

/// 可以作为 MPTP 客户端底层连接的类型约束。
///
/// 它等价于 `rpc_core_v1::TrUserConn<Dock>`：复用 RPC 层现成的连接/垛口约束，避免
/// 在 CLI 里维护第二套连接配置。`rpc_core_v1::ClientConfig` 的实现已经为默认
/// `Dock<u32>` 提供了 `TrDefaultDock`。
pub trait CliConnection: rpc_core_v1::TrUserConn<Dock> + 'static {}

impl<C> CliConnection for C where C: rpc_core_v1::TrUserConn<Dock> + 'static {}

/// 本 CLI 使用的标准插件客户端类型（空插件组合，保留给兼容路径）。
///
/// 配置直接取 `rpc_core_v1::ClientConfig`：连接、共享连接分配器、ring 准备工厂与缺省
/// 服务垛口都由已有的 `ClientPrepFactory` 回答。
pub type CliClient<Conn> =
    PluggableMptpClient<rpc_core_v1::ClientConfig<Conn>, MptpPlugins, DefaultBump>;

/// 在共享连接上构造一个新的标准插件客户端（空插件组合）。
///
/// Construct a fresh standard plugin client with an empty plugin set over a shared
/// connection.
pub fn make_client<Conn>(shared: Shared<Conn, CoreAlloc>) -> CliClient<Conn>
where
    Conn: CliConnection,
{
    let low = MptpClient::<rpc_core_v1::ClientConfig<Conn>>::new(shared);
    PluggableMptpClient::new(low, MptpPlugins::empty())
}

/// 登录请求选项：`AuthChallenge` 触发自动登录时使用。
#[derive(Clone, Debug)]
pub struct LoginOptions {
    /// 登录资源位置；`None` 时使用挑战中的 `login_location`。
    pub location: Option<String>,
    /// 登录请求方法（缺省由命令行设为 `post`）。
    pub method: Method,
    /// 登录请求体。
    pub body: Option<Vec<u8>>,
}

/// 连接级客户端选项：Cookie 存储、AuthChallenge 自动登录与按主机/路径自动附加头。
#[derive(Clone, Debug)]
pub struct ClientOptions {
    /// 初始加载的 cookie 文件（格式由 `--cookie-jar` 写出）。
    pub cookie: Option<PathBuf>,
    /// 请求结束后保存 cookie 的文件。
    pub cookie_jar: Option<PathBuf>,
    /// 是否把连接视作 Secure（决定 `Secure` cookie 能否存储与发送）。
    ///
    /// MPTP 当前没有 TLS；`mptp_cli` 缺省把连接当作受信任测试环境（`true`），以便
    /// `AuthToken` 等 Secure cookie 能走通；需要验证 Secure 限制时设为 `false`。
    pub cookie_secure: bool,
    /// 401 认证挑战时触发自动登录的配置；`None` 表示不自动登录。
    pub login: Option<LoginOptions>,
    /// 按目标主机 / 请求路径自动附加的请求头规则（由 `mptp_client` 初始化器执行）。
    pub header_rules: Vec<HeaderRule>,
    /// 是否跟随 301/302/303 重定向；默认不跟随。
    pub follow_redirects: bool,
}

impl Default for ClientOptions {
    fn default() -> Self {
        ClientOptions {
            cookie: None,
            cookie_jar: None,
            cookie_secure: true,
            login: None,
            header_rules: Vec::new(),
            follow_redirects: false,
        }
    }
}

/// 一条连接内部共享的状态：cookie 存储、目标主机、登录配置与自动头规则。
#[derive(Clone)]
struct ConnectionState_ {
    /// cookie 存储（jar + 可持久化记录）。
    store_: CookieStore_,
    /// 目标 host；UDS 没有 host。
    host_: Option<String>,
    /// 是否把连接视作 secure。
    secure_: bool,
    /// 自动登录配置。
    login_: Option<LoginOptions>,
    /// cookie 保存路径。
    cookie_save_: Option<PathBuf>,
    /// 自动请求头规则。
    header_rules_: Arc<Vec<HeaderRule>>,
    /// 是否跟随重定向。
    follow_redirects_: bool,
}

/// 连接的实际传输。
#[derive(Clone)]
enum ConnectionInner_ {
    /// 基于 TCP 的连接（直连或经 SOCKS5 代理）。
    Tcp(Shared<ClientConn<TcpStream>, CoreAlloc>),
    /// 基于 UNIX domain socket 的连接。
    Uds(Shared<ClientConn<UnixStream>, CoreAlloc>),
}

/// 已经建立并可复用的客户端连接。
///
/// 克隆只增加共享连接的引用计数，不会重连；Cookie 存储与登录配置随连接共享，TUI 与
/// 一次性模式都可以在多个请求间复用它。Cookie 按目标 host 与请求 path 自动附加，
/// `Auth_Challenge` 的自动登录复用同一条连接同一个 cookie jar。
///
/// # Examples
///
/// ```no_run
/// use mptp_cli::target::TargetSpec;
///
/// # async fn demo() -> Result<(), mptp_cli::error::CliError> {
/// let target = TargetSpec::parse("tcp://127.0.0.1:9000")?;
/// let connection = mptp_cli::connection::connect_target(&target).await?;
/// # let _ = connection;
/// # Ok(())
/// # }
/// ```
#[derive(Clone)]
pub struct Connection {
    /// 实际传输。
    inner_: ConnectionInner_,
    /// 连接级共享客户端状态。
    state_: ConnectionState_,
}

impl Connection {
    /// 是否通过 UNIX domain socket 连接。
    pub fn is_uds(&self) -> bool {
        matches!(self.inner_, ConnectionInner_::Uds(_))
    }

    /// 返回请求副本（不发送）。
    ///
    /// 自动请求头、Cookie 与凭据都由 `mptp_client` 在发送阶段注入，本副本只包含调用方
    /// 显式给出的请求头，用于请求报告。
    pub fn effective_request(
        &self,
        request: &crate::protocol::RequestSpec,
    ) -> crate::protocol::RequestSpec {
        request.clone()
    }

    /// 在共享连接上发送一次通用请求。
    ///
    /// 生效的 Cookie、凭据与尝试策略插件会按连接状态自动附加；`Auth_Challenge` 的
    /// 登录请求复用同一条连接。匹配的自动头规则先于用户显式头附加。请求成功时按配置
    /// 保存 cookie 文件；请求失败时仍尝试保存（保存失败不覆盖原请求错误）。
    ///
    /// # Errors
    ///
    /// 请求校验、前缀/体发送、回复读取、插件处理失败或超时时返回错误；成功请求遇到
    /// cookie 文件写入失败也会返回 I/O 错误。
    ///
    /// Send one generic request on this shared connection. Cookie, credential and retry
    /// plugins are attached from the connection state.
    pub async fn send_request(
        &self,
        request: &crate::protocol::RequestSpec,
        timeout: Option<std::time::Duration>,
    ) -> Result<crate::protocol::ResponseReport, CliError> {
        let result = match &self.inner_ {
            ConnectionInner_::Tcp(shared) => {
                send_with_plugins_::<ClientConn<TcpStream>>(
                    shared.clone(),
                    &self.state_,
                    request,
                    timeout,
                )
                .await
            }
            ConnectionInner_::Uds(shared) => {
                send_with_plugins_::<ClientConn<UnixStream>>(
                    shared.clone(),
                    &self.state_,
                    request,
                    timeout,
                )
                .await
            }
        };
        let save_result = match &self.state_.cookie_save_ {
            Some(path) => self.state_.store_.save_(path),
            None => Ok(()),
        };
        match result {
            Ok(report) => {
                save_result?;
                Ok(report)
            }
            Err(error) => {
                let _ = save_result;
                Err(error)
            }
        }
    }
}

/// 用连接状态装配 `mptp_client` 插件/策略并发送一次请求。
async fn send_with_plugins_<Conn>(
    shared: Shared<Conn, CoreAlloc>,
    state: &ConnectionState_,
    request: &crate::protocol::RequestSpec,
    timeout: Option<std::time::Duration>,
) -> Result<crate::protocol::ResponseReport, CliError>
where
    Conn: CliConnection,
{
    let mut header_rules = HeaderRules::new_in(Global);
    for rule in state.header_rules_.iter() {
        header_rules = header_rules.push(rule.clone());
    }
    let executor = CliLoginExecutor_ {
        shared_: shared.clone(),
        store_: state.store_.clone(),
        host_: state.host_.clone(),
        secure_: state.secure_,
    };
    let (login_method, login_location, login_body, auth_policy) = match state.login_.as_ref() {
        Some(login) => (
            login.method.access_method(),
            login.location.as_deref(),
            login.body.as_deref(),
            AuthChallengePolicy::retry_on_missing_or_invalid(),
        ),
        None => (
            crate::cli::Method::Post.access_method(),
            Option::None,
            Option::None,
            AuthChallengePolicy::none(),
        ),
    };
    let provider = MptpLoginRequestProvider::new(
        executor,
        Global,
        login_method,
        login_location,
        login_body,
    );
    let credentials = MptpTokenCredentialsPlugin::new(provider, Global);
    let redirect_policy = if state.follow_redirects_ {
        RedirectPolicy::limited(DEFAULT_REDIRECT_LIMIT)
    } else {
        RedirectPolicy::none()
    };
    let plugins = MptpPlugins::empty()
        .with_cookies(state.store_.plugin_(state.host_.as_deref(), state.secure_))
        .with_request_initialiser(header_rules)
        .with_credentials(credentials)
        .with_auth_challenge_policy(auth_policy)
        .with_redirect_policy(redirect_policy);
    crate::protocol::send_request_with_plugins(shared, plugins, request, timeout).await
}

/// 当前是否处于可用的 compio 运行时，并返回该运行时值。
///
/// 返回的错误同时覆盖「不在运行时上下文内」和「整体被别的后端覆盖成 tokio/smol」两种
/// 情况，方便在 feature 被 workspace 统一拉入别的后端时给出明确提示。
fn current_compio_runtime_() -> Result<abs_art_facade::Runtime, CliError> {
    let runtime = <abs_art_facade::Runtime as TrRtCurrent>::try_current_rt().ok_or_else(|| {
        CliError::Runtime(
            "当前线程不在所选后端的运行时内；请通过 compio 运行时（#[compio::main] / #[compio::test]）运行 mptp_cli 代码"
                .to_string(),
        )
    })?;
    if runtime.about() != RuntimeTag::Compio {
        return Err(CliError::Runtime(format!(
            "mptp_cli 需要 compio 后端，当前后端是 {:?}；请使用缺省 compio 特性，不要用 rt-tokio / rt-smol 覆盖后端",
            runtime.about()
        )));
    }
    Ok(runtime)
}

/// 按目标地址建立连接并完成 smux 握手（缺省客户端选项）。
///
/// 等价于用 [`ClientOptions::default`]（内存 cookie jar、Secure cookie 可用、无自动
/// 登录、无自动头规则）调用 [`connect_target_with`]。
///
/// # Errors
///
/// 目标连接失败、SOCKS5 握手失败、smux 握手失败或当前不在 compio 运行时内时返回错误。
///
/// Connect to the target and complete the smux handshake with default client options.
pub async fn connect_target(target: &TargetSpec) -> Result<Connection, CliError> {
    connect_target_with(target, &ClientOptions::default()).await
}

/// 按目标地址与客户端选项建立连接并完成 smux 握手。
///
/// 会创建连接级 cookie 存储（若配置了 `cookie` 则先加载文件），并记录目标 host 供
/// Cookie 的 host 匹配与自动请求头规则使用。
///
/// # Errors
///
/// 目标连接失败、SOCKS5 握手失败、smux 握手失败、cookie 文件加载失败或当前不在 compio
/// 运行时内时返回错误。
///
/// Connect to the target and complete the smux handshake with client options.
pub async fn connect_target_with(
    target: &TargetSpec,
    options: &ClientOptions,
) -> Result<Connection, CliError> {
    let _ = current_compio_runtime_()?;
    let store_ = CookieStore_::new_();
    if let Some(path) = &options.cookie {
        store_.load_(path).await?;
    }
    connect_target_with_store(target, options, store_).await
}

/// 使用已有 cookie 存储建立连接（TUI 重连时共享内存 cookie jar）。
pub(crate) async fn connect_target_with_store(
    target: &TargetSpec,
    options: &ClientOptions,
    store_: CookieStore_,
) -> Result<Connection, CliError> {
    let _ = current_compio_runtime_()?;
    let host_ = match target {
        TargetSpec::Tcp { host, .. } => Some(host.clone()),
        TargetSpec::Socks5 { dest_host, .. } => Some(dest_host.clone()),
        TargetSpec::Uds { .. } => None,
    };
    let state_ = ConnectionState_ {
        store_,
        host_,
        secure_: options.cookie_secure,
        login_: options.login.clone(),
        cookie_save_: options.cookie_jar.clone(),
        header_rules_: Arc::new(options.header_rules.clone()),
        follow_redirects_: options.follow_redirects,
    };
    match target {
        TargetSpec::Tcp { host, port } => {
            let stream = TcpStream::connect(format_host_port_(host, *port))
                .await
                .map_err(CliError::transport)?;
            stream.set_nodelay(true)?;
            let connection = build_client_connection_(stream).await?;
            Ok(Connection {
                inner_: ConnectionInner_::Tcp(Shared::new(connection, CoreAlloc)),
                state_,
            })
        }
        TargetSpec::Uds { path } => {
            let stream = UnixStream::connect(path)
                .await
                .map_err(CliError::transport)?;
            let connection = build_client_connection_(stream).await?;
            Ok(Connection {
                inner_: ConnectionInner_::Uds(Shared::new(connection, CoreAlloc)),
                state_,
            })
        }
        TargetSpec::Socks5 {
            proxy_host,
            proxy_port,
            username,
            password,
            dest_host,
            dest_port,
        } => {
            let stream = open_socks5_stream_(
                proxy_host,
                *proxy_port,
                username.as_deref(),
                password.as_deref(),
                dest_host,
                *dest_port,
            )
            .await?;
            let connection = build_client_connection_(stream).await?;
            Ok(Connection {
                inner_: ConnectionInner_::Tcp(Shared::new(connection, CoreAlloc)),
                state_,
            })
        }
    }
}

/// 为已建立的 compio 流装配读写环、发起 smux invite 握手并构造连接。
///
/// Assemble buffered rings, run the smux invite handshake on an established compio
/// stream and build the multiplexed connection.
async fn build_client_connection_<S>(stream: S) -> Result<ClientConn<S>, CliError>
where
    S: CompioStream,
{
    let (read_half, write_half) = stream.split_();
    let rx = BuffRead::<S>::try_new(read_half, K_RING_CAP_, DefaultAllocConfig)
        .map_err(CliError::transport)?;
    let tx = BuffWrite::<S>::try_new(write_half, K_RING_CAP_, DefaultAllocConfig)
        .map_err(CliError::transport)?;
    let opts = BasicOpts::default();
    let delivery = HandshakeAgent::new(tx, rx)
        .invite_async(&opts, AcceptAllEntries)
        .await
        .map_err(CliError::transport)?;
    let runtime = current_compio_runtime_()?;
    let (delivery, cfg) = DefaultConnCfg::<
        BuffWrite<S>,
        BuffRead<S>,
        NoMetrics,
        DefaultPolicy,
        abs_art_facade::Runtime,
    >::new_with_rt(delivery, DefaultPolicy, runtime);
    Ok(MuxConnection::new(delivery, cfg))
}

/// 读取固定长度的字节。
///
/// Read an exact number of bytes from a compio stream.
async fn read_exact_<S>(stream: &mut S, len: usize) -> Result<Vec<u8>, CliError>
where
    S: AsyncRead + Unpin,
{
    let buffer = vec![0u8; len];
    let compio::buf::BufResult(result, buffer) = stream.read_exact(buffer).await;
    result.map_err(CliError::transport)?;
    Ok(buffer)
}

/// 把整段字节写进 compio 流。
///
/// Write all bytes into a compio stream.
async fn write_all_<S>(stream: &mut S, bytes: Vec<u8>) -> Result<(), CliError>
where
    S: AsyncWrite + Unpin,
{
    let compio::buf::BufResult(result, _) = stream.write_all(bytes).await;
    result.map_err(CliError::transport)?;
    Ok(())
}

/// 通过 SOCKS5 代理建立到目标地址的 TCP 流。
///
/// 支持无认证与用户名/密码认证（RFC 1929），目标地址支持 IPv4、IPv6 与域名（由代理
/// 解析）。返回的流已经完成 SOCKS5 握手，可直接交给上层 MPTP 会话。
///
/// Open a TCP stream to the destination through a SOCKS5 proxy. Supports no-auth and
/// username/password authentication, plus IPv4, IPv6 and domain destinations.
async fn open_socks5_stream_(
    proxy_host: &str,
    proxy_port: u16,
    username: Option<&str>,
    password: Option<&str>,
    dest_host: &str,
    dest_port: u16,
) -> Result<TcpStream, CliError> {
    let mut stream = TcpStream::connect(format_host_port_(proxy_host, proxy_port))
        .await
        .map_err(CliError::transport)?;
    stream.set_nodelay(true)?;

    // 协商认证方式：始终提供 no-auth；有用户名时再提供用户名/密码。
    let mut greeting = vec![0x05u8];
    if username.is_some() {
        greeting.extend_from_slice(&[0x02, 0x00, 0x02]);
    } else {
        greeting.extend_from_slice(&[0x01, 0x00]);
    }
    write_all_(&mut stream, greeting).await?;
    let choice = read_exact_(&mut stream, 2).await?;
    if choice[0] != 0x05 {
        return Err(CliError::Transport(format!(
            "SOCKS5 代理版本不是 5：{}",
            choice[0]
        )));
    }
    match choice[1] {
        0x00 => {}
        0x02 => {
            let user = username.ok_or_else(|| {
                CliError::Transport(
                    "SOCKS5 代理要求用户名/密码认证，但地址里没有提供凭据".to_string(),
                )
            })?;
            let pass = password.unwrap_or("");
            if user.len() > 255usize || pass.len() > 255usize {
                return Err(CliError::Target(
                    "SOCKS5 用户名或密码超过 255 字节".to_string(),
                ));
            }
            let mut auth = Vec::with_capacity(3usize + user.len() + pass.len());
            auth.push(0x01);
            auth.push(user.len() as u8);
            auth.extend_from_slice(user.as_bytes());
            auth.push(pass.len() as u8);
            auth.extend_from_slice(pass.as_bytes());
            write_all_(&mut stream, auth).await?;
            let reply = read_exact_(&mut stream, 2).await?;
            if reply[0] != 0x01 || reply[1] != 0x00 {
                return Err(CliError::Transport(
                    "SOCKS5 用户名/密码认证失败".to_string(),
                ));
            }
        }
        0xFF => {
            return Err(CliError::Transport(
                "SOCKS5 代理没有可接受的认证方式".to_string(),
            ));
        }
        other => {
            return Err(CliError::Transport(format!(
                "SOCKS5 代理选择了未提供的认证方式：0x{other:02X}"
            )));
        }
    }

    // CONNECT 请求：目标地址优先按 IP 字面量编码，否则交给代理按域名解析。
    let mut request = vec![0x05u8, 0x01, 0x00];
    if let Ok(ip) = dest_host.parse::<Ipv4Addr>() {
        request.push(0x01);
        request.extend_from_slice(&ip.octets());
    } else if let Ok(ip) = dest_host.parse::<Ipv6Addr>() {
        request.push(0x04);
        request.extend_from_slice(&ip.octets());
    } else {
        let bytes = dest_host.as_bytes();
        if bytes.is_empty() || bytes.len() > 255usize {
            return Err(CliError::Target(
                "SOCKS5 目标域名长度必须在 1..=255 字节".to_string(),
            ));
        }
        request.push(0x03);
        request.push(bytes.len() as u8);
        request.extend_from_slice(bytes);
    }
    request.extend_from_slice(&dest_port.to_be_bytes());
    write_all_(&mut stream, request).await?;

    let head = read_exact_(&mut stream, 4).await?;
    if head[0] != 0x05 {
        return Err(CliError::Transport(format!(
            "SOCKS5 应答版本不是 5：{}",
            head[0]
        )));
    }
    if head[1] != 0x00 {
        return Err(CliError::Transport(format!(
            "SOCKS5 CONNECT 失败：{}（代码 0x{:02X}）",
            socks5_reply_text_(head[1]),
            head[1]
        )));
    }
    match head[3] {
        0x01 => {
            let _ = read_exact_(&mut stream, 4).await?;
        }
        0x04 => {
            let _ = read_exact_(&mut stream, 16).await?;
        }
        0x03 => {
            let len = read_exact_(&mut stream, 1).await?[0] as usize;
            let _ = read_exact_(&mut stream, len).await?;
        }
        other => {
            return Err(CliError::Transport(format!(
                "SOCKS5 应答地址类型非法：0x{other:02X}"
            )));
        }
    }
    let _ = read_exact_(&mut stream, 2).await?;
    Ok(stream)
}

/// SOCKS5 CONNECT 应答码的可读说明。
///
/// Human-readable description of a SOCKS5 CONNECT reply code.
fn socks5_reply_text_(code: u8) -> &'static str {
    match code {
        0x01 => "通用失败",
        0x02 => "规则不允许",
        0x03 => "网络不可达",
        0x04 => "主机不可达",
        0x05 => "连接被拒绝",
        0x06 => "TTL 过期",
        0x07 => "不支持的命令",
        0x08 => "不支持的地址类型",
        _ => "未知错误",
    }
}

#[cfg(test)]
mod tests_ {
    use compio::net::TcpListener;

    use super::*;

    /// 测试 SOCKS5 用户名/密码认证与域名 CONNECT 请求的发送。
    /// Test SOCKS5 username/password authentication and a domain CONNECT request.
    ///
    /// - 手段：在本地监听一个假代理，依次校验 greeting、认证子协商、CONNECT 域名与端口，
    ///   再返回成功应答；客户端调用 SOCKS5 建立函数。
    /// - 判断：代理收到的字节流与预期完全一致，客户端返回成功且未报错。
    ///
    /// - Means: run a local fake proxy that validates the greeting, auth exchange and
    ///   domain CONNECT request, then replies success; the client calls the SOCKS5 opener.
    /// - Verdict: the proxy sees the exact expected bytes and the client returns `Ok`.
    #[compio::test]
    async fn socks5_auth_domain_handshake_() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("绑定假代理");
        let address = listener.local_addr().expect("取代理地址");
        let proxy = compio::runtime::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("接受客户端");
            let head = read_exact_(&mut stream, 2).await.expect("读 greeting 头");
            assert_eq!(head[0], 0x05);
            let methods = read_exact_(&mut stream, usize::from(head[1]))
                .await
                .expect("读认证方式");
            assert!(methods.contains(&0x02));
            write_all_(&mut stream, vec![0x05, 0x02])
                .await
                .expect("选择认证");
            let auth_head = read_exact_(&mut stream, 2).await.expect("读认证头");
            assert_eq!(auth_head[0], 0x01);
            let user = read_exact_(&mut stream, usize::from(auth_head[1]))
                .await
                .expect("读用户名");
            assert_eq!(user, b"alice");
            let pass_len = read_exact_(&mut stream, 1).await.expect("读密码长度")[0];
            let pass = read_exact_(&mut stream, usize::from(pass_len))
                .await
                .expect("读密码");
            assert_eq!(pass, b"secret");
            write_all_(&mut stream, vec![0x01, 0x00])
                .await
                .expect("认证成功");
            let connect_head = read_exact_(&mut stream, 4).await.expect("读 CONNECT 头");
            assert_eq!(connect_head, vec![0x05, 0x01, 0x00, 0x03]);
            let host_len = read_exact_(&mut stream, 1).await.expect("读域名长度")[0];
            let host = read_exact_(&mut stream, usize::from(host_len))
                .await
                .expect("读域名");
            assert_eq!(host, b"example.com");
            let port = read_exact_(&mut stream, 2).await.expect("读目标端口");
            assert_eq!(u16::from_be_bytes([port[0], port[1]]), 80u16);
            write_all_(
                &mut stream,
                vec![0x05, 0x00, 0x00, 0x01, 127, 0, 0, 1, 0, 0],
            )
            .await
            .expect("CONNECT 成功");
        });

        let stream = open_socks5_stream_(
            "127.0.0.1",
            address.port(),
            Some("alice"),
            Some("secret"),
            "example.com",
            80u16,
        )
        .await
        .expect("SOCKS5 握手应成功");
        drop(stream);
        proxy.await.expect("假代理任务应正常结束");
    }

    /// 测试 SOCKS5 无认证与 IPv4 目标编码，以及握手后的双向字节透传。
    /// Test SOCKS5 no-auth with an IPv4 destination and bidirectional byte passthrough.
    ///
    /// - 手段：假代理只接受无认证并用 IPv4 应答，握手后原样回送一个字节。
    /// - 判断：客户端能读回同一个字节，说明握手后流仍可正常使用。
    ///
    /// - Means: the fake proxy selects no-auth, replies with an IPv4 bind address and
    ///   echoes one byte after the handshake.
    /// - Verdict: the client reads back the same byte, proving the stream remains usable.
    #[compio::test]
    async fn socks5_no_auth_ipv4_passthrough_() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("绑定假代理");
        let address = listener.local_addr().expect("取代理地址");
        let proxy = compio::runtime::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("接受客户端");
            let head = read_exact_(&mut stream, 2).await.expect("读 greeting 头");
            let methods = read_exact_(&mut stream, usize::from(head[1]))
                .await
                .expect("读认证方式");
            assert!(methods.contains(&0x00));
            write_all_(&mut stream, vec![0x05, 0x00])
                .await
                .expect("选择无认证");
            let connect_head = read_exact_(&mut stream, 4).await.expect("读 CONNECT 头");
            assert_eq!(connect_head, vec![0x05, 0x01, 0x00, 0x01]);
            let address = read_exact_(&mut stream, 4).await.expect("读 IPv4 目标");
            assert_eq!(address, vec![127, 0, 0, 1]);
            let port = read_exact_(&mut stream, 2).await.expect("读目标端口");
            assert_eq!(u16::from_be_bytes([port[0], port[1]]), 9000u16);
            write_all_(
                &mut stream,
                vec![0x05, 0x00, 0x00, 0x01, 127, 0, 0, 1, 0, 0],
            )
            .await
            .expect("CONNECT 成功");
            let byte = read_exact_(&mut stream, 1).await.expect("读透传字节");
            write_all_(&mut stream, byte).await.expect("回送字节");
        });

        let mut stream = open_socks5_stream_(
            "127.0.0.1",
            address.port(),
            None,
            None,
            "127.0.0.1",
            9000u16,
        )
        .await
        .expect("SOCKS5 握手应成功");
        write_all_(&mut stream, vec![b'z'])
            .await
            .expect("写透传字节");
        let echoed = read_exact_(&mut stream, 1).await.expect("读回送字节");
        assert_eq!(echoed, b"z");
        drop(stream);
        proxy.await.expect("假代理任务应正常结束");
    }
}
