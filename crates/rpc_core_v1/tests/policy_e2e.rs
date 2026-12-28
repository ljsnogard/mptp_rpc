//! 客户端操作策略与服务端认证 / Cookie 的真实连接端到端集成测试。
//!
//! 测试在真实 tokio TCP socket 上装配 `smux_core` 连接、服务端 `MptpServlet` +
//! `RadixRouter` + `AuthMiddleware` 与 `mptp_client::PluggableMptpClient` 新插件客户端的
//! 标准路径（401 重试与旧会话释放、cookie 轮换/过期、suffix/流式、取消、预算与
//! singleflight）。
//!
//! # `policy_e2e`: real-connection integration tests for client policy and server auth
//!
//! These tests wire a real tokio TCP + `smux_core` connection into a server `MptpServlet`
//! (router + auth middleware) and the standard `mptp_client::PluggableMptpClient` plugin
//! path (401 retry and old-session release, cookie rotation/expiry, suffix/streaming,
//! cancellation, budget and singleflight).

#![feature(allocator_ext)]
#![feature(impl_trait_in_assoc_type)]
// 测试 handler 保留显式 `impl Future` 返回，覆盖作者 trait 的非 async-fn 形状。
#![allow(clippy::manual_async_fn)]

use core::{
    alloc::{Allocator, AllocatorClone},
    future::Future,
};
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
use denco_macro::{Decode, Encode, TrHasTypeId};
use gen_mcf2::gen_may_cancel_future;
use mptp_client::{
    AuthChallengePolicy, ErrorAction, MptpClientError, MptpCookiePlugin, MptpElapsedClock,
    MptpErrorContext, MptpMiddlewareAction, MptpPluginError, MptpPlugins, MptpRequestContext,
    MptpResponseContext, MptpTokenCredentialsPlugin, PluggableMptpClient, RedirectPolicy,
    TrMptpClientBumpExt, TrMptpClientMiddleware, TrMptpCookiesPlugin, TrMptpCredentialProvider,
    TrMptpElapsedClock, TrMptpErrorPolicy, TrMptpPluginsManager,
};
use mptp_serving::{
    App, AppServices, AuthCredentialSource, AuthCredentials, AuthDecision, AuthIdentity,
    AuthMiddleware, Conn, DefaultBump, Endpoint, MethodSet, MiddlewareFuture, MptpContext,
    RadixRouter, RequireAuth, TrAuthVerifier, TrEndpointHandler, TrEndpointHandlerBumpExt,
    TrFromRequestParts, TrMiddleware, TrMiddlewareNext, bump_future_,
    issue_auth_token_cookie_header,
    x_deps::{
        abs_str,
        bumplist_alloc::{BigPage, BumpListAlloc, PageSize, SegregatedFit},
    },
};
use mptp_smux::{
    DefaultBump as ClientBump_, K_DEFAULT_SERVING_DOCK, ServeError, client::MptpClient,
    serving::MptpServlet, x_deps::abs_smux::conn::TrConnection,
};
use mptp_wire::{
    Headers, RequestPrefix,
    auth::{AuthChallenge, auth_challenge_to_header_val},
    cookies::{
        AuthToken, CookieKey, CookieRequestTarget, CookieValue, InMemCookiesJar,
        SetCookieDirective, cookie_header_from_header_val_in,
        set_cookie_directive_from_header_val_in, set_cookie_directive_to_header_val,
    },
};
use rpc_core_v1::{
    client::{call_endpoint_async, open_push_async},
    serving::{decode_body_async, write_ok_async},
    stream::{BodyCodec, RpcDataTypeInfo, StreamError, TrDataTypeId, TypedJustFlux},
    x_deps::{
        abs_art_facade,
        abs_async_iter::{TrAsyncIterator, TrFlux},
        abs_buff::SliceBuffRead,
        abs_cancel::{NonCancellableToken, TrCancellationToken, TrMayCancel},
        abs_mm::CoreAlloc,
        abs_mptp::{
            auth::{AuthChallengeError, TrAuthChallenge},
            client::{TrMptpClient, TrRoundtripSession},
            cookies::Expiration,
            messaging::{RequestReplayability, TrMsgPrefix, TrRequestPrefix, TrResponsePrefix},
            spec::{Status, StdHeaderKey, TrHeaders, access_method::AccessMethod},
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

/// typed Push 的流元素。
#[derive(Clone, Debug, PartialEq, Decode, Encode, TrHasTypeId)]
struct PushItem {
    /// 文本。
    text: String,
}

/// 带 allocator 泛型的测试 DTO：客户端与服务端各自用自己的 arena 收发。
#[derive(Clone, Decode, Encode, TrHasTypeId)]
struct ArenaText<B: Allocator> {
    /// 文本内容。
    text: abs_str::String<B>,
}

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

    /// 重定向目标 handler 观察到的请求方法、是否携带 Cookie 头与请求体文本。
    redirect_seen_: Mutex<Vec<(AccessMethod, bool, Option<String>)>>,

    /// 最近一次重定向目标 handler 解码出的 Cookie 键列表。
    redirect_cookie_keys_: Mutex<Vec<String>>,

    /// 最近一次验证器看到的 token。
    last_token_: Mutex<Vec<u8>>,

    /// 最近一次验证器看到的凭据来源。
    last_source_: Mutex<Option<AuthCredentialSource>>,

    /// 最近一次 `/public` handler 看到的规范路径。
    last_location_: Mutex<String>,

    /// typed Push handler 收到的文本。
    push_texts_: Mutex<Vec<String>>,

    /// 为真时验证器对所有凭据都返回 `Invalid`。
    reject_all_: bool,

    /// `/arena-echo` handler 解码请求体之前的 arena live bytes。
    arena_before_: AtomicUsize,

    /// `/arena-echo` handler 解码请求体之后的 arena live bytes。
    arena_during_: AtomicUsize,

    /// 本连接 `MptpServlet` 的 arena 句柄（测试观察回收）。
    server_bump_: Mutex<Option<DefaultBump>>,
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
                redirect_seen_: Mutex::new(Vec::new()),
                redirect_cookie_keys_: Mutex::new(Vec::new()),
                last_token_: Mutex::new(Vec::new()),
                last_source_: Mutex::new(Option::None),
                last_location_: Mutex::new(String::new()),
                push_texts_: Mutex::new(Vec::new()),
                reject_all_: reject_all,
                arena_before_: AtomicUsize::new(0usize),
                arena_during_: AtomicUsize::new(0usize),
                server_bump_: Mutex::new(Option::None),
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

/// `/typed-push` handler：读取请求 suffix 中的 `PushItem`，回 200 无体。
struct TypedPushHandler_;

impl TrEndpointHandler<TestServerCfg> for TypedPushHandler_ {
    fn handle<'f, 'x>(
        &'x self,
        ctx: &'x mut MptpContext<'f, TestServerCfg>,
    ) -> impl Future<Output = Result<(), ServeError>> + 'x
    where
        'f: 'x,
    {
        async move {
            let state =
                <Conn<TestStateArc> as TrFromRequestParts<TestServerCfg>>::from_request_parts(ctx)
                    .expect("测试连接状态已装配")
                    .into_inner();
            let texts = {
                let view = ctx.req_suffix_async().await?;
                let mut flux = TypedJustFlux::<_, PushItem>::new(view);
                let mut items = flux.pull_async().await;
                let mut texts = Vec::new();
                loop {
                    match items.next_async().await {
                        Ok(just) => texts.push(just.take().text),
                        Err(StreamError::Decode(_)) => break,
                        Err(err) => {
                            return Err(ServeError::Target {
                                detail: err.to_string(),
                            });
                        }
                    }
                }
                texts
            };
            *state.push_texts_.lock().expect("测试锁未中毒") = texts;
            ctx.session_mut()
                .response(Status::Ok)
                .no_body_async()
                .await?;
            Result::Ok(())
        }
    }
}

/// `/arena-echo` handler：用 ctx bump 解码 allocator 泛型 DTO 并原样回写。
struct ArenaEchoHandler_;

impl TrEndpointHandler<TestServerCfg> for ArenaEchoHandler_ {
    fn handle<'f, 'x>(
        &'x self,
        ctx: &'x mut MptpContext<'f, TestServerCfg>,
    ) -> impl Future<Output = Result<(), ServeError>> + 'x
    where
        'f: 'x,
    {
        async move {
            let state =
                <Conn<TestStateArc> as TrFromRequestParts<TestServerCfg>>::from_request_parts(ctx)
                    .expect("测试连接状态已装配")
                    .into_inner();
            let before = ctx.bump().stats().live_bytes;
            let decode_alloc = ctx.bump_clone();
            let value: ArenaText<DefaultBump> =
                decode_body_async(ctx.session_mut(), decode_alloc).await?;
            let during = ctx.bump().stats().live_bytes;
            state.arena_before_.store(before, Ordering::SeqCst);
            state.arena_during_.store(during, Ordering::SeqCst);
            write_ok_async(ctx.session_mut(), &value).await?;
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
            let state =
                <Conn<TestStateArc> as TrFromRequestParts<TestServerCfg>>::from_request_parts(ctx)
                    .expect("测试连接状态已装配")
                    .into_inner();
            let app_marker =
                <App<u64> as TrFromRequestParts<TestServerCfg>>::from_request_parts(ctx)
                    .expect("测试应用服务已装配")
                    .into_inner();
            assert_eq!(app_marker, 42u64);
            let _ = state.public_hits_.fetch_add(1usize, Ordering::SeqCst);
            *state.last_location_.lock().expect("测试锁未中毒") = ctx.location().to_string();
            let name: String = decode_body_async(ctx.session_mut(), Global).await?;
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
            let state =
                <Conn<TestStateArc> as TrFromRequestParts<TestServerCfg>>::from_request_parts(ctx)
                    .expect("测试连接状态已装配")
                    .into_inner();
            let _ = state.protected_hits_.fetch_add(1usize, Ordering::SeqCst);
            let caller =
                <AuthIdentity as TrFromRequestParts<TestServerCfg>>::from_request_parts(ctx)
                    .expect("认证中间件应写入身份");
            assert_eq!(caller.subject(), b"u");
            let name: String = decode_body_async(ctx.session_mut(), Global).await?;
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
            let _ = state.challenge_hits_.fetch_add(1usize, Ordering::SeqCst);
            let _name: String = decode_body_async(ctx.session_mut(), Global).await?;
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
            let _name: String = decode_body_async(ctx.session_mut(), Global).await?;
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
            let _name: String = decode_body_async(ctx.session_mut(), Global).await?;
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
        next: &'x mut dyn TrMiddlewareNext<'f, TestServerCfg>,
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
            next.next(&mut *ctx).await
        })
    }
}

/// 返回固定 3xx 状态与 `Location` 的无体 handler。
struct RedirectResponseHandler_ {
    /// 回复状态。
    status_: Status,

    /// 回复 `Location` 文本。
    location_: &'static str,
}

impl TrEndpointHandler<TestServerCfg> for RedirectResponseHandler_ {
    fn handle<'f, 'x>(
        &'x self,
        ctx: &'x mut MptpContext<'f, TestServerCfg>,
    ) -> impl Future<Output = Result<(), ServeError>> + 'x
    where
        'f: 'x,
    {
        let status_ = self.status_;
        let location_ = self.location_;
        async move {
            let mut builder = ctx.session_mut().response(status_);
            builder.header_text(StdHeaderKey::Location, location_);
            builder.no_body_async().await?;
            Result::Ok(())
        }
    }
}

/// 重定向目标 handler：记录请求方法、是否携带 `Cookie`、`Cookie` 键与请求体文本，回 200 无体。
struct RedirectTargetHandler_;

impl TrEndpointHandler<TestServerCfg> for RedirectTargetHandler_ {
    fn handle<'f, 'x>(
        &'x self,
        ctx: &'x mut MptpContext<'f, TestServerCfg>,
    ) -> impl Future<Output = Result<(), ServeError>> + 'x
    where
        'f: 'x,
    {
        async move {
            let state =
                <Conn<TestStateArc> as TrFromRequestParts<TestServerCfg>>::from_request_parts(ctx)
                    .expect("测试连接状态已装配")
                    .into_inner();
            let method = ctx.method();
            let cookie_val = ctx.headers().try_get_std_header(StdHeaderKey::Cookie);
            let cookie_present = cookie_val.is_some();
            let cookie_keys: Vec<String> = cookie_val
                .and_then(|val| cookie_header_from_header_val_in(val, Global).ok())
                .map(|header| {
                    header
                        .iter()
                        .filter_map(|pair| pair.key().as_text().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let has_body = ctx
                .headers()
                .try_get_std_header(StdHeaderKey::Body_Size)
                .is_some()
                || ctx
                    .headers()
                    .try_get_std_header(StdHeaderKey::Body_Transfer)
                    .is_some();
            let body: Option<String> = if has_body {
                Option::Some(decode_body_async(ctx.session_mut(), Global).await?)
            } else {
                Option::None
            };
            *state.redirect_cookie_keys_.lock().expect("测试锁未中毒") = cookie_keys;
            state
                .redirect_seen_
                .lock()
                .expect("测试锁未中毒")
                .push((method, cookie_present, body));
            ctx.session_mut()
                .response(Status::Ok)
                .no_body_async()
                .await?;
            Result::Ok(())
        }
    }
}

/// 设置 `/redir-target` 作用域 Cookie 并返回 302 的 handler。
struct RedirectCookieHandler_;

impl TrEndpointHandler<TestServerCfg> for RedirectCookieHandler_ {
    fn handle<'f, 'x>(
        &'x self,
        ctx: &'x mut MptpContext<'f, TestServerCfg>,
    ) -> impl Future<Output = Result<(), ServeError>> + 'x
    where
        'f: 'x,
    {
        async move {
            let alloc = ctx.session().allocator();
            let directive = SetCookieDirective::new(
                CookieKey::from_text("scoped", alloc.clone()),
                CookieValue::from_num(1u16),
                Expiration::Session,
                false,
            )
            .with_path("/redir-target", alloc);
            let header = set_cookie_directive_to_header_val(&directive, ctx.session().allocator())
                .map_err(|err| ServeError::Target {
                    detail: err.to_string(),
                })?;
            ctx.pending_headers_mut()
                .add(StdHeaderKey::Set_Cookie, header);
            let mut builder = ctx.session_mut().response(Status::Found);
            builder.header_text(StdHeaderKey::Location, "/redir-target");
            builder.no_body_async().await?;
            Result::Ok(())
        }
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
    let mut app_store = AppServices::new_in(bump.clone());
    app_store.insert(42u64);
    let app_services = Arc::new_in(app_store, bump.clone());
    let mut connection_services = AppServices::new_connection_in(&app_services, bump.clone());
    connection_services.insert(Arc::clone(&state));
    let router = RadixRouter::<TestServerCfg>::new_in(root, connection_services, bump.clone());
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
        .bind_endpoint(Endpoint::new(
            "arena-echo",
            MethodSet::CALL,
            Arc::new_in(ArenaEchoHandler_, bump.clone()),
        ))
        .expect("绑定 arena-echo")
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
        .bind_endpoint(Endpoint::new(
            "typed-push",
            MethodSet::PUSH,
            Arc::new_in(TypedPushHandler_, bump.clone()),
        ))
        .expect("绑定 typed-push")
        .bind_endpoint(Endpoint::new(
            "redir-301",
            MethodSet::ALL,
            Arc::new_in(
                RedirectResponseHandler_ {
                    status_: Status::MovedPermanently,
                    location_: "/redir-target",
                },
                bump.clone(),
            ),
        ))
        .expect("绑定 redir-301")
        .bind_endpoint(Endpoint::new(
            "redir-302",
            MethodSet::ALL,
            Arc::new_in(
                RedirectResponseHandler_ {
                    status_: Status::Found,
                    location_: "/redir-target",
                },
                bump.clone(),
            ),
        ))
        .expect("绑定 redir-302")
        .bind_endpoint(Endpoint::new(
            "redir-303",
            MethodSet::ALL,
            Arc::new_in(
                RedirectResponseHandler_ {
                    status_: Status::SeeOther,
                    location_: "/redir-target",
                },
                bump.clone(),
            ),
        ))
        .expect("绑定 redir-303")
        .bind_endpoint(Endpoint::new(
            "redir-loop",
            MethodSet::ALL,
            Arc::new_in(
                RedirectResponseHandler_ {
                    status_: Status::Found,
                    location_: "/redir-loop",
                },
                bump.clone(),
            ),
        ))
        .expect("绑定 redir-loop")
        .bind_endpoint(Endpoint::new(
            "redir-chain-1",
            MethodSet::ALL,
            Arc::new_in(
                RedirectResponseHandler_ {
                    status_: Status::Found,
                    location_: "/redir-chain-2",
                },
                bump.clone(),
            ),
        ))
        .expect("绑定 redir-chain-1")
        .bind_endpoint(Endpoint::new(
            "redir-chain-2",
            MethodSet::ALL,
            Arc::new_in(
                RedirectResponseHandler_ {
                    status_: Status::Found,
                    location_: "/redir-target",
                },
                bump.clone(),
            ),
        ))
        .expect("绑定 redir-chain-2")
        .bind_endpoint(Endpoint::new(
            "redir-cookie",
            MethodSet::ALL,
            Arc::new_in(RedirectCookieHandler_, bump.clone()),
        ))
        .expect("绑定 redir-cookie")
        .bind_endpoint(Endpoint::new(
            "redir-target",
            MethodSet::ALL,
            Arc::new_in(RedirectTargetHandler_, bump.clone()),
        ))
        .expect("绑定 redir-target")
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

    let servlet_bump = request_bump_();
    *state.server_bump_.lock().expect("测试锁未中毒") = Option::Some(servlet_bump.clone());
    let servlet = TestServlet::new_with(build_router_(Arc::clone(&state)), servlet_bump);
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

/// 仅挂 cookie 插件的客户端插件组合：共享 cookie jar，无凭据、无自动重试。
type CookieOnlyPlugins = MptpPlugins<MptpCookiePlugin>;

/// 仅挂 cookie 插件的标准可插拔客户端。
type CookieOnlyClient = PluggableMptpClient<TestClientCfg, CookieOnlyPlugins>;

/// 完整新插件组合：cookie + 单域 token credential + 默认认证尝试策略。
type RawMainPlugins = MptpPlugins<
    MptpCookiePlugin,
    MptpTokenCredentialsPlugin<RawLoginProvider>,
    AuthChallengePolicy,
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
    let plugins = MptpPlugins::empty().with_cookies(MptpCookiePlugin::new(
        jar,
        clock,
        Global,
        Option::Some("test.local"),
        true,
    ));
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
    let plugins = MptpPlugins::empty()
        .with_cookies(MptpCookiePlugin::new(
            jar,
            clock,
            Global,
            Option::Some("test.local"),
            true,
        ))
        .with_credentials(MptpTokenCredentialsPlugin::new(provider, Global))
        .with_auth_challenge_policy(AuthChallengePolicy::retry_on_missing_or_invalid());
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

/// 构造 MessagePack fixstr 编码的测试文本（长度小于 32）。
fn msgpack_str_(text: &str) -> Vec<u8> {
    assert!(text.len() < 32usize, "测试文本应能用 fixstr 编码");
    let mut bytes = Vec::with_capacity(text.len() + 1usize);
    bytes.push(0xA0u8 | text.len() as u8);
    bytes.extend_from_slice(text.as_bytes());
    bytes
}

/// 回复中一条已解码的 `Set-Cookie` 指令摘要。
#[derive(Debug)]
struct SeenSetCookie_ {
    /// cookie 键文本；数字键为 `None`。
    key_: Option<String>,

    /// 数字形态的 cookie 值；对象形态为 `None`。
    value_num_: Option<u16>,
}

/// 原始调用的回复摘要：状态、`Location` 文本与解码出的 `Set-Cookie`。
#[derive(Debug)]
struct RawReply_ {
    /// 回复状态。
    status_: Status,

    /// `Location` 头文本；没有该头时为 `None`。
    location_: Option<String>,

    /// 回复携带的 `Set-Cookie` 指令摘要。
    set_cookies_: Vec<SeenSetCookie_>,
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

/// 用标准可插拔客户端完成一次原始调用并返回回复摘要（状态、`Location` 与 `Set-Cookie`）。
async fn raw_exchange_reply_<P, R>(
    client: &PluggableMptpClient<TestClientCfg, P>,
    prefix: R,
    body: &[u8],
) -> Result<RawReply_, MptpClientError<ClientBump_>>
where
    P: TrMptpPluginsManager,
    R: TrRequestPrefix,
{
    let mut session = client
        .request_roundtrip_async(prefix)
        .may_cancel_with(NonCancellableToken::new())
        .await?;
    if !body.is_empty() {
        let mut body_reader = SliceBuffRead::new(body);
        let _ = session
            .send_req_body_async(&mut body_reader)
            .may_cancel_with(NonCancellableToken::new())
            .await?;
    }
    let response = session
        .recv_resp_prefix_async()
        .may_cancel_with(NonCancellableToken::new())
        .await?;
    let status_ = TrResponsePrefix::status(&response);
    let location_ = response
        .headers()
        .and_then(|headers| headers.try_get_std_header(StdHeaderKey::Location))
        .and_then(|value| value.as_text())
        .map(str::to_string);
    let set_cookies_ = response
        .headers()
        .and_then(|headers| headers.try_get_std_headers(StdHeaderKey::Set_Cookie))
        .map(|values| {
            values
                .filter_map(|value| set_cookie_directive_from_header_val_in(value, Global).ok())
                .map(|directive| SeenSetCookie_ {
                    key_: directive.key().as_text().map(str::to_string),
                    value_num_: directive.value().as_num(),
                })
                .collect()
        })
        .unwrap_or_default();
    Result::Ok(RawReply_ {
        status_,
        location_,
        set_cookies_,
    })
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

/// 用标准可插拔客户端完成一次原始调用并返回状态或客户端错误；支持请求体。
async fn raw_exchange_result_<P, R>(
    client: &PluggableMptpClient<TestClientCfg, P>,
    prefix: R,
    body: &[u8],
) -> Result<Status, MptpClientError<ClientBump_>>
where
    P: TrMptpPluginsManager,
    R: TrRequestPrefix,
{
    Result::Ok(raw_exchange_reply_(client, prefix, body).await?.status_)
}

/// 真实连接上的 3xx 场景：302 保持方法/重放体、303 改无体 View、不可重放门控、
/// 循环与 limited 上限、Cookie path 重新匹配与默认不跟随。
async fn raw_pluggable_redirect_scenario_() {
    let state = TestState::new_(false);
    let jar = Shared::new(InMemCookiesJar::new(Global), CoreAlloc);
    let clock: Shared<dyn TrMptpElapsedClock, CoreAlloc> =
        Shared::new(MptpElapsedClock::new(ManualClock::new()), CoreAlloc);
    with_connection_(state, move |client, other_client, state| async move {
        let follow_plugins = MptpPlugins::empty()
            .with_cookies(MptpCookiePlugin::new(
                jar.clone(),
                clock.clone(),
                Global,
                Option::Some("test.local"),
                true,
            ))
            .with_redirect_policy(RedirectPolicy::limited(1));
        let follow_client = PluggableMptpClient::new(client, follow_plugins);
        let nofollow_plugins = MptpPlugins::empty().with_cookies(MptpCookiePlugin::new(
            jar,
            clock,
            Global,
            Option::Some("test.local"),
            true,
        ));
        let nofollow_client = PluggableMptpClient::new(other_client, nofollow_plugins);

        let payload = msgpack_str_("payload");

        // 302：可重放 Call 保持方法与请求体重放。
        let status = raw_exchange_result_(
            &follow_client,
            replayable_call_prefix_("/redir-302", &payload),
            &payload,
        )
        .await
        .expect("302 跟随应成功");
        assert_eq!(status, Status::Ok);
        let last = {
            let seen = state.redirect_seen_.lock().expect("测试锁未中毒");
            seen.last().cloned().expect("应命中重定向目标")
        };
        assert_eq!(last.0, AccessMethod::Call);
        assert_eq!(
            last.2.as_deref(),
            Option::Some("payload"),
            "302 应重放原请求体"
        );

        // 303：即使原请求不可重放，也改成无体 View。
        let status = raw_exchange_result_(
            &follow_client,
            raw_prefix_("/redir-303", AccessMethod::Call, &payload),
            &payload,
        )
        .await
        .expect("303 跟随应成功");
        assert_eq!(status, Status::Ok);
        let last = {
            let seen = state.redirect_seen_.lock().expect("测试锁未中毒");
            seen.last().cloned().expect("应命中重定向目标")
        };
        assert_eq!(last.0, AccessMethod::View);
        assert_eq!(
            last.2, Option::None,
            "303 应改成无体 View，目标不应收到请求体"
        );

        // 不可重放的 302 不跟随，返回 302 响应。
        let status = raw_exchange_result_(
            &follow_client,
            raw_prefix_("/redir-302", AccessMethod::Call, &payload),
            &payload,
        )
        .await
        .expect("应返回 302 响应");
        assert_eq!(status, Status::Found);

        // 循环目标不跟随，返回 302 响应。
        let status = raw_exchange_result_(
            &follow_client,
            raw_prefix_("/redir-loop", AccessMethod::View, b""),
            b"",
        )
        .await
        .expect("应返回 302 响应");
        assert_eq!(status, Status::Found);

        // limited(1) 下第二跳超过策略上限，返回策略错误。
        let error = raw_exchange_result_(
            &follow_client,
            raw_prefix_("/redir-chain-1", AccessMethod::View, b""),
            b"",
        )
        .await
        .expect_err("超过 limited 上限应报错");
        assert!(
            matches!(error, MptpClientError::Redirect("too many redirects")),
            "实际错误：{error:?}"
        );

        // 302 响应设置 `/redir-target` 作用域 Cookie，跟随后的新 path 应能匹配并附加。
        let status = raw_exchange_result_(
            &follow_client,
            raw_prefix_("/redir-cookie", AccessMethod::View, b""),
            b"",
        )
        .await
        .expect("Cookie 重定向应成功");
        assert_eq!(status, Status::Ok);
        let last = {
            let seen = state.redirect_seen_.lock().expect("测试锁未中毒");
            seen.last().cloned().expect("应命中重定向目标")
        };
        assert_eq!(last.0, AccessMethod::View);
        assert!(last.1, "跟随重定向后应按新 path 附加 Cookie");

        // 默认策略不跟随 3xx。
        let status = raw_exchange_result_(
            &nofollow_client,
            replayable_call_prefix_("/redir-302", &payload),
            &payload,
        )
        .await
        .expect("应返回 302 响应");
        assert_eq!(status, Status::Found);
    })
    .await;
}

/// 真实连接上的 301 场景：默认策略不跟随并返回 `Location`；安装 `RedirectPolicy::limited`
/// 后可重放请求跟随 301 并把原方法与请求体发送到目标。
async fn raw_pluggable_redirect_301_scenario_() {
    let state = TestState::new_(false);
    let jar = Shared::new(InMemCookiesJar::new(Global), CoreAlloc);
    let clock: Shared<dyn TrMptpElapsedClock, CoreAlloc> =
        Shared::new(MptpElapsedClock::new(ManualClock::new()), CoreAlloc);
    with_connection_(state, move |client, other_client, state| async move {
        let follow_plugins = MptpPlugins::empty()
            .with_cookies(MptpCookiePlugin::new(
                jar.clone(),
                clock.clone(),
                Global,
                Option::Some("test.local"),
                true,
            ))
            .with_redirect_policy(RedirectPolicy::limited(1));
        let follow_client = PluggableMptpClient::new(client, follow_plugins);
        let nofollow_plugins = MptpPlugins::empty().with_cookies(MptpCookiePlugin::new(
            jar,
            clock,
            Global,
            Option::Some("test.local"),
            true,
        ));
        let nofollow_client = PluggableMptpClient::new(other_client, nofollow_plugins);

        let payload = msgpack_str_("payload");

        // 默认策略不跟随 301：返回 301 与 Location，目标 handler 不被命中。
        let reply = raw_exchange_reply_(
            &nofollow_client,
            replayable_call_prefix_("/redir-301", &payload),
            &payload,
        )
        .await
        .expect("应返回 301 响应");
        assert_eq!(reply.status_, Status::MovedPermanently);
        assert_eq!(
            reply.location_.as_deref(),
            Option::Some("/redir-target"),
            "301 响应应携带 Location"
        );
        assert!(
            state
                .redirect_seen_
                .lock()
                .expect("测试锁未中毒")
                .is_empty(),
            "默认策略不应跟随 301"
        );

        // limited(1) 下可重放 Call 跟随 301，目标收到原方法与请求体。
        let reply = raw_exchange_reply_(
            &follow_client,
            replayable_call_prefix_("/redir-301", &payload),
            &payload,
        )
        .await
        .expect("301 跟随应成功");
        assert_eq!(reply.status_, Status::Ok);
        let last = {
            let seen = state.redirect_seen_.lock().expect("测试锁未中毒");
            seen.last().cloned().expect("应命中重定向目标")
        };
        assert_eq!(last.0, AccessMethod::Call);
        assert_eq!(
            last.2.as_deref(),
            Option::Some("payload"),
            "301 应重放原请求体"
        );

        // 带体 View 在 301 下也保持方法并重放请求体。
        let view_body = msgpack_str_("view-body");
        let reply = raw_exchange_reply_(
            &follow_client,
            raw_prefix_("/redir-301", AccessMethod::View, &view_body),
            &view_body,
        )
        .await
        .expect("View 301 跟随应成功");
        assert_eq!(reply.status_, Status::Ok);
        let seen = state.redirect_seen_.lock().expect("测试锁未中毒");
        let last = seen.last().expect("应命中重定向目标");
        assert_eq!(last.0, AccessMethod::View);
        assert_eq!(
            last.2.as_deref(),
            Option::Some("view-body"),
            "带体 View 在 301 下应重放请求体"
        );
    })
    .await;
}

/// 向共享 jar 种入一个 `Path=/` 的会话认证 cookie。
async fn seed_session_auth_cookie_(
    jar: Shared<InMemCookiesJar<Global>, CoreAlloc>,
    elapsed: Shared<dyn TrMptpElapsedClock, CoreAlloc>,
    token: &[u8],
) {
    let seed_plugin = MptpCookiePlugin::new(
        jar,
        elapsed.clone(),
        Global,
        Option::Some("test.local"),
        true,
    );
    let target = CookieRequestTarget::from_parts(Option::Some("test.local"), "/", true, Global)
        .expect("种子目标应合法");
    let token = AuthToken::from_bytes(token, Global).expect("测试 token 应合法");
    let header = issue_auth_token_cookie_header(
        &token,
        Option::Some("/"),
        Expiration::Session,
        Global,
    )
    .expect("应能构造认证 cookie");
    let mut headers = Headers::new_in(Global);
    headers.add(StdHeaderKey::Set_Cookie, header);
    seed_plugin
        .apply_set_cookie_async(&target, elapsed.elapsed(), &headers)
        .may_cancel_with(NonCancellableToken::new())
        .await
        .expect("应能把种子 cookie 写入 jar");
}

/// 真实连接上的 401/403 短路响应 `Set-Cookie` 场景：服务端在 `/protected` 前挂的
/// `mptp.probe=1` 随短路响应下发，客户端 Cookie 插件应用它并在后续请求携带。
async fn raw_pluggable_short_circuit_cookie_scenario_() {
    let state = TestState::new_(false);
    let jar_401 = Shared::new(InMemCookiesJar::new(Global), CoreAlloc);
    let jar_403 = Shared::new(InMemCookiesJar::new(Global), CoreAlloc);
    let clock: Shared<dyn TrMptpElapsedClock, CoreAlloc> =
        Shared::new(MptpElapsedClock::new(ManualClock::new()), CoreAlloc);
    seed_session_auth_cookie_(jar_403.clone(), clock.clone(), b"noscope").await;
    with_connection_(state, move |client, other_client, state| async move {
        let client_401 = cookie_only_client_(client, jar_401, clock.clone());
        let client_403 = cookie_only_client_(other_client, jar_403, clock);

        // 401 短路响应携带 `Set-Cookie: mptp.probe=1`。
        let reply = raw_exchange_reply_(
            &client_401,
            raw_prefix_("/protected", AccessMethod::Call, b""),
            b"",
        )
        .await
        .expect("应返回 401 响应");
        assert_eq!(reply.status_, Status::Unauthorized);
        assert!(
            reply.set_cookies_.iter().any(|cookie| {
                cookie.key_.as_deref() == Option::Some("mptp.probe")
                    && cookie.value_num_ == Option::Some(1u16)
            }),
            "401 短路响应应携带 mptp.probe=1：{:?}",
            reply.set_cookies_
        );
        // 后续请求携带已被 Cookie 插件记录的 `mptp.probe`。
        let status = raw_exchange_result_(
            &client_401,
            raw_prefix_("/redir-target", AccessMethod::View, b""),
            b"",
        )
        .await
        .expect("后续请求应成功");
        assert_eq!(status, Status::Ok);
        assert!(
            state
                .redirect_cookie_keys_
                .lock()
                .expect("测试锁未中毒")
                .iter()
                .any(|key| key == "mptp.probe"),
            "401 短路响应的 Set-Cookie 应被 Cookie 插件应用到后续请求"
        );

        // 403 短路响应同样携带 `Set-Cookie: mptp.probe=1` 并被应用。
        let reply = raw_exchange_reply_(
            &client_403,
            raw_prefix_("/protected", AccessMethod::Call, b""),
            b"",
        )
        .await
        .expect("应返回 403 响应");
        assert_eq!(reply.status_, Status::Forbidden);
        assert!(
            reply.set_cookies_.iter().any(|cookie| {
                cookie.key_.as_deref() == Option::Some("mptp.probe")
                    && cookie.value_num_ == Option::Some(1u16)
            }),
            "403 短路响应应携带 mptp.probe=1：{:?}",
            reply.set_cookies_
        );
        let status = raw_exchange_result_(
            &client_403,
            raw_prefix_("/redir-target", AccessMethod::View, b""),
            b"",
        )
        .await
        .expect("后续请求应成功");
        assert_eq!(status, Status::Ok);
        assert!(
            state
                .redirect_cookie_keys_
                .lock()
                .expect("测试锁未中毒")
                .iter()
                .any(|key| key == "mptp.probe"),
            "403 短路响应的 Set-Cookie 应被 Cookie 插件应用到后续请求"
        );
        assert_eq!(
            state.protected_hits_.load(Ordering::SeqCst),
            0usize,
            "401/403 短路不应执行受保护 handler"
        );
    })
    .await;
}

/// 中间件写入请求扩展的类型化标记。
struct ClientRequestTag_(u32);

/// 中间件与错误策略共享的观察记录。
#[derive(Default)]
struct ClientPolicyObservation_ {
    /// `on_request` 调用次数。
    request_calls_: usize,

    /// `on_response` 调用次数。
    response_calls_: usize,

    /// `on_error` 调用次数。
    error_calls_: usize,

    /// 最近一次 `on_response` 看到的最终状态。
    last_response_status_: Option<Status>,

    /// 最近一次 `on_response` 看到的尝试次数。
    last_response_attempts_: Option<u32>,

    /// 最近一次 `on_response` 看到的重定向跳数。
    last_response_redirect_hops_: Option<u32>,

    /// 最近一次 `on_response` 读取到的请求扩展标记。
    last_response_tag_: Option<u32>,

    /// 最近一次 `on_error` 是否观察到重定向策略错误。
    last_error_redirect_: bool,

    /// 最近一次 `on_error` 读取到的请求扩展标记。
    last_error_tag_: Option<u32>,

    /// 错误策略 `on_error` 调用次数。
    error_policy_calls_: usize,

    /// 最近一次错误策略是否观察到重定向策略错误。
    error_policy_redirect_: bool,

    /// 最近一次错误策略读取到的请求扩展标记。
    error_policy_tag_: Option<u32>,
}

/// 测试客户端中间件：前置写入类型化扩展，后置与错误阶段读取并记录。
struct RecordingMiddleware_ {
    /// 共享观察记录。
    obs_: Arc<Mutex<ClientPolicyObservation_>>,
}

impl TrMptpClientMiddleware for RecordingMiddleware_ {
    fn on_request<A>(
        &self,
        request: &mut MptpRequestContext<'_, A>,
    ) -> Result<MptpMiddlewareAction, MptpClientError<A>>
    where
        A: AllocatorClone,
    {
        request.extensions_mut().insert(ClientRequestTag_(77u32));
        self.obs_.lock().expect("测试锁未中毒").request_calls_ += 1usize;
        Result::Ok(MptpMiddlewareAction::Continue)
    }

    fn on_response<A>(
        &self,
        response: &mut MptpResponseContext<'_, A>,
    ) -> Result<(), MptpClientError<A>>
    where
        A: AllocatorClone,
    {
        let mut obs = self.obs_.lock().expect("测试锁未中毒");
        obs.response_calls_ += 1usize;
        obs.last_response_status_ = Option::Some(response.status());
        obs.last_response_attempts_ = Option::Some(response.attempts_made());
        obs.last_response_redirect_hops_ = Option::Some(response.redirect_hops());
        obs.last_response_tag_ = response
            .extensions()
            .get::<ClientRequestTag_>()
            .map(|tag| tag.0);
        drop(obs);
        Result::Ok(())
    }

    fn on_error<A>(&self, error: &MptpErrorContext<'_, A>) -> Result<(), MptpClientError<A>>
    where
        A: AllocatorClone,
    {
        let mut obs = self.obs_.lock().expect("测试锁未中毒");
        obs.error_calls_ += 1usize;
        obs.last_error_redirect_ = matches!(error.error(), MptpClientError::Redirect(_));
        obs.last_error_tag_ = error
            .extensions()
            .get::<ClientRequestTag_>()
            .map(|tag| tag.0);
        drop(obs);
        Result::Ok(())
    }
}

/// 测试错误策略：记录最后一次观察到的错误与请求扩展。
struct RecordingErrorPolicy_ {
    /// 共享观察记录。
    obs_: Arc<Mutex<ClientPolicyObservation_>>,
}

impl TrMptpErrorPolicy for RecordingErrorPolicy_ {
    fn on_error<A>(&self, context: &MptpErrorContext<'_, A>) -> ErrorAction
    where
        A: AllocatorClone,
    {
        let mut obs = self.obs_.lock().expect("测试锁未中毒");
        obs.error_policy_calls_ += 1usize;
        obs.error_policy_redirect_ = matches!(context.error(), MptpClientError::Redirect(_));
        obs.error_policy_tag_ = context
            .extensions()
            .get::<ClientRequestTag_>()
            .map(|tag| tag.0);
        drop(obs);
        ErrorAction::Return
    }
}

/// 真实连接上的客户端中间件/扩展/错误策略场景：认证重试后一次 200、最终 401 与重定向链
/// 策略错误分别驱动 `on_response` 与 `on_error`，请求扩展跨重试保留。
async fn raw_pluggable_middleware_extensions_scenario_() {
    let state = TestState::new_(false);
    let jar = Shared::new(InMemCookiesJar::new(Global), CoreAlloc);
    let obs = Arc::new(Mutex::new(ClientPolicyObservation_::default()));
    with_connection_(state, move |client, login_client, state| async move {
        let clock: Shared<dyn TrMptpElapsedClock, CoreAlloc> =
            Shared::new(MptpElapsedClock::new(ManualClock::new()), CoreAlloc);
        let login_client = cookie_only_client_(login_client, jar.clone(), clock.clone());
        let plugins = MptpPlugins::empty()
            .with_cookies(MptpCookiePlugin::new(
                jar,
                clock,
                Global,
                Option::Some("test.local"),
                true,
            ))
            .with_credentials(MptpTokenCredentialsPlugin::new(
                RawLoginProvider {
                    client_: login_client,
                },
                Global,
            ))
            .with_auth_challenge_policy(AuthChallengePolicy::retry_on_missing_or_invalid())
            .with_redirect_policy(RedirectPolicy::limited(1))
            .with_middleware(RecordingMiddleware_ { obs_: obs.clone() })
            .with_error_policy(RecordingErrorPolicy_ { obs_: obs.clone() });
        let main_client = PluggableMptpClient::new(client, plugins);
        let body = [0xa1u8, b'x'];

        // 认证重试成功：中间件钩子每个逻辑操作只执行一次，扩展跨重试保留。
        let status = raw_exchange_result_(
            &main_client,
            replayable_call_prefix_("/protected", &body),
            &body,
        )
        .await
        .expect("认证重试后应成功");
        assert_eq!(status, Status::Ok);
        {
            let obs = obs.lock().expect("测试锁未中毒");
            assert_eq!(obs.request_calls_, 1usize);
            assert_eq!(obs.response_calls_, 1usize);
            assert_eq!(obs.error_calls_, 0usize);
            assert_eq!(obs.last_response_status_, Option::Some(Status::Ok));
            assert_eq!(obs.last_response_attempts_, Option::Some(2u32));
            assert_eq!(obs.last_response_redirect_hops_, Option::Some(0u32));
            assert_eq!(obs.last_response_tag_, Option::Some(77u32));
            assert_eq!(obs.error_policy_calls_, 0usize);
        }

        // 重定向链超过 limited(1)：最终错误驱动 `on_error` 与 ErrorPolicy，扩展可见。
        let error = raw_exchange_result_(
            &main_client,
            raw_prefix_("/redir-chain-1", AccessMethod::View, b""),
            b"",
        )
        .await
        .expect_err("超过 limited 上限应报错");
        assert!(
            matches!(error, MptpClientError::Redirect("too many redirects")),
            "实际错误：{error:?}"
        );
        {
            let obs = obs.lock().expect("测试锁未中毒");
            assert_eq!(obs.request_calls_, 2usize);
            assert_eq!(obs.response_calls_, 1usize);
            assert_eq!(obs.error_calls_, 1usize);
            assert!(obs.last_error_redirect_);
            assert_eq!(obs.last_error_tag_, Option::Some(77u32));
            assert_eq!(obs.error_policy_calls_, 1usize);
            assert!(obs.error_policy_redirect_);
            assert_eq!(obs.error_policy_tag_, Option::Some(77u32));
        }

        // 真实服务端最终 401：重试预算耗尽后 `on_response` 看到两次尝试与 401。
        let status = raw_exchange_result_(
            &main_client,
            replayable_call_prefix_("/challenge-body", &body),
            &body,
        )
        .await
        .expect("应返回 401 响应");
        assert_eq!(status, Status::Unauthorized);
        {
            let obs = obs.lock().expect("测试锁未中毒");
            assert_eq!(obs.request_calls_, 3usize);
            assert_eq!(obs.response_calls_, 2usize);
            assert_eq!(obs.error_calls_, 1usize);
            assert_eq!(
                obs.last_response_status_,
                Option::Some(Status::Unauthorized)
            );
            assert_eq!(obs.last_response_attempts_, Option::Some(2u32));
            assert_eq!(obs.last_response_tag_, Option::Some(77u32));
            assert_eq!(obs.error_policy_calls_, 1usize);
        }
        assert_eq!(state.protected_hits_.load(Ordering::SeqCst), 1usize);
        assert_eq!(state.challenge_hits_.load(Ordering::SeqCst), 2usize);
        assert_eq!(state.login_hits_.load(Ordering::SeqCst), 2usize);
    })
    .await;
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
        let plugins = MptpPlugins::empty()
            .with_cookies(MptpCookiePlugin::new(
                jar,
                clock,
                Global,
                Option::Some("test.local"),
                true,
            ))
            .with_credentials(MptpTokenCredentialsPlugin::new(provider, Global))
            .with_auth_challenge_policy(AuthChallengePolicy::retry_on_missing_or_invalid());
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
        let plugins = MptpPlugins::empty()
            .with_cookies(MptpCookiePlugin::new(
                jar,
                clock,
                Global,
                Option::Some("test.local"),
                true,
            ))
            .with_credentials(MptpTokenCredentialsPlugin::new(provider, Global))
            .with_auth_challenge_policy(AuthChallengePolicy::retry_on_missing_or_invalid());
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

/// typed Push：客户端通过 `open_push_async` 写两个 `PushItem`，服务端逐项读出。
async fn typed_push_scenario_() {
    let state = TestState::new_(false);
    with_connection_(state, move |client, _login_client, state| async move {
        let client = PluggableMptpClient::new(client, MptpPlugins::empty());
        let info = RpcDataTypeInfo::new(BodyCodec::MsgPack)
            .with_request_suffix(<PushItem as TrDataTypeId>::DATA_TYPE_ID);
        let mut flux = open_push_async::<
            TestClientCfg,
            MptpPlugins,
            mptp_smux::DefaultBump,
            PushItem,
        >(&client, "/typed-push", info)
        .may_cancel_with(NonCancellableToken::new())
        .await
        .expect("打开 typed Push 流");
        let mut slots = flux.pull_async().await;
        let first = slots.next_async().await.expect("取第一个 Push 槽");
        first
            .set_async(PushItem {
                text: String::from("one"),
            })
            .await
            .expect("写第一个 Push 元素");
        let second = slots.next_async().await.expect("取第二个 Push 槽");
        second
            .set_async(PushItem {
                text: String::from("two"),
            })
            .await
            .expect("写第二个 Push 元素");
        let response = slots.finish_async().await.expect("结束 Push 写流");
        assert_eq!(response.status(), Status::Ok);
        assert_eq!(
            state.push_texts_.lock().expect("测试锁未中毒").as_slice(),
            ["one".to_string(), "two".to_string()]
        );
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

/// 测试真实连接上的 302/303 语义、默认不跟随、limited 上限、循环保护与 Cookie path 重匹配。
/// Test real-connection 302/303 semantics, no-follow default, limited hops, loop
/// protection and cookie path re-matching.
///
/// - 手段：装配带 Cookie 插件与 `RedirectPolicy::limited(1)` 的标准客户端，向测试路由的
///   重定向端点发起请求，并记录目标 handler 看到的方法与 Cookie。
/// - 判断：302 可重放 Call 保持方法与请求体；303 改为无体 View；不可重放 302 与循环目标
///   返回 302；超过 limited 返回策略错误；跟随后的新 path 能匹配刚写入的作用域 Cookie；
///   未安装重定向策略的客户端原样返回 3xx。
///
/// - Means: build a standard client with the cookie plugin and
///   `RedirectPolicy::limited(1)`, send requests to test-route redirect endpoints and
///   record the method/cookie seen by the target handler.
/// - Verdict: a replayable 302 Call keeps its method and body; 303 becomes a bodyless
///   View; non-replayable 302 and loop targets return 302; exceeding limited yields a
///   policy error; the followed path matches the scoped cookie just written; and a client
///   without a redirect policy returns 3xx unchanged.
#[test]
fn policy_e2e_raw_pluggable_redirect_() {
    run_isolated_(raw_pluggable_redirect_scenario_);
}

/// 测试真实连接上 301 的默认不跟随与安装受限策略后的正向跟随（含带体 View 重放）。
/// Test the 301 no-follow default and positive following under a limited redirect policy
/// over a real connection, including replaying a body-bearing `View`.
///
/// - 手段：共享同一 cookie jar 装配两个标准客户端：一个不装重定向策略，另一个装
///   `RedirectPolicy::limited(1)`；分别向 `/redir-301` 发送可重放 `Call` 与带体 `View`，
///   并由目标 handler 记录方法、Cookie 与请求体。
/// - 判断：不装策略的客户端收到 301 与 `Location: /redir-target`，目标 handler 零次命中；
///   装策略的客户端跟随成功收到 200，目标看到原方法（`Call`/`View`）与原始请求体。
///
/// - Means: two standard clients share one cookie jar: one without a redirect policy and
///   one with `RedirectPolicy::limited(1)`; replayable `Call` and body-bearing `View`
///   requests are sent to `/redir-301`, with the target handler recording the method,
///   cookies and request body.
/// - Verdict: the client without the policy receives 301 and `Location: /redir-target`
///   with zero target hits; the following client receives 200 after following, and the
///   target observes the original method (`Call`/`View`) and original request body.
#[test]
fn policy_e2e_raw_pluggable_redirect_301_() {
    run_isolated_(raw_pluggable_redirect_301_scenario_);
}

/// 测试真实连接上 401/403 短路响应的 `Set-Cookie` 被客户端 Cookie 插件接收并应用。
/// Test that `Set-Cookie` on 401/403 short-circuit responses is received and applied by the
/// client cookie plugin over a real connection.
///
/// - 手段：两个仅挂 Cookie 插件的标准客户端共享独立 jar：一个空 jar 匿名请求
///   `/protected`（401），另一个预置 `noscope` 认证 cookie 请求 `/protected`（403）；
///   两者随后都请求无保护的 `/redir-target`，由目标 handler 解码请求 `Cookie` 头。
/// - 判断：两次短路响应都带回可解码的 `mptp.probe=1` 指令；后续请求的 `Cookie` 头都
///   包含 `mptp.probe` 键；受保护 handler 零次命中。
///
/// - Means: two cookie-only standard clients with separate jars: the empty jar requests
///   `/protected` anonymously (401), the other with a pre-seeded `noscope` auth cookie
///   requests `/protected` (403); both then request the unprotected `/redir-target`, whose
///   handler decodes the request `Cookie` header.
/// - Verdict: both short-circuit responses carry a decodable `mptp.probe=1` directive; the
///   later request's `Cookie` header contains the `mptp.probe` key; the protected handler
///   runs zero times.
#[test]
fn policy_e2e_raw_pluggable_short_circuit_cookie_() {
    run_isolated_(raw_pluggable_short_circuit_cookie_scenario_);
}

/// 测试真实连接上客户端中间件两阶段、Extensions 跨重试保留与 ErrorPolicy 触发点。
/// Test the two client middleware phases, extensions retained across retries and the
/// `ErrorPolicy` call point over a real connection.
///
/// - 手段：完整插件客户端额外挂载记录型中间件与错误策略；依次请求 `/protected`（401 后
///   登录重试成功）、`/redir-chain-1`（`limited(1)` 触发重定向策略错误）与
///   `/challenge-body`（两次 401 耗尽重试预算）；中间件前置写入类型化扩展，后置与错误
///   阶段读取并记录。
/// - 判断：最终 200 与最终 401 的 `on_response` 各只执行一次并看到扩展标记、尝试次数
///   与状态；重定向策略错误触发一次 `on_error` 与一次 `ErrorPolicy::on_error`，两者都
///   能看到同一扩展标记；`on_request` 每个逻辑操作一次。
///
/// - Means: the full plugin client additionally mounts a recording middleware and error
///   policy; it requests `/protected` (login retry after 401), `/redir-chain-1`
///   (`limited(1)` triggers a redirect policy error) and `/challenge-body` (two 401s
///   exhaust the retry budget); the middleware inserts a typed extension on request and
///   records it in response/error phases.
/// - Verdict: `on_response` runs once for the final 200 and once for the final 401, seeing
///   the extension tag, attempt count and status; the redirect policy error triggers one
///   `on_error` and one `ErrorPolicy::on_error`, both seeing the same extension tag; and
///   `on_request` runs once per logical operation.
#[test]
fn policy_e2e_raw_pluggable_middleware_extensions_() {
    run_isolated_(raw_pluggable_middleware_extensions_scenario_);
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

/// 测试真实连接下 typed Push 流：`open_push_async` 写入的两个元素被服务端完整读出。
/// Test the typed Push stream over a real connection: two elements written through
/// `open_push_async` are fully read by the server.
///
/// - 手段：在真实 TCP + smux 连接上，用 `PluggableMptpClient` 打开 `/typed-push` 的
///   `open_push_async` 流，写入两个 `PushItem` 并 `finish_async`。
/// - 判断：回复状态为 200；服务端 handler 记录的文本依次为 `one`、`two`。
///
/// - Means: over a real TCP + smux connection, open a `/typed-push` stream via
///   `open_push_async`, write two `PushItem`s and `finish_async`.
/// - Verdict: the response status is 200 and the server handler recorded `one`, `two`.
#[test]
fn policy_e2e_typed_push_stream_() {
    run_isolated_(typed_push_scenario_);
}

/// 测试客户端 unary 响应进入 Client arena、服务端请求体进入 MptpContext arena 并在
/// handler 返回后由 BumpListAlloc 回收。
/// Test that a client unary response is allocated in the client arena and that the server
/// request body is allocated in the `MptpContext` arena and reclaimed after the handler.
///
/// - 手段：在同一真实连接上用客户端的 `DefaultBump`（`BigPage<MostFullFirst>`）调用
///   `/arena-echo`；服务端 handler 用 `ctx.bump_clone()` 解码
///   `ArenaText<DefaultBump>`（`BigPage<SegregatedFit>`），客户端响应解码使用客户端
///   arena；比较两端 bump 的 `live_bytes`，并等待 servlet arena 回落到调用前基线。
/// - 判断：客户端收到回复时客户端 arena 的 `live_bytes` 增长，drop 回复后回到基线；服务端
///   handler 解码后 live bytes 大于解码前，请求结束后 servlet arena 回到基线。
///
/// - Means: call `/arena-echo` over one real connection with the client `DefaultBump`
///   (`BigPage<MostFullFirst>`); the server handler decodes `ArenaText<DefaultBump>`
///   (`BigPage<SegregatedFit>`) via `ctx.bump_clone()` while the client decodes the
///   response into its own arena; compare `live_bytes` on both sides and wait for the
///   servlet arena to return to its pre-request baseline.
/// - Verdict: the client arena grows while the reply is alive and returns to baseline after
///   drop; the server observes growth during decoding and its arena returns to baseline
///   after the request ends.
#[test]
fn client_and_server_allocator_arenas_() {
    run_isolated_(|| async {
        let state = TestState::new_(false);
        let state_for_action = Arc::clone(&state);
        with_connection_(state, move |client, _login_client, state| {
            let _ = state_for_action;
            async move {
                let client_bump = client.bump().clone();
                let baseline_client = client_bump.stats().live_bytes;
                let baseline_server = state
                    .server_bump_
                    .lock()
                    .expect("测试锁未中毒")
                    .as_ref()
                    .expect("server bump 已保存")
                    .stats()
                    .live_bytes;
                let plug = PluggableMptpClient::new(client, MptpPlugins::empty());
                let request = ArenaText {
                    text: abs_str::String::from_str_in("arena-hello", client_bump.clone()),
                };
                let reply: ArenaText<mptp_smux::DefaultBump> = call_endpoint_async::<
                    TestClientCfg,
                    MptpPlugins,
                    mptp_smux::DefaultBump,
                    mptp_smux::DefaultBump,
                    ArenaText<mptp_smux::DefaultBump>,
                    ArenaText<mptp_smux::DefaultBump>,
                >(
                    &plug,
                    AccessMethod::Call,
                    "arena-echo",
                    request,
                    client_bump.clone(),
                )
                .may_cancel_with(NonCancellableToken::new())
                .await
                .expect("arena echo 调用应成功");
                assert_eq!(reply.text.as_str(), "arena-hello");
                assert!(
                    client_bump.stats().live_bytes > baseline_client,
                    "响应的字符串应分配在 Client arena"
                );

                let before = state.arena_before_.load(Ordering::SeqCst);
                let during = state.arena_during_.load(Ordering::SeqCst);
                assert!(
                    during > before,
                    "服务端请求体应分配在 MptpContext 的 arena（before={before}, during={during}）"
                );

                drop(reply);
                assert_eq!(
                    client_bump.stats().live_bytes,
                    baseline_client,
                    "客户端回复 DTO drop 后块应归还 Client arena"
                );

                let server_bump = state
                    .server_bump_
                    .lock()
                    .expect("测试锁未中毒")
                    .as_ref()
                    .expect("server bump 已保存")
                    .clone();
                let mut reclaimed = false;
                for _ in 0..100usize {
                    if server_bump.stats().live_bytes <= baseline_server {
                        reclaimed = true;
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(5u64)).await;
                }
                assert!(
                    reclaimed,
                    "请求结束后 servlet arena 应回落到基线（baseline={baseline_server}, now={}）",
                    server_bump.stats().live_bytes
                );
            }
        })
        .await
    });
}
