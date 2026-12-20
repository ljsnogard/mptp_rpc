//! 客户端操作策略与服务端认证 / Cookie 的真实连接端到端集成测试。
//!
//! 测试在真实 tokio TCP socket 上装配 `smux_core` 连接、服务端 `MptpServlet` +
//! `RadixRouter` + `AuthMiddleware` 与客户端 `MptpClient` + `ClientPolicy`，覆盖公共 /
//! 受保护资源、401/403 挑战、pending response headers、cookie 自动携带与更新、认证重试、
//! 预算、取消与 singleflight；同时覆盖 `mptp_client::PluggableMptpClient` 新插件客户端的
//! 标准路径（401 重试与旧会话释放、cookie 轮换/过期、suffix/流式、取消、预算与
//! singleflight）。
//!
//! # `policy_e2e`: real-connection integration tests for client policy and server auth
//!
//! These tests wire a real tokio TCP + `smux_core` connection into a server `MptpServlet`
//! (router + auth middleware) and a client `MptpClient` + `ClientPolicy`, covering public
//! and protected resources, 401/403 challenges, pending headers, cookie attach/update,
//! auth retry, budgets, cancellation and singleflight. They also cover the standard
//! `mptp_client::PluggableMptpClient` plugin path (401 retry and old-session release, cookie
//! rotation/expiry, suffix/streaming, cancellation, budget and singleflight).

#![feature(allocator_ext)]
#![feature(impl_trait_in_assoc_type)]
// 测试 handler 保留显式 `impl Future` 返回，覆盖作者 trait 的非 async-fn 形状。
#![allow(clippy::manual_async_fn)]

use core::future::Future;
use std::{
    alloc::Global,
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use abs_art_facade::TrLocalScope;
use abs_art_mock_clock::{ManualClock, ManualClockApi};
use buffex_tokio_adapt::{BuffRead, BuffWrite, DefaultAllocConfig};
use cantok_rs::CancellationSource;
use gen_mcf2::gen_may_cancel_future;
use mptp_client::{
    MptpAuthAttemptPolicy, MptpClientError, MptpCookiePlugin, MptpElapsedClock, MptpPluginError,
    MptpPlugins, MptpTokenCredentialsPlugin, NoAttemptPolicy, NoCredentials, PluggableMptpClient,
    TrMptpClientBumpExt, TrMptpCookiesPlugin, TrMptpCredentialProvider, TrMptpElapsedClock,
    TrMptpPluginsManager,
};
use mptp_serving::{
    App, AppServices, AuthCredentialSource, AuthCredentials, AuthDecision, AuthIdentity,
    AuthMiddleware, Conn, ConnectionServices, DefaultBump, Endpoint, MethodSet, MiddlewareFuture,
    MptpContext, NextFn, RadixRouter, RequireAuth, TrAuthVerifier, TrEndpointHandler,
    TrEndpointHandlerBumpExt, TrFromRequestParts, TrMiddleware, bump_future_,
    issue_auth_token_cookie_header,
    x_deps::bumplist_alloc::{BigPage, BumpListAlloc, PageSize, SegregatedFit},
};
use mptp_smux::{
    K_DEFAULT_SERVING_DOCK, ServeError, client::MptpClient, serving::MptpServlet,
    x_deps::abs_smux::conn::TrConnection,
};
use mptp_wire::{
    Headers, RequestPrefix,
    auth::{AuthChallenge, auth_challenge_to_header_val},
    cookies::{
        AuthToken, CookieKey, CookieRequestTarget, CookieValue, InMemCookiesJar,
        SetCookieDirective, set_cookie_directive_to_header_val,
    },
};
use rpc_core_v1::{
    client::{
        AuthManager, ClientPolicy, CredentialError, CredentialRequest, NoCredentialManager,
        OperationCapabilities, PolicyCallOutcome, TrCredentialManager, TrCredentialProvider,
        call_endpoint_typed_with_policy_async,
    },
    messaging::RpcError,
    serving::{decode_body_async, write_ok_async},
    stream::{BodyCodec, RpcDataTypeInfo},
    x_deps::{
        abs_art_facade,
        abs_buff::SliceBuffRead,
        abs_cancel::{CancelledToken, NonCancellableToken, TrCancellationToken, TrMayCancel},
        abs_mm::CoreAlloc,
        abs_mptp::{
            auth::{AuthChallengeError, TrAuthChallenge},
            client::{TrMptpClient, TrRoundtripSession},
            cookies::{Expiration, TrCookiesJar},
            messaging::{RequestReplayability, TrMsgPrefix, TrRequestPrefix, TrResponsePrefix},
            spec::{Status, StdHeaderKey, access_method::AccessMethod},
        },
        mm_ptr::Shared,
    },
};
use smux_core::{
    connection::{DefaultConnCfg, Dock, MuxConnection},
    flow_ctrl::DefaultPolicy,
    handshake::{
        agent::{AcceptAllEntries, HandshakeAgent},
        opts::BasicOpts,
    },
    metrics::NoMetrics,
};
use tokio::net::{TcpListener, TcpStream};

/// 请求 / 回复的类型元信息：只要求 MessagePack，不固定 Data_Type_Id。
const K_TEST_INFO: RpcDataTypeInfo = RpcDataTypeInfo::new(BodyCodec::MsgPack);

/// 测试连接的 ring 容量。
const K_TEST_RING_CAP: usize = 64usize * 1024usize;

/// 传输写半边类型。
type TestTx = BuffWrite<tokio::net::tcp::OwnedWriteHalf>;

/// 传输读半边类型。
type TestRx = BuffRead<tokio::net::tcp::OwnedReadHalf>;

/// smux 连接配置。
type TestConnCfg =
    DefaultConnCfg<TestTx, TestRx, NoMetrics, DefaultPolicy, abs_art_facade::Runtime>;

/// 一条 smux 连接。
type TestConn = MuxConnection<TestConnCfg>;

/// 客户端配置。
type TestClientCfg = rpc_core_v1::ClientConfig<TestConn>;

/// 服务端配置。
type TestServerCfg = rpc_core_v1::ServingConfig<TestConn>;

/// 测试 router。
type TestRouter = RadixRouter<TestServerCfg>;

/// 测试 servlet。
type TestServlet = MptpServlet<TestServerCfg, TestRouter>;

/// 服务端共享的测试状态：命中次数与最近一次验证到的凭据。
struct TestState {
    /// `/public` handler 命中次数。
    public_hits_: AtomicUsize,

    /// `/protected` handler 命中次数。
    protected_hits_: AtomicUsize,

    /// `/login` handler 命中次数。
    login_hits_: AtomicUsize,

    /// `/challenge-body` handler 命中次数。
    challenge_hits_: AtomicUsize,

    /// 最近一次验证器看到的 token。
    last_token_: Mutex<Vec<u8>>,

    /// 最近一次验证器看到的凭据来源。
    last_source_: Mutex<Option<AuthCredentialSource>>,

    /// 最近一次 `/public` handler 看到的规范路径。
    last_location_: Mutex<String>,

    /// 为真时验证器对所有凭据都返回 `Invalid`。
    reject_all_: bool,
}

impl TestState {
    /// 构造一份测试状态。
    fn new_(reject_all: bool) -> TestStateArc {
        Arc::new_in(
            TestState {
                public_hits_: AtomicUsize::new(0usize),
                protected_hits_: AtomicUsize::new(0usize),
                login_hits_: AtomicUsize::new(0usize),
                challenge_hits_: AtomicUsize::new(0usize),
                last_token_: Mutex::new(Vec::new()),
                last_source_: Mutex::new(Option::None),
                last_location_: Mutex::new(String::new()),
                reject_all_: reject_all,
            },
            request_bump_(),
        )
    }
}

/// 测试共享状态的共享引用。
type TestStateArc = Arc<TestState, DefaultBump>;

/// 测试认证验证器：按 token 文本给出身份与 scope。
#[derive(Clone)]
struct TestVerifier {
    /// 服务端共享状态。
    state_: TestStateArc,
}

impl TrAuthVerifier for TestVerifier {
    type VerifyFuture<'f>
        = core::future::Ready<AuthDecision>
    where
        Self: 'f;

    fn verify<'f>(&'f self, credentials: &'f AuthCredentials) -> Self::VerifyFuture<'f> {
        *self.state_.last_source_.lock().expect("测试锁未中毒") =
            Option::Some(credentials.source());
        let mut last = self.state_.last_token_.lock().expect("测试锁未中毒");
        last.clear();
        last.extend_from_slice(credentials.token());
        drop(last);
        let decision = if self.state_.reject_all_ {
            AuthDecision::Invalid
        } else {
            match credentials.token() {
                b"noscope" => AuthDecision::Authenticated(AuthIdentity::new(b"u", ["other"])),
                b"token-1" | b"token-2" => {
                    AuthDecision::Authenticated(AuthIdentity::new(b"u", ["read"]))
                }
                _ => AuthDecision::Invalid,
            }
        };
        core::future::ready(decision)
    }
}

/// 未匹配路径的兜底 handler：回 404。
struct FallbackHandler_;

impl TrEndpointHandler<TestServerCfg> for FallbackHandler_ {
    fn handle<'f, 'x>(
        &'x self,
        ctx: &'x mut MptpContext<'f, TestServerCfg>,
    ) -> impl Future<Output = Result<(), ServeError>> + 'x
    where
        'f: 'x,
    {
        async move {
            ctx.session_mut()
                .response(Status::NotFound)
                .no_body_async()
                .await?;
            Result::Ok(())
        }
    }
}

/// `/public` handler：无需认证，回显请求体。
struct PublicHandler_;

impl TrEndpointHandler<TestServerCfg> for PublicHandler_ {
    fn handle<'f, 'x>(
        &'x self,
        ctx: &'x mut MptpContext<'f, TestServerCfg>,
    ) -> impl Future<Output = Result<(), ServeError>> + 'x
    where
        'f: 'x,
    {
        async move {
            let state = <Conn<TestStateArc> as TrFromRequestParts<TestServerCfg>>::from_request_parts(
                ctx,
            )
            .expect("测试连接状态已装配")
            .into_inner();
            let app_marker = <App<u64> as TrFromRequestParts<TestServerCfg>>::from_request_parts(ctx)
                .expect("测试应用服务已装配")
                .into_inner();
            assert_eq!(app_marker, 42u64);
            let _ = state.public_hits_.fetch_add(1usize, Ordering::SeqCst);
            *state.last_location_.lock().expect("测试锁未中毒") = ctx.location().to_string();
            let name: String = decode_body_async(ctx.session_mut()).await?;
            let reply = std::format!("public:{name}");
            write_ok_async(ctx.session_mut(), &reply).await?;
            Result::Ok(())
        }
    }
}

/// `/protected` handler：只在认证通过后执行，回显请求体。
struct ProtectedHandler_;

impl TrEndpointHandler<TestServerCfg> for ProtectedHandler_ {
    fn handle<'f, 'x>(
        &'x self,
        ctx: &'x mut MptpContext<'f, TestServerCfg>,
    ) -> impl Future<Output = Result<(), ServeError>> + 'x
    where
        'f: 'x,
    {
        async move {
            let state = <Conn<TestStateArc> as TrFromRequestParts<TestServerCfg>>::from_request_parts(
                ctx,
            )
            .expect("测试连接状态已装配")
            .into_inner();
            let _ = state
                .protected_hits_
                .fetch_add(1usize, Ordering::SeqCst);
            let caller = <AuthIdentity as TrFromRequestParts<TestServerCfg>>::from_request_parts(
                ctx,
            )
            .expect("认证中间件应写入身份");
            assert_eq!(caller.subject(), b"u");
            let name: String = decode_body_async(ctx.session_mut()).await?;
            let reply = std::format!("protected:{name}");
            write_ok_async(ctx.session_mut(), &reply).await?;
            Result::Ok(())
        }
    }
}

/// `/challenge-body` handler：总是返回带回复体与挑战头的 401。
///
/// 用于验证 401 回复体未读时，旧会话释放后服务端仍能接受重试的新会话。
struct ChallengeBodyHandler_;

impl TrEndpointHandler<TestServerCfg> for ChallengeBodyHandler_ {
    fn handle<'f, 'x>(
        &'x self,
        ctx: &'x mut MptpContext<'f, TestServerCfg>,
    ) -> impl Future<Output = Result<(), ServeError>> + 'x
    where
        'f: 'x,
    {
        async move {
            let state = ctx
                .connection_services()
                .get::<TestStateArc>()
                .expect("测试状态已装配");
            let _ = state
                .challenge_hits_
                .fetch_add(1usize, Ordering::SeqCst);
            let _name: String = decode_body_async(ctx.session_mut()).await?;
            let alloc = ctx.session().allocator();
            let challenge = AuthChallenge::new(AuthChallengeError::MissingToken, alloc.clone());
            let challenge_header =
                auth_challenge_to_header_val(&challenge, alloc).map_err(|err| {
                    ServeError::Target {
                        detail: err.to_string(),
                    }
                })?;
            let body = b"unread-401-body";
            let mut builder = ctx.session_mut().response(Status::Unauthorized);
            builder.header(StdHeaderKey::Auth_Challenge, challenge_header);
            let mut reader = SliceBuffRead::new(&body[..]);
            builder.sized_async(&mut reader, body.len()).await?;
            Result::Ok(())
        }
    }
}

/// `/login` handler：公共资源，签发 `token-1`。
struct LoginHandler_;

impl TrEndpointHandler<TestServerCfg> for LoginHandler_ {
    fn handle<'f, 'x>(
        &'x self,
        ctx: &'x mut MptpContext<'f, TestServerCfg>,
    ) -> impl Future<Output = Result<(), ServeError>> + 'x
    where
        'f: 'x,
    {
        async move {
            let state = ctx
                .connection_services()
                .get::<TestStateArc>()
                .expect("测试状态已装配");
            let _ = state.login_hits_.fetch_add(1usize, Ordering::SeqCst);
            let _name: String = decode_body_async(ctx.session_mut()).await?;
            let alloc = ctx.session().allocator();
            let token = AuthToken::from_bytes(b"token-1", alloc.clone()).map_err(|err| {
                ServeError::Target {
                    detail: err.to_string(),
                }
            })?;
            let header = issue_auth_token_cookie_header(
                &token,
                Option::Some("/"),
                Expiration::Session,
                alloc,
            )
            .map_err(|err| ServeError::Target {
                detail: err.to_string(),
            })?;
            ctx.pending_headers_mut()
                .add(StdHeaderKey::Set_Cookie, header);
            write_ok_async(ctx.session_mut(), &"login-ok".to_string()).await?;
            Result::Ok(())
        }
    }
}

/// `/rotate` handler：认证通过后签发 `token-2`，验证成功响应上的轮换。
struct RotateHandler_;

impl TrEndpointHandler<TestServerCfg> for RotateHandler_ {
    fn handle<'f, 'x>(
        &'x self,
        ctx: &'x mut MptpContext<'f, TestServerCfg>,
    ) -> impl Future<Output = Result<(), ServeError>> + 'x
    where
        'f: 'x,
    {
        async move {
            let _name: String = decode_body_async(ctx.session_mut()).await?;
            let alloc = ctx.session().allocator();
            let token = AuthToken::from_bytes(b"token-2", alloc.clone()).map_err(|err| {
                ServeError::Target {
                    detail: err.to_string(),
                }
            })?;
            let header = issue_auth_token_cookie_header(
                &token,
                Option::Some("/"),
                Expiration::Session,
                alloc,
            )
            .map_err(|err| ServeError::Target {
                detail: err.to_string(),
            })?;
            ctx.pending_headers_mut()
                .add(StdHeaderKey::Set_Cookie, header);
            write_ok_async(ctx.session_mut(), &"rotated".to_string()).await?;
            Result::Ok(())
        }
    }
}

/// 在 `/protected` 请求上预先挂一条 pending `Set-Cookie`，验证短路响应也会合并 pending 头。
struct ProbeMiddleware_;

impl TrMiddleware<TestServerCfg> for ProbeMiddleware_ {
    fn call<'x, 'f>(
        &'x self,
        _endpoint: &'x Endpoint<TestServerCfg>,
        ctx: &'x mut MptpContext<'f, TestServerCfg>,
        next: &'x mut NextFn<'x, 'f, TestServerCfg>,
    ) -> MiddlewareFuture<'x>
    where
        'f: 'x,
    {
        let bump = ctx.bump_clone();
        bump_future_(bump, async move {
            if ctx.location() == "/protected" {
                let alloc = ctx.session().allocator();
                let directive = SetCookieDirective::new(
                    CookieKey::from_text("mptp.probe", alloc.clone()),
                    CookieValue::from_num(1u16),
                    Expiration::Session,
                    false,
                );
                let header =
                    set_cookie_directive_to_header_val(&directive, alloc).map_err(|err| {
                        ServeError::Target {
                            detail: err.to_string(),
                        }
                    })?;
                ctx.pending_headers_mut()
                    .add(StdHeaderKey::Set_Cookie, header);
            }
            next(ctx).await
        })
    }
}

fn request_bump_() -> DefaultBump {
    BumpListAlloc::with_policy::<BigPage<SegregatedFit>>(Global, PageSize::P2K)
        .expect("测试 bump 初始化")
}

/// 装配测试 router：探针中间件 → 认证中间件 → 端点。
fn build_router_(state: TestStateArc) -> TestRouter {
    let bump = request_bump_();
    let root: Arc<dyn TrEndpointHandlerBumpExt<TestServerCfg>, DefaultBump> =
        Arc::new_in(FallbackHandler_, bump.clone());
    let mut app_services = AppServices::new_in(bump.clone());
    app_services.insert(42u64);
    let mut connection_services = ConnectionServices::new_in(bump.clone());
    connection_services.insert(Arc::clone(&state));
    let router = RadixRouter::<TestServerCfg>::new_in(root, bump.clone())
        .with_app_services(Arc::new_in(app_services, bump.clone()))
        .with_connection_services(Arc::new_in(connection_services, bump.clone()));
    let router = router
        .use_middleware(ProbeMiddleware_)
        .use_middleware(AuthMiddleware::new(TestVerifier { state_: state }));
    let require_read = || {
        RequireAuth::new(&["read"])
            .with_realm("test-realm")
            .with_scheme("session")
            .with_login_location("/login")
    };
    router
        .bind_endpoint(Endpoint::new(
            "login",
            MethodSet::CALL,
            Arc::new_in(LoginHandler_, bump.clone()),
        ))
        .expect("绑定 login")
        .bind_endpoint(Endpoint::new(
            "public",
            MethodSet::CALL,
            Arc::new_in(PublicHandler_, bump.clone()),
        ))
        .expect("绑定 public")
        .bind_endpoint(
            Endpoint::new(
                "protected",
                MethodSet::CALL,
                Arc::new_in(ProtectedHandler_, bump.clone()),
            )
            .with_metadata(require_read()),
        )
        .expect("绑定 protected")
        .bind_endpoint(
            Endpoint::new(
                "rotate",
                MethodSet::CALL,
                Arc::new_in(RotateHandler_, bump.clone()),
            )
            .with_metadata(require_read()),
        )
        .expect("绑定 rotate")
        .bind_endpoint(Endpoint::new(
            "challenge-body",
            MethodSet::CALL,
            Arc::new_in(ChallengeBodyHandler_, bump.clone()),
        ))
        .expect("绑定 challenge-body")
        .bind_endpoint(
            Endpoint::new(
                "stream-pull",
                MethodSet::PULL,
                Arc::new_in(FallbackHandler_, bump.clone()),
            )
            .with_metadata(require_read()),
        )
        .expect("绑定 stream-pull")
        .bind_endpoint(
            Endpoint::new(
                "stream-push",
                MethodSet::PUSH,
                Arc::new_in(FallbackHandler_, bump.clone()),
            )
            .with_metadata(require_read()),
        )
        .expect("绑定 stream-push")
}

/// 一次带策略的 typed unary 调用辅助。
async fn call_generic_<M>(
    client: &MptpClient<TestClientCfg>,
    policy: &ClientPolicy<M>,
    location: &'static str,
    body: &str,
    capabilities: OperationCapabilities,
    extra_headers: Option<&Headers<Global>>,
) -> PolicyCallOutcome<String>
where
    M: TrCredentialManager,
{
    call_endpoint_typed_with_policy_async(
        client,
        AccessMethod::Call,
        location,
        &K_TEST_INFO,
        body.to_string(),
        extra_headers,
        policy,
        capabilities,
        Duration::ZERO,
    )
    .may_cancel_with(NonCancellableToken::new())
    .await
}

/// 结构化登录提供者：通过同一连接的另一个 `MptpClient` 调 `/login`。
struct LoginProvider {
    /// 登录用的客户端（与主客户端共享同一 smux 连接）。
    client_: MptpClient<TestClientCfg>,

    /// 登录用的策略：共享 cookie jar，但没有凭据管理器，避免递归。
    policy_: ClientPolicy<NoCredentialManager>,
}

impl TrCredentialProvider for LoginProvider {
    fn login_async<'f>(
        &'f self,
        _request: &'f CredentialRequest,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), CredentialError>> {
        LoginFutureAsync::new(self)
    }
}

#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(LoginFuture, pub(crate), new(pub(crate)))]
async fn login_future_<'f, K>(provider: &'f LoginProvider, cancel: K) -> Result<(), CredentialError>
where
    K: TrCancellationToken,
{
    let outcome: PolicyCallOutcome<String> = call_endpoint_typed_with_policy_async(
        &provider.client_,
        AccessMethod::Call,
        "/login",
        &K_TEST_INFO,
        "login".to_string(),
        Option::None,
        &provider.policy_,
        OperationCapabilities::unary_login(),
        Duration::ZERO,
    )
    .may_cancel_with(cancel.child_token())
    .await;
    if outcome.result().is_ok() {
        Result::Ok(())
    } else {
        Result::Err(CredentialError::Failed(String::from("登录失败")))
    }
}

/// 在真实连接上执行一段客户端动作；服务端监听循环与之并发运行。
async fn with_connection_<F, Fut, T>(state: TestStateArc, action: F) -> T
where
    F: FnOnce(MptpClient<TestClientCfg>, MptpClient<TestClientCfg>, TestStateArc) -> Fut,
    Fut: core::future::Future<Output = T>,
{
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("绑定测试 TCP 端口");
    let addr: SocketAddr = listener.local_addr().expect("取本地地址");
    let (client_stream, server_accept) = tokio::join!(TcpStream::connect(addr), listener.accept());
    let client_stream = client_stream.expect("客户端连接");
    let (server_stream, _) = server_accept.expect("服务端接受连接");
    client_stream
        .set_nodelay(true)
        .expect("设置客户端 TCP_NODELAY");
    server_stream
        .set_nodelay(true)
        .expect("设置服务端 TCP_NODELAY");

    let runtime = abs_art_facade::default_rt_();
    let (client_tx, client_rx) = {
        let (read, write) = client_stream.into_split();
        let rx = BuffRead::try_new(read, K_TEST_RING_CAP, DefaultAllocConfig).expect("客户端读环");
        let tx = BuffWrite::try_new_local(write, K_TEST_RING_CAP, DefaultAllocConfig)
            .expect("客户端写环");
        (tx, rx)
    };
    let (server_tx, server_rx) = {
        let (read, write) = server_stream.into_split();
        let rx = BuffRead::try_new(read, K_TEST_RING_CAP, DefaultAllocConfig).expect("服务端读环");
        let tx = BuffWrite::try_new_local(write, K_TEST_RING_CAP, DefaultAllocConfig)
            .expect("服务端写环");
        (tx, rx)
    };

    let opts = BasicOpts::default();
    let (client_delivery, server_delivery) = tokio::join!(
        async {
            HandshakeAgent::new(client_tx, client_rx)
                .invite_async(&opts, AcceptAllEntries)
                .await
        },
        async {
            HandshakeAgent::new(server_tx, server_rx)
                .listen_async(&opts, AcceptAllEntries)
                .await
        },
    );
    let (client_delivery, client_cfg) = DefaultConnCfg::<
        TestTx,
        TestRx,
        NoMetrics,
        DefaultPolicy,
        abs_art_facade::Runtime,
    >::new_with_rt(
        client_delivery.expect("客户端握手"),
        DefaultPolicy,
        runtime.clone(),
    );
    let client_conn = MuxConnection::new(client_delivery, client_cfg);
    let (server_delivery, server_cfg) = DefaultConnCfg::<
        TestTx,
        TestRx,
        NoMetrics,
        DefaultPolicy,
        abs_art_facade::Runtime,
    >::new_with_rt(
        server_delivery.expect("服务端握手"),
        DefaultPolicy,
        runtime,
    );
    let server_conn = MuxConnection::new(server_delivery, server_cfg);

    let shared = Shared::new(client_conn, CoreAlloc);
    let client = MptpClient::<TestClientCfg>::new(shared.clone());
    let login_client = MptpClient::<TestClientCfg>::new(shared);

    let servlet = TestServlet::new(build_router_(Arc::clone(&state)));
    let mut binding = server_conn
        .bind_async(Dock::new(u32::from(K_DEFAULT_SERVING_DOCK)))
        .await
        .expect("服务端绑定默认服务垛口");
    let server_future = async { servlet.serve_listener_async(&mut binding, 16usize).await };
    let client_future = action(client, login_client, state);
    futures::pin_mut!(server_future);
    futures::pin_mut!(client_future);
    match futures::future::select(client_future, server_future).await {
        futures::future::Either::Left((output, _server)) => output,
        futures::future::Either::Right((result, _client)) => {
            panic!("客户端完成前服务端监听循环已退出：{result:?}")
        }
    }
}

/// 在新线程、新 tokio 运行时与新的本地作用域里运行一个端到端场景。
fn run_isolated_<T, F, Fut>(make: F) -> T
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: core::future::Future<Output = T>,
    T: Send + 'static,
{
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("构建当前线程 tokio 运行时");
        runtime.block_on(async move {
            let runtime_value = abs_art_facade::default_rt_();
            let scope = runtime_value.local_scope();
            scope.run_until(make()).await
        })
    })
    .join()
    .expect("测试线程不应 panic")
}

/// 构造共享 jar 的客户端策略与登录提供者。
fn build_policy_(
    jar: &Arc<InMemCookiesJar<Global>>,
    login_client: MptpClient<TestClientCfg>,
) -> ClientPolicy<AuthManager<LoginProvider>> {
    let login_policy = ClientPolicy::new()
        .with_cookie_jar(Arc::clone(jar))
        .with_cookie_default_host("test.local")
        .with_cookie_secure(true);
    let provider = LoginProvider {
        client_: login_client,
        policy_: login_policy,
    };
    ClientPolicy::new()
        .with_cookie_jar(Arc::clone(jar))
        .with_cookie_default_host("test.local")
        .with_cookie_secure(true)
        .with_auth(AuthManager::new(provider))
}

async fn auth_retry_and_rotation_scenario_() {
    let state = TestState::new_(false);
    let jar = Arc::new(InMemCookiesJar::new(Global));
    let jar_for_client = Arc::clone(&jar);
    with_connection_(state, move |client, login_client, state| {
        let policy = build_policy_(&jar_for_client, login_client);
        async move {
            let outcome = call_generic_(
                &client,
                &policy,
                "/public",
                "p",
                OperationCapabilities::unary_idempotent(),
                Option::None,
            )
            .await;
            assert_eq!(
                outcome.result().as_ref().ok().map(String::as_str),
                Some("public:p")
            );
            assert_eq!(outcome.attempts(), 1u32);
            assert_eq!(state.public_hits_.load(Ordering::SeqCst), 1usize);

            let outcome = call_generic_(
                &client,
                &policy,
                "/protected",
                "x",
                OperationCapabilities::unary_idempotent(),
                Option::None,
            )
            .await;
            assert_eq!(
                outcome.result().as_ref().ok().map(String::as_str),
                Some("protected:x")
            );
            assert_eq!(outcome.attempts(), 2u32);
            assert_eq!(state.login_hits_.load(Ordering::SeqCst), 1usize);
            assert_eq!(state.protected_hits_.load(Ordering::SeqCst), 1usize);
            assert_eq!(
                *state.last_source_.lock().expect("测试锁未中毒"),
                Some(AuthCredentialSource::AuthTokenCookie)
            );

            let mut extra = Headers::new_in(Global);
            extra.set_text(StdHeaderKey::Authorization, "noscope");
            let outcome = call_generic_(
                &client,
                &policy,
                "/protected",
                "x",
                OperationCapabilities::unary_idempotent(),
                Some(&extra),
            )
            .await;
            assert_eq!(outcome.attempts(), 1u32);
            assert_eq!(state.login_hits_.load(Ordering::SeqCst), 1usize);
            assert_eq!(
                outcome.challenge().map(|challenge| challenge.error()),
                Some(AuthChallengeError::InsufficientScope)
            );
            assert!(matches!(
                outcome.result(),
                Result::Err(RpcError::Remote { status, .. }) if *status == Status::Forbidden
            ));
            assert_eq!(state.protected_hits_.load(Ordering::SeqCst), 1usize);

            let outcome = call_generic_(
                &client,
                &policy,
                "/rotate",
                "r",
                OperationCapabilities::unary_idempotent(),
                Option::None,
            )
            .await;
            assert!(outcome.result().is_ok());
            assert_eq!(outcome.attempts(), 1u32);
            assert_eq!(*state.last_token_.lock().expect("测试锁未中毒"), b"token-1");

            let outcome = call_generic_(
                &client,
                &policy,
                "/protected",
                "y",
                OperationCapabilities::unary_idempotent(),
                Option::None,
            )
            .await;
            assert_eq!(
                outcome.result().as_ref().ok().map(String::as_str),
                Some("protected:y")
            );
            assert_eq!(*state.last_token_.lock().expect("测试锁未中毒"), b"token-2");
            assert_eq!(state.protected_hits_.load(Ordering::SeqCst), 2usize);

            let cancelled: PolicyCallOutcome<String> = call_endpoint_typed_with_policy_async(
                &client,
                AccessMethod::Call,
                "/public",
                &K_TEST_INFO,
                "z".to_string(),
                Option::None,
                &policy,
                OperationCapabilities::unary_idempotent(),
                Duration::ZERO,
            )
            .may_cancel_with(CancelledToken::new())
            .await;
            assert!(matches!(
                cancelled.result(),
                Result::Err(RpcError::Cancelled)
            ));
            assert_eq!(cancelled.attempts(), 0u32);
            assert_eq!(state.public_hits_.load(Ordering::SeqCst), 1usize);
        }
    })
    .await;
}

async fn challenges_and_pending_headers_scenario_() {
    let state = TestState::new_(false);
    let jar = Arc::new(InMemCookiesJar::new(Global));
    with_connection_(state, move |client, _login_client, state| async move {
        let policy = ClientPolicy::new()
            .with_cookie_jar(Arc::clone(&jar))
            .with_cookie_default_host("test.local")
            .with_cookie_secure(true);

        let outcome = call_generic_(
            &client,
            &policy,
            "/protected",
            "x",
            OperationCapabilities::unary_idempotent(),
            Option::None,
        )
        .await;
        assert_eq!(outcome.attempts(), 1u32);
        assert_eq!(state.protected_hits_.load(Ordering::SeqCst), 0usize);
        let challenge = outcome.challenge().expect("401 应带挑战");
        assert_eq!(challenge.error(), AuthChallengeError::MissingToken);
        assert_eq!(challenge.realm(), Some("test-realm"));
        assert_eq!(challenge.scopes().collect::<Vec<_>>(), vec!["read"]);
        assert_eq!(challenge.scheme(), Some("session"));
        assert_eq!(challenge.login_location(), Some("/login"));
        assert!(matches!(
            outcome.result(),
            Result::Err(RpcError::Remote { status, .. }) if *status == Status::Unauthorized
        ));

        let target =
            CookieRequestTarget::from_parts(Option::Some("test.local"), "/protected", true, Global)
                .expect("构造 cookie 目标");
        let cookies = policy
            .cookie_jar()
            .get_cookies_async(&target, Duration::ZERO)
            .may_cancel_with(NonCancellableToken::new())
            .await
            .expect("读取 jar")
            .collect::<Vec<_>>();
        assert!(
            cookies
                .iter()
                .any(|cookie| cookie.key().as_text() == Some("mptp.probe")),
            "401 短路响应也应合并 pending Set-Cookie 并写入 jar"
        );

        let mut invalid = Headers::new_in(Global);
        invalid.set_text(StdHeaderKey::Authorization, "invalid");
        let outcome = call_generic_(
            &client,
            &policy,
            "/protected",
            "x",
            OperationCapabilities::unary_idempotent(),
            Some(&invalid),
        )
        .await;
        assert_eq!(outcome.attempts(), 1u32);
        assert_eq!(
            outcome.challenge().map(|challenge| challenge.error()),
            Some(AuthChallengeError::InvalidToken)
        );
        assert_eq!(state.protected_hits_.load(Ordering::SeqCst), 0usize);

        let mut good = Headers::new_in(Global);
        good.set_text(StdHeaderKey::Authorization, "token-1");
        let outcome = call_generic_(
            &client,
            &policy,
            "/protected",
            "ok",
            OperationCapabilities::unary_idempotent(),
            Some(&good),
        )
        .await;
        assert_eq!(
            outcome.result().as_ref().ok().map(String::as_str),
            Some("protected:ok")
        );
        assert_eq!(state.protected_hits_.load(Ordering::SeqCst), 1usize);
        assert_eq!(
            *state.last_source_.lock().expect("测试锁未中毒"),
            Some(AuthCredentialSource::Authorization)
        );
    })
    .await;
}

async fn singleflight_scenario_() {
    let state = TestState::new_(false);
    let jar = Arc::new(InMemCookiesJar::new(Global));
    let jar_for_client = Arc::clone(&jar);
    with_connection_(state, move |client, login_client, state| {
        let policy = build_policy_(&jar_for_client, login_client);
        async move {
            let (first, second, third) = tokio::join!(
                call_generic_(
                    &client,
                    &policy,
                    "/protected",
                    "a",
                    OperationCapabilities::unary_idempotent(),
                    Option::None,
                ),
                call_generic_(
                    &client,
                    &policy,
                    "/protected",
                    "b",
                    OperationCapabilities::unary_idempotent(),
                    Option::None,
                ),
                call_generic_(
                    &client,
                    &policy,
                    "/protected",
                    "c",
                    OperationCapabilities::unary_idempotent(),
                    Option::None,
                ),
            );
            for outcome in [first, second, third] {
                assert!(outcome.result().is_ok(), "并发请求最终都应成功");
            }
            assert_eq!(state.login_hits_.load(Ordering::SeqCst), 1usize);
            assert_eq!(state.protected_hits_.load(Ordering::SeqCst), 3usize);
        }
    })
    .await;
}

async fn budget_scenario_() {
    let state = TestState::new_(true);
    let jar = Arc::new(InMemCookiesJar::new(Global));
    let jar_for_client = Arc::clone(&jar);
    with_connection_(state, move |client, login_client, state| {
        let policy = build_policy_(&jar_for_client, login_client);
        async move {
            let outcome = call_generic_(
                &client,
                &policy,
                "/protected",
                "x",
                OperationCapabilities::unary_idempotent(),
                Option::None,
            )
            .await;
            assert_eq!(outcome.attempts(), 2u32);
            assert_eq!(state.login_hits_.load(Ordering::SeqCst), 1usize);
            assert_eq!(state.protected_hits_.load(Ordering::SeqCst), 0usize);
            assert_eq!(
                outcome.challenge().map(|challenge| challenge.error()),
                Some(AuthChallengeError::InvalidToken)
            );
            assert!(matches!(
                outcome.result(),
                Result::Err(RpcError::Remote { status, .. }) if *status == Status::Unauthorized
            ));
        }
    })
    .await;
}

async fn canonical_path_scenario_() {
    let state = TestState::new_(false);
    let jar = Arc::new(InMemCookiesJar::new(Global));
    with_connection_(state, move |client, _login_client, state| async move {
        let policy = ClientPolicy::new()
            .with_cookie_jar(Arc::clone(&jar))
            .with_cookie_default_host("test.local")
            .with_cookie_secure(true);
        let outcome = call_generic_(
            &client,
            &policy,
            "/a/../public//",
            "canon",
            OperationCapabilities::unary_idempotent(),
            Option::None,
        )
        .await;
        assert_eq!(
            outcome.result().as_ref().ok().map(String::as_str),
            Some("public:canon")
        );
        assert_eq!(outcome.attempts(), 1u32);
        assert_eq!(state.public_hits_.load(Ordering::SeqCst), 1usize);
        assert_eq!(
            state.last_location_.lock().expect("测试锁未中毒").as_str(),
            "/public/"
        );
        let target = policy
            .cookie_request_target("/a/../public//")
            .expect("有默认 host 应能构造目标");
        assert_eq!(target.path_str(), "/public/");
    })
    .await;
}

/// 仅挂 cookie 插件的客户端插件组合：共享 cookie jar，无凭据、无自动重试。
type CookieOnlyPlugins = MptpPlugins<MptpCookiePlugin, NoCredentials, NoAttemptPolicy>;

/// 仅挂 cookie 插件的标准可插拔客户端。
type CookieOnlyClient = PluggableMptpClient<TestClientCfg, CookieOnlyPlugins>;

/// 完整新插件组合：cookie + 单域 token credential + 默认认证尝试策略。
type RawMainPlugins = MptpPlugins<
    MptpCookiePlugin,
    MptpTokenCredentialsPlugin<RawLoginProvider>,
    MptpAuthAttemptPolicy,
>;

/// 完整新插件标准客户端。
type RawMainClient = PluggableMptpClient<TestClientCfg, RawMainPlugins>;

/// 原始 MPTP 登录提供者：通过同一连接上的另一个标准客户端调用 `/login`。
struct RawLoginProvider {
    /// 登录用的可插拔客户端（共享 cookie jar，无 credential 管理器、无自动重试）。
    client_: CookieOnlyClient,
}

impl TrMptpCredentialProvider for RawLoginProvider {
    type Error = MptpPluginError<Global>;

    fn login_async<'f, C>(
        &'f self,
        _challenge: &'f C,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), Self::Error>> + 'f
    where
        C: TrAuthChallenge + ?Sized,
    {
        RawLoginFutureAsync::new(self)
    }
}

#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(RawLoginFuture, pub(crate), new(pub(crate)))]
async fn raw_login_future_<'f, K>(
    provider: &'f RawLoginProvider,
    cancel: K,
) -> Result<(), MptpPluginError<Global>>
where
    K: TrCancellationToken,
{
    let body = [0xa1u8, b'x'];
    let mut prefix = RequestPrefix::new_in(AccessMethod::Call, "/login", Global);
    prefix
        .headers_mut(Global)
        .set_num(StdHeaderKey::Body_Size, body.len() as u16);
    let mut session = provider
        .client_
        .request_roundtrip_async(prefix)
        .may_cancel_with(cancel.child_token())
        .await
        .map_err(|_error| MptpPluginError::Unavailable)?;
    let mut body_reader = SliceBuffRead::new(&body[..]);
    let _ = session
        .send_req_body_async(&mut body_reader)
        .may_cancel_with(cancel.child_token())
        .await
        .map_err(|_error| MptpPluginError::Unavailable)?;
    let response = session
        .recv_resp_prefix_async()
        .may_cancel_with(cancel.child_token())
        .await
        .map_err(|_error| MptpPluginError::Unavailable)?;
    if TrResponsePrefix::status(&response) == Status::Ok {
        Result::Ok(())
    } else {
        Result::Err(MptpPluginError::Unavailable)
    }
}

/// 构造仅启用 cookie 插件的标准可插拔客户端。
fn cookie_only_client_(
    client: MptpClient<TestClientCfg>,
    jar: Shared<InMemCookiesJar<Global>, CoreAlloc>,
    clock: Shared<dyn TrMptpElapsedClock, CoreAlloc>,
) -> CookieOnlyClient {
    let plugins = MptpPlugins::new(
        MptpCookiePlugin::new(jar, clock, Global, Option::Some("test.local"), true),
        NoCredentials,
        NoAttemptPolicy,
    );
    PluggableMptpClient::new(client, plugins)
}

/// 构造完整的新插件客户端，并让登录 provider 使用共享 jar 的独立标准客户端。
fn raw_main_client_(
    client: MptpClient<TestClientCfg>,
    login_client: MptpClient<TestClientCfg>,
    jar: Shared<InMemCookiesJar<Global>, CoreAlloc>,
    clock: Shared<dyn TrMptpElapsedClock, CoreAlloc>,
) -> RawMainClient {
    let login_client = cookie_only_client_(login_client, jar.clone(), clock.clone());
    let provider = RawLoginProvider {
        client_: login_client,
    };
    let plugins = MptpPlugins::new(
        MptpCookiePlugin::new(jar, clock, Global, Option::Some("test.local"), true),
        MptpTokenCredentialsPlugin::new(provider, Global),
        MptpAuthAttemptPolicy,
    );
    PluggableMptpClient::new(client, plugins)
}

/// 门控登录 provider：登录被调用时计数，并在释放前等待或响应取消。
struct GatedRawLoginProvider {
    /// 真正执行 `/login` 的 provider。
    inner_: RawLoginProvider,

    /// 登录调用计数。
    started_: Shared<AtomicUsize, CoreAlloc>,

    /// 为 `true` 时允许登录继续执行。
    release_: Shared<AtomicBool, CoreAlloc>,
}

#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(GatedRawLoginFuture, pub(crate), new(pub(crate)))]
async fn gated_raw_login_future_<'f, K>(
    provider: &'f GatedRawLoginProvider,
    cancel: K,
) -> Result<(), MptpPluginError<Global>>
where
    K: TrCancellationToken,
{
    provider.started_.fetch_add(1usize, Ordering::SeqCst);
    while !provider.release_.load(Ordering::Acquire) {
        if cancel.is_cancelled() {
            return Result::Err(MptpPluginError::Cancelled);
        }
        tokio::task::yield_now().await;
    }
    raw_login_future_(&provider.inner_, cancel).await
}

impl TrMptpCredentialProvider for GatedRawLoginProvider {
    type Error = MptpPluginError<Global>;

    fn login_async<'f, C>(
        &'f self,
        _challenge: &'f C,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), Self::Error>> + 'f
    where
        C: TrAuthChallenge + ?Sized,
    {
        GatedRawLoginFutureAsync::new(self)
    }
}

/// 构造测试用请求前缀；`body` 非空时声明定长请求体。
fn raw_prefix_(location: &'static str, method: AccessMethod, body: &[u8]) -> RequestPrefix<Global> {
    let mut prefix = RequestPrefix::new_in(method, location, Global);
    if !body.is_empty() {
        prefix
            .headers_mut(Global)
            .set_num(StdHeaderKey::Body_Size, body.len() as u16);
    }
    prefix
}

/// 用标准客户端完成一次原始调用并返回回复前缀状态；不读取回复体。
async fn raw_exchange_status_<P, R>(
    client: &PluggableMptpClient<TestClientCfg, P>,
    prefix: R,
    body: &[u8],
    suffix: Option<&[u8]>,
) -> Status
where
    P: TrMptpPluginsManager,
    R: TrRequestPrefix,
{
    let mut session = client
        .request_roundtrip_async(prefix)
        .may_cancel_with(NonCancellableToken::new())
        .await
        .expect("应能建立会话");
    if !body.is_empty() {
        let mut body_reader = SliceBuffRead::new(body);
        let _ = session
            .send_req_body_async(&mut body_reader)
            .may_cancel_with(NonCancellableToken::new())
            .await
            .expect("应能发送请求体");
    }
    if let Option::Some(suffix) = suffix {
        let mut suffix_reader = SliceBuffRead::new(suffix);
        let _ = session
            .send_req_suffix_async(&mut suffix_reader)
            .may_cancel_with(NonCancellableToken::new())
            .await
            .expect("应能发送请求后缀");
    }
    let response = session
        .recv_resp_prefix_async()
        .may_cancel_with(NonCancellableToken::new())
        .await
        .expect("应能接收回复前缀");
    TrResponsePrefix::status(&response)
}

/// 可重放的 `Call` 请求前缀包装：`Call` 默认不可重放，这里为幂等 `/protected` 显式声明。
struct ReplayableCallPrefix_ {
    /// 实际前缀。
    inner_: RequestPrefix<Global>,
}

impl TrMsgPrefix for ReplayableCallPrefix_ {
    type Headers<'f>
        = Headers<Global>
    where
        Self: 'f;

    fn headers(&self) -> Option<&Self::Headers<'_>> {
        self.inner_.headers()
    }
}

impl TrRequestPrefix for ReplayableCallPrefix_ {
    fn method(&self) -> AccessMethod {
        self.inner_.method()
    }

    fn location(&self) -> &str {
        self.inner_.location()
    }

    fn replayability(&self) -> RequestReplayability {
        RequestReplayability::Replayable
    }
}

/// 构造显式声明为可重放的 `Call` 请求前缀包装。
fn replayable_call_prefix_(location: &'static str, body: &[u8]) -> ReplayableCallPrefix_ {
    ReplayableCallPrefix_ {
        inner_: raw_prefix_(location, AccessMethod::Call, body),
    }
}

/// 用标准可插拔客户端完成一次受保护调用：cookie 插件自动携带/更新 `Set-Cookie`，
/// credential 插件观察 401 挑战并通过登录 provider 取凭据后重试一次。
async fn raw_pluggable_client_scenario_() {
    let state = TestState::new_(false);
    let jar = Shared::new(InMemCookiesJar::new(Global), CoreAlloc);
    with_connection_(state, move |client, login_client, state| async move {
        let clock: Shared<dyn TrMptpElapsedClock, CoreAlloc> =
            Shared::new(MptpElapsedClock::new(ManualClock::new()), CoreAlloc);
        let main_client = raw_main_client_(client, login_client, jar, clock);
        let body = [0xa1u8, b'x'];
        let status = raw_exchange_status_(
            &main_client,
            replayable_call_prefix_("/protected", &body),
            &body,
            Option::None,
        )
        .await;
        assert_eq!(status, Status::Ok);
        assert_eq!(state.login_hits_.load(Ordering::SeqCst), 1usize);
        assert_eq!(state.protected_hits_.load(Ordering::SeqCst), 1usize);
    })
    .await;
}

/// 401 带回复体和挑战头时，客户端释放旧会话并重试；第二次 401 不再无限恢复。
async fn raw_pluggable_challenge_body_scenario_() {
    let state = TestState::new_(false);
    let jar = Shared::new(InMemCookiesJar::new(Global), CoreAlloc);
    with_connection_(state, move |client, login_client, state| async move {
        let clock: Shared<dyn TrMptpElapsedClock, CoreAlloc> =
            Shared::new(MptpElapsedClock::new(ManualClock::new()), CoreAlloc);
        let main_client = raw_main_client_(client, login_client, jar, clock);
        let body = [0xa1u8, b'x'];
        let status = raw_exchange_status_(
            &main_client,
            replayable_call_prefix_("/challenge-body", &body),
            &body,
            Option::None,
        )
        .await;
        assert_eq!(status, Status::Unauthorized);
        assert_eq!(state.challenge_hits_.load(Ordering::SeqCst), 2usize);
        assert_eq!(state.login_hits_.load(Ordering::SeqCst), 1usize);
    })
    .await;
}

/// 登录、成功响应轮换与后续请求携带新 token 的 cookie 更新链路。
async fn raw_pluggable_cookie_rotation_scenario_() {
    let state = TestState::new_(false);
    let jar = Shared::new(InMemCookiesJar::new(Global), CoreAlloc);
    with_connection_(state, move |client, login_client, state| async move {
        let clock: Shared<dyn TrMptpElapsedClock, CoreAlloc> =
            Shared::new(MptpElapsedClock::new(ManualClock::new()), CoreAlloc);
        let login_client = cookie_only_client_(login_client, jar.clone(), clock.clone());
        let main_client = cookie_only_client_(client, jar, clock);
        let body = [0xa1u8, b'x'];
        let status = raw_exchange_status_(
            &login_client,
            raw_prefix_("/login", AccessMethod::Call, &body),
            &body,
            Option::None,
        )
        .await;
        assert_eq!(status, Status::Ok);
        let status = raw_exchange_status_(
            &main_client,
            raw_prefix_("/rotate", AccessMethod::Call, &body),
            &body,
            Option::None,
        )
        .await;
        assert_eq!(status, Status::Ok);
        let status = raw_exchange_status_(
            &main_client,
            raw_prefix_("/protected", AccessMethod::Call, &body),
            &body,
            Option::None,
        )
        .await;
        assert_eq!(status, Status::Ok);
        assert_eq!(
            state.last_token_.lock().expect("测试锁未中毒").as_slice(),
            b"token-2"
        );
    })
    .await;
}

/// 共享 ManualClock 下 cookie 在 Max-Age 前可携带、推进时钟后过期不再携带。
async fn raw_pluggable_cookie_expiry_scenario_() {
    let state = TestState::new_(false);
    let jar = Shared::new(InMemCookiesJar::new(Global), CoreAlloc);
    let manual = ManualClock::new();
    let elapsed: Shared<dyn TrMptpElapsedClock, CoreAlloc> =
        Shared::new(MptpElapsedClock::new(manual.clone()), CoreAlloc);
    {
        let seed_plugin = MptpCookiePlugin::new(
            jar.clone(),
            elapsed.clone(),
            Global,
            Option::Some("test.local"),
            true,
        );
        let target = CookieRequestTarget::from_parts(Option::Some("test.local"), "/", true, Global)
            .expect("种子目标应合法");
        let token = AuthToken::from_bytes(b"token-1", Global).expect("测试 token 应合法");
        let header = issue_auth_token_cookie_header(
            &token,
            Option::Some("/"),
            Expiration::MaxAge(Duration::from_secs(10)),
            Global,
        )
        .expect("应能构造 Max-Age 认证 cookie");
        let mut headers = Headers::new_in(Global);
        headers.add(StdHeaderKey::Set_Cookie, header);
        seed_plugin
            .apply_set_cookie_async(&target, elapsed.elapsed(), &headers)
            .may_cancel_with(NonCancellableToken::new())
            .await
            .expect("应能把种子 cookie 写入 jar");
    }
    with_connection_(state, move |client, _login_client, state| async move {
        let main_client = cookie_only_client_(client, jar, elapsed);
        let body = [0xa1u8, b'x'];
        let status = raw_exchange_status_(
            &main_client,
            raw_prefix_("/protected", AccessMethod::Call, &body),
            &body,
            Option::None,
        )
        .await;
        assert_eq!(status, Status::Ok, "过期前应携带有效 cookie");
        manual.advance_by(Duration::from_secs(11));
        let status = raw_exchange_status_(
            &main_client,
            raw_prefix_("/protected", AccessMethod::Call, &body),
            &body,
            Option::None,
        )
        .await;
        assert_eq!(status, Status::Unauthorized, "过期后不应再携带 cookie");
        assert_eq!(state.protected_hits_.load(Ordering::SeqCst), 1usize);
    })
    .await;
}

/// 认证恢复只在两次尝试内进行：第二次 401 后返回当前响应，不再继续登录。
async fn raw_pluggable_retry_budget_scenario_() {
    let state = TestState::new_(true);
    let jar = Shared::new(InMemCookiesJar::new(Global), CoreAlloc);
    with_connection_(state, move |client, login_client, state| async move {
        let clock: Shared<dyn TrMptpElapsedClock, CoreAlloc> =
            Shared::new(MptpElapsedClock::new(ManualClock::new()), CoreAlloc);
        let main_client = raw_main_client_(client, login_client, jar, clock);
        let body = [0xa1u8, b'x'];
        let status = raw_exchange_status_(
            &main_client,
            replayable_call_prefix_("/protected", &body),
            &body,
            Option::None,
        )
        .await;
        assert_eq!(status, Status::Unauthorized);
        assert_eq!(state.login_hits_.load(Ordering::SeqCst), 1usize);
        assert_eq!(state.protected_hits_.load(Ordering::SeqCst), 0usize);
    })
    .await;
}

/// 不可重放、已发 suffix 与 Pull/Push 流式调用收到 401 时都不触发认证恢复。
async fn raw_pluggable_suffix_streaming_scenario_() {
    let state = TestState::new_(false);
    let jar = Shared::new(InMemCookiesJar::new(Global), CoreAlloc);
    with_connection_(state, move |client, login_client, state| async move {
        let clock: Shared<dyn TrMptpElapsedClock, CoreAlloc> =
            Shared::new(MptpElapsedClock::new(ManualClock::new()), CoreAlloc);
        let main_client = raw_main_client_(client, login_client, jar, clock);
        let body = [0xa1u8, b'x'];
        let status = raw_exchange_status_(
            &main_client,
            raw_prefix_("/protected", AccessMethod::Call, &body),
            &body,
            Option::None,
        )
        .await;
        assert_eq!(status, Status::Unauthorized);
        let status = raw_exchange_status_(
            &main_client,
            raw_prefix_("/protected", AccessMethod::Call, &[]),
            &[],
            Option::Some(b"chunk"),
        )
        .await;
        assert_eq!(status, Status::Unauthorized);
        let status = raw_exchange_status_(
            &main_client,
            raw_prefix_("/stream-pull", AccessMethod::Pull, &[]),
            &[],
            Option::None,
        )
        .await;
        assert_eq!(status, Status::Unauthorized);
        let status = raw_exchange_status_(
            &main_client,
            raw_prefix_("/stream-push", AccessMethod::Push, &[]),
            &[],
            Option::Some(b"push-data"),
        )
        .await;
        assert_eq!(status, Status::Unauthorized);
        assert_eq!(state.login_hits_.load(Ordering::SeqCst), 0usize);
    })
    .await;
}

/// 两个并发受保护请求共享同一 credential 插件时，真实路径只触发一次登录。
async fn raw_pluggable_singleflight_scenario_() {
    let state = TestState::new_(false);
    let jar = Shared::new(InMemCookiesJar::new(Global), CoreAlloc);
    let started = Shared::new(AtomicUsize::new(0usize), CoreAlloc);
    let release = Shared::new(AtomicBool::new(false), CoreAlloc);
    with_connection_(state, move |client, login_client, state| async move {
        let clock: Shared<dyn TrMptpElapsedClock, CoreAlloc> =
            Shared::new(MptpElapsedClock::new(ManualClock::new()), CoreAlloc);
        let login_client = cookie_only_client_(login_client, jar.clone(), clock.clone());
        let provider = GatedRawLoginProvider {
            inner_: RawLoginProvider {
                client_: login_client,
            },
            started_: started.clone(),
            release_: release.clone(),
        };
        let plugins = MptpPlugins::new(
            MptpCookiePlugin::new(jar, clock, Global, Option::Some("test.local"), true),
            MptpTokenCredentialsPlugin::new(provider, Global),
            MptpAuthAttemptPolicy,
        );
        let main_client = PluggableMptpClient::new(client, plugins);
        let body = [0xa1u8, b'x'];
        let first = raw_exchange_status_(
            &main_client,
            replayable_call_prefix_("/protected", &body),
            &body,
            Option::None,
        );
        let second = raw_exchange_status_(
            &main_client,
            replayable_call_prefix_("/protected", &body),
            &body,
            Option::None,
        );
        let release_fut = async {
            while started.load(Ordering::SeqCst) == 0usize {
                tokio::task::yield_now().await;
            }
            tokio::task::yield_now().await;
            release.store(true, Ordering::Release);
        };
        let (first, second, _) = tokio::join!(first, second, release_fut);
        assert_eq!(first, Status::Ok);
        assert_eq!(second, Status::Ok);
        assert_eq!(state.login_hits_.load(Ordering::SeqCst), 1usize);
        assert_eq!(state.protected_hits_.load(Ordering::SeqCst), 2usize);
        assert_eq!(started.load(Ordering::SeqCst), 1usize);
    })
    .await;
}

/// acquire 等待期间取消时返回取消错误，而不是返回旧 401 或继续发送重试。
async fn raw_pluggable_cancel_acquire_scenario_() {
    let state = TestState::new_(false);
    let jar = Shared::new(InMemCookiesJar::new(Global), CoreAlloc);
    let started = Shared::new(AtomicUsize::new(0usize), CoreAlloc);
    let release = Shared::new(AtomicBool::new(false), CoreAlloc);
    with_connection_(state, move |client, login_client, state| async move {
        let clock: Shared<dyn TrMptpElapsedClock, CoreAlloc> =
            Shared::new(MptpElapsedClock::new(ManualClock::new()), CoreAlloc);
        let login_client = cookie_only_client_(login_client, jar.clone(), clock.clone());
        let provider = GatedRawLoginProvider {
            inner_: RawLoginProvider {
                client_: login_client,
            },
            started_: started.clone(),
            release_: release.clone(),
        };
        let plugins = MptpPlugins::new(
            MptpCookiePlugin::new(jar, clock, Global, Option::Some("test.local"), true),
            MptpTokenCredentialsPlugin::new(provider, Global),
            MptpAuthAttemptPolicy,
        );
        let main_client = PluggableMptpClient::new(client, plugins);
        let body = [0xa1u8, b'x'];
        let source = CancellationSource::new();
        let call_fut = async {
            let mut session = main_client
                .request_roundtrip_async(replayable_call_prefix_("/protected", &body))
                .may_cancel_with(source.child_token())
                .await?;
            let mut body_reader = SliceBuffRead::new(&body[..]);
            let _ = session
                .send_req_body_async(&mut body_reader)
                .may_cancel_with(source.child_token())
                .await?;
            let _ = session
                .recv_resp_prefix_async()
                .may_cancel_with(source.child_token())
                .await?;
            Result::<(), MptpClientError<_>>::Ok(())
        };
        let cancel_fut = async {
            while started.load(Ordering::SeqCst) == 0usize {
                tokio::task::yield_now().await;
            }
            source.cancel();
        };
        let (result, _) = tokio::join!(call_fut, cancel_fut);
        assert!(
            matches!(result, Result::Err(MptpClientError::Cancelled)),
            "取消应返回 Cancelled，实际 {result:?}"
        );
        assert_eq!(state.login_hits_.load(Ordering::SeqCst), 0usize);
        assert_eq!(state.protected_hits_.load(Ordering::SeqCst), 0usize);
    })
    .await;
}

/// 通过通用 `TrMptpClientBumpExt` 方法糖在真实连接上发送带请求体与后缀的 `Call`。
async fn generic_request_builder_scenario_() {
    let state = TestState::new_(false);
    with_connection_(state, move |client, _login_client, state| async move {
        let client = PluggableMptpClient::new(client, MptpPlugins::empty());
        let _ = client.head("/public");
        let _ = client.view("/public");
        let _ = client.post("/public");
        let _ = client.drop("/public");
        let _ = client.push("/public");
        let _ = client.pull("/public");
        let _ = client.call("/public");
        let body = [0xa7u8, b'g', b'e', b'n', b'e', b'r', b'i', b'c'];
        let response = client
            .call("/public")
            .body_bytes(&body)
            .send_async()
            .await
            .expect("通用方法糖应能发起带请求体的 Call");
        assert_eq!(response.status(), Status::Ok);
        drop(response);
        assert_eq!(state.public_hits_.load(Ordering::SeqCst), 1usize);

        let mut sized_reader = SliceBuffRead::new(&body[..]);
        let response = client
            .call("/public")
            .body_sized(&mut sized_reader, body.len())
            .send_async()
            .await
            .expect("通用方法糖应能发起定长请求体 Call");
        assert_eq!(response.status(), Status::Ok);
        drop(response);
        assert_eq!(state.public_hits_.load(Ordering::SeqCst), 2usize);

        let mut chunked_reader = SliceBuffRead::new(&body[..]);
        let response = client
            .call("/public")
            .body_chunked(&mut chunked_reader)
            .send_async()
            .await
            .expect("通用方法糖应能发起分块请求体 Call");
        assert_eq!(response.status(), Status::Ok);
        drop(response);
        assert_eq!(state.public_hits_.load(Ordering::SeqCst), 3usize);

        let mut suffix_reader = SliceBuffRead::new(&b"suffix"[..]);
        let response = client
            .call("/public")
            .body_bytes(&body)
            .suffix(&mut suffix_reader)
            .send_async()
            .await
            .expect("通用方法糖应能发起带后缀的 Call");
        assert_eq!(response.status(), Status::Ok);
        drop(response);
        assert_eq!(state.public_hits_.load(Ordering::SeqCst), 4usize);
    })
    .await;
}

/// 测试真实连接下 `PluggableMptpClient` 的 cookie / credential / 尝试策略插件协作。
/// Test that the cookie, credential and attempt-policy plugins cooperate through
/// `PluggableMptpClient` over a real connection.
///
/// - 手段：用 `mptp_client` 的组合插件通过标准 `TrMptpClient` 流程发送可重放幂等
///   unary 到受保护资源；cookie 插件共享 jar，credential 插件的 provider 用另一个
///   标准客户端调用 `/login`。
/// - 判断：首次 401 后只登录一次并重试成功，受保护 handler 只执行一次。
///
/// - Means: send a replayable idempotent unary to the protected resource through the
///   standard `TrMptpClient` flow using the `mptp_client` plugin stack; the cookie plugin
///   shares the jar and the credential provider calls `/login` through another standard
///   client.
/// - Verdict: after the first 401, login happens once and the retry succeeds; the
///   protected handler runs once.
#[test]
fn policy_e2e_raw_pluggable_client_plugins_() {
    run_isolated_(raw_pluggable_client_scenario_);
}

/// 测试 401 带回复体且首次回复体未读时，标准客户端仍释放旧会话并重试一次。
/// Test that the standard client releases the old session and retries once even when the
/// first 401 response has an unread body.
///
/// - 手段：服务端 `/challenge-body` 每次返回带回复体与 MissingToken 挑战的 401；完整
///   插件客户端发送可重放 `Call`，登录 provider 通过 `/login` 获取 cookie。
/// - 判断：最终状态为 401，challenge handler 命中两次、登录一次，说明第一次未读回复体
///   没有阻塞重试，第二次 401 不再继续恢复。
///
/// - Means: the server `/challenge-body` always returns a 401 with a body and a
///   MissingToken challenge; the full plugin client sends a replayable `Call` and the login
///   provider obtains a cookie through `/login`.
/// - Verdict: the final status is 401, the challenge handler runs twice and login runs
///   once, proving the unread first body does not block the retry and the second 401 does
///   not recover again.
#[test]
fn policy_e2e_raw_pluggable_challenge_body_retry_() {
    run_isolated_(raw_pluggable_challenge_body_scenario_);
}

/// 测试标准客户端在真实连接上应用登录与成功响应轮换的 `Set-Cookie`。
/// Test that the standard client applies `Set-Cookie` from login and response rotation
/// over a real connection.
///
/// - 手段：两个共享 jar 的 cookie-only 客户端依次调用 `/login`、`/rotate`、`/protected`。
/// - 判断：三次均为 200，且最后一次验证器看到的是轮换后的 `token-2`。
///
/// - Means: two cookie-only clients sharing one jar call `/login`, `/rotate` and
///   `/protected` in sequence.
/// - Verdict: all three return 200 and the verifier sees the rotated `token-2` on the final
///   request.
#[test]
fn policy_e2e_raw_pluggable_cookie_rotation_() {
    run_isolated_(raw_pluggable_cookie_rotation_scenario_);
}

/// 测试标准客户端的共享 `ManualClock` 控制 cookie 的 Max-Age 过期。
/// Test that the standard client's shared `ManualClock` controls Max-Age cookie expiry.
///
/// - 手段：向共享 jar 种入有效期 10 秒的 `token-1` 认证 cookie，在推进时钟前后各发一次
///   `/protected`。
/// - 判断：过期前返回 200 且受保护 handler 命中一次；推进 11 秒后返回 401。
///
/// - Means: seed a 10-second `token-1` auth cookie into the shared jar, then send
///   `/protected` before and after advancing the clock.
/// - Verdict: before expiry returns 200 with one protected handler hit; after 11 seconds it
///   returns 401.
#[test]
fn policy_e2e_raw_pluggable_cookie_expiry_() {
    run_isolated_(raw_pluggable_cookie_expiry_scenario_);
}

/// 测试标准客户端认证恢复最多重试一次：第二次 401 后直接返回当前响应。
/// Test that standard-client authentication recovery retries at most once and returns the
/// current response after a second 401.
///
/// - 手段：服务端验证器拒绝所有 cookie；完整插件客户端发送可重放 `/protected`。
/// - 判断：最终状态为 401，登录一次，受保护 handler 零次。
///
/// - Means: the server verifier rejects every cookie; the full plugin client sends a
///   replayable `/protected`.
/// - Verdict: the final status is 401, login runs once, and the protected handler runs zero
///   times.
#[test]
fn policy_e2e_raw_pluggable_retry_budget_() {
    run_isolated_(raw_pluggable_retry_budget_scenario_);
}

/// 测试不可重放、已发 suffix 与 Pull/Push 流式请求在真实连接上都不自动重试。
/// Test that non-replayable requests, requests with a started suffix, and Pull/Push
/// streaming requests never auto-retry over a real connection.
///
/// - 手段：同一完整插件客户端依次发送不可重放 `Call`、带 suffix 的 `Call`、`Pull` 与带
///   suffix 的 `Push` 到需要认证的路径。
/// - 判断：四次都是 401，且登录零次。
///
/// - Means: the same full plugin client sends a non-replayable `Call`, a `Call` with a
///   suffix, a `Pull`, and a `Push` with a suffix to authenticated paths.
/// - Verdict: all four return 401 and login runs zero times.
#[test]
fn policy_e2e_raw_pluggable_suffix_streaming_() {
    run_isolated_(raw_pluggable_suffix_streaming_scenario_);
}

/// 测试真实连接下两个并发请求共享同一 credential 插件时 singleflight 只登录一次。
/// Test that two concurrent requests sharing one credential plugin log in only once through
/// singleflight over a real connection.
///
/// - 手段：两个并发可重放 `/protected` 请求共享完整插件客户端，门控 provider 等待释放。
/// - 判断：两者最终都 200，登录一次、受保护 handler 两次、provider 启动一次。
///
/// - Means: two concurrent replayable `/protected` requests share one full plugin client,
///   with a gated provider waiting for release.
/// - Verdict: both finish 200, login runs once, the protected handler runs twice, and the
///   provider starts once.
#[test]
fn policy_e2e_raw_pluggable_singleflight_() {
    run_isolated_(raw_pluggable_singleflight_scenario_);
}

/// 测试真实连接下 acquire 等待期间取消返回 `Cancelled`，且不再发送重试。
/// Test that cancelling while acquire is waiting returns `Cancelled` over a real
/// connection without sending a retry.
///
/// - 手段：门控 provider 进入 acquire 后，由并发任务取消请求的取消源。
/// - 判断：请求返回 `MptpClientError::Cancelled`，登录与受保护 handler 都为 0 次。
///
/// - Means: after the gated provider enters acquire, a concurrent task cancels the
///   request's cancellation source.
/// - Verdict: the request returns `MptpClientError::Cancelled`, and both login and the
///   protected handler run zero times.
#[test]
fn policy_e2e_raw_pluggable_cancel_acquire_() {
    run_isolated_(raw_pluggable_cancel_acquire_scenario_);
}

/// 测试通用 `TrMptpClientBumpExt` 方法糖在真实连接上共享请求体、后缀、半关闭与响应路径。
/// Test that the generic `TrMptpClientBumpExt` method sugar shares the request body, suffix,
/// half-close and response path over a real connection.
///
/// - 手段：用空插件管理器包装真实连接上的 `PluggableMptpClient`，先构造七个方法糖的
///   builder，再通过 `invoke` 发送 `body_bytes`、`body_sized`、`body_chunked` 与带 suffix
///   的 `Call`。
/// - 判断：四次回复状态均为 200，服务端公共 handler 命中四次，说明方法糖、定长/分块
///   请求体、后缀与显式 close 都通过通用层完成，而不依赖 smux 旧 `RequestBuilder`。
///
/// - Means: wrap the real-connection `PluggableMptpClient` with an empty plugin manager,
///   construct builders for all seven method-sugar entries, then send `Call`s with
///   `body_bytes`, `body_sized`, `body_chunked` and an additional suffix.
/// - Verdict: all four responses are 200 and the server public handler runs four times,
///   proving the method sugar, sized/chunked bodies, suffix and explicit close all went
///   through the generic layer rather than the old smux `RequestBuilder`.
#[test]
fn policy_e2e_generic_request_builder_() {
    run_isolated_(generic_request_builder_scenario_);
}

/// 测试真实连接下的公共/受保护资源、可重放 unary 认证重试一次、cookie 自动携带、
/// 成功响应轮换、403 不重试与取消后不再发请求。
/// Test public/protected resources, one auth retry for a replayable unary, automatic cookie
/// attach, rotation on a successful response, no retry on 403, and no request after cancel
/// over a real connection.
///
/// - 手段：在真实 TCP + smux 连接上装配服务端 router + auth middleware 与客户端
///   `ClientPolicy`；依次调用公共资源、受保护资源、带显式 `Authorization` 的 403、
///   `/rotate` 与预取消的调用。
/// - 判断：首次受保护调用 401 后登录一次并重试成功（attempts=2、handler 只执行一次）；
///   403 不触发登录且 attempts=1；轮换后后续请求携带 token-2；取消调用 attempts=0 且
///   handler 命中数不变。
///
/// - Means: wire a server router + auth middleware and a client `ClientPolicy` over a
///   real TCP + smux connection; call the public resource, the protected resource, a 403
///   with explicit `Authorization`, `/rotate` and a pre-cancelled call.
/// - Verdict: the first protected call gets 401, logs in once and retries successfully
///   (attempts = 2, handler runs once); 403 does not trigger login and uses attempts = 1;
///   after rotation the next request carries token-2; the cancelled call has attempts = 0
///   and does not change the handler hit count.
#[test]
fn policy_e2e_auth_retry_and_rotation_() {
    run_isolated_(auth_retry_and_rotation_scenario_);
}

/// 测试真实连接下的 401/403 挑战短路、pending `Set-Cookie` 合并与显式 Authorization 优先级。
/// Test 401/403 challenge short-circuiting, pending `Set-Cookie` merging and explicit
/// Authorization precedence over a real connection.
///
/// - 手段：使用不带凭据管理器的 `ClientPolicy` 调用受保护资源：无凭据、非法
///   `Authorization`、有效 `Authorization` 各一次，并检查 jar。
/// - 判断：无凭据返回 401 MissingToken 且挑战字段与元数据一致、handler 未执行；401 响应
///   的 pending `Set-Cookie` 写入 jar；非法凭据返回 InvalidToken；有效 `Authorization`
///   放行且凭据来源为 `Authorization`。
///
/// - Means: call the protected resource with a credential-manager-free `ClientPolicy`
///   three times (no credential, invalid `Authorization`, valid `Authorization`) and
///   inspect the jar.
/// - Verdict: missing credentials yield 401 MissingToken with metadata fields and no
///   handler run; the pending `Set-Cookie` on the 401 response reaches the jar; invalid
///   credentials yield InvalidToken; valid `Authorization` passes with source
///   `Authorization`.
#[test]
fn policy_e2e_challenges_and_pending_headers_() {
    run_isolated_(challenges_and_pending_headers_scenario_);
}

/// 测试真实连接下同一认证域的并发请求只触发一次登录（singleflight）。
/// Test that concurrent requests in the same auth domain trigger only one login
/// (singleflight) over a real connection.
///
/// - 手段：同一 `ClientPolicy` 并发发起三个无凭据的受保护 unary 调用。
/// - 判断：三个调用最终都成功；登录 handler 只命中一次；受保护 handler 命中三次。
///
/// - Means: run three credential-free protected unary calls concurrently on one
///   `ClientPolicy`.
/// - Verdict: all three succeed; the login handler runs once; the protected handler runs
///   three times.
#[test]
fn policy_e2e_singleflight_() {
    run_isolated_(singleflight_scenario_);
}

/// 测试真实连接下认证重试预算耗尽后返回最后一次 401，而不是无限循环。
/// Test that exhausting the auth retry budget returns the last 401 instead of looping
/// over a real connection.
///
/// - 手段：使用对所有凭据都返回 `Invalid` 的验证器，发送一次无凭据的可重放受保护
///   unary 调用。
/// - 判断：登录只发生一次；共尝试两次；handler 从未执行；最终挑战为 InvalidToken 且
///   结果是 401。
///
/// - Means: use a verifier that rejects every credential and send one credential-free
///   replayable protected unary call.
/// - Verdict: login happens once; there are two attempts; the handler never runs; the
///   final challenge is InvalidToken and the result is 401.
#[test]
fn policy_e2e_budget_() {
    run_isolated_(budget_scenario_);
}

/// 测试真实连接下服务端请求入口与客户端 cookie 目标使用同一份 canonical path。
/// Test that the server request entry and the client cookie target use the same canonical
/// path over a real connection.
///
/// - 手段：用包含 dot-segment、重复斜杠与尾斜杠的 `/a/../public//` 发起公共调用，并同时
///   构造客户端 cookie 目标。
/// - 判断：调用成功；handler 看到的 location 与 cookie target 的 path 都是 `/public/`。
///
/// - Means: call the public endpoint with `/a/../public//` (dot segment, repeated slash and
///   trailing slash) and also build a client cookie target for the same input.
/// - Verdict: the call succeeds; the handler sees `/public/` and the cookie target path is
///   also `/public/`.
#[test]
fn policy_e2e_canonical_path_() {
    run_isolated_(canonical_path_scenario_);
}
