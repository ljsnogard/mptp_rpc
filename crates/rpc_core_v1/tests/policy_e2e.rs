//! 客户端操作策略与服务端认证 / Cookie 的真实连接端到端集成测试。
//!
//! 测试在真实 tokio TCP socket 上装配 `smux_core` 连接、服务端 `MptpServlet` +
//! `RadixRouter` + `AuthMiddleware` 与客户端 `MptpClient` + `ClientPolicy`，覆盖公共 /
//! 受保护资源、401/403 挑战、pending response headers、cookie 自动携带与更新、认证重试、
//! 预算、取消与 singleflight。
//!
//! # `policy_e2e`: real-connection integration tests for client policy and server auth
//!
//! These tests wire a real tokio TCP + `smux_core` connection into a server `MptpServlet`
//! (router + auth middleware) and a client `MptpClient` + `ClientPolicy`, covering public
//! and protected resources, 401/403 challenges, pending headers, cookie attach/update,
//! auth retry, budgets, cancellation and singleflight.

#![feature(impl_trait_in_assoc_type)]

use std::{
    alloc::Global,
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use abs_art_facade::TrLocalScope;
use abs_art_mock_clock::ManualClock;
use buffex_tokio_adapt::{BuffRead, BuffWrite, DefaultAllocConfig};
use gen_mcf2::gen_may_cancel_future;
use mptp_client::{
    MptpAuthAttemptPolicy, MptpCookiePlugin, MptpElapsedClock, MptpPluginError, MptpPlugins,
    MptpTokenCredentialsPlugin, NoAttemptPolicy, NoCredentials, PluggableMptpClient,
    TrMptpCredentialProvider, TrMptpElapsedClock,
};
use mptp_serving::{
    AuthCredentialSource, AuthCredentials, AuthDecision, AuthIdentity, AuthMiddleware, Endpoint,
    HandlerFuture, MethodSet, MiddlewareFuture, MptpContext, NextFn, RadixRouter, RequireAuth,
    TrAuthVerifier, TrEndpointHandler, TrMiddleware, box_future_, issue_auth_token_cookie_header,
};
use mptp_smux::{
    K_DEFAULT_SERVING_DOCK, ServeError, client::MptpClient, serving::MptpServlet,
    x_deps::abs_smux::conn::TrConnection,
};
use mptp_wire::{
    Headers, RequestPrefix,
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
type TestRouter = RadixRouter<TestServerCfg, TestState>;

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
    fn new_(reject_all: bool) -> Arc<Self> {
        Arc::new(TestState {
            public_hits_: AtomicUsize::new(0usize),
            protected_hits_: AtomicUsize::new(0usize),
            login_hits_: AtomicUsize::new(0usize),
            last_token_: Mutex::new(Vec::new()),
            last_source_: Mutex::new(Option::None),
            last_location_: Mutex::new(String::new()),
            reject_all_: reject_all,
        })
    }
}

/// 测试认证验证器：按 token 文本给出身份与 scope。
#[derive(Clone)]
struct TestVerifier {
    /// 服务端共享状态。
    state_: Arc<TestState>,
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

impl TrEndpointHandler<TestServerCfg, TestState> for FallbackHandler_ {
    fn handle<'f, 'x>(
        &'x self,
        ctx: &'x mut MptpContext<'f, TestServerCfg, TestState>,
    ) -> HandlerFuture<'x>
    where
        'f: 'x,
    {
        let bump = ctx.bump_clone();
        box_future_(bump, async move {
            ctx.session_mut()
                .response(Status::NotFound)
                .no_body_async()
                .await?;
            Result::Ok(())
        })
    }
}

/// `/public` handler：无需认证，回显请求体。
struct PublicHandler_;

impl TrEndpointHandler<TestServerCfg, TestState> for PublicHandler_ {
    fn handle<'f, 'x>(
        &'x self,
        ctx: &'x mut MptpContext<'f, TestServerCfg, TestState>,
    ) -> HandlerFuture<'x>
    where
        'f: 'x,
    {
        let bump = ctx.bump_clone();
        box_future_(bump, async move {
            let _ = ctx.state().public_hits_.fetch_add(1usize, Ordering::SeqCst);
            *ctx.state().last_location_.lock().expect("测试锁未中毒") = ctx.location().to_string();
            let name: String = decode_body_async(ctx.session_mut()).await?;
            let reply = std::format!("public:{name}");
            write_ok_async(ctx.session_mut(), &reply).await?;
            Result::Ok(())
        })
    }
}

/// `/protected` handler：只在认证通过后执行，回显请求体。
struct ProtectedHandler_;

impl TrEndpointHandler<TestServerCfg, TestState> for ProtectedHandler_ {
    fn handle<'f, 'x>(
        &'x self,
        ctx: &'x mut MptpContext<'f, TestServerCfg, TestState>,
    ) -> HandlerFuture<'x>
    where
        'f: 'x,
    {
        let bump = ctx.bump_clone();
        box_future_(bump, async move {
            let _ = ctx
                .state()
                .protected_hits_
                .fetch_add(1usize, Ordering::SeqCst);
            let name: String = decode_body_async(ctx.session_mut()).await?;
            let reply = std::format!("protected:{name}");
            write_ok_async(ctx.session_mut(), &reply).await?;
            Result::Ok(())
        })
    }
}

/// `/login` handler：公共资源，签发 `token-1`。
struct LoginHandler_;

impl TrEndpointHandler<TestServerCfg, TestState> for LoginHandler_ {
    fn handle<'f, 'x>(
        &'x self,
        ctx: &'x mut MptpContext<'f, TestServerCfg, TestState>,
    ) -> HandlerFuture<'x>
    where
        'f: 'x,
    {
        let bump = ctx.bump_clone();
        box_future_(bump, async move {
            let _ = ctx.state().login_hits_.fetch_add(1usize, Ordering::SeqCst);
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
        })
    }
}

/// `/rotate` handler：认证通过后签发 `token-2`，验证成功响应上的轮换。
struct RotateHandler_;

impl TrEndpointHandler<TestServerCfg, TestState> for RotateHandler_ {
    fn handle<'f, 'x>(
        &'x self,
        ctx: &'x mut MptpContext<'f, TestServerCfg, TestState>,
    ) -> HandlerFuture<'x>
    where
        'f: 'x,
    {
        let bump = ctx.bump_clone();
        box_future_(bump, async move {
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
        })
    }
}

/// 在 `/protected` 请求上预先挂一条 pending `Set-Cookie`，验证短路响应也会合并 pending 头。
struct ProbeMiddleware_;

impl TrMiddleware<TestServerCfg, TestState> for ProbeMiddleware_ {
    fn call<'x, 'f>(
        &'x self,
        _endpoint: &'x Endpoint<TestServerCfg, TestState>,
        ctx: &'x mut MptpContext<'f, TestServerCfg, TestState>,
        next: &'x mut NextFn<'x, 'f, TestServerCfg, TestState>,
    ) -> MiddlewareFuture<'x>
    where
        'f: 'x,
    {
        let bump = ctx.bump_clone();
        box_future_(bump, async move {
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

/// 装配测试 router：探针中间件 → 认证中间件 → 端点。
fn build_router_(state: Arc<TestState>) -> TestRouter {
    let router = RadixRouter::<TestServerCfg, TestState>::new_with_state(
        Arc::new(FallbackHandler_),
        Arc::clone(&state),
    );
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
            Arc::new(LoginHandler_),
        ))
        .expect("绑定 login")
        .bind_endpoint(Endpoint::new(
            "public",
            MethodSet::CALL,
            Arc::new(PublicHandler_),
        ))
        .expect("绑定 public")
        .bind_endpoint(
            Endpoint::new("protected", MethodSet::CALL, Arc::new(ProtectedHandler_))
                .with_metadata(require_read()),
        )
        .expect("绑定 protected")
        .bind_endpoint(
            Endpoint::new("rotate", MethodSet::CALL, Arc::new(RotateHandler_))
                .with_metadata(require_read()),
        )
        .expect("绑定 rotate")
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
async fn with_connection_<F, Fut, T>(state: Arc<TestState>, action: F) -> T
where
    F: FnOnce(MptpClient<TestClientCfg>, MptpClient<TestClientCfg>, Arc<TestState>) -> Fut,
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

/// 原始 MPTP 登录提供者用的插件组合：共享 cookie jar，无凭据、无自动重试。
type RawLoginPlugins = MptpPlugins<MptpCookiePlugin, NoCredentials, NoAttemptPolicy>;

/// 原始 MPTP 登录提供者用的标准可插拔客户端。
type RawLoginClient = PluggableMptpClient<TestClientCfg, RawLoginPlugins>;

/// 原始 MPTP 登录提供者：通过同一连接上的另一个标准客户端调用 `/login`。
struct RawLoginProvider {
    /// 登录用的可插拔客户端（共享 cookie jar，无 credential 管理器、无自动重试）。
    client_: RawLoginClient,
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

/// 用标准可插拔客户端完成一次受保护调用：cookie 插件自动携带/更新 `Set-Cookie`，
/// credential 插件观察 401 挑战并通过登录 provider 取凭据后重试一次。
async fn raw_pluggable_client_scenario_() {
    let state = TestState::new_(false);
    let jar = Shared::new(InMemCookiesJar::new(Global), CoreAlloc);
    let jar_for_login = jar.clone();
    let jar_for_main = jar;
    with_connection_(state, move |client, login_client, state| async move {
        let clock: Shared<dyn TrMptpElapsedClock, CoreAlloc> =
            Shared::new(MptpElapsedClock::new(ManualClock::new()), CoreAlloc);
        let login_plugins = MptpPlugins::new(
            MptpCookiePlugin::new(
                jar_for_login,
                clock.clone(),
                Global,
                Option::Some("test.local"),
                true,
            ),
            NoCredentials,
            NoAttemptPolicy,
        );
        let login_client = PluggableMptpClient::new(login_client, login_plugins);
        let provider = RawLoginProvider {
            client_: login_client,
        };
        let main_plugins = MptpPlugins::new(
            MptpCookiePlugin::new(
                jar_for_main,
                clock,
                Global,
                Option::Some("test.local"),
                true,
            ),
            MptpTokenCredentialsPlugin::new(provider, Global),
            MptpAuthAttemptPolicy,
        );
        let main_client = PluggableMptpClient::new(client, main_plugins);
        let body = [0xa1u8, b'x'];
        let mut prefix = RequestPrefix::new_in(AccessMethod::Call, "/protected", Global);
        prefix
            .headers_mut(Global)
            .set_num(StdHeaderKey::Body_Size, body.len() as u16);
        let mut session = main_client
            .request_roundtrip_async(ReplayableCallPrefix_ { inner_: prefix })
            .may_cancel_with(NonCancellableToken::new())
            .await
            .expect("应能建立受保护会话");
        let mut body_reader = SliceBuffRead::new(&body[..]);
        let _ = session
            .send_req_body_async(&mut body_reader)
            .may_cancel_with(NonCancellableToken::new())
            .await
            .expect("应能发送请求体");
        let response = session
            .recv_resp_prefix_async()
            .may_cancel_with(NonCancellableToken::new())
            .await
            .expect("应能接收回复前缀");
        assert_eq!(TrResponsePrefix::status(&response), Status::Ok);
        assert_eq!(state.login_hits_.load(Ordering::SeqCst), 1usize);
        assert_eq!(state.protected_hits_.load(Ordering::SeqCst), 1usize);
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
