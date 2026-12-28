//! 用 `mptp_cli` 验证 `mptp_serving` 的横切面处理能力。
//!
//! 对照 `external/aspnetcore-chat` 中展示的横切处理，本文件在真实 compio TCP 连接上
//! 装配一组 `mptp_serving` 中间件与端点，再由 `mptp_cli` 的目标连接 / 请求 API 驱动：
//!
//! - 请求日志（`RequestLogMiddleware`）↔ 洋葱中间件在 `next` 之前执行前置动作；同时
//!   验证 `AppServices` 应用级共享指标。**发现缺口**：`next(ctx)` 会把 `ctx` 按 `'x`
//!   借出，`next` 返回后中间件不能再借用 `ctx`，所以无法读取最终状态、无法检查
//!   `reply_written()`，也无法写定制错误响应；
//! - 异常边界（`ExceptionHandlingMiddleware`）↔ 中间件最多只能观察 `Result<Err>` 并把
//!   错误继续上抛；真正的 500 兜底由框架 `settle_reply_` 完成，错误细节经
//!   `with_error_hook` 上报，不能由中间件定制 500 体；
//! - 动作过滤器（`ActionTraceFilter`）↔ 端点元数据驱动的动作前后处理与响应头；
//! - 认证 / 授权 / 挑战 / 身份注入（Cookie 与 Authorization）↔ `RequireAuth` 元数据 +
//!   `AuthMiddleware` + `RequestState` + `TrFromRequestParts`；
//! - 组默认元数据（[`RadixRouter::with_group_metadata`]）与 `Head` 显式端点；
//! - 当前缺口：`405` 与根兜底不经过 `Pipeline`；中间件 `next` 之后无法再借用
//!   `ctx`（无法实现后置读状态/定制错误）；`RadixRouter` 缺少候选端点枚举，因此
//!   `DefaultHeadIntrospectionMiddleware` 那种「按调用者身份枚举方法集合」无法在
//!   `mptp_cli` 中用当前公开 API 实现；资源级授权、应用宿主 / HostedService 也暂无框架
//!   抽象。mptp_cli 的 Cookie / AuthChallenge 插件链路已在本文件验证：登录响应
//!   `Set-Cookie` 自动进入 jar，后续请求按目标 host 与请求 path 自动附加 `Cookie`；
//!   401 `Auth_Challenge` 可按 `login_location` 自动登录并重试可重放请求；按 host/path
//!   的自动请求头规则也可验证。mptp_cli 仍未支持 MPTP suffix 流，流相关的横切验证不在
//!   本文件范围内。
//!
//! # Cross-cutting verification through `mptp_cli`
//!
//! The tests assemble an in-process compio server using `mptp_serving` middleware
//! (pre-processing logging, error observation, metadata-driven action trace, auth/authz
//! with challenge and cookies, shared app services) and drive it through `mptp_cli`'s
//! connection/request API over a real TCP connection. Each test documents the capability
//! it verifies, the means used, and the exact verdict. Because `next(ctx)` borrows `ctx`
//! for `'x`, middlewares cannot touch `ctx` after awaiting `next`; the tests record that
//! limitation explicitly.

#![cfg(feature = "e2e")]
#![feature(allocator_ext)]
// 测试 handler / 中间件保留作者 trait 的显式 `impl Future` 返回形状。
#![allow(clippy::manual_async_fn)]

use core::future::Future;
use std::{
    alloc::Global,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use buffex_compio_adapt::{BuffRead, BuffWrite, DefaultAllocConfig};
use compio::net::{TcpListener, TcpStream};
use mptp_cli::{
    cli::Method,
    connection::{
        ClientOptions, Connection, HeaderRule, LoginOptions, connect_target, connect_target_with,
    },
    protocol::{HeaderReport, RequestHeader, RequestSpec, ResponseReport},
    target::TargetSpec,
};
use mptp_serving::{
    App, AppServices, AuthCredentialSource, AuthCredentials, AuthDecision, AuthIdentity,
    AuthMiddleware, DefaultBump, Endpoint, MethodSet, MiddlewareFuture, MptpContext, NextFn,
    RadixRouter, RequireAuth, TrAuthVerifier, TrEndpointHandler, TrEndpointHandlerBumpExt,
    TrFromRequestParts, TrMiddleware, bump_future_,
    x_deps::{
        abs_mptp::{
            auth::AuthChallengeError,
            cookies::Expiration,
            spec::{Status, StdHeaderKey},
        },
        mptp_wire::{HeaderVal, auth::auth_challenge_from_header_val, cookies::AuthToken},
    },
};
use mptp_smux::{
    K_DEFAULT_SERVING_DOCK, ServeError,
    serving::MptpServlet,
    x_deps::{abs_buff::SliceBuffRead, abs_smux::conn::TrConnection},
};
use smux_core::{
    connection::{DefaultConnCfg, Dock, MuxConnection},
    flow_ctrl::DefaultPolicy,
    handshake::{
        agent::{AcceptAllEntries, HandshakeAgent},
        opts::BasicOpts,
    },
    metrics::NoMetrics,
    x_deps::abs_art_facade,
};

/// 服务端读半边类型。
type SrvRx = BuffRead<TcpStream>;
/// 服务端写半边类型。
type SrvTx = BuffWrite<TcpStream>;
/// 服务端 smux 连接类型。
type SrvConn =
    MuxConnection<DefaultConnCfg<SrvTx, SrvRx, NoMetrics, DefaultPolicy, abs_art_facade::Runtime>>;
/// 服务端 RPC 配置。
type SrvCfg = rpc_core_v1::ServingConfig<SrvConn>;
/// 服务端路由。
type SrvRouter = RadixRouter<SrvCfg>;
/// 应用作用域共享句柄。
type AppServicesArc_ = Arc<AppServices<DefaultBump>, DefaultBump>;
/// 测试共享状态句柄。
type Shared_ = Arc<SharedState_>;

/// 一次请求后等待服务端完成 `next` 之后的收尾观察，避免与客户端读取竞争。
const K_SETTLE_: Duration = Duration::from_millis(20u64);

/// 端点上的动作名元数据，对应 `ActionTraceFilter` 读取的 action 描述符。
#[derive(Clone, Copy)]
struct ActionLabel_(&'static str);

/// 服务端跨连接共享的观测状态：事件顺序、计数与最近状态。
#[derive(Default)]
struct SharedState_ {
    /// 中间件/处理器按发生顺序写入的事件日志。
    events_: Mutex<Vec<String>>,
    /// 进入管线的请求数。
    requests_: AtomicUsize,
    /// `/protected` 处理器命中数（用于验证短路不进入处理器）。
    protected_hits_: AtomicUsize,
    /// `/admin` 处理器命中数。
    admin_hits_: AtomicUsize,
    /// `/items` 处理器命中数。
    items_hits_: AtomicUsize,
    /// 动作跟踪中间件执行次数。
    action_hits_: AtomicUsize,
    /// `/boom` 处理器命中数。
    boom_hits_: AtomicUsize,
    /// 异常边界捕获到的错误数。
    boundary_errors_: AtomicUsize,
    /// 框架错误钩子收到的错误数。
    error_hook_hits_: AtomicUsize,
    /// 认证验证器被调用次数。
    auth_checks_: AtomicUsize,
    /// 认证验证器从 Cookie 来源取到凭据的次数。
    cookie_sources_: AtomicUsize,
    /// 认证验证器判定为 Invalid 的次数。
    auth_invalid_: AtomicUsize,
    /// 根兜底处理器命中数（验证 Root 绕过管线但确实执行）。
    root_hits_: AtomicUsize,
    /// `/secure/profile` 处理器命中数（组默认元数据）。
    secure_profile_hits_: AtomicUsize,
    /// `/login` 与 `/login-scoped` 处理器命中数。
    login_hits_: AtomicUsize,
}

/// 取共享状态，测试装配缺失时明确失败。
fn shared_(ctx: &MptpContext<'_, SrvCfg>) -> Shared_ {
    ctx.app_services()
        .get::<Shared_>()
        .cloned()
        .expect("应用作用域应包含 SharedState_")
}

/// 向事件日志追加一条文本。
fn push_event_(shared: &Shared_, event: String) {
    shared
        .events_
        .lock()
        .expect("事件日志锁不应中毒")
        .push(event);
}

/// 写一个定长 UTF-8 文本回复。
async fn respond_text_(
    ctx: &mut MptpContext<'_, SrvCfg>,
    status: Status,
    text: &str,
) -> Result<(), ServeError> {
    let bytes = text.as_bytes();
    let mut reader = SliceBuffRead::new(bytes);
    ctx.response(status)
        .sized_async(&mut reader, bytes.len())
        .await?;
    Result::Ok(())
}

/// 请求日志中间件：对照 `RequestLogMiddleware` 的可实现部分。
///
/// 验证能力：洋葱中间件能否在 `next` 之前挂起响应头、在 `next` 之后用**提前捕获的共享
/// 状态**做计量。**缺口**：`next(ctx)` 之后 `ctx` 被借用为 `'x`，不能读取
/// `sent_response_prefix()` 得到最终状态；也无法使用 `ctx` 做其他后置动作。
/// 手段：进入时写 `x-request-log` 到 pending headers、记录 `log:pre` 事件并提前克隆
/// 共享状态；`next(ctx).await` 只根据返回的 `Err` 记错误标记与计数，不再触碰 `ctx`。
/// 判定：测试断言响应头出现、事件顺序为 `log:pre → 动作/处理器 → log:post`，且
/// `log:post` 能区分处理器是否返回错误；最终状态无法由中间件观测，作为缺口记录。
struct RequestLogMiddleware_;

impl TrMiddleware<SrvCfg> for RequestLogMiddleware_ {
    fn call<'x, 'f>(
        &'x self,
        _endpoint: &'x Endpoint<SrvCfg>,
        ctx: &'x mut MptpContext<'f, SrvCfg>,
        next: &'x mut NextFn<'x, 'f, SrvCfg>,
    ) -> MiddlewareFuture<'x>
    where
        'f: 'x,
    {
        let bump = ctx.bump_clone();
        bump_future_(bump, async move {
            let shared = shared_(ctx);
            let method = format!("{:?}", ctx.method());
            let location = ctx.location().to_string();
            push_event_(&shared, format!("log:pre:{method} {location}"));
            ctx.pending_headers_mut()
                .set_text_named("x-request-log", "1");
            let result = next(ctx).await;
            let suffix = if result.is_err() { " err" } else { "" };
            push_event_(&shared, format!("log:post:{method} {location}{suffix}"));
            shared.requests_.fetch_add(1usize, Ordering::SeqCst);
            result
        })
    }
}

/// 错误观察中间件：对照 `ExceptionHandlingMiddleware` 的可实现部分。
///
/// 验证能力：中间件能否观察终端处理器返回的 `Err`。**缺口**：`next(ctx)` 之后不能
/// 借用 `ctx`，因此无法判断回复是否已开始、无法把未开始回复的错误改写成自定义 500
/// JSON；只能把错误继续上抛，由框架 `settle_reply_` 兜底 500 并经错误钩子上报。
/// 手段：进入时提前克隆共享状态；`next(ctx).await` 返回 `Err` 时递增错误计数并记录
/// `boundary:error` 事件，随后原样返回 `Err`。
/// 判定：`/boom` 客户端看到框架兜底的 500（无自定义体、不泄漏细节）且错误钩子被调用；
/// `/boom-after-reply` 客户端看到已写出的 200 与 body、错误钩子被调用且状态不被重写。
struct ErrorObserverMiddleware_;

impl TrMiddleware<SrvCfg> for ErrorObserverMiddleware_ {
    fn call<'x, 'f>(
        &'x self,
        _endpoint: &'x Endpoint<SrvCfg>,
        ctx: &'x mut MptpContext<'f, SrvCfg>,
        next: &'x mut NextFn<'x, 'f, SrvCfg>,
    ) -> MiddlewareFuture<'x>
    where
        'f: 'x,
    {
        let bump = ctx.bump_clone();
        bump_future_(bump, async move {
            let shared = shared_(ctx);
            let result = next(ctx).await;
            if result.is_err() {
                shared.boundary_errors_.fetch_add(1usize, Ordering::SeqCst);
                push_event_(&shared, "boundary:error".to_string());
            }
            result
        })
    }
}

/// 动作跟踪中间件：对照 `ActionTraceFilter`。
///
/// 验证能力：端点元数据驱动的动作前后处理，以及它与认证短路、端点元数据为空时的行为。
/// 手段：仅当端点挂有 [`ActionLabel_`] 元数据时记录事件、递增计数并在前置阶段写入
/// `x-action` 响应头；没有该元数据的端点直接放行。
/// 判定：受保护且带元数据的 `/items` 在认证通过后响应头出现 `x-action`；匿名 401
/// 不出现该头、不产生动作事件；未挂元数据的端点不产生该头。
struct ActionTraceMiddleware_;

impl TrMiddleware<SrvCfg> for ActionTraceMiddleware_ {
    fn call<'x, 'f>(
        &'x self,
        endpoint: &'x Endpoint<SrvCfg>,
        ctx: &'x mut MptpContext<'f, SrvCfg>,
        next: &'x mut NextFn<'x, 'f, SrvCfg>,
    ) -> MiddlewareFuture<'x>
    where
        'f: 'x,
    {
        let Some(label) = endpoint.metadata().get::<ActionLabel_>().copied() else {
            return next(ctx);
        };
        let bump = ctx.bump_clone();
        bump_future_(bump, async move {
            let shared = shared_(ctx);
            shared.action_hits_.fetch_add(1usize, Ordering::SeqCst);
            push_event_(&shared, format!("action:{}", label.0));
            ctx.pending_headers_mut()
                .set_text_named("x-action", label.0);
            next(ctx).await
        })
    }
}

/// 认证验证器：按 token 文本返回身份与 scope，并记录来源。
struct TestVerifier_ {
    /// 共享观测状态。
    shared_: Shared_,
}

impl TrAuthVerifier for TestVerifier_ {
    type VerifyFuture<'f>
        = core::future::Ready<AuthDecision>
    where
        Self: 'f;

    fn verify<'f>(&'f self, credentials: &'f AuthCredentials) -> Self::VerifyFuture<'f> {
        self.shared_
            .auth_checks_
            .fetch_add(1usize, Ordering::SeqCst);
        if credentials.source() == AuthCredentialSource::AuthTokenCookie {
            self.shared_
                .cookie_sources_
                .fetch_add(1usize, Ordering::SeqCst);
        }
        let decision = match credentials.token() {
            b"token-read" => AuthDecision::Authenticated(AuthIdentity::new(b"alice", ["read"])),
            b"token-admin" => {
                AuthDecision::Authenticated(AuthIdentity::new(b"admin", ["read", "admin"]))
            }
            b"token-noscope" => AuthDecision::Authenticated(AuthIdentity::new(b"bob", ["other"])),
            b"cookie-read" => AuthDecision::Authenticated(AuthIdentity::new(b"carol", ["read"])),
            _ => {
                self.shared_
                    .auth_invalid_
                    .fetch_add(1usize, Ordering::SeqCst);
                AuthDecision::Invalid
            }
        };
        core::future::ready(decision)
    }
}

/// 未匹配路径的根兜底：回 404 并记录命中。
struct RootFallback_;

impl TrEndpointHandler<SrvCfg> for RootFallback_ {
    fn handle<'f, 'x>(
        &'x self,
        ctx: &'x mut MptpContext<'f, SrvCfg>,
    ) -> impl Future<Output = Result<(), ServeError>> + 'x
    where
        'f: 'x,
    {
        async move {
            let shared = shared_(ctx);
            shared.root_hits_.fetch_add(1usize, Ordering::SeqCst);
            ctx.response(Status::NotFound).no_body_async().await?;
            Result::Ok(())
        }
    }
}

/// `/public`：匿名端点。
struct PublicHandler_;

impl TrEndpointHandler<SrvCfg> for PublicHandler_ {
    fn handle<'f, 'x>(
        &'x self,
        ctx: &'x mut MptpContext<'f, SrvCfg>,
    ) -> impl Future<Output = Result<(), ServeError>> + 'x
    where
        'f: 'x,
    {
        async move { respond_text_(ctx, Status::Ok, "public").await }
    }
}

/// `/protected`：要求 `read` scope；业务从请求状态提取 `AuthIdentity`。
///
/// 验证能力：`AuthMiddleware` 把身份写入请求作用域后，处理器可用
/// [`TrFromRequestParts`] 提取当前调用者身份与 scope。
/// 判定：响应体为 `subject=alice;scopes=read`（或对应 token 的身份）。
struct ProtectedHandler_;

impl TrEndpointHandler<SrvCfg> for ProtectedHandler_ {
    fn handle<'f, 'x>(
        &'x self,
        ctx: &'x mut MptpContext<'f, SrvCfg>,
    ) -> impl Future<Output = Result<(), ServeError>> + 'x
    where
        'f: 'x,
    {
        async move {
            let shared = shared_(ctx);
            shared.protected_hits_.fetch_add(1usize, Ordering::SeqCst);
            push_event_(&shared, "handler:protected".to_string());
            let identity =
                AuthIdentity::from_request_parts(ctx).map_err(|error| ServeError::Target {
                    detail: error.message().to_string(),
                })?;
            let scopes: Vec<String> = identity.scopes().map(str::to_string).collect();
            let body = format!(
                "subject={};scopes={}",
                String::from_utf8_lossy(identity.subject()),
                scopes.join(",")
            );
            respond_text_(ctx, Status::Ok, &body).await
        }
    }
}

/// `/admin`：要求 `admin` scope。
struct AdminHandler_;

impl TrEndpointHandler<SrvCfg> for AdminHandler_ {
    fn handle<'f, 'x>(
        &'x self,
        ctx: &'x mut MptpContext<'f, SrvCfg>,
    ) -> impl Future<Output = Result<(), ServeError>> + 'x
    where
        'f: 'x,
    {
        async move {
            let shared = shared_(ctx);
            shared.admin_hits_.fetch_add(1usize, Ordering::SeqCst);
            let identity =
                AuthIdentity::from_request_parts(ctx).map_err(|error| ServeError::Target {
                    detail: error.message().to_string(),
                })?;
            let body = format!("admin={}", String::from_utf8_lossy(identity.subject()));
            respond_text_(ctx, Status::Ok, &body).await
        }
    }
}

/// `/items`：带动作元数据、要求 `read` scope 的端点。
struct ItemsHandler_;

impl TrEndpointHandler<SrvCfg> for ItemsHandler_ {
    fn handle<'f, 'x>(
        &'x self,
        ctx: &'x mut MptpContext<'f, SrvCfg>,
    ) -> impl Future<Output = Result<(), ServeError>> + 'x
    where
        'f: 'x,
    {
        async move {
            let shared = shared_(ctx);
            shared.items_hits_.fetch_add(1usize, Ordering::SeqCst);
            push_event_(&shared, "handler:items".to_string());
            respond_text_(ctx, Status::Ok, "items").await
        }
    }
}

/// `/boom`：返回普通错误，不写回复。
struct BoomHandler_;

impl TrEndpointHandler<SrvCfg> for BoomHandler_ {
    fn handle<'f, 'x>(
        &'x self,
        ctx: &'x mut MptpContext<'f, SrvCfg>,
    ) -> impl Future<Output = Result<(), ServeError>> + 'x
    where
        'f: 'x,
    {
        async move {
            let shared = shared_(ctx);
            shared.boom_hits_.fetch_add(1usize, Ordering::SeqCst);
            push_event_(&shared, "handler:boom".to_string());
            Result::Err(ServeError::Target {
                detail: "secret-detail".to_string(),
            })
        }
    }
}

/// `/boom-after-reply`：先写出 200 回复，再返回错误。
struct BoomAfterReplyHandler_;

impl TrEndpointHandler<SrvCfg> for BoomAfterReplyHandler_ {
    fn handle<'f, 'x>(
        &'x self,
        ctx: &'x mut MptpContext<'f, SrvCfg>,
    ) -> impl Future<Output = Result<(), ServeError>> + 'x
    where
        'f: 'x,
    {
        async move {
            let shared = shared_(ctx);
            push_event_(&shared, "handler:boom-after-reply".to_string());
            respond_text_(ctx, Status::Ok, "partial").await?;
            Result::Err(ServeError::Target {
                detail: "after-reply-secret".to_string(),
            })
        }
    }
}

/// `/stats`：用 `App<Shared_>` 提取应用作用域服务并返回计数。
struct StatsHandler_;

impl TrEndpointHandler<SrvCfg> for StatsHandler_ {
    fn handle<'f, 'x>(
        &'x self,
        ctx: &'x mut MptpContext<'f, SrvCfg>,
    ) -> impl Future<Output = Result<(), ServeError>> + 'x
    where
        'f: 'x,
    {
        async move {
            push_event_(&shared_(ctx), "handler:stats".to_string());
            let app =
                App::<Shared_>::from_request_parts(ctx).map_err(|error| ServeError::Target {
                    detail: error.message().to_string(),
                })?;
            let shared = app.into_inner();
            let body = format!(
                "requests={};protected={};items={};action={};boundary={};errors={};root={}",
                shared.requests_.load(Ordering::SeqCst),
                shared.protected_hits_.load(Ordering::SeqCst),
                shared.items_hits_.load(Ordering::SeqCst),
                shared.action_hits_.load(Ordering::SeqCst),
                shared.boundary_errors_.load(Ordering::SeqCst),
                shared.error_hook_hits_.load(Ordering::SeqCst),
                shared.root_hits_.load(Ordering::SeqCst),
            );
            respond_text_(ctx, Status::Ok, &body).await
        }
    }
}

/// `/login`：签发 `AuthToken` cookie，验证 `Set_Cookie` 响应头与后续 Cookie 认证。
struct LoginHandler_;

impl TrEndpointHandler<SrvCfg> for LoginHandler_ {
    fn handle<'f, 'x>(
        &'x self,
        ctx: &'x mut MptpContext<'f, SrvCfg>,
    ) -> impl Future<Output = Result<(), ServeError>> + 'x
    where
        'f: 'x,
    {
        async move {
            let shared = shared_(ctx);
            shared.login_hits_.fetch_add(1usize, Ordering::SeqCst);
            let alloc = ctx.session().allocator();
            let token = AuthToken::from_bytes(b"cookie-read", alloc.clone()).map_err(|error| {
                ServeError::Target {
                    detail: error.to_string(),
                }
            })?;
            let header = mptp_serving::issue_auth_token_cookie_header(
                &token,
                Some("/"),
                Expiration::Session,
                alloc,
            )
            .map_err(|error| ServeError::Target {
                detail: error.to_string(),
            })?;
            ctx.pending_headers_mut()
                .add(StdHeaderKey::Set_Cookie, header);
            respond_text_(ctx, Status::Ok, "login-ok").await
        }
    }
}

/// `/login-scoped`：签发 Path=/protected 的 AuthToken cookie，验证按请求路径匹配。
struct ScopedLoginHandler_;

impl TrEndpointHandler<SrvCfg> for ScopedLoginHandler_ {
    fn handle<'f, 'x>(
        &'x self,
        ctx: &'x mut MptpContext<'f, SrvCfg>,
    ) -> impl Future<Output = Result<(), ServeError>> + 'x
    where
        'f: 'x,
    {
        async move {
            let shared = shared_(ctx);
            shared.login_hits_.fetch_add(1usize, Ordering::SeqCst);
            let alloc = ctx.session().allocator();
            let token = AuthToken::from_bytes(b"cookie-read", alloc.clone()).map_err(|error| {
                ServeError::Target {
                    detail: error.to_string(),
                }
            })?;
            let header = mptp_serving::issue_auth_token_cookie_header(
                &token,
                Some("/protected"),
                Expiration::Session,
                alloc,
            )
            .map_err(|error| ServeError::Target {
                detail: error.to_string(),
            })?;
            ctx.pending_headers_mut()
                .add(StdHeaderKey::Set_Cookie, header);
            respond_text_(ctx, Status::Ok, "login-scoped-ok").await
        }
    }
}

/// `/ping`：显式 `Head` 端点，无体回复。
struct PingHandler_;

impl TrEndpointHandler<SrvCfg> for PingHandler_ {
    fn handle<'f, 'x>(
        &'x self,
        ctx: &'x mut MptpContext<'f, SrvCfg>,
    ) -> impl Future<Output = Result<(), ServeError>> + 'x
    where
        'f: 'x,
    {
        async move {
            let mut response = ctx.response(Status::Ok);
            response.header_text_named("x-pong", "1");
            response.no_body_async().await?;
            Result::Ok(())
        }
    }
}

/// `/only-post`：只接受 `Post`，用于验证 405 与 `Allow`。
struct OnlyPostHandler_;

impl TrEndpointHandler<SrvCfg> for OnlyPostHandler_ {
    fn handle<'f, 'x>(
        &'x self,
        ctx: &'x mut MptpContext<'f, SrvCfg>,
    ) -> impl Future<Output = Result<(), ServeError>> + 'x
    where
        'f: 'x,
    {
        async move { respond_text_(ctx, Status::Ok, "posted").await }
    }
}

/// 组内 `/secure/profile`：受子 router 组默认 `RequireAuth` 保护。
struct GroupProfileHandler_;

impl TrEndpointHandler<SrvCfg> for GroupProfileHandler_ {
    fn handle<'f, 'x>(
        &'x self,
        ctx: &'x mut MptpContext<'f, SrvCfg>,
    ) -> impl Future<Output = Result<(), ServeError>> + 'x
    where
        'f: 'x,
    {
        async move {
            let shared = shared_(ctx);
            shared
                .secure_profile_hits_
                .fetch_add(1usize, Ordering::SeqCst);
            let identity =
                AuthIdentity::from_request_parts(ctx).map_err(|error| ServeError::Target {
                    detail: error.message().to_string(),
                })?;
            let body = format!("secure={}", String::from_utf8_lossy(identity.subject()));
            respond_text_(ctx, Status::Ok, &body).await
        }
    }
}

/// 构造一个新的装配期 bump。
fn make_bump_() -> DefaultBump {
    use mptp_serving::x_deps::bumplist_alloc::{BigPage, BumpListAlloc, PageSize, SegregatedFit};

    BumpListAlloc::with_policy::<BigPage<SegregatedFit>>(Global, PageSize::P2K)
        .expect("测试 bump 初始化")
}

/// 构造应用作用域并放入共享观测状态。
fn build_app_services_(shared: &Shared_) -> AppServicesArc_ {
    let bump = make_bump_();
    let mut app = AppServices::new_in(bump.clone());
    app.insert(Arc::clone(shared));
    Arc::new_in(app, bump)
}

/// 装配一个连接的路由：请求日志 → 错误观察 → 认证 → 动作跟踪 → 处理器。
///
/// 验证能力：中间件顺序、洋葱后置、元数据驱动的认证与动作处理、错误钩子、组默认元数据。
/// 手段：按 ASP.NET Core 的 `UseMiddleware<ExceptionHandling>` → route → authentication →
/// RequestLog → Authorization → MVC filter 语义，把对应角色映射到 `TrMiddleware` 顺序；
/// 错误边界只保留可实现的前置/观察部分。
/// 判定：各测试分别断言事件顺序、401/403 短路不进入内层、200 响应头、框架 500 兜底与
/// 组保护。
fn build_router_(shared: &Shared_, app_services: &AppServicesArc_) -> SrvRouter {
    let bump = make_bump_();
    let connection_services = AppServices::new_connection_in(app_services, bump.clone());
    let root: Arc<dyn TrEndpointHandlerBumpExt<SrvCfg>, DefaultBump> =
        Arc::new_in(RootFallback_, bump.clone());
    let require_read = || {
        RequireAuth::new(&["read"])
            .with_realm("chat-realm")
            .with_scheme("token")
            .with_login_location("/login")
    };
    let router = RadixRouter::<SrvCfg>::new_in(root, connection_services, bump.clone())
        .use_middleware(RequestLogMiddleware_)
        .use_middleware(ErrorObserverMiddleware_)
        .use_middleware(AuthMiddleware::new(TestVerifier_ {
            shared_: Arc::clone(shared),
        }))
        .use_middleware(ActionTraceMiddleware_);
    let hook_shared = Arc::clone(shared);
    let router = router.with_error_hook(move |_error| {
        hook_shared
            .error_hook_hits_
            .fetch_add(1usize, Ordering::SeqCst);
    });

    // 子 router 演示组默认元数据：端点自己不带 RequireAuth，也会继承组元数据。
    let child_root: Arc<dyn TrEndpointHandlerBumpExt<SrvCfg>, DefaultBump> =
        Arc::new_in(RootFallback_, bump.clone());
    let child_connection = AppServices::new_connection_in(app_services, bump.clone());
    let child = RadixRouter::<SrvCfg>::new_in(child_root, child_connection, bump.clone())
        .with_group_metadata(require_read())
        .bind_endpoint(Endpoint::new(
            "profile",
            MethodSet::CALL,
            Arc::new_in(GroupProfileHandler_, bump.clone()),
        ))
        .expect("绑定 secure/profile");
    let router = router.bind_router("secure", Arc::new_in(child, bump.clone()) as _);

    router
        .bind_endpoint(Endpoint::new(
            "public",
            MethodSet::CALL,
            Arc::new_in(PublicHandler_, bump.clone()),
        ))
        .expect("绑定 public")
        .bind_endpoint(Endpoint::new(
            "login",
            MethodSet::POST,
            Arc::new_in(LoginHandler_, bump.clone()),
        ))
        .expect("绑定 login")
        .bind_endpoint(Endpoint::new(
            "login-scoped",
            MethodSet::POST,
            Arc::new_in(ScopedLoginHandler_, bump.clone()),
        ))
        .expect("绑定 login-scoped")
        .bind_endpoint(
            Endpoint::new(
                "protected",
                MethodSet::CALL.union(MethodSet::VIEW),
                Arc::new_in(ProtectedHandler_, bump.clone()),
            )
            .with_metadata(require_read()),
        )
        .expect("绑定 protected")
        .bind_endpoint(
            Endpoint::new(
                "admin",
                MethodSet::CALL,
                Arc::new_in(AdminHandler_, bump.clone()),
            )
            .with_metadata(RequireAuth::new(&["admin"])),
        )
        .expect("绑定 admin")
        .bind_endpoint(
            Endpoint::new(
                "items",
                MethodSet::CALL,
                Arc::new_in(ItemsHandler_, bump.clone()),
            )
            .with_metadata(require_read())
            .with_metadata(ActionLabel_("items.list")),
        )
        .expect("绑定 items")
        .bind_endpoint(Endpoint::new(
            "boom",
            MethodSet::CALL,
            Arc::new_in(BoomHandler_, bump.clone()),
        ))
        .expect("绑定 boom")
        .bind_endpoint(Endpoint::new(
            "boom-after-reply",
            MethodSet::CALL,
            Arc::new_in(BoomAfterReplyHandler_, bump.clone()),
        ))
        .expect("绑定 boom-after-reply")
        .bind_endpoint(Endpoint::new(
            "stats",
            MethodSet::CALL,
            Arc::new_in(StatsHandler_, bump.clone()),
        ))
        .expect("绑定 stats")
        .bind_endpoint(Endpoint::new(
            "ping",
            MethodSet::HEAD,
            Arc::new_in(PingHandler_, bump.clone()),
        ))
        .expect("绑定 ping")
        .bind_endpoint(Endpoint::new(
            "only-post",
            MethodSet::POST,
            Arc::new_in(OnlyPostHandler_, bump.clone()),
        ))
        .expect("绑定 only-post")
}

/// 在一条已接受的 TCP 流上完成 smux 握手并持续服务。
async fn serve_connection_(
    stream: TcpStream,
    shared: Shared_,
    app_services: AppServicesArc_,
) -> Result<(), String> {
    let (read_half, write_half) = stream.into_split();
    let rx = BuffRead::<TcpStream>::try_new(read_half, 64usize * 1024usize, DefaultAllocConfig)
        .map_err(|error| error.to_string())?;
    let tx = BuffWrite::<TcpStream>::try_new(write_half, 64usize * 1024usize, DefaultAllocConfig)
        .map_err(|error| error.to_string())?;
    let delivery = HandshakeAgent::new(tx, rx)
        .listen_async(&BasicOpts::default(), AcceptAllEntries)
        .await
        .map_err(|error| error.to_string())?;
    let runtime = abs_art_facade::default_rt_();
    let (delivery, cfg) = DefaultConnCfg::<
        SrvTx,
        SrvRx,
        NoMetrics,
        DefaultPolicy,
        abs_art_facade::Runtime,
    >::new_with_rt(delivery, DefaultPolicy, runtime);
    let connection = MuxConnection::new(delivery, cfg);
    let mut binding = connection
        .bind_async(Dock::new(u32::from(K_DEFAULT_SERVING_DOCK)))
        .await
        .map_err(|error| error.to_string())?;
    let servlet = MptpServlet::<SrvCfg, SrvRouter>::new(build_router_(&shared, &app_services));
    servlet
        .serve_listener_async(&mut binding, 16usize)
        .await
        .map_err(|error| error.to_string())
}

/// 监听本地端口并为每条接受连接启动服务任务。
async fn serve_listener_(listener: TcpListener, shared: Shared_, app_services: AppServicesArc_) {
    loop {
        let (stream, _) = listener.accept().await.expect("接受客户端连接");
        let _ = stream.set_nodelay(true);
        let shared = Arc::clone(&shared);
        let app_services = Arc::clone(&app_services);
        compio::runtime::spawn(async move {
            let _ = serve_connection_(stream, shared, app_services).await;
        })
        .detach();
    }
}

/// 测试宿主：本地 TCP 目标、共享观测状态与服务器任务句柄。
struct TestHost_ {
    /// 客户端连接目标。
    target_: TargetSpec,
    /// 跨连接共享观测状态。
    shared_: Shared_,
    /// 监听任务；丢弃会取消任务。
    server_: compio::runtime::JoinHandle<()>,
}

impl TestHost_ {
    /// 取消监听任务，结束本测试的服务器。
    async fn shutdown_(self) {
        let _ = self.server_.cancel().await;
    }
}

/// 启动一个本地测试服务器。
async fn start_host_() -> TestHost_ {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("绑定测试 TCP 端口");
    let address = listener.local_addr().expect("取本地监听地址");
    let shared: Shared_ = Arc::new(SharedState_::default());
    let app_services = build_app_services_(&shared);
    let server =
        compio::runtime::spawn(serve_listener_(listener, Arc::clone(&shared), app_services));
    TestHost_ {
        target_: TargetSpec::Tcp {
            host: "127.0.0.1".to_string(),
            port: address.port(),
        },
        shared_: shared,
        server_: server,
    }
}

/// 通过 `mptp_cli` 的连接请求 API 发送一次无请求体的请求。
async fn send_(
    connection: &Connection,
    method: Method,
    location: &str,
    header_lines: &[&str],
) -> ResponseReport {
    let headers = header_lines
        .iter()
        .map(|line| RequestHeader::parse(line).expect("请求头应可解析"))
        .collect();
    let request = RequestSpec {
        method,
        location: location.to_string(),
        headers,
        body: None,
        chunked: false,
    };
    connection
        .send_request(&request, Some(Duration::from_secs(5u64)))
        .await
        .expect("请求应完成")
}

/// 读取一条回复头的值文本；头必须存在且为文本形态。
fn header_text_<'a>(response: &'a ResponseReport, key: &str) -> Option<&'a str> {
    response
        .headers
        .iter()
        .find(|header| header.key == key && header.value_kind == "text")
        .map(|header| header.value.as_str())
}

/// 查找一条回复头；不存在返回 `None`。
fn find_header_<'a>(response: &'a ResponseReport, key: &str) -> Option<&'a HeaderReport> {
    response.headers.iter().find(|header| header.key == key)
}

/// 回复体按 UTF-8 文本读取。
fn body_text_(response: &ResponseReport) -> String {
    let bytes = response.body.to_bytes().expect("回复体摘要应可还原");
    String::from_utf8(bytes).expect("测试回复体应为 UTF-8")
}

/// 十进制/十六进制字符转数值。
fn hex_digit_(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10u8),
        b'A'..=b'F' => Some(byte - b'A' + 10u8),
        _ => None,
    }
}

/// 十六进制文本解码。
fn hex_decode_(text: &str) -> Option<Vec<u8>> {
    if text.len() % 2usize != 0 {
        return None;
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2usize);
    let mut index = 0usize;
    while index < bytes.len() {
        let high = hex_digit_(bytes[index])?;
        let low = hex_digit_(bytes[index + 1usize])?;
        out.push((high << 4) | low);
        index += 2usize;
    }
    Some(out)
}

/// 把响应报告里的对象头还原成 `HeaderVal`。
fn decode_object_header_(report: &HeaderReport) -> HeaderVal<Global> {
    assert_eq!(report.value_kind, "obj", "{} 应是对象头", report.key);
    let rest = report
        .value
        .strip_prefix("type_id=0x")
        .expect("对象头应带 type_id");
    let (type_hex, rest) = rest.split_once(',').expect("对象头应有逗号分隔");
    let type_id = u32::from_str_radix(type_hex, 16u32).expect("type_id 应为十六进制");
    let data_hex = rest.split("data=").nth(1usize).expect("对象头应带 data=");
    let data = hex_decode_(data_hex).expect("对象 data 应为十六进制");
    HeaderVal::from_bytes(type_id, &data, Global)
}

/// 从 `mptp_cli` 的响应报告里还原并解码 `Auth_Challenge` 头对象。
fn decode_challenge_(
    response: &ResponseReport,
) -> mptp_serving::x_deps::mptp_wire::auth::AuthChallenge<Global> {
    let report = find_header_(response, "Auth_Challenge").expect("应带 Auth_Challenge 头");
    let value = decode_object_header_(report);
    auth_challenge_from_header_val(&value, Global).expect("应能解码 AuthChallenge")
}

/// 等一等，让服务端完成 `next` 之后的收尾观察再读取共享状态。
async fn settle_() {
    compio::time::sleep(K_SETTLE_).await;
}

/// 测试洋葱中间件前置/可观察后置、共享指标与应用作用域服务提取。
/// Test onion pre-processing, observable post-processing, shared metrics and app extraction.
///
/// - 验证能力：`RequestLogMiddleware` 对应的「前置挂头」与「`next` 后用提前捕获的共享
///   状态写计数」；`AppServices` 能否把指标放在应用作用域并被 `App<T>` 提取器读取；
///   共享状态是否跨连接可见。后置读取最终状态是当前缺口（见模块文档）。
/// - 手段：在真实 compio TCP 上启动装配好中间件的服务器；用 `mptp_cli` 连接并发
///   `Call /protected`（带 `Authorization: token-read`），再发 `Call /stats`；随后新建
///   第二条 `mptp_cli` 连接再发 `Call /stats`。每次请求后短暂让出执行体，再读取测试
///   进程持有的共享状态与事件日志。
/// - 判断：`/protected` 返回 200、`subject=alice;scopes=read`、响应头
///   `x-request-log=1`；事件顺序为 `log:pre` → `handler:protected` → `log:post`，
///   第一条连接的 `/stats` 反映 `protected=1`；第二条连接看到 `requests` 递增，证明
///   应用级共享服务跨连接共享。
#[compio::test]
async fn middleware_onion_observability_and_shared_app_services_() {
    let host = start_host_().await;
    let connection = connect_target(&host.target_)
        .await
        .expect("客户端连接应成功");

    let response = send_(
        &connection,
        Method::Call,
        "/protected",
        &["Authorization: token-read"],
    )
    .await;
    assert_eq!(response.status, 200u16);
    assert_eq!(body_text_(&response), "subject=alice;scopes=read");
    assert_eq!(
        header_text_(&response, "x-request-log"),
        Some("1"),
        "外层中间件前置挂起的响应头应出现在回复里"
    );
    settle_().await;

    {
        let events = host
            .shared_
            .events_
            .lock()
            .expect("事件日志锁不应中毒")
            .clone();
        assert_eq!(
            events,
            vec![
                "log:pre:Call /protected".to_string(),
                "handler:protected".to_string(),
                "log:post:Call /protected".to_string(),
            ],
            "事件顺序应体现洋葱的前置、处理器、后置"
        );
        assert_eq!(host.shared_.requests_.load(Ordering::SeqCst), 1usize);
    }

    let stats = send_(&connection, Method::Call, "/stats", &[]).await;
    assert_eq!(stats.status, 200u16);
    let stats_text = body_text_(&stats);
    assert!(
        stats_text.contains("requests=1;protected=1;"),
        "首次 /stats 应看到之前一次受保护请求，实际：{stats_text}"
    );
    settle_().await;

    // 第二条连接必须看到同一个应用作用域里的计数。
    let second = connect_target(&host.target_)
        .await
        .expect("第二条客户端连接应成功");
    let stats_second = send_(&second, Method::Call, "/stats", &[]).await;
    assert_eq!(stats_second.status, 200u16);
    let stats_second_text = body_text_(&stats_second);
    assert!(
        stats_second_text.contains("requests=2;protected=1;"),
        "第二条连接应看到应用级共享计数，实际：{stats_second_text}"
    );

    host.shutdown_().await;
}

/// 测试认证挑战、scope 授权、身份提取与 401/403 短路。
/// Test auth challenges, scope authorization, identity extraction and 401/403 short-circuit.
///
/// - 验证能力：`RequireAuth` 元数据 + `AuthMiddleware` 的缺失/非法/scope 不足挑战；
///   `AuthIdentity` 经 `RequestState` 与 `TrFromRequestParts` 到达业务处理器；认证失败
///   不进入处理器。
/// - 手段：用 `mptp_cli` 在真实连接上分别发送匿名、非法 token、scope 不足、合法
///   `read` token 与 `admin` token 的 `Call`；检查状态、响应头、响应体和共享命中计数。
/// - 判断：匿名/非法 token 得到 401 且 `Auth_Challenge` 可解码为 `MissingToken` /
///   `InvalidToken`；`token-noscope` 对 `/protected` 得 403 且挑战为
///   `InsufficientScope`；`token-read` 访问 `/protected` 得 200 且响应体含身份与 scope；
///   `token-read` 访问 `/admin` 得 403；`token-admin` 访问 `/admin` 得 200；被拒绝的
///   请求不增加处理器命中数。
#[compio::test]
async fn auth_challenge_scope_and_identity_injection_() {
    let host = start_host_().await;
    let connection = connect_target(&host.target_)
        .await
        .expect("客户端连接应成功");

    // 匿名：缺 token → 401 + MissingToken 挑战。
    let anonymous = send_(&connection, Method::Call, "/protected", &[]).await;
    assert_eq!(anonymous.status, 401u16);
    let challenge = decode_challenge_(&anonymous);
    assert_eq!(challenge.error(), AuthChallengeError::MissingToken);
    assert_eq!(challenge.realm(), Some("chat-realm"));
    assert_eq!(challenge.scheme(), Some("token"));
    assert_eq!(challenge.login_location(), Some("/login"));
    assert_eq!(challenge.scopes().collect::<Vec<_>>(), vec!["read"]);
    assert_eq!(
        header_text_(&anonymous, "x-request-log"),
        Some("1"),
        "短路回复也应合并外层中间件的 pending 响应头"
    );

    // 非法 token → 401 + InvalidToken。
    let invalid = send_(
        &connection,
        Method::Call,
        "/protected",
        &["Authorization: wrong-token"],
    )
    .await;
    assert_eq!(invalid.status, 401u16);
    assert_eq!(
        decode_challenge_(&invalid).error(),
        AuthChallengeError::InvalidToken
    );

    // 有效 token 但 scope 不足 → 403 + InsufficientScope。
    let forbidden = send_(
        &connection,
        Method::Call,
        "/protected",
        &["Authorization: token-noscope"],
    )
    .await;
    assert_eq!(forbidden.status, 403u16);
    assert_eq!(
        decode_challenge_(&forbidden).error(),
        AuthChallengeError::InsufficientScope
    );
    settle_().await;
    assert_eq!(
        host.shared_.protected_hits_.load(Ordering::SeqCst),
        0usize,
        "被拒绝的请求不应进入处理器"
    );

    // 有效 read token → 200，身份从请求作用域提取。
    let allowed = send_(
        &connection,
        Method::Call,
        "/protected",
        &["Authorization: token-read"],
    )
    .await;
    assert_eq!(allowed.status, 200u16);
    assert_eq!(body_text_(&allowed), "subject=alice;scopes=read");

    // read token 访问 admin 端点 → 403；admin token → 200。
    let admin_forbidden = send_(
        &connection,
        Method::Call,
        "/admin",
        &["Authorization: token-read"],
    )
    .await;
    assert_eq!(admin_forbidden.status, 403u16);
    let admin = send_(
        &connection,
        Method::Call,
        "/admin",
        &["Authorization: token-admin"],
    )
    .await;
    assert_eq!(admin.status, 200u16);
    assert_eq!(body_text_(&admin), "admin=admin");

    settle_().await;
    assert_eq!(host.shared_.protected_hits_.load(Ordering::SeqCst), 1usize);
    assert_eq!(host.shared_.admin_hits_.load(Ordering::SeqCst), 1usize);
    assert_eq!(host.shared_.auth_invalid_.load(Ordering::SeqCst), 1usize);

    host.shutdown_().await;
}

/// 测试认证短路与动作跟踪中间件的顺序、元数据驱动和 401 不写动作头。
/// Test pipeline order, metadata-driven action tracing and no action header on 401.
///
/// - 验证能力：`ActionTraceFilter` 对应的端点元数据驱动前置/后置；认证中间件位于动作
///   中间件之前时，未认证请求被短路且不进入动作中间件；中间件动作头出现在回复中。
/// - 手段：用 `mptp_cli` 对带 `ActionLabel_("items.list")` 且要求 `read` 的 `/items`
///   先匿名请求（401），再带 `Authorization: token-read` 请求（200）；检查响应头与
///   共享事件日志、`action_hits_`、`items_hits_`。
/// - 判断：匿名响应无 `x-action`，事件日志无 `action:items.list` / `handler:items`；
///   合法响应带 `x-action=items.list`，事件顺序为 `log:pre → action:items.list →
///   handler:items → log:post`，且两个命中计数各为 1。
#[compio::test]
async fn action_trace_metadata_order_and_auth_short_circuit_() {
    let host = start_host_().await;
    let connection = connect_target(&host.target_)
        .await
        .expect("客户端连接应成功");

    let anonymous = send_(&connection, Method::Call, "/items", &[]).await;
    assert_eq!(anonymous.status, 401u16);
    assert!(
        find_header_(&anonymous, "x-action").is_none(),
        "认证短路后不应执行动作中间件"
    );
    settle_().await;
    {
        let events = host
            .shared_
            .events_
            .lock()
            .expect("事件日志锁不应中毒")
            .clone();
        assert!(
            !events.iter().any(|event| event.starts_with("action:")),
            "匿名请求不应产生动作事件：{events:?}"
        );
        assert!(
            !events.iter().any(|event| event == "handler:items"),
            "匿名请求不应进入处理器：{events:?}"
        );
        assert_eq!(host.shared_.action_hits_.load(Ordering::SeqCst), 0usize);
        assert_eq!(host.shared_.items_hits_.load(Ordering::SeqCst), 0usize);
    }
    // 清空匿名请求的事件，便于断言受保护请求的完整顺序。
    host.shared_.events_.lock().expect("锁").clear();

    let allowed = send_(
        &connection,
        Method::Call,
        "/items",
        &["Authorization: token-read"],
    )
    .await;
    assert_eq!(allowed.status, 200u16);
    assert_eq!(header_text_(&allowed, "x-action"), Some("items.list"));
    assert_eq!(body_text_(&allowed), "items");
    settle_().await;
    {
        let events = host
            .shared_
            .events_
            .lock()
            .expect("事件日志锁不应中毒")
            .clone();
        let action_index = events
            .iter()
            .position(|event| event == "action:items.list")
            .expect("应出现动作事件");
        let handler_index = events
            .iter()
            .position(|event| event == "handler:items")
            .expect("应出现处理器事件");
        let post_index = events
            .iter()
            .position(|event| event.starts_with("log:post:Call /items"))
            .expect("应出现后置日志事件");
        assert!(
            action_index < handler_index && handler_index < post_index,
            "动作/处理器/后置日志顺序不对：{events:?}"
        );
        assert_eq!(host.shared_.action_hits_.load(Ordering::SeqCst), 1usize);
        assert_eq!(host.shared_.items_hits_.load(Ordering::SeqCst), 1usize);
    }

    host.shutdown_().await;
}

/// 测试登录下发 Set_Cookie 后，后续请求自动按目标 host/路径附加 Cookie。
/// Test that Set-Cookie from login is attached automatically on later requests.
///
/// - 验证能力：`mptp_cli` 的 cookie jar 插件把登录响应的对象形态 `Set_Cookie` 写入
///   jar，后续同连接请求自动附加 `Cookie` 头并完成 `AuthMiddleware` 认证；显式
///   `Authorization` 仍优先于自动附加的 Cookie。
/// - 手段：用 `connect_target` 建立缺省连接，发 `Post /login` 拿到 Set-Cookie，再发
///   `Call /protected`（无显式头）与同时带 `Authorization: token-admin` 的
///   `Call /admin`。
/// - 判断：`/protected` 得 200 与 `subject=carol;scopes=read`，验证器记录的 Cookie
///   来源计数为 1；`/admin` 得 200 与 `admin=admin`，Cookie 来源计数保持 1，说明
///   Authorization 优先；登录与处理器命中计数各为 1。
#[compio::test]
async fn cookie_auto_attach_and_authorization_precedence_() {
    let host = start_host_().await;
    let connection = connect_target(&host.target_)
        .await
        .expect("客户端连接应成功");

    let login = send_(&connection, Method::Post, "/login", &[]).await;
    assert_eq!(login.status, 200u16);
    let set_cookie = find_header_(&login, "Set_Cookie").expect("登录应下发 Set_Cookie 头");
    assert_eq!(
        set_cookie.value_kind, "obj",
        "Set_Cookie 应是协议对象头而不是文本头"
    );

    let protected = send_(&connection, Method::Call, "/protected", &[]).await;
    assert_eq!(protected.status, 200u16);
    assert_eq!(body_text_(&protected), "subject=carol;scopes=read");
    settle_().await;
    assert_eq!(host.shared_.cookie_sources_.load(Ordering::SeqCst), 1usize);

    let both = send_(
        &connection,
        Method::Call,
        "/admin",
        &["Authorization: token-admin"],
    )
    .await;
    assert_eq!(both.status, 200u16);
    assert_eq!(body_text_(&both), "admin=admin");
    settle_().await;
    assert_eq!(host.shared_.login_hits_.load(Ordering::SeqCst), 1usize);
    assert_eq!(host.shared_.protected_hits_.load(Ordering::SeqCst), 1usize);
    assert_eq!(host.shared_.admin_hits_.load(Ordering::SeqCst), 1usize);
    assert_eq!(
        host.shared_.cookie_sources_.load(Ordering::SeqCst),
        1usize,
        "Authorization 存在时不应走 Cookie 来源"
    );

    host.shutdown_().await;
}

/// 测试 401 认证挑战按 login_location 自动登录并重试可重放请求。
/// Test automatic login on a 401 challenge using login_location and retry.
///
/// - 验证能力：`MptpTokenCredentialsPlugin` + `MptpAuthAttemptPolicy` 观察
///   `Auth_Challenge`，以共享连接/jar 向挑战给出的 `login_location` 发登录请求，登录
///   `Set-Cookie` 进入 jar，随后重试原 `View` 请求并成功。
/// - 手段：用 `connect_target_with` 配置 `LoginOptions`（location 留空、方法 post、无
///   请求体），直接向只接受 `Call|View` 的 `/protected` 发 `View`，不带任何凭据头。
/// - 判断：最终 200 且体为 `subject=carol;scopes=read`；登录处理器与受保护处理器各
///   命中 1 次，验证器记录 Cookie 来源 1 次。
#[compio::test]
async fn auth_challenge_auto_login_and_retry_() {
    let host = start_host_().await;
    let options = ClientOptions {
        login: Some(LoginOptions {
            location: None,
            method: Method::Post,
            body: None,
        }),
        ..ClientOptions::default()
    };
    let connection = connect_target_with(&host.target_, &options)
        .await
        .expect("客户端连接应成功");

    let response = send_(&connection, Method::View, "/protected", &[]).await;
    assert_eq!(response.status, 200u16);
    assert_eq!(body_text_(&response), "subject=carol;scopes=read");
    settle_().await;
    assert_eq!(host.shared_.login_hits_.load(Ordering::SeqCst), 1usize);
    assert_eq!(host.shared_.protected_hits_.load(Ordering::SeqCst), 1usize);
    assert_eq!(host.shared_.cookie_sources_.load(Ordering::SeqCst), 1usize);

    host.shutdown_().await;
}

/// 测试 cookie 文件持久化与按请求路径的作用域匹配。
/// Test cookie-file persistence and request-path scoping.
///
/// - 验证能力：`--cookie-jar` 路径保存存活 cookie，`--cookie` 路径在后续连接加载；
///   cookie 按请求 path 匹配，窄 path cookie 不会附加到不匹配的请求。
/// - 手段：临时 cookie 文件；第一连接配置 `cookie_jar` 后 `Post /login-scoped`（登录
///   下发 Path=/protected 的 AuthToken cookie），再分别 `Call /protected` 与
///   `Call /items`；第二连接配置 `cookie` 加载该文件后再次 `Call /protected`。
/// - 判断：第一连接 `/protected` 得 200、`/items` 匿名得 401（路径不匹配）；文件存在
///   且为两条以内记录；第二连接加载后 `/protected` 得 200，说明跨连接复用成功。
#[compio::test]
async fn cookie_file_persistence_and_path_scope_() {
    let host = start_host_().await;
    let path = std::env::temp_dir().join(format!(
        "mptp_cli_serving_cookie_{}.txt",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&path);
    let save_options = ClientOptions {
        cookie_jar: Some(path.clone()),
        ..ClientOptions::default()
    };
    let first = connect_target_with(&host.target_, &save_options)
        .await
        .expect("第一连接应成功");
    let login = send_(&first, Method::Post, "/login-scoped", &[]).await;
    assert_eq!(login.status, 200u16);
    let protected = send_(&first, Method::Call, "/protected", &[]).await;
    assert_eq!(protected.status, 200u16);
    assert_eq!(body_text_(&protected), "subject=carol;scopes=read");
    let other = send_(&first, Method::Call, "/items", &[]).await;
    assert_eq!(
        other.status, 401u16,
        "Path=/protected 的 cookie 不应附加到 /items"
    );
    assert_eq!(
        decode_challenge_(&other).error(),
        AuthChallengeError::MissingToken
    );
    assert!(path.exists(), "请求后应写出 cookie 文件");

    let load_options = ClientOptions {
        cookie: Some(path.clone()),
        ..ClientOptions::default()
    };
    let second = connect_target_with(&host.target_, &load_options)
        .await
        .expect("第二连接应成功");
    let second_protected = send_(&second, Method::Call, "/protected", &[]).await;
    assert_eq!(second_protected.status, 200u16);
    assert_eq!(body_text_(&second_protected), "subject=carol;scopes=read");
    let _ = std::fs::remove_file(&path);

    host.shutdown_().await;
}

/// 测试按目标 host / 请求路径匹配的自动请求头规则。
/// Test automatic request headers matched by target host and request path.
///
/// - 验证能力：`ClientOptions::header_rules` 只在目标 host 与 location 前缀同时匹配时
///   把规则头附加到请求；不匹配路径或 host 时请求仍匿名。
/// - 手段：配置一条 `host=127.0.0.1, path_prefix=/protected` 且携带
///   `Authorization: token-read` 的规则；同一连接分别 `Call /protected`、
///   `Call /items`、`Call /admin`；再建一条 host 不匹配的连接请求 `/protected`。
/// - 判断：`/protected` 得 200（`subject=alice;scopes=read`）；`/items` 与 `/admin`
///   得 401 缺 token；host 不匹配的连接请求 `/protected` 也得 401。
#[compio::test]
async fn auto_header_rules_match_host_and_path_() {
    let host = start_host_().await;
    let auth_header = |text: &str| RequestHeader::parse(text).expect("测试请求头应合法");
    let options = ClientOptions {
        header_rules: vec![HeaderRule {
            host: Some("127.0.0.1".to_string()),
            path_prefix: Some("/protected".to_string()),
            headers: vec![auth_header("Authorization: token-read")],
        }],
        ..ClientOptions::default()
    };
    let connection = connect_target_with(&host.target_, &options)
        .await
        .expect("客户端连接应成功");
    let protected = send_(&connection, Method::Call, "/protected", &[]).await;
    assert_eq!(protected.status, 200u16);
    assert_eq!(body_text_(&protected), "subject=alice;scopes=read");
    let items = send_(&connection, Method::Call, "/items", &[]).await;
    assert_eq!(items.status, 401u16);
    let admin = send_(&connection, Method::Call, "/admin", &[]).await;
    assert_eq!(admin.status, 401u16);

    let wrong_host = ClientOptions {
        header_rules: vec![HeaderRule {
            host: Some("example.invalid".to_string()),
            path_prefix: Some("/protected".to_string()),
            headers: vec![auth_header("Authorization: token-read")],
        }],
        ..ClientOptions::default()
    };
    let wrong = connect_target_with(&host.target_, &wrong_host)
        .await
        .expect("客户端连接应成功");
    let wrong_protected = send_(&wrong, Method::Call, "/protected", &[]).await;
    assert_eq!(wrong_protected.status, 401u16);

    host.shutdown_().await;
}

/// 测试组默认元数据对子 router 内端点的认证保护。
/// Test group default metadata protecting an endpoint in a child router.
///
/// - 验证能力：`RadixRouter::with_group_metadata(RequireAuth)` 在绑定时继承到端点，
///   父 router 的认证中间件能读到该元数据；子 router 只负责匹配，父管线仍然生效。
/// - 手段：用 `mptp_cli` 对子 router 下的 `/secure/profile` 分别匿名请求与带
///   `Authorization: token-read` 请求。
/// - 判断：匿名得到 401 + `MissingToken` 挑战且处理器命中数不变；合法 token 得到 200、
///   响应体 `secure=alice`，命中计数为 1。
#[compio::test]
async fn group_default_metadata_protects_child_router_endpoint_() {
    let host = start_host_().await;
    let connection = connect_target(&host.target_)
        .await
        .expect("客户端连接应成功");

    let anonymous = send_(&connection, Method::Call, "/secure/profile", &[]).await;
    assert_eq!(anonymous.status, 401u16);
    assert_eq!(
        decode_challenge_(&anonymous).error(),
        AuthChallengeError::MissingToken
    );
    settle_().await;
    assert_eq!(
        host.shared_.secure_profile_hits_.load(Ordering::SeqCst),
        0usize
    );

    let allowed = send_(
        &connection,
        Method::Call,
        "/secure/profile",
        &["Authorization: token-read"],
    )
    .await;
    assert_eq!(allowed.status, 200u16);
    assert_eq!(body_text_(&allowed), "secure=alice");
    settle_().await;
    assert_eq!(
        host.shared_.secure_profile_hits_.load(Ordering::SeqCst),
        1usize
    );

    host.shutdown_().await;
}

/// 测试处理错误经框架兜底成 500、不泄漏细节，并记录中间件观察受限。
/// Test framework fallback 500 without leaks and the middleware observation limit.
///
/// - 验证能力：中间件能看到 `next` 的 `Err` 并计数，但受 `'x` 借用限制不能改写回复；
///   未写回复的错误由框架 `settle_reply_` 兜底为 500，错误细节经错误钩子上报而不写到
///   线上。
/// - 手段：用 `mptp_cli` 发 `Call /boom`，处理器返回带 `secret-detail` 的错误而不写
///   回复。
/// - 判断：客户端得到 500 且体为空（不含 `secret-detail`）；错误观察计数、处理器命中与
///   框架错误钩子计数各为 1；事件日志含 `handler:boom`、`boundary:error` 与带
///   `err` 标记的后置日志，说明错误确实经过中间件观察后上抛给框架。
#[compio::test]
async fn framework_fallback_500_without_leaking_detail_() {
    let host = start_host_().await;
    let connection = connect_target(&host.target_)
        .await
        .expect("客户端连接应成功");

    let response = send_(&connection, Method::Call, "/boom", &[]).await;
    assert_eq!(response.status, 500u16);
    let text = body_text_(&response);
    assert!(
        text.is_empty(),
        "当前框架兜底 500 无自定义错误体，实际：{text}"
    );
    assert!(!text.contains("secret-detail"));
    settle_().await;

    assert_eq!(host.shared_.boom_hits_.load(Ordering::SeqCst), 1usize);
    assert_eq!(host.shared_.boundary_errors_.load(Ordering::SeqCst), 1usize);
    assert_eq!(host.shared_.error_hook_hits_.load(Ordering::SeqCst), 1usize);
    {
        let events = host
            .shared_
            .events_
            .lock()
            .expect("事件日志锁不应中毒")
            .clone();
        let handler_index = events
            .iter()
            .position(|event| event == "handler:boom")
            .expect("应出现处理器事件");
        let boundary_index = events
            .iter()
            .position(|event| event == "boundary:error")
            .expect("应出现中间件观察到的错误事件");
        let post_index = events
            .iter()
            .position(|event| event == "log:post:Call /boom err")
            .expect("后置日志应带错误标记");
        assert!(
            handler_index < boundary_index && boundary_index < post_index,
            "异常边界事件顺序不对：{events:?}"
        );
        assert!(
            !events.iter().any(|event| event == "boundary:500"),
            "中间件不应自行写 500：{events:?}"
        );
    }

    host.shutdown_().await;
}

/// 测试回复已写出后再返回错误时不被框架重写，且错误经钩子上报。
/// Test that an error after the response started is not rewritten and reaches the hook.
///
/// - 验证能力：中间件观察到 `Err` 后原样上抛；`settle_reply_` 对已写回复不重写状态，
///   但通过 `with_error_hook` 上报错误（等价于 `HasStarted` 守卫）。
/// - 手段：用 `mptp_cli` 发 `Call /boom-after-reply`，处理器先写 200 + `partial`，
///   再返回错误。
/// - 判断：客户端只看到一次 200 + `partial`；错误观察计数为 1、错误钩子计数为 1；
///   后置日志带错误标记。
#[compio::test]
async fn error_after_reply_started_is_not_rewritten_and_reaches_hook_() {
    let host = start_host_().await;
    let connection = connect_target(&host.target_)
        .await
        .expect("客户端连接应成功");

    let response = send_(&connection, Method::Call, "/boom-after-reply", &[]).await;
    assert_eq!(response.status, 200u16);
    assert_eq!(body_text_(&response), "partial");
    settle_().await;

    assert_eq!(host.shared_.boundary_errors_.load(Ordering::SeqCst), 1usize);
    assert_eq!(host.shared_.error_hook_hits_.load(Ordering::SeqCst), 1usize);
    {
        let events = host
            .shared_
            .events_
            .lock()
            .expect("事件日志锁不应中毒")
            .clone();
        assert!(
            events
                .iter()
                .any(|event| event == "log:post:Call /boom-after-reply err"),
            "后置日志应带错误标记：{events:?}"
        );
    }

    host.shutdown_().await;
}

/// 测试 405、根兜底绕过管线，以及显式 Head 端点能经过管线。
/// Test that 405 and root fallback bypass the pipeline while an explicit Head route uses it.
///
/// - 验证能力：当前 `serve_handler_` 对 `MethodNotAllowed` 与 `Root` 直接回复而不经过
///   `Pipeline`（这是 ASP.NET Core 中间件可见性与默认 Head 自省所需的基础缺口）；
///   显式 `Head` 端点仍会经过中间件，`mptp_cli` 能读取无体回复与 `Allow` 头。
/// - 手段：用 `mptp_cli` 发送 `Call /only-post`（应 405）、`Call /nope`（应 404）、
///   `Head /ping`（应 200 无体）。
/// - 判断：405 回复带 `0x009E`（临时 `Allow`）头含 `Post`，404 走根兜底且 `root` 计数
///   增加；这两种请求都不改变管线请求计数与事件日志；`Head /ping` 为 200、带
///   `x-pong=1` 且无体，并且管线请求计数与 `x-request-log` 头增加。
#[compio::test]
async fn method_not_allowed_and_root_bypass_pipeline_while_head_route_uses_it_() {
    let host = start_host_().await;
    let connection = connect_target(&host.target_)
        .await
        .expect("客户端连接应成功");

    let method_not_allowed = send_(&connection, Method::Call, "/only-post", &[]).await;
    assert_eq!(method_not_allowed.status, 405u16);
    let allow = header_text_(&method_not_allowed, "0x009E").expect("405 应带临时 Allow 头");
    assert!(
        allow.eq_ignore_ascii_case("POST") || allow.contains("POST"),
        "Allow 应表示 Post，实际：{allow}"
    );
    settle_().await;
    assert_eq!(host.shared_.requests_.load(Ordering::SeqCst), 0usize);
    assert!(
        host.shared_.events_.lock().expect("锁").is_empty(),
        "405 不应经过管线"
    );

    let root = send_(&connection, Method::Call, "/nope", &[]).await;
    assert_eq!(root.status, 404u16);
    settle_().await;
    assert_eq!(host.shared_.root_hits_.load(Ordering::SeqCst), 1usize);
    assert_eq!(host.shared_.requests_.load(Ordering::SeqCst), 0usize);
    assert!(
        host.shared_.events_.lock().expect("锁").is_empty(),
        "根兜底不应经过管线"
    );

    let ping = send_(&connection, Method::Head, "/ping", &[]).await;
    assert_eq!(ping.status, 200u16);
    assert_eq!(header_text_(&ping, "x-pong"), Some("1"));
    assert_eq!(
        header_text_(&ping, "x-request-log"),
        Some("1"),
        "显式 Head 端点应经过中间件"
    );
    let ping_body = ping.body.to_bytes().expect("Head 回复体摘要应可还原");
    assert!(ping_body.is_empty(), "Head 回复不应有体");
    settle_().await;
    assert_eq!(host.shared_.requests_.load(Ordering::SeqCst), 1usize);

    host.shutdown_().await;
}
