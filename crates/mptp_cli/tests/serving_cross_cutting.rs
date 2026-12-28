//! 用 `mptp_cli` 验证 `mptp_serving` 的横切面处理能力（全部为「已具备能力」的正向实证）。
//!
//! 对照 `external/aspnetcore-chat` 中展示的横切处理，本文件在真实 compio TCP 连接上
//! 装配框架自带的中间件与端点，再由 `mptp_cli` 的目标连接 / 请求 API 驱动：
//!
//! - 请求 ID / 请求日志：`RequestIdMiddleware` 生成并挂起 `x-request-id`；`RequestLogMiddleware`
//!   在 `next` 返回后读取最终有效状态、失败标记、耗时与请求 ID（`next` 只短借 `ctx`）；
//!   同时验证 `AppServices` 应用级共享指标跨连接可见；
//! - 错误边界：`ErrorBoundaryMiddleware` + 自定义 `TrErrorResponder` 在未开始回复时写出
//!   定制 500 体 / `Content-Type` 并保留错误上报；关闭该中间件时由框架 `settle_reply_`
//!   兜底无体 500；错误细节只经 `with_error_hook` 上报，不写到线上；已开始回复时中间件
//!   不改写、responder 不被调用；
//! - 动作追踪：`ActionName` 端点元数据 + `ActionTraceMiddleware` 的前后置事件与
//!   `x-action` 响应头；认证短路时不产生动作事件；
//! - 认证 / 授权 / 挑战 / 身份注入（Cookie 与 Authorization）：`RequireAuth` 元数据 +
//!   `AuthMiddleware` + `RequestState` + `TrFromRequestParts`；以及 401/403 短路上的
//!   pending `Set-Cookie` 合并、自动登录重试预算与 `LoginOptions.location` 覆盖；
//! - 路由与 `Head`：405 与根兜底使用空元数据合成端点统一经过 `Pipeline`，通过
//!   `ctx.route_kind()` / `route_allowed_methods()` / `route_candidates()` 观察路由视图；
//!   `HeadIntrospectionMiddleware` 对无显式 `Head` 的路径按调用者做端点级授权过滤并返回
//!   `200` + 临时头 `0x009F`（`Available_Methods`）；显式 `Head` 端点优先、Root 不介入；
//! - 3xx 与 `RedirectPolicy`：服务端返回 `301/302/303 + Location`；`mptp_cli` 默认不跟随，
//!   `follow_redirects` 时 301/302 保持可重放的方法与体、303 改无体 `View`；非法/缺失
//!   `Location` 不跟随、循环停在 3xx、超过跳数上限返回错误、3xx 上的 `Set-Cookie` 在
//!   跟随前生效并按新 path 重匹配；
//! - 组默认元数据（[`RadixRouter::with_group_metadata`]）继承与端点自身元数据覆盖。
//!
//! 本文件不覆盖：资源级授权、应用宿主 / HostedService（框架暂无该抽象）；`mptp_cli`
//! 仍不支持 MPTP suffix 流，流相关的横切验证不在本文件范围内；客户端 `ErrorPolicy` /
//! 自定义中间件注入属于 `mptp_client` / `policy_e2e` 的验证范围（CLI 公共 API 不提供
//! 插件注入入口）。
//!
//! # Cross-cutting verification through `mptp_cli`
//!
//! The tests assemble an in-process compio server using `mptp_serving`'s own middlewares
//! (`RequestIdMiddleware`, `RequestLogMiddleware`, `ErrorBoundaryMiddleware`,
//! `AuthMiddleware`, `HeadIntrospectionMiddleware`, `ActionTraceMiddleware` with
//! `ActionName`) plus redirect / auth / cookie endpoints, and drive it through
//! `mptp_cli`'s connection/request API over a real TCP connection. Each test documents the
//! capability it verifies, the means used, and the exact verdict. All assertions are
//! positive capabilities; the only test-local middleware records route views and adds a
//! pending cookie so that 405/root pipeline coverage and short-circuit cookie merging can
//! be observed through the CLI.

#![cfg(feature = "e2e")]
#![feature(allocator_ext)]
// 测试 handler / 中间件保留作者 trait 的显式 `impl Future` 返回形状。
#![allow(clippy::manual_async_fn)]

use core::future::Future;
use std::{
    alloc::Global,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use buffex_compio_adapt::{BuffRead, BuffWrite, DefaultAllocConfig};
use compio::net::{TcpListener, TcpStream};
use mptp_cli::{
    cli::Method,
    connection::{
        ClientOptions, Connection, LoginOptions, connect_target, connect_target_with,
    },
    error::CliError,
    protocol::{HeaderReport, RequestHeader, RequestSpec, ResponseReport},
    target::TargetSpec,
};
use mptp_client::HeaderRule;
use mptp_serving::{
    ActionName, ActionTraceEvent, ActionTraceMiddleware, App, AppServices, AuthCredentialSource,
    AuthCredentials, AuthDecision, AuthIdentity, AuthMiddleware, DefaultBump, Endpoint,
    ErrorBoundaryMiddleware, ErrorResponse, HeadIntrospectionMiddleware, MethodSet,
    MiddlewareFuture, MptpContext, RadixRouter, RequestId, RequestIdMiddleware,
    RequestLogMiddleware, RequestLogRecord, RequireAuth, RouteResultKind, TrAuthVerifier,
    TrEndpointHandler, TrEndpointHandlerBumpExt, TrErrorResponder, TrFromRequestParts,
    TrMiddleware, TrMiddlewareNext, bump_future_,
    x_deps::{
        abs_mptp::{
            auth::AuthChallengeError,
            cookies::Expiration,
            spec::{Status, StdHeaderKey, TrHeaders},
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

/// 服务端跨连接共享的观测状态：事件顺序、计数与最近状态。
#[derive(Default)]
struct SharedState_ {
    /// 中间件/处理器按发生顺序写入的事件日志。
    events_: Mutex<Vec<String>>,
    /// 进入管线的请求数（由 `RequestLogMiddleware` 的完成回调递增）。
    requests_: AtomicUsize,
    /// `/protected` 处理器命中数（用于验证短路不进入处理器）。
    protected_hits_: AtomicUsize,
    /// `/admin` 处理器命中数。
    admin_hits_: AtomicUsize,
    /// `/items` 处理器命中数。
    items_hits_: AtomicUsize,
    /// `/public` 处理器命中数（用于验证 Head 自省不进入处理器）。
    public_hits_: AtomicUsize,
    /// 动作跟踪中间件报告 `Start` 事件的次数。
    action_hits_: AtomicUsize,
    /// `/boom` 处理器命中数。
    boom_hits_: AtomicUsize,
    /// 错误边界 responder 被调用的次数（对应写出的定制错误回复）。
    boundary_events_: AtomicUsize,
    /// 框架错误钩子收到的错误数。
    error_hook_hits_: AtomicUsize,
    /// 认证验证器被调用次数。
    auth_checks_: AtomicUsize,
    /// 认证验证器从 Cookie 来源取到凭据的次数。
    cookie_sources_: AtomicUsize,
    /// 认证验证器判定为 Invalid 的次数。
    auth_invalid_: AtomicUsize,
    /// 根兜底处理器命中数（验证 Root 经管线后确实执行根处理器）。
    root_hits_: AtomicUsize,
    /// `/secure/profile` 处理器命中数（组默认元数据）。
    secure_profile_hits_: AtomicUsize,
    /// `/secure/admin` 处理器命中数（端点自身元数据覆盖组默认）。
    secure_admin_hits_: AtomicUsize,
    /// `/login` 与 `/login-scoped` 处理器命中数。
    login_hits_: AtomicUsize,
    /// `/login-invalid` 处理器命中数（签发被验证器判为 Invalid 的 token）。
    login_invalid_hits_: AtomicUsize,
    /// `/redirect/target` 处理器命中数。
    redirect_target_hits_: AtomicUsize,
    /// `/redirect/cookie-target` 处理器命中数。
    redirect_cookie_target_hits_: AtomicUsize,
    /// 下一个请求 ID 的生成计数（`RequestIdMiddleware` 跨连接共享）。
    next_request_id_: AtomicU64,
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

/// 读取当前请求的 `RequestId` 文本；未由 `RequestIdMiddleware` 写入时返回 `none`。
///
/// Read the current request's `RequestId` as text, or `none` when absent.
fn ctx_request_id_text_(ctx: &MptpContext<'_, SrvCfg>) -> String {
    ctx.request_state()
        .get::<RequestId>()
        .copied()
        .map(|request_id| request_id.value().to_string())
        .unwrap_or_else(|| "none".to_string())
}

/// 把 `ServeError` 还原成测试断言用的错误细节文本。
///
/// Map a `ServeError` to the detail text used by test assertions.
fn serve_error_detail_(error: &ServeError) -> String {
    match error {
        ServeError::Target { detail } => detail.clone(),
        other => other.to_string(),
    }
}

/// 十六进制编码（用于断言 cookie 文件里的 host/path 字段）。
///
/// Hex-encode bytes for asserting the host/path fields of the cookie file.
fn hex_encode_(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// 把一段短文本编码成 MessagePack 字符串（长度 < 32），供重定向目标解码验证。
///
/// Encode a short text as a MessagePack string (length < 32) for redirect target
/// decoding.
fn msgpack_string_(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    assert!(bytes.len() < 32usize, "测试只编码短字符串");
    let mut out = vec![0xA0u8 | bytes.len() as u8];
    out.extend_from_slice(bytes);
    out
}

/// 向 pending headers 追加一条 AuthToken cookie 的 `Set-Cookie`（供登录/短路/重定向端点
/// 复用）。
///
/// Append an `AuthToken` cookie `Set-Cookie` to the pending response headers.
fn attach_auth_token_cookie_(
    ctx: &mut MptpContext<'_, SrvCfg>,
    token_bytes: &[u8],
    path: &str,
) -> Result<(), ServeError> {
    let alloc = ctx.session().allocator();
    let token =
        AuthToken::from_bytes(token_bytes, alloc.clone()).map_err(|error| ServeError::Target {
            detail: error.to_string(),
        })?;
    let header = mptp_serving::issue_auth_token_cookie_header(
        &token,
        Some(path),
        Expiration::Session,
        alloc,
    )
    .map_err(|error| ServeError::Target {
        detail: error.to_string(),
    })?;
    ctx.pending_headers_mut()
        .add(StdHeaderKey::Set_Cookie, header);
    Result::Ok(())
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

/// 测试辅助路由视图中间件：仅对非 `Matched` 的路由结果记录路由视图事件。
///
/// 验证能力：405 与根兜底经管线时，中间件可以读取 `ctx.route_kind()`、
/// `ctx.route_allowed_methods()` 与 `ctx.route_candidates()`（候选端点数）。
/// 手段：在最外层观测中间件之内、端点之前执行；`Matched` 不记录，避免污染其他断言；
/// `MethodNotAllowed` 记录 `route:MethodNotAllowed:allowed=<Allow 文本>:candidates=<n>`，
/// `Root` 记录 `route:Root`。
/// 判定：`Call /only-post` 的事件为 `route:MethodNotAllowed:allowed=POST:candidates=1`；
/// `Call /nope` 的事件为 `route:Root`。
struct RouteViewMiddleware_;

impl TrMiddleware<SrvCfg> for RouteViewMiddleware_ {
    fn call<'x, 'f>(
        &'x self,
        _endpoint: &'x Endpoint<SrvCfg>,
        ctx: &'x mut MptpContext<'f, SrvCfg>,
        next: &'x mut dyn TrMiddlewareNext<'f, SrvCfg>,
    ) -> MiddlewareFuture<'x>
    where
        'f: 'x,
    {
        let bump = ctx.bump_clone();
        bump_future_(bump, async move {
            let event = match ctx.route_kind() {
                RouteResultKind::Matched => None,
                RouteResultKind::MethodNotAllowed => {
                    let allowed = ctx.route_allowed_methods().to_allow_value();
                    let candidates = ctx
                        .route_candidates()
                        .map(|candidates| candidates.len())
                        .unwrap_or(0usize);
                    Some(format!(
                        "route:MethodNotAllowed:allowed={allowed}:candidates={candidates}"
                    ))
                }
                RouteResultKind::Root => Some("route:Root".to_string()),
            };
            if let Some(event) = event {
                let shared = shared_(ctx);
                push_event_(&shared, event);
            }
            next.next(&mut *ctx).await
        })
    }
}

/// 自定义错误边界 responder：写出 `500` + 静态 JSON 体 + `Content-Type: application/json`。
///
/// 验证能力：`ErrorBoundaryMiddleware` 只向 responder 询问未开始回复的错误；responder 能
/// 拿到具体错误细节但决定不把细节写到线上。
/// 手段：记录 `boundary:respond:<detail>` 事件并递增 `boundary_events_`，返回静态 JSON
/// 错误回复。
/// 判定：错误边界开启时 `/boom` 得到 500 + `{"error":"internal_error"}` +
/// `Content-Type: application/json`，且 body 不含 `secret-detail`；已开始回复时事件与
/// 计数都不增加。
struct TestErrorResponder_ {
    /// 共享观测状态。
    shared_: Shared_,
}

impl TrErrorResponder for TestErrorResponder_ {
    fn respond(&self, error: &ServeError) -> Option<ErrorResponse> {
        self.shared_
            .boundary_events_
            .fetch_add(1usize, Ordering::SeqCst);
        push_event_(
            &self.shared_,
            format!("boundary:respond:{}", serve_error_detail_(error)),
        );
        Option::Some(
            ErrorResponse::new(Status::InternalServerError)
                .with_body(br#"{"error":"internal_error"}"#)
                .with_content_type("application/json"),
        )
    }
}

/// 测试辅助中间件：在认证中间件之前给 `/protected` 挂起一条 `AuthToken` cookie 的
/// `Set-Cookie`，用于验证 401/403 短路响应也会合并 pending `Set-Cookie`。
///
/// 验证能力：pending headers 在认证短路写出的 401/403 回复上被合并；客户端收到 401 上的
/// `Set-Cookie` 后会在后续请求自动附加 cookie。
/// 手段：仅当请求路径为 `/protected` 时追加 `Set-Cookie: AuthToken=cookie-read; Path=/`，
/// 然后放行到内层；仅在开启主机选项时装配。
/// 判定：匿名 `Call /protected` 得 401 且响应含 `Set-Cookie`；随后不带 Authorization 的
/// `Call /protected` 得 200；带 `Authorization: token-noscope` 的 403 响应也含
/// `Set-Cookie`。
struct ShortCircuitCookieMiddleware_;

impl TrMiddleware<SrvCfg> for ShortCircuitCookieMiddleware_ {
    fn call<'x, 'f>(
        &'x self,
        _endpoint: &'x Endpoint<SrvCfg>,
        ctx: &'x mut MptpContext<'f, SrvCfg>,
        next: &'x mut dyn TrMiddlewareNext<'f, SrvCfg>,
    ) -> MiddlewareFuture<'x>
    where
        'f: 'x,
    {
        let bump = ctx.bump_clone();
        bump_future_(bump, async move {
            if ctx.location() == "/protected" {
                attach_auth_token_cookie_(ctx, b"cookie-read", "/")?;
            }
            next.next(&mut *ctx).await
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
        async move {
            let shared = shared_(ctx);
            shared.public_hits_.fetch_add(1usize, Ordering::SeqCst);
            respond_text_(ctx, Status::Ok, "public").await
        }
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
            push_event_(
                &shared,
                format!("handler:protected rid={}", ctx_request_id_text_(ctx)),
            );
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
                shared.boundary_events_.load(Ordering::SeqCst),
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
            attach_auth_token_cookie_(ctx, b"cookie-read", "/")?;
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
            attach_auth_token_cookie_(ctx, b"cookie-read", "/protected")?;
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

/// 组内 `/secure/admin`：端点自身 `RequireAuth(admin)` 覆盖子 router 的组默认 `read`。
struct GroupAdminHandler_;

impl TrEndpointHandler<SrvCfg> for GroupAdminHandler_ {
    fn handle<'f, 'x>(
        &'x self,
        ctx: &'x mut MptpContext<'f, SrvCfg>,
    ) -> impl Future<Output = Result<(), ServeError>> + 'x
    where
        'f: 'x,
    {
        async move {
            let shared = shared_(ctx);
            shared.secure_admin_hits_.fetch_add(1usize, Ordering::SeqCst);
            let identity =
                AuthIdentity::from_request_parts(ctx).map_err(|error| ServeError::Target {
                    detail: error.message().to_string(),
                })?;
            let body = format!(
                "secure-admin={}",
                String::from_utf8_lossy(identity.subject())
            );
            respond_text_(ctx, Status::Ok, &body).await
        }
    }
}

/// `/login-invalid`：签发验证器判为 `Invalid` 的 AuthToken cookie，用于验证自动登录的
/// 重试预算与 `LoginOptions.location` 覆盖。
struct LoginInvalidHandler_;

impl TrEndpointHandler<SrvCfg> for LoginInvalidHandler_ {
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
                .login_invalid_hits_
                .fetch_add(1usize, Ordering::SeqCst);
            attach_auth_token_cookie_(ctx, b"wrong-token", "/")?;
            respond_text_(ctx, Status::Ok, "login-invalid-ok").await
        }
    }
}

/// 返回固定状态与可选 `Location` 的无体重定向 handler；`location_` 为 `None` 时故意不写
/// `Location`（用于验证客户端不跟随缺失 `Location` 的 3xx）。
struct RedirectResponseHandler_ {
    /// 回复状态。
    status_: Status,
    /// 回复 `Location` 文本；`None` 表示不写该头。
    location_: Option<&'static str>,
}

impl TrEndpointHandler<SrvCfg> for RedirectResponseHandler_ {
    fn handle<'f, 'x>(
        &'x self,
        ctx: &'x mut MptpContext<'f, SrvCfg>,
    ) -> impl Future<Output = Result<(), ServeError>> + 'x
    where
        'f: 'x,
    {
        let status_ = self.status_;
        let location_ = self.location_;
        async move {
            let mut response = ctx.response(status_);
            if let Some(location) = location_ {
                response.header_text(StdHeaderKey::Location, location);
            }
            response.no_body_async().await?;
            Result::Ok(())
        }
    }
}

/// 重定向目标 handler：按请求体是否存在解码 MessagePack 字符串，并回报观察到的
/// 方法与体文本（`method=<Method Debug>;body=<string|none>`）。
struct RedirectTargetHandler_;

impl TrEndpointHandler<SrvCfg> for RedirectTargetHandler_ {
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
                .redirect_target_hits_
                .fetch_add(1usize, Ordering::SeqCst);
            let has_body = ctx
                .headers()
                .try_get_std_header(StdHeaderKey::Body_Size)
                .is_some()
                || ctx
                    .headers()
                    .try_get_std_header(StdHeaderKey::Body_Transfer)
                    .is_some();
            let body_text = if has_body {
                let text: String =
                    rpc_core_v1::serving::decode_body_async(ctx.session_mut(), Global).await?;
                text
            } else {
                "none".to_string()
            };
            let method = format!("{:?}", ctx.method());
            let body = format!("method={method};body={body_text}");
            respond_text_(ctx, Status::Ok, &body).await
        }
    }
}

/// `/redirect/cookie`：在 3xx 响应上追加 `AuthToken` cookie 并重定向到 cookie 作用域端点。
struct CookieRedirectHandler_;

impl TrEndpointHandler<SrvCfg> for CookieRedirectHandler_ {
    fn handle<'f, 'x>(
        &'x self,
        ctx: &'x mut MptpContext<'f, SrvCfg>,
    ) -> impl Future<Output = Result<(), ServeError>> + 'x
    where
        'f: 'x,
    {
        async move {
            attach_auth_token_cookie_(ctx, b"cookie-read", "/redirect/cookie-target")?;
            let mut response = ctx.response(Status::Found);
            response.header_text(StdHeaderKey::Location, "/redirect/cookie-target");
            response.no_body_async().await?;
            Result::Ok(())
        }
    }
}

/// `/redirect/cookie-target`：要求 `read` scope，返回从请求作用域提取的身份。
struct CookieTargetHandler_;

impl TrEndpointHandler<SrvCfg> for CookieTargetHandler_ {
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
                .redirect_cookie_target_hits_
                .fetch_add(1usize, Ordering::SeqCst);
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

/// `/redirect/chain/{n}`：302 重定向到 `/redirect/chain/{n+1}`，用于验证客户端跳数上限。
struct ChainRedirectHandler_;

impl TrEndpointHandler<SrvCfg> for ChainRedirectHandler_ {
    fn handle<'f, 'x>(
        &'x self,
        ctx: &'x mut MptpContext<'f, SrvCfg>,
    ) -> impl Future<Output = Result<(), ServeError>> + 'x
    where
        'f: 'x,
    {
        async move {
            let next_index = ctx
                .route()
                .get("n")
                .and_then(|text| text.parse::<u32>().ok())
                .unwrap_or(0u32)
                .wrapping_add(1u32);
            let location = format!("/redirect/chain/{next_index}");
            let mut response = ctx.response(Status::Found);
            response.header_text(StdHeaderKey::Location, location.as_str());
            response.no_body_async().await?;
            Result::Ok(())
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

/// 测试宿主装配选项：控制可选中间件与测试辅助行为。
#[derive(Clone, Copy, Debug)]
struct HostOptions_ {
    /// 是否装配 `ErrorBoundaryMiddleware`（默认开启）。
    error_boundary_: bool,
    /// 是否装配 `HeadIntrospectionMiddleware`（默认开启）。
    head_introspection_: bool,
    /// 是否装配给 `/protected` 挂 pending `Set-Cookie` 的测试辅助中间件（默认关闭）。
    short_circuit_cookie_: bool,
}

impl Default for HostOptions_ {
    fn default() -> Self {
        HostOptions_ {
            error_boundary_: true,
            head_introspection_: true,
            short_circuit_cookie_: false,
        }
    }
}

/// 装配一个连接的路由。
///
/// 中间件顺序：`RequestIdMiddleware` → `RequestLogMiddleware` →（可选）
/// `ErrorBoundaryMiddleware` →（可选）`ShortCircuitCookieMiddleware_` → `AuthMiddleware` →
///（可选）`HeadIntrospectionMiddleware` → `RouteViewMiddleware_` → `ActionTraceMiddleware`
/// （`x-action`）→ 端点。
///
/// 验证能力：框架中间件顺序与洋葱后置、`RequestIdMiddleware` 生成并挂起 `x-request-id`、
/// `RequestLogMiddleware` 读取最终状态/失败/请求 ID、`ErrorBoundaryMiddleware` 定制 500、
/// `HeadIntrospectionMiddleware` 调用者感知方法集合、`ActionTraceMiddleware` 动作事件与
/// 响应头、`AuthMiddleware` 认证短路、组默认元数据与端点自身元数据覆盖、错误钩子。
/// 手段：按 ASP.NET Core 的 `UseMiddleware` 语义把对应角色映射到 `TrMiddleware` 顺序；
/// 错误钩子记录具体错误细节事件。
/// 判定：各测试分别断言事件顺序、401/403/405/404 管线可见性、响应头、定制或兜底 500、动作
/// 事件、Head 自省与组/端点元数据行为。
fn build_router_(
    shared: &Shared_,
    app_services: &AppServicesArc_,
    options: HostOptions_,
) -> SrvRouter {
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

    let id_shared = Arc::clone(shared);
    let log_shared = Arc::clone(shared);
    let clock_start = Instant::now();
    let mut router = RadixRouter::<SrvCfg>::new_in(root, connection_services, bump.clone())
        .use_middleware(RequestIdMiddleware::new(move || {
            id_shared.next_request_id_.fetch_add(1u64, Ordering::SeqCst) + 1u64
        }))
        .use_middleware(RequestLogMiddleware::new(
            move || clock_start.elapsed(),
            move |record: &RequestLogRecord<'_>| {
                let method = format!("{:?}", record.method());
                let status = record
                    .status()
                    .map(|status| status.inner().to_string())
                    .unwrap_or_else(|| "none".to_string());
                let request_id = record
                    .request_id()
                    .map(|request_id| request_id.value().to_string())
                    .unwrap_or_else(|| "none".to_string());
                log_shared.requests_.fetch_add(1usize, Ordering::SeqCst);
                push_event_(
                    &log_shared,
                    format!(
                        "log:post:{method} {} status={status} failed={} rid={request_id}",
                        record.location(),
                        record.failed(),
                    ),
                );
            },
        ));
    if options.error_boundary_ {
        router = router.use_middleware(ErrorBoundaryMiddleware::new(TestErrorResponder_ {
            shared_: Arc::clone(shared),
        }));
    }
    if options.short_circuit_cookie_ {
        router = router.use_middleware(ShortCircuitCookieMiddleware_);
    }
    router = router.use_middleware(AuthMiddleware::new(TestVerifier_ {
        shared_: Arc::clone(shared),
    }));
    if options.head_introspection_ {
        router = router.use_middleware(HeadIntrospectionMiddleware::new(TestVerifier_ {
            shared_: Arc::clone(shared),
        }));
    }
    let action_shared = Arc::clone(shared);
    router = router
        .use_middleware(RouteViewMiddleware_)
        .use_middleware(
            ActionTraceMiddleware::new(move |event: &ActionTraceEvent<'_>| match event {
                ActionTraceEvent::Start { action, .. } => {
                    action_shared
                        .action_hits_
                        .fetch_add(1usize, Ordering::SeqCst);
                    push_event_(&action_shared, format!("action:start:{action}"));
                }
                ActionTraceEvent::Finish {
                    action,
                    status,
                    failed,
                    ..
                } => {
                    let status = status
                        .map(|status| status.inner().to_string())
                        .unwrap_or_else(|| "none".to_string());
                    push_event_(
                        &action_shared,
                        format!("action:finish:{action} status={status} failed={failed}"),
                    );
                }
            })
            .with_header_name("x-action"),
        );
    let hook_shared = Arc::clone(shared);
    router = router.with_error_hook(move |error: &ServeError| {
        hook_shared
            .error_hook_hits_
            .fetch_add(1usize, Ordering::SeqCst);
        push_event_(
            &hook_shared,
            format!("error_hook:{}", serve_error_detail_(error)),
        );
    });

    // 子 router 演示组默认元数据：`/secure/profile` 自身不带 RequireAuth，继承组元数据；
    // `/secure/admin` 端点自身声明 RequireAuth(admin)，覆盖组默认的 read。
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
        .expect("绑定 secure/profile")
        .bind_endpoint(
            Endpoint::new(
                "admin",
                MethodSet::CALL,
                Arc::new_in(GroupAdminHandler_, bump.clone()),
            )
            .with_metadata(RequireAuth::new(&["admin"])),
        )
        .expect("绑定 secure/admin");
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
        .bind_endpoint(Endpoint::new(
            "login-invalid",
            MethodSet::POST,
            Arc::new_in(LoginInvalidHandler_, bump.clone()),
        ))
        .expect("绑定 login-invalid")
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
            .with_metadata(ActionName::new("items.list")),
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
        .bind_endpoint(Endpoint::new(
            "redirect/301",
            MethodSet::VIEW,
            Arc::new_in(
                RedirectResponseHandler_ {
                    status_: Status::MovedPermanently,
                    location_: Some("/redirect/target"),
                },
                bump.clone(),
            ),
        ))
        .expect("绑定 redirect/301")
        .bind_endpoint(Endpoint::new(
            "redirect/302",
            MethodSet::VIEW,
            Arc::new_in(
                RedirectResponseHandler_ {
                    status_: Status::Found,
                    location_: Some("/redirect/target"),
                },
                bump.clone(),
            ),
        ))
        .expect("绑定 redirect/302")
        .bind_endpoint(Endpoint::new(
            "redirect/303",
            MethodSet::POST,
            Arc::new_in(
                RedirectResponseHandler_ {
                    status_: Status::SeeOther,
                    location_: Some("/redirect/target"),
                },
                bump.clone(),
            ),
        ))
        .expect("绑定 redirect/303")
        .bind_endpoint(Endpoint::new(
            "redirect/target",
            MethodSet::VIEW,
            Arc::new_in(RedirectTargetHandler_, bump.clone()),
        ))
        .expect("绑定 redirect/target")
        .bind_endpoint(Endpoint::new(
            "redirect/cookie",
            MethodSet::VIEW,
            Arc::new_in(CookieRedirectHandler_, bump.clone()),
        ))
        .expect("绑定 redirect/cookie")
        .bind_endpoint(
            Endpoint::new(
                "redirect/cookie-target",
                MethodSet::VIEW.union(MethodSet::CALL),
                Arc::new_in(CookieTargetHandler_, bump.clone()),
            )
            .with_metadata(require_read()),
        )
        .expect("绑定 redirect/cookie-target")
        .bind_endpoint(Endpoint::new(
            "redirect/invalid",
            MethodSet::VIEW,
            Arc::new_in(
                RedirectResponseHandler_ {
                    status_: Status::SeeOther,
                    location_: Some("http://evil/x"),
                },
                bump.clone(),
            ),
        ))
        .expect("绑定 redirect/invalid")
        .bind_endpoint(Endpoint::new(
            "redirect/missing",
            MethodSet::VIEW,
            Arc::new_in(
                RedirectResponseHandler_ {
                    status_: Status::Found,
                    location_: None,
                },
                bump.clone(),
            ),
        ))
        .expect("绑定 redirect/missing")
        .bind_endpoint(Endpoint::new(
            "redirect/loop",
            MethodSet::VIEW,
            Arc::new_in(
                RedirectResponseHandler_ {
                    status_: Status::Found,
                    location_: Some("/redirect/loop"),
                },
                bump.clone(),
            ),
        ))
        .expect("绑定 redirect/loop")
        .bind_endpoint(Endpoint::new(
            "redirect/chain/{n}",
            MethodSet::VIEW,
            Arc::new_in(ChainRedirectHandler_, bump.clone()),
        ))
        .expect("绑定 redirect/chain/{n}")
}

/// 在一条已接受的 TCP 流上完成 smux 握手并持续服务。
async fn serve_connection_(
    stream: TcpStream,
    shared: Shared_,
    app_services: AppServicesArc_,
    options: HostOptions_,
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
    let servlet =
        MptpServlet::<SrvCfg, SrvRouter>::new(build_router_(&shared, &app_services, options));
    servlet
        .serve_listener_async(&mut binding, 16usize)
        .await
        .map_err(|error| error.to_string())
}

/// 监听本地端口并为每条接受连接启动服务任务。
async fn serve_listener_(
    listener: TcpListener,
    shared: Shared_,
    app_services: AppServicesArc_,
    options: HostOptions_,
) {
    loop {
        let (stream, _) = listener.accept().await.expect("接受客户端连接");
        let _ = stream.set_nodelay(true);
        let shared = Arc::clone(&shared);
        let app_services = Arc::clone(&app_services);
        compio::runtime::spawn(async move {
            let _ = serve_connection_(stream, shared, app_services, options).await;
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

/// 启动一个本地测试服务器（缺省装配：错误边界与 Head 自省开启，短路 cookie 关闭）。
async fn start_host_() -> TestHost_ {
    start_host_with_(HostOptions_::default()).await
}

/// 按指定装配选项启动一个本地测试服务器。
async fn start_host_with_(options: HostOptions_) -> TestHost_ {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("绑定测试 TCP 端口");
    let address = listener.local_addr().expect("取本地监听地址");
    let shared: Shared_ = Arc::new(SharedState_::default());
    let app_services = build_app_services_(&shared);
    let server = compio::runtime::spawn(serve_listener_(
        listener,
        Arc::clone(&shared),
        app_services,
        options,
    ));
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

/// 通过 `mptp_cli` 的连接请求 API 发送一次带原始请求体的请求。
async fn send_with_body_(
    connection: &Connection,
    method: Method,
    location: &str,
    header_lines: &[&str],
    body: Vec<u8>,
) -> ResponseReport {
    let headers = header_lines
        .iter()
        .map(|line| RequestHeader::parse(line).expect("请求头应可解析"))
        .collect();
    let request = RequestSpec {
        method,
        location: location.to_string(),
        headers,
        body: Some(body),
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

/// 测试洋葱中间件后置观测、请求 ID 关联、共享指标与应用作用域服务提取。
/// Test onion post-processing, request-ID correlation, shared metrics and app extraction.
///
/// - 验证能力：框架 `RequestIdMiddleware` 生成并挂起 `x-request-id`，`RequestLogMiddleware`
///   在 `next` 返回后读取最终有效状态 / 失败标记 / 请求 ID 并递增 `requests_`；
///   `AppServices` 能把指标放在应用作用域并被 `App<T>` 提取器读取；共享状态跨连接可见。
/// - 手段：在真实 compio TCP 上启动装配好中间件的服务器；用 `mptp_cli` 连接并发
///   `Call /protected`（带 `Authorization: token-read`），再发 `Call /stats`；随后新建
///   第二条 `mptp_cli` 连接再发 `Call /stats`。每次请求后短暂让出执行体，再读取测试
///   进程持有的共享状态与事件日志。
/// - 判断：`/protected` 返回 200、`subject=alice;scopes=read`、响应头 `x-request-id=1`；
///   处理器事件 `handler:protected rid=1` 与日志事件
///   `log:post:Call /protected status=200 failed=false rid=1` 共享同一请求 ID 且处理器
///   事件在前；`requests_=1`；第一条连接的 `/stats` 反映 `requests=1;protected=1;`；
///   第二条连接看到 `requests=2;protected=1;`，证明应用级共享服务跨连接共享。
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
        header_text_(&response, "x-request-id"),
        Some("1"),
        "RequestIdMiddleware 挂起的 x-request-id 应出现在回复里"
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
                "handler:protected rid=1".to_string(),
                "log:post:Call /protected status=200 failed=false rid=1".to_string(),
            ],
            "事件顺序应体现处理器先于后置日志，且两者共享同一请求 ID"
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
///   不进入处理器；`RequestIdMiddleware` 的 pending `x-request-id` 在 401/403 短路回复上
///   同样合并。
/// - 手段：用 `mptp_cli` 在真实连接上分别发送匿名、非法 token、scope 不足、合法
///   `read` token 与 `admin` token 的 `Call`；检查状态、响应头、响应体和共享命中计数。
/// - 判断：匿名/非法 token 得到 401 且 `Auth_Challenge` 可解码为 `MissingToken` /
///   `InvalidToken`；`token-noscope` 对 `/protected` 得 403 且挑战为
///   `InsufficientScope` 且 `realm/scheme/login_location/scopes` 与元数据一致；401/403
///   回复体为空并带 `x-request-id`；`token-read` 访问 `/protected` 得 200 且响应体含身份
///   与 scope；`token-read` 访问 `/admin` 得 403；`token-admin` 访问 `/admin` 得 200；
///   被拒绝的请求不增加处理器命中数，也不触发自动登录。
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
        header_text_(&anonymous, "x-request-id"),
        Some("1"),
        "401 短路回复也应合并 RequestIdMiddleware 的 pending x-request-id"
    );
    assert!(
        anonymous
            .body
            .to_bytes()
            .expect("401 回复体摘要应可还原")
            .is_empty(),
        "401 短路回复不应有回复体"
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
    assert_eq!(header_text_(&invalid, "x-request-id"), Some("2"));
    assert!(
        invalid
            .body
            .to_bytes()
            .expect("401 回复体摘要应可还原")
            .is_empty(),
        "非法 token 的 401 短路回复不应有回复体"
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
    let forbidden_challenge = decode_challenge_(&forbidden);
    assert_eq!(
        forbidden_challenge.error(),
        AuthChallengeError::InsufficientScope
    );
    assert_eq!(forbidden_challenge.realm(), Some("chat-realm"));
    assert_eq!(forbidden_challenge.scheme(), Some("token"));
    assert_eq!(forbidden_challenge.login_location(), Some("/login"));
    assert_eq!(
        forbidden_challenge.scopes().collect::<Vec<_>>(),
        vec!["read"]
    );
    assert_eq!(
        header_text_(&forbidden, "x-request-id"),
        Some("3"),
        "403 短路回复也应合并 RequestIdMiddleware 的 pending x-request-id"
    );
    assert!(
        forbidden
            .body
            .to_bytes()
            .expect("403 回复体摘要应可还原")
            .is_empty(),
        "403 短路回复不应有回复体"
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
    assert_eq!(
        host.shared_.login_hits_.load(Ordering::SeqCst),
        0usize,
        "未配置登录选项时不应发生自动登录"
    );

    host.shutdown_().await;
}

/// 测试认证短路与动作跟踪中间件的顺序、元数据驱动和 401 不写动作头。
/// Test pipeline order, metadata-driven action tracing and no action header on 401.
///
/// - 验证能力：框架 `ActionName` 元数据 + `ActionTraceMiddleware` 驱动的前置/后置事件
///   与 `x-action` 响应头；认证中间件位于动作中间件之前时，未认证请求被短路且不进入
///   动作中间件；动作结束事件带最终状态与失败标记。
/// - 手段：用 `mptp_cli` 对带 `ActionName::new("items.list")` 且要求 `read` 的 `/items`
///   先匿名请求（401），再带 `Authorization: token-read` 请求（200）；检查响应头与
///   共享事件日志、`action_hits_`、`items_hits_`。
/// - 判断：匿名响应无 `x-action`，事件日志无 `action:` 事件与 `handler:items`；
///   合法响应带 `x-action=items.list`，事件顺序为 `action:start:items.list →
///   handler:items → action:finish:items.list status=200 failed=false →
///   log:post:Call /items status=200 failed=false rid=2`，且 `action_hits_` 与 `items_hits_`
///   各为 1。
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
        assert!(
            events
                .iter()
                .any(|event| event == "log:post:Call /items status=401 failed=false rid=1"),
            "匿名请求仍应经过请求日志中间件：{events:?}"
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
    assert_eq!(header_text_(&allowed, "x-request-id"), Some("2"));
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
            .position(|event| event == "action:start:items.list")
            .expect("应出现动作事件");
        let handler_index = events
            .iter()
            .position(|event| event == "handler:items")
            .expect("应出现处理器事件");
        let finish_index = events
            .iter()
            .position(|event| event == "action:finish:items.list status=200 failed=false")
            .expect("应出现动作结束事件");
        let post_index = events
            .iter()
            .position(|event| event == "log:post:Call /items status=200 failed=false rid=2")
            .expect("应出现后置日志事件");
        assert!(
            action_index < handler_index
                && handler_index < finish_index
                && finish_index < post_index,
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
/// - 验证能力：`MptpTokenCredentialsPlugin` + `MptpLoginRequestProvider` +
///   `AuthChallengePolicy` 观察 `Auth_Challenge`，以共享连接/jar 向挑战给出的
///   `login_location` 发登录请求，登录 `Set-Cookie` 进入 jar，随后重试原 `View` 请求并成功。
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
///   且恰好一条 `mptp-cookie-v1` 记录，host 字段为 `127.0.0.1`、path 字段为
///   `/protected`、expires 字段为空（会话 cookie）；第二连接加载后 `/protected` 得 200，
///   说明跨连接复用成功。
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
    let file_text = std::fs::read_to_string(&path).expect("cookie 文件应可读");
    let lines: Vec<&str> = file_text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    assert_eq!(lines.len(), 1usize, "应恰好写出一条 cookie 记录：{file_text:?}");
    let fields: Vec<&str> = lines[0].split('\t').collect();
    assert_eq!(fields.len(), 6usize, "cookie 记录应有六个字段：{file_text:?}");
    assert_eq!(fields[0], "mptp-cookie-v1");
    assert_eq!(fields[1], hex_encode_(b"127.0.0.1"), "host 字段");
    assert_eq!(fields[2], hex_encode_(b"/protected"), "path 字段");
    assert_eq!(fields[5], "", "会话 cookie 的 expires 字段应为空");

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
///   得 401 缺 token；显式 `Authorization: wrong-token` 覆盖规则头后 `/protected` 得
///   401 + `InvalidToken`（证明规则只补缺失头）；host 不匹配的连接请求 `/protected` 也得
///   401。
#[compio::test]
async fn auto_header_rules_match_host_and_path_() {
    let host = start_host_().await;
    let options = ClientOptions {
        header_rules: vec![HeaderRule::host("127.0.0.1")
            .path_prefix("/protected")
            .header("Authorization", "token-read")],
        ..ClientOptions::default()
    };
    let connection = connect_target_with(&host.target_, &options)
        .await
        .expect("客户端连接应成功");
    let protected = send_(&connection, Method::Call, "/protected", &[]).await;
    assert_eq!(protected.status, 200u16);
    assert_eq!(body_text_(&protected), "subject=alice;scopes=read");
    let explicit_override = send_(
        &connection,
        Method::Call,
        "/protected",
        &["Authorization: wrong-token"],
    )
    .await;
    assert_eq!(
        explicit_override.status, 401u16,
        "显式 Authorization 应覆盖规则头，不能被规则补成 token-read"
    );
    assert_eq!(
        decode_challenge_(&explicit_override).error(),
        AuthChallengeError::InvalidToken
    );
    let items = send_(&connection, Method::Call, "/items", &[]).await;
    assert_eq!(items.status, 401u16);
    let admin = send_(&connection, Method::Call, "/admin", &[]).await;
    assert_eq!(admin.status, 401u16);

    let wrong_host = ClientOptions {
        header_rules: vec![HeaderRule::host("example.invalid")
            .path_prefix("/protected")
            .header("Authorization", "token-read")],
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
///   父 router 的认证中间件能读到该元数据；子 router 只负责匹配，父管线仍然生效；
///   端点自身声明的 `RequireAuth` 覆盖组默认值（组元数据只补缺失类型）。
/// - 手段：用 `mptp_cli` 对子 router 下的 `/secure/profile` 分别匿名请求与带
///   `Authorization: token-read` 请求；再对端点自带 `RequireAuth(admin)` 的
///   `/secure/admin` 分别用 `token-read` 与 `token-admin` 请求。
/// - 判断：匿名 `/secure/profile` 得到 401 + `MissingToken` 挑战（挑战 scopes 为组默认的
///   `read`）且处理器命中数不变；合法 token 得到 200、响应体 `secure=alice`，命中计数
///   为 1；`token-read` 访问 `/secure/admin` 得 403 + `InsufficientScope`（挑战 scopes 为
///   端点自身的 `admin`，而非组默认 `read`），`token-admin` 得 200、
///   `secure-admin=admin`，命中计数为 1。
#[compio::test]
async fn group_default_metadata_protects_child_router_endpoint_() {
    let host = start_host_().await;
    let connection = connect_target(&host.target_)
        .await
        .expect("客户端连接应成功");

    let anonymous = send_(&connection, Method::Call, "/secure/profile", &[]).await;
    assert_eq!(anonymous.status, 401u16);
    let anonymous_challenge = decode_challenge_(&anonymous);
    assert_eq!(anonymous_challenge.error(), AuthChallengeError::MissingToken);
    assert_eq!(
        anonymous_challenge.scopes().collect::<Vec<_>>(),
        vec!["read"],
        "组默认 RequireAuth 的 scopes 应被挑战带出"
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

    // 端点自身元数据覆盖组默认：组要求 read，但 /secure/admin 要求 admin。
    let admin_denied = send_(
        &connection,
        Method::Call,
        "/secure/admin",
        &["Authorization: token-read"],
    )
    .await;
    assert_eq!(admin_denied.status, 403u16);
    let admin_challenge = decode_challenge_(&admin_denied);
    assert_eq!(
        admin_challenge.error(),
        AuthChallengeError::InsufficientScope
    );
    assert_eq!(
        admin_challenge.scopes().collect::<Vec<_>>(),
        vec!["admin"],
        "端点自身的 RequireAuth(admin) 应覆盖组默认的 read"
    );
    let admin_allowed = send_(
        &connection,
        Method::Call,
        "/secure/admin",
        &["Authorization: token-admin"],
    )
    .await;
    assert_eq!(admin_allowed.status, 200u16);
    assert_eq!(body_text_(&admin_allowed), "secure-admin=admin");
    settle_().await;
    assert_eq!(
        host.shared_.secure_admin_hits_.load(Ordering::SeqCst),
        1usize
    );

    host.shutdown_().await;
}

/// 测试关闭错误边界时框架兜底 500 无体、不泄漏细节，且错误仍经钩子上报。
/// Test that disabling the error boundary keeps the framework's body-less 500 without
/// leaks while the error still reaches the hook.
///
/// - 验证能力：`error_boundary=false` 时未写回复的错误由 `settle_reply_` 兜底为无体
///   `500`；pending `x-request-id` 仍合并；错误细节只经 `with_error_hook` 上报、不写到
///   线上；`RequestLogMiddleware` 在回复尚未写出时记录 `status=none` 与 `failed=true`。
/// - 手段：用 `HostOptions_ { error_boundary_: false, .. }` 启动服务器，再用 `mptp_cli`
///   发 `Call /boom`（处理器返回带 `secret-detail` 的错误而不写回复）。
/// - 判断：客户端得到 500、空体、不含 `secret-detail`、带 `x-request-id=1`、无
///   `Content-Type`；`boundary_events_` 为 0；错误钩子计数为 1 且观察到具体错误文本；
///   事件顺序为 `handler:boom` →
///   `log:post:Call /boom status=none failed=true rid=1` →
///   `error_hook:secret-detail`。
#[compio::test]
async fn framework_fallback_500_without_error_boundary_keeps_empty_body_() {
    let host = start_host_with_(HostOptions_ {
        error_boundary_: false,
        ..HostOptions_::default()
    })
    .await;
    let connection = connect_target(&host.target_)
        .await
        .expect("客户端连接应成功");

    let response = send_(&connection, Method::Call, "/boom", &[]).await;
    assert_eq!(response.status, 500u16);
    assert_eq!(header_text_(&response, "x-request-id"), Some("1"));
    assert!(
        find_header_(&response, "Content-Type").is_none(),
        "关闭错误边界时框架兜底 500 不应带 Content-Type"
    );
    let text = body_text_(&response);
    assert!(
        text.is_empty(),
        "关闭错误边界时框架兜底 500 应为空体，实际：{text}"
    );
    assert!(!text.contains("secret-detail"));
    settle_().await;

    assert_eq!(host.shared_.boom_hits_.load(Ordering::SeqCst), 1usize);
    assert_eq!(host.shared_.boundary_events_.load(Ordering::SeqCst), 0usize);
    assert_eq!(host.shared_.error_hook_hits_.load(Ordering::SeqCst), 1usize);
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
                "handler:boom".to_string(),
                "log:post:Call /boom status=none failed=true rid=1".to_string(),
                "error_hook:secret-detail".to_string(),
            ],
            "无错误边界时错误在请求日志返回后才由框架兜底，事件顺序与状态应如实反映"
        );
    }

    host.shutdown_().await;
}

/// 测试开启错误边界时 `/boom` 得到定制 500 JSON，且错误仍被观测与上报。
/// Test that with the error boundary enabled `/boom` gets a custom 500 JSON reply while
/// the error is still observed and reported.
///
/// - 验证能力：`ErrorBoundaryMiddleware` + 自定义 `TrErrorResponder` 在未开始回复时写出
///   状态 / 静态体 / `Content-Type`；pending `x-request-id` 合并；responder 拿到具体错误
///   细节但不泄漏到线上；写完定制回复后仍返回错误，`RequestLogMiddleware` 记录
///   `status=500 failed=true`，`with_error_hook` 仍被调用。
/// - 手段：用缺省装配（错误边界开启）启动服务器，用 `mptp_cli` 发 `Call /boom`。
/// - 判断：500 + `{"error":"internal_error"}` + `Content-Type: application/json` +
///   `x-request-id=1`，体不含 `secret-detail`；`boundary_events_`、`error_hook_hits_` 与
///   `boom_hits_` 各为 1；事件顺序为 `handler:boom` → `boundary:respond:secret-detail` →
///   `log:post:Call /boom status=500 failed=true rid=1` →
///   `error_hook:secret-detail`。
#[compio::test]
async fn error_boundary_writes_custom_500_and_still_reports_error_() {
    let host = start_host_().await;
    let connection = connect_target(&host.target_)
        .await
        .expect("客户端连接应成功");

    let response = send_(&connection, Method::Call, "/boom", &[]).await;
    assert_eq!(response.status, 500u16);
    assert_eq!(header_text_(&response, "Content-Type"), Some("application/json"));
    assert_eq!(header_text_(&response, "x-request-id"), Some("1"));
    let text = body_text_(&response);
    assert_eq!(text, r#"{"error":"internal_error"}"#);
    assert!(!text.contains("secret-detail"));
    settle_().await;

    assert_eq!(host.shared_.boom_hits_.load(Ordering::SeqCst), 1usize);
    assert_eq!(host.shared_.boundary_events_.load(Ordering::SeqCst), 1usize);
    assert_eq!(host.shared_.error_hook_hits_.load(Ordering::SeqCst), 1usize);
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
                "handler:boom".to_string(),
                "boundary:respond:secret-detail".to_string(),
                "log:post:Call /boom status=500 failed=true rid=1".to_string(),
                "error_hook:secret-detail".to_string(),
            ],
            "错误边界写出定制 500 后仍上抛错误，请求日志与错误钩子都应看到错误"
        );
    }

    host.shutdown_().await;
}

/// 测试回复已写出后再返回错误时不被框架重写，且错误经钩子上报。
/// Test that an error after the response started is not rewritten and reaches the hook.
///
/// - 验证能力：`ErrorBoundaryMiddleware` 看到 `reply_written()` 为真时不重写、也不调用
///   responder；`settle_reply_` 对已写回复不重写状态，但通过 `with_error_hook` 上报错误
///   （等价于 `HasStarted` 守卫）；`RequestLogMiddleware` 记录已写出的 `200` 与
///   `failed=true`。
/// - 手段：用 `mptp_cli` 发 `Call /boom-after-reply`，处理器先写 200 + `partial`，
///   再返回错误。
/// - 判断：客户端只看到一次 200 + `partial`；`boundary_events_` 为 0；错误钩子计数为 1
///   且收到 `after-reply-secret`；事件为 `handler:boom-after-reply` →
///   `log:post:Call /boom-after-reply status=200 failed=true rid=1` →
///   `error_hook:after-reply-secret`，不含任何 `boundary:` 事件。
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

    assert_eq!(
        host.shared_.boundary_events_.load(Ordering::SeqCst),
        0usize,
        "已开始回复时错误边界不应调用 responder"
    );
    assert_eq!(host.shared_.error_hook_hits_.load(Ordering::SeqCst), 1usize);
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
                "handler:boom-after-reply".to_string(),
                "log:post:Call /boom-after-reply status=200 failed=true rid=1".to_string(),
                "error_hook:after-reply-secret".to_string(),
            ],
            "已写回复的错误不应触发边界改写，后置日志保留 200 与 failed=true"
        );
        assert!(
            !events.iter().any(|event| event.starts_with("boundary:")),
            "已开始回复不应出现边界事件：{events:?}"
        );
    }

    host.shutdown_().await;
}

/// 测试 405 与根兜底经过管线并可读取路由视图，显式 Head 端点同样经过管线。
/// Test that 405 and the root fallback travel through the pipeline with a readable route
/// view, and that an explicit Head endpoint also uses the pipeline.
///
/// - 验证能力：`MethodNotAllowed` 与 `Root` 使用空元数据合成端点进入 `Pipeline`；
///   `RequestIdMiddleware` / `RequestLogMiddleware` / `RouteViewMiddleware_` 均能看到它们；
///   `ctx.route_kind()` / `route_allowed_methods()` / `route_candidates()` 正确反映 405 与
///   Root；端点级 `RequireAuth` 不适用于框架结果（匿名仍 405/404）；显式 `Head` 端点命中
///   `Matched` 并运行处理器。
/// - 手段：用 `mptp_cli` 发送 `Call /only-post`（应 405）、`Call /nope`（应 404）、
///   `Head /ping`（应 200 无体）。
/// - 判断：405 回复带 `x-request-id=1` 与 `0x009E`（临时 `Allow`）= `POST`，空体；404
///   走根兜底且 `root_hits_=1`、带 `x-request-id=2`；`Head /ping` 为 200、带
///   `x-pong=1` 与 `x-request-id=3`、无体、无 `0x009F`；`requests_=3`、`auth_checks_=0`；
///   事件恰为
///   `route:MethodNotAllowed:allowed=POST:candidates=1` →
///   `log:post:Call /only-post status=405 failed=false rid=1` → `route:Root` →
///   `log:post:Call /nope status=404 failed=false rid=2` →
///   `log:post:Head /ping status=200 failed=false rid=3`。
#[compio::test]
async fn method_not_allowed_and_root_use_pipeline_while_explicit_head_route_does_() {
    let host = start_host_().await;
    let connection = connect_target(&host.target_)
        .await
        .expect("客户端连接应成功");

    let method_not_allowed = send_(&connection, Method::Call, "/only-post", &[]).await;
    assert_eq!(method_not_allowed.status, 405u16);
    assert_eq!(header_text_(&method_not_allowed, "x-request-id"), Some("1"));
    let allow = header_text_(&method_not_allowed, "0x009E").expect("405 应带临时 Allow 头");
    assert_eq!(allow, "POST", "Allow 应表示 Post，实际：{allow}");
    assert!(
        method_not_allowed
            .body
            .to_bytes()
            .expect("405 回复体摘要应可还原")
            .is_empty(),
        "405 回复不应有体"
    );
    settle_().await;
    assert_eq!(
        host.shared_.auth_checks_.load(Ordering::SeqCst),
        0usize,
        "框架级 405 使用空元数据合成端点，不应触发端点级认证"
    );

    let root = send_(&connection, Method::Call, "/nope", &[]).await;
    assert_eq!(root.status, 404u16);
    assert_eq!(header_text_(&root, "x-request-id"), Some("2"));
    settle_().await;
    assert_eq!(host.shared_.root_hits_.load(Ordering::SeqCst), 1usize);

    let ping = send_(&connection, Method::Head, "/ping", &[]).await;
    assert_eq!(ping.status, 200u16);
    assert_eq!(header_text_(&ping, "x-pong"), Some("1"));
    assert_eq!(header_text_(&ping, "x-request-id"), Some("3"));
    assert!(
        find_header_(&ping, "0x009F").is_none(),
        "显式 Head 端点命中 Matched，不应触发 Head 自省头"
    );
    let ping_body = ping.body.to_bytes().expect("Head 回复体摘要应可还原");
    assert!(ping_body.is_empty(), "Head 回复不应有体");
    settle_().await;
    assert_eq!(host.shared_.requests_.load(Ordering::SeqCst), 3usize);
    assert_eq!(host.shared_.root_hits_.load(Ordering::SeqCst), 1usize);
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
                "route:MethodNotAllowed:allowed=POST:candidates=1".to_string(),
                "log:post:Call /only-post status=405 failed=false rid=1".to_string(),
                "route:Root".to_string(),
                "log:post:Call /nope status=404 failed=false rid=2".to_string(),
                "log:post:Head /ping status=200 failed=false rid=3".to_string(),
            ],
            "405/Root 应经过管线并留下路由视图与请求日志事件"
        );
    }

    host.shutdown_().await;
}

/// 测试 Head 自省按调用者授权返回可用方法集合，且不执行任何业务处理器。
/// Test that Head introspection returns the caller-visible method set without running any
/// business handler.
///
/// - 验证能力：`HeadIntrospectionMiddleware` 仅对 `Head` + `MethodNotAllowed` 且存在候选
///   端点时介入；按端点级 `RequireAuth` 与验证器决策过滤可用方法（始终含 `HEAD`）；
///   返回 `200` 无体 + `0x009F` `Available_Methods`；显式 `Head` 端点优先、Root 不介入；
///   不触发动作事件、不进入处理器、不写 `Auth_Challenge`。
/// - 手段：用 `mptp_cli` 对 `/protected`、`/public`、`/items`、`/nope`、`/ping` 分别发送
///   `Head`（含匿名、`token-read`、`token-noscope` 调用者）；检查状态、`0x009F` 头值、
///   回复体、错误头、共享计数与事件日志。
/// - 判断：匿名 `/protected` 得 200 + `0x009F=HEAD`；`token-read` 得
///   `HEAD,VIEW,CALL`；`token-noscope` 得 `HEAD`；匿名 `/public` 与 `token-read /items`
///   得 `HEAD,CALL`；`/nope` 得 404 且无 `0x009F`；`/ping` 得 200 + `x-pong=1` 且无
///   `0x009F`；`protected_hits_`/`items_hits_`/`public_hits_`/`action_hits_` 全为 0；
///   `requests_=7`、`root_hits_=1`、`auth_checks_=3`，事件中无 `action:` 事件。
#[compio::test]
async fn head_introspection_reports_caller_allowed_methods_without_running_handlers_() {
    let host = start_host_().await;
    let connection = connect_target(&host.target_)
        .await
        .expect("客户端连接应成功");

    let anonymous = send_(&connection, Method::Head, "/protected", &[]).await;
    assert_eq!(anonymous.status, 200u16);
    assert_eq!(header_text_(&anonymous, "0x009F"), Some("HEAD"));
    assert_eq!(header_text_(&anonymous, "x-request-id"), Some("1"));
    assert!(
        find_header_(&anonymous, "Auth_Challenge").is_none(),
        "Head 自省不应写 Auth_Challenge"
    );
    assert!(
        anonymous
            .body
            .to_bytes()
            .expect("Head 回复体摘要应可还原")
            .is_empty(),
        "Head 自省回复不应有体"
    );

    let with_read = send_(
        &connection,
        Method::Head,
        "/protected",
        &["Authorization: token-read"],
    )
    .await;
    assert_eq!(with_read.status, 200u16);
    assert_eq!(header_text_(&with_read, "0x009F"), Some("HEAD,VIEW,CALL"));
    assert!(
        with_read
            .body
            .to_bytes()
            .expect("Head 回复体摘要应可还原")
            .is_empty()
    );

    let with_other_scope = send_(
        &connection,
        Method::Head,
        "/protected",
        &["Authorization: token-noscope"],
    )
    .await;
    assert_eq!(with_other_scope.status, 200u16);
    assert_eq!(header_text_(&with_other_scope, "0x009F"), Some("HEAD"));

    let public_head = send_(&connection, Method::Head, "/public", &[]).await;
    assert_eq!(public_head.status, 200u16);
    assert_eq!(header_text_(&public_head, "0x009F"), Some("HEAD,CALL"));

    let items_head = send_(
        &connection,
        Method::Head,
        "/items",
        &["Authorization: token-read"],
    )
    .await;
    assert_eq!(items_head.status, 200u16);
    assert_eq!(header_text_(&items_head, "0x009F"), Some("HEAD,CALL"));

    let missing_route = send_(&connection, Method::Head, "/nope", &[]).await;
    assert_eq!(missing_route.status, 404u16);
    assert!(
        find_header_(&missing_route, "0x009F").is_none(),
        "Root 路径不应被 Head 自省变成 200"
    );
    assert_eq!(header_text_(&missing_route, "x-request-id"), Some("6"));

    let ping = send_(&connection, Method::Head, "/ping", &[]).await;
    assert_eq!(ping.status, 200u16);
    assert_eq!(header_text_(&ping, "x-pong"), Some("1"));
    assert_eq!(header_text_(&ping, "x-request-id"), Some("7"));
    assert!(
        find_header_(&ping, "0x009F").is_none(),
        "显式 Head 端点应优先于自省"
    );
    assert!(
        ping.body
            .to_bytes()
            .expect("Head 回复体摘要应可还原")
            .is_empty()
    );
    settle_().await;

    assert_eq!(host.shared_.requests_.load(Ordering::SeqCst), 7usize);
    assert_eq!(host.shared_.root_hits_.load(Ordering::SeqCst), 1usize);
    assert_eq!(host.shared_.protected_hits_.load(Ordering::SeqCst), 0usize);
    assert_eq!(host.shared_.public_hits_.load(Ordering::SeqCst), 0usize);
    assert_eq!(host.shared_.items_hits_.load(Ordering::SeqCst), 0usize);
    assert_eq!(host.shared_.action_hits_.load(Ordering::SeqCst), 0usize);
    assert_eq!(
        host.shared_.auth_checks_.load(Ordering::SeqCst),
        3usize,
        "只有带 RequireAuth 候选且携带凭据的自省请求才调用验证器"
    );
    {
        let events = host
            .shared_
            .events_
            .lock()
            .expect("事件日志锁不应中毒")
            .clone();
        assert!(
            !events.iter().any(|event| event.starts_with("action:")),
            "Head 自省不应产生动作事件：{events:?}"
        );
        assert!(
            events.iter().any(|event| event == "route:Root"),
            "Head /nope 应作为 Root 经过管线：{events:?}"
        );
    }

    host.shutdown_().await;
}

/// 测试默认 `ClientOptions` 不跟随 301，且 `Location` 可读、目标未被命中。
/// Test that default `ClientOptions` does not follow 301 while `Location` is readable and
/// the target is never hit.
///
/// - 验证能力：`ClientOptions::default()` 对应 `RedirectPolicy::none`，3xx 原样返回；
///   CLI 可读取文本形态的 `Location` 响应头；`RequestIdMiddleware` 的 pending
///   `x-request-id` 在 3xx 回复上同样合并。
/// - 手段：用 `connect_target` 建立缺省连接，发送 `View /redirect/301`（无可重放请求体）。
/// - 判断：响应 301、`Location=/redirect/target`、`x-request-id=1`；`redirect_target_hits_`
///   为 0，`requests_=1`，证明客户端没有跟随。
#[compio::test]
async fn redirect_default_client_does_not_follow_and_location_is_readable_() {
    let host = start_host_().await;
    let connection = connect_target(&host.target_)
        .await
        .expect("客户端连接应成功");

    let response = send_(&connection, Method::View, "/redirect/301", &[]).await;
    assert_eq!(response.status, 301u16);
    assert_eq!(
        header_text_(&response, "Location"),
        Some("/redirect/target")
    );
    assert_eq!(header_text_(&response, "x-request-id"), Some("1"));
    settle_().await;
    assert_eq!(
        host.shared_.redirect_target_hits_.load(Ordering::SeqCst),
        0usize,
        "默认不跟随，重定向目标不应被命中"
    );
    assert_eq!(host.shared_.requests_.load(Ordering::SeqCst), 1usize);

    host.shutdown_().await;
}

/// 测试开启 `follow_redirects` 时 301/302 保持 `View` 与原请求体，303 改为无体 `View`。
/// Test that with `follow_redirects`, 301/302 keep `View` and the original body while 303
/// becomes a body-less `View`.
///
/// - 验证能力：`ClientOptions { follow_redirects: true }` 映射为 `RedirectPolicy::limited(10)`；
///   301/302 对可重放 `View` 保持方法与请求体；303 即使原请求为不可重放的 `Post` 也改为
///   无体 `View`；服务端目标端点能观察到最终方法与体。
/// - 手段：在本机配置的直连连接上发送：`View /redirect/301`、`View /redirect/302`
///   （各带 MessagePack 字符串体）与 `Post /redirect/303`（带 MessagePack 字符串体），
///   检查最终响应体与目标命中计数。
/// - 判断：三次最终均为 200；目标端点回报的体依次为
///   `method=View;body=hello`、`method=View;body=world`、`method=View;body=none`；
///   `redirect_target_hits_=3`。
#[compio::test]
async fn redirect_follow_301_302_keeps_view_and_body_and_303_drops_body_() {
    let host = start_host_().await;
    let options = ClientOptions {
        follow_redirects: true,
        ..ClientOptions::default()
    };
    let connection = connect_target_with(&host.target_, &options)
        .await
        .expect("客户端连接应成功");

    let moved = send_with_body_(
        &connection,
        Method::View,
        "/redirect/301",
        &[],
        msgpack_string_("hello"),
    )
    .await;
    assert_eq!(moved.status, 200u16);
    assert_eq!(body_text_(&moved), "method=View;body=hello");

    let found = send_with_body_(
        &connection,
        Method::View,
        "/redirect/302",
        &[],
        msgpack_string_("world"),
    )
    .await;
    assert_eq!(found.status, 200u16);
    assert_eq!(body_text_(&found), "method=View;body=world");

    let see_other = send_with_body_(
        &connection,
        Method::Post,
        "/redirect/303",
        &[],
        msgpack_string_("dropped"),
    )
    .await;
    assert_eq!(see_other.status, 200u16);
    assert_eq!(
        body_text_(&see_other),
        "method=View;body=none",
        "303 应改为无体 View，原请求体被丢弃"
    );
    settle_().await;
    assert_eq!(
        host.shared_.redirect_target_hits_.load(Ordering::SeqCst),
        3usize
    );

    host.shutdown_().await;
}

/// 测试非法/缺失 `Location` 不跟随、循环停在 3xx、超长跳链返回客户端错误。
/// Test that invalid/missing `Location` is not followed, loops stop at 3xx, and an
/// over-long chain yields a client error.
///
/// - 验证能力：CLI 跟随 3xx 时仍走客户端引擎的 `Location` 合法性检查（空、非 `/` 开头、
///   `//authority`、scheme/absolute URI 等视为非法）；循环目标不重复发送；`limited(10)`
///   超过 10 跳返回 `RedirectAction::Error("too many redirects")`，经 CLI 映射为
///   `CliError::Protocol`。
/// - 手段：在开启 `follow_redirects` 的连接上依次 `View /redirect/invalid`（303 +
///   `http://evil/x`）、`View /redirect/missing`（302 无 `Location`）、
///   `View /redirect/loop`、`View /redirect/chain/0`。
/// - 判断：前三次分别返回 303、302、302 且 `Location` 与响应一致，`redirect_target_hits_`
///   保持 0；`/redirect/chain/0` 返回 `Err(CliError::Protocol(_))` 且错误文本含
///   `too many redirects`；`requests_=14`（1+1+1+11 次服务端请求）。
#[compio::test]
async fn redirect_invalid_missing_loop_and_chain_limits_() {
    let host = start_host_().await;
    let options = ClientOptions {
        follow_redirects: true,
        ..ClientOptions::default()
    };
    let connection = connect_target_with(&host.target_, &options)
        .await
        .expect("客户端连接应成功");

    let invalid = send_(&connection, Method::View, "/redirect/invalid", &[]).await;
    assert_eq!(invalid.status, 303u16);
    assert_eq!(header_text_(&invalid, "Location"), Some("http://evil/x"));

    let missing = send_(&connection, Method::View, "/redirect/missing", &[]).await;
    assert_eq!(missing.status, 302u16);
    assert!(
        header_text_(&missing, "Location").is_none(),
        "缺少 Location 的 302 应原样返回"
    );

    let looped = send_(&connection, Method::View, "/redirect/loop", &[]).await;
    assert_eq!(looped.status, 302u16);
    assert_eq!(header_text_(&looped, "Location"), Some("/redirect/loop"));

    let chain_request = RequestSpec {
        method: Method::View,
        location: "/redirect/chain/0".to_string(),
        headers: Vec::new(),
        body: None,
        chunked: false,
    };
    let chain = connection
        .send_request(&chain_request, Some(Duration::from_secs(5u64)))
        .await;
    match chain {
        Err(CliError::Protocol(message)) => assert!(
            message.contains("too many redirects"),
            "超限错误应带 too many redirects，实际：{message}"
        ),
        Err(other) => panic!("超限应映射为协议错误，实际：{other:?}"),
        Ok(report) => panic!("超过 10 跳应返回错误，实际状态：{}", report.status),
    }
    settle_().await;
    assert_eq!(
        host.shared_.redirect_target_hits_.load(Ordering::SeqCst),
        0usize
    );
    assert_eq!(
        host.shared_.requests_.load(Ordering::SeqCst),
        14usize,
        "非法/缺失/循环各 1 次请求，跳链为 chain/0..chain/10 共 11 次"
    );

    host.shutdown_().await;
}

/// 测试 3xx 上的 `Set-Cookie` 在跟随前生效，并按新 path 重新匹配后完成认证。
/// Test that `Set-Cookie` on a 3xx applies before following and re-matches the new path
/// to authenticate the target.
///
/// - 验证能力：客户端在 3xx 回复后先应用 `Set-Cookie` 再决定跟随；新请求按新 path 重新
///   匹配 cookie 并附加，从而通过目标端点的 `RequireAuth`。
/// - 手段：在开启 `follow_redirects` 的匿名连接上发送 `View /redirect/cookie`；该端点返回
///   302 + `Location=/redirect/cookie-target` + `Path=/redirect/cookie-target` 的
///   `AuthToken=cookie-read` cookie，目标端点要求 `read` scope。
/// - 判断：最终响应 200、体为 `subject=carol;scopes=read`；
///   `redirect_cookie_target_hits_=1`、`cookie_sources_=1`。
#[compio::test]
async fn redirect_set_cookie_is_applied_before_following_and_rematches_new_path_() {
    let host = start_host_().await;
    let options = ClientOptions {
        follow_redirects: true,
        ..ClientOptions::default()
    };
    let connection = connect_target_with(&host.target_, &options)
        .await
        .expect("客户端连接应成功");

    let response = send_(&connection, Method::View, "/redirect/cookie", &[]).await;
    assert_eq!(response.status, 200u16);
    assert_eq!(body_text_(&response), "subject=carol;scopes=read");
    settle_().await;
    assert_eq!(
        host.shared_
            .redirect_cookie_target_hits_
            .load(Ordering::SeqCst),
        1usize
    );
    assert_eq!(
        host.shared_.cookie_sources_.load(Ordering::SeqCst),
        1usize,
        "目标端点应通过跟随前应用的 cookie 完成认证"
    );

    host.shutdown_().await;
}

/// 测试配置登录后 403 `InsufficientScope` 不触发登录，且显式 `LoginOptions.location`
/// 覆盖挑战位置并只登录一次。
/// Test that a 403 `InsufficientScope` does not trigger login, and that an explicit
/// `LoginOptions.location` overrides the challenge location with a single login attempt.
///
/// - 验证能力：`AuthChallengePolicy::retry_on_missing_or_invalid` 只对 401 的
///   `MissingToken`/`InvalidToken` 恢复，403 不登录不重试；`MptpLoginRequestProvider`
///   优先使用配置的 `location` 而不是挑战的 `login_location`；认证恢复预算只允许重试
///   一次，第二次 401 直接返回；显式 `Get` 之外的 `Post` 登录复用共享连接与 cookie jar。
/// - 手段：配置 `LoginOptions { location: Some("/login-invalid"), method: Post, body: None }`；
///   先 `Call /admin` 带 `Authorization: token-noscope`（应 403 且不登录），再
///   `View /protected`（无凭据）：挑战 `login_location=/login`，但客户端登录
///   `/login-invalid` 拿到 `wrong-token` cookie，重试 `/protected` 得 401 `InvalidToken`
///   且不再重试。
/// - 判断：`/admin` 得 403 + `InsufficientScope` + 挑战 scopes `["admin"]`，`admin_hits_=0`；
///   最终 `/protected` 得 401 + `InvalidToken`，挑战 `login_location` 仍为 `/login`；
///   `login_invalid_hits_=1`、`login_hits_=0`、`protected_hits_=0`、`auth_invalid_=1`、
///   `requests_=4`（admin、首次受保护、登录、重试各一次）。
#[compio::test]
async fn auth_403_skips_login_and_explicit_login_location_overrides_challenge_() {
    let host = start_host_().await;
    let options = ClientOptions {
        login: Some(LoginOptions {
            location: Some("/login-invalid".to_string()),
            method: Method::Post,
            body: None,
        }),
        ..ClientOptions::default()
    };
    let connection = connect_target_with(&host.target_, &options)
        .await
        .expect("客户端连接应成功");

    let forbidden = send_(
        &connection,
        Method::Call,
        "/admin",
        &["Authorization: token-noscope"],
    )
    .await;
    assert_eq!(forbidden.status, 403u16);
    let forbidden_challenge = decode_challenge_(&forbidden);
    assert_eq!(
        forbidden_challenge.error(),
        AuthChallengeError::InsufficientScope
    );
    assert_eq!(
        forbidden_challenge.scopes().collect::<Vec<_>>(),
        vec!["admin"]
    );
    settle_().await;
    assert_eq!(host.shared_.admin_hits_.load(Ordering::SeqCst), 0usize);
    assert_eq!(host.shared_.login_hits_.load(Ordering::SeqCst), 0usize);
    assert_eq!(
        host.shared_.login_invalid_hits_.load(Ordering::SeqCst),
        0usize,
        "403 不应触发自动登录"
    );

    let response = send_(&connection, Method::View, "/protected", &[]).await;
    assert_eq!(response.status, 401u16);
    let challenge = decode_challenge_(&response);
    assert_eq!(challenge.error(), AuthChallengeError::InvalidToken);
    assert_eq!(
        challenge.login_location(),
        Some("/login"),
        "服务端挑战位置仍是 /login；客户端应使用配置的覆盖位置"
    );
    settle_().await;
    assert_eq!(
        host.shared_.login_invalid_hits_.load(Ordering::SeqCst),
        1usize,
        "客户端应只登录一次（重试预算）"
    );
    assert_eq!(
        host.shared_.login_hits_.load(Ordering::SeqCst),
        0usize,
        "显式 LoginOptions.location 应覆盖挑战的 /login"
    );
    assert_eq!(host.shared_.protected_hits_.load(Ordering::SeqCst), 0usize);
    assert_eq!(host.shared_.auth_invalid_.load(Ordering::SeqCst), 1usize);
    assert_eq!(
        host.shared_.requests_.load(Ordering::SeqCst),
        4usize,
        "请求数应为 admin + 首次受保护 + 登录 + 重试"
    );

    host.shutdown_().await;
}

/// 测试短路 Set-Cookie：401/403 响应合并 pending `Set-Cookie`，后续请求自动携带。
/// Test that short-circuit 401/403 replies merge pending `Set-Cookie` and later requests
/// attach the cookie automatically.
///
/// - 验证能力：`ShortCircuitCookieMiddleware_` 在认证中间件之前加入的 pending `Set-Cookie`
///   会合并进认证短路写出的 401/403；客户端收到 401 上的 `Set-Cookie` 后写入 jar，后续
///   无显式凭据请求自动附加 `Cookie` 并认证成功；显式 `Authorization` 仍优先。
/// - 手段：启动 `short_circuit_cookie` 主机；同一连接依次发送匿名 `Call /protected`、
///   无头 `Call /protected`、带 `Authorization: token-noscope` 的 `Call /protected`。
/// - 判断：匿名得 401 且响应含对象形态 `Set-Cookie`；随后无需 Authorization 得 200 +
///   `subject=carol;scopes=read`，`cookie_sources_=1`、`protected_hits_=1`；带
///   `token-noscope` 得 403 + `InsufficientScope` 且响应仍含 `Set-Cookie`，处理器命中
///   保持 1。
#[compio::test]
async fn short_circuit_set_cookie_is_merged_on_401_and_403_() {
    let host = start_host_with_(HostOptions_ {
        short_circuit_cookie_: true,
        ..HostOptions_::default()
    })
    .await;
    let connection = connect_target(&host.target_)
        .await
        .expect("客户端连接应成功");

    let anonymous = send_(&connection, Method::Call, "/protected", &[]).await;
    assert_eq!(anonymous.status, 401u16);
    let set_cookie =
        find_header_(&anonymous, "Set_Cookie").expect("401 短路响应应合并 pending Set-Cookie");
    assert_eq!(
        set_cookie.value_kind, "obj",
        "Set_Cookie 应是协议对象头而不是文本头"
    );
    assert_eq!(header_text_(&anonymous, "x-request-id"), Some("1"));
    settle_().await;
    assert_eq!(
        host.shared_.protected_hits_.load(Ordering::SeqCst),
        0usize
    );

    let by_cookie = send_(&connection, Method::Call, "/protected", &[]).await;
    assert_eq!(by_cookie.status, 200u16);
    assert_eq!(body_text_(&by_cookie), "subject=carol;scopes=read");
    settle_().await;
    assert_eq!(
        host.shared_.cookie_sources_.load(Ordering::SeqCst),
        1usize,
        "401 上的 Set-Cookie 应被 jar 记录并在后续请求携带"
    );
    assert_eq!(
        host.shared_.protected_hits_.load(Ordering::SeqCst),
        1usize
    );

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
    assert!(
        find_header_(&forbidden, "Set_Cookie").is_some(),
        "403 短路响应也应合并 pending Set-Cookie"
    );
    settle_().await;
    assert_eq!(
        host.shared_.protected_hits_.load(Ordering::SeqCst),
        1usize,
        "403 不应进入处理器"
    );
    assert_eq!(
        host.shared_.cookie_sources_.load(Ordering::SeqCst),
        1usize,
        "显式 Authorization 优先，不应增加 cookie 来源计数"
    );

    host.shutdown_().await;
}
