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

use core::net::{Ipv4Addr, Ipv6Addr};

use compio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpStream, UnixStream},
};

use abs_mm::CoreAlloc;
use buffex_compio_adapt::{BuffRead, BuffWrite, DefaultAllocConfig};
use mm_ptr::Shared;
use mptp_client::{MptpPlugins, PluggableMptpClient};
use mptp_smux::{
    DefaultBump,
    client::MptpClient,
    x_deps::{abs_mm, mm_ptr},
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
    error::CliError,
    target::{TargetSpec, format_host_port_},
};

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

/// 本 CLI 使用的标准插件客户端类型（空插件组合）。
///
/// 配置直接取 `rpc_core_v1::ClientConfig`：连接、共享连接分配器、ring 准备工厂与缺省
/// 服务垛口都由已有的 `ClientPrepFactory` 回答。
pub type CliClient<Conn> =
    PluggableMptpClient<rpc_core_v1::ClientConfig<Conn>, MptpPlugins, DefaultBump>;

/// 在共享连接上构造一个新的标准插件客户端。
///
/// Construct a fresh standard plugin client over a shared connection.
pub fn make_client<Conn>(shared: Shared<Conn, CoreAlloc>) -> CliClient<Conn>
where
    Conn: CliConnection,
{
    let low = MptpClient::<rpc_core_v1::ClientConfig<Conn>>::new(shared);
    PluggableMptpClient::new(low, MptpPlugins::empty())
}

/// 已经建立并可复用的客户端连接。
///
/// 克隆只增加共享连接的引用计数，不会重连；TUI 与一次性模式都可以在多个请求间复用它。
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
pub enum Connection {
    /// 基于 TCP 的连接（直连或经 SOCKS5 代理）。
    Tcp(Shared<ClientConn<TcpStream>, CoreAlloc>),
    /// 基于 UNIX domain socket 的连接。
    Uds(Shared<ClientConn<UnixStream>, CoreAlloc>),
}

impl Connection {
    /// 在共享连接上发送一次通用请求。
    ///
    /// 请求成功时返回回复报告；错误按目标连接类型分发到泛型的请求函数。每次调用都会
    /// 在同一个 `Shared` 连接上新建一个标准插件客户端，连接本身不会重建。
    ///
    /// # Errors
    ///
    /// 请求校验、前缀/体发送、回复读取失败或超时时返回错误。
    ///
    /// Send one generic request on this shared connection. Each call builds a fresh
    /// standard plugin client over the same shared connection.
    pub async fn send_request(
        &self,
        request: &crate::protocol::RequestSpec,
        timeout: Option<std::time::Duration>,
    ) -> Result<crate::protocol::ResponseReport, CliError> {
        match self {
            Connection::Tcp(shared) => {
                crate::protocol::send_request::<ClientConn<TcpStream>>(
                    shared.clone(),
                    request,
                    timeout,
                )
                .await
            }
            Connection::Uds(shared) => {
                crate::protocol::send_request::<ClientConn<UnixStream>>(
                    shared.clone(),
                    request,
                    timeout,
                )
                .await
            }
        }
    }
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

/// 按目标地址建立连接并完成 smux 握手。
///
/// # Errors
///
/// 目标连接失败、SOCKS5 握手失败、smux 握手失败或当前不在 compio 运行时内时返回错误。
///
/// Connect to the target and complete the smux handshake.
pub async fn connect_target(target: &TargetSpec) -> Result<Connection, CliError> {
    let _ = current_compio_runtime_()?;
    match target {
        TargetSpec::Tcp { host, port } => {
            let stream = TcpStream::connect(format_host_port_(host, *port))
                .await
                .map_err(CliError::transport)?;
            stream.set_nodelay(true)?;
            let connection = build_client_connection_(stream).await?;
            Ok(Connection::Tcp(Shared::new(connection, CoreAlloc)))
        }
        TargetSpec::Uds { path } => {
            let stream = UnixStream::connect(path)
                .await
                .map_err(CliError::transport)?;
            let connection = build_client_connection_(stream).await?;
            Ok(Connection::Uds(Shared::new(connection, CoreAlloc)))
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
            Ok(Connection::Tcp(Shared::new(connection, CoreAlloc)))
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
