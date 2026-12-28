//! `mptp_serving`：MPTP 服务端框架——端点、元数据、中间件与分层路由。
//!
//! 本 crate 把「一次请求该交给哪个端点、端点携带什么元数据、中间件按元数据执行什么策略、
//! 终端处理器只写业务」这四件事分开。它**不**重做会话驱动：一次请求的前缀 / 体 / 后缀顺序、
//! 半关闭与收尾仍由 [`mptp_smux`] 承担；本 crate 只负责“在会话之上如何路由与分派”。
//!
//! 目标运行环境是 `#![no_std]` + `alloc`。所有堆上对象要么带分配器参数、要么进
//! [`matchit_route`] 的 `bumpalo` arena；`String` 一律用 [`abs_str::String<B>`]，
//! 不引入 `std::sync::OnceLock` / `RwLock` / `Mutex`。
//!
//! # 分层位置
//!
//! ```text
//! 应用 / RPC：service 实现、资源 handler（只写业务）
//!       ▲
//! mptp_serving：Endpoint / 元数据 / 中间件 / 分层 router（本 crate）
//!       ▲
//! mptp_smux：一次请求的会话驱动 + smux 绑定
//!       ▲
//! mptp_wire / abs_mptp / smux_v1
//! ```
//!
//! # 当前状态（round 1–6 / P0–P2 + Phase A–C）
//!
//! 已落地：`Endpoint`（含类型化 [`EndpointMetadata`]）、[`TrEndpointHandler`]（作者
//! trait，收 [`MptpContext`] 并返回普通 future）与对象安全的
//! [`TrEndpointHandlerBumpExt`]（自动完成请求级 bump 装箱）、
//! [`TrMiddleware`] + [`Pipeline`]（**洋葱**中间件：`next` 回调是对象安全的
//! [`TrMiddlewareNext`]，只借用 `ctx` 一次 `.await`，返回后可继续借用 `ctx` 做后置观测/
//! 错误改写/定制回复；可前置 / 后置 / 短路）、
//! [`ReqHandlerTarget`]（旧 `TrReqHandler` 适配）、`RouteParams`、[`TrRouteMatcher`] 与
//! 默认实现 [`RadixRouter`]（复用 `matchit_route`，同一路径可挂多个方法不同的端点），以及：
//!
//! - 显式的应用 / 连接 / 请求作用域：共享服务放在 [`AppServices`] /
//!   [`ConnectionServices`]，请求状态放在 [`RequestState`]，经 [`MptpContext`] 访问；
//! - 请求组件提取器 [`TrFromRequestParts`]，把请求作用域事实转成 handler / service 参数；
//! - controller 的公共基础：[`ControllerBase`] 收拢每请求的 method / location / route /
//!   header / auth identity / cancel / 待写响应头；[`TrController`] 是宏生成的装配期契约
//!   （interface / patterns / installer / 中间件装配）；
//! - 请求头参数解析 [`TrFromHeaderParam`]，配合 controller 的
//!   `#[rpc(param = "...", from = "header")]`；
//! - 请求级取消句柄 [`RequestCancel`]（经 [`MptpContext::cancel`] 注入，复用 `cantok_rs`
//!   的 `Copy` 令牌）；
//! - 请求 / 回复一级 helper（[`MptpContext::headers_mut`]、
//!   [`MptpContext::response`]、[`MptpContext::req_body_async`]、
//!   [`MptpContext::req_suffix_async`]）与「是否已回复」状态
//!   [`MptpContext::reply_written`]；
//! - 收尾兜底：处理器 / 中间件出错或没写回复时补 `500`，错误经
//!   [`RadixRouter::with_error_hook`] 上报，不泄漏到线上；
//! - 元数据分配器参数化（`Endpoint<C, B>` 的 `B`）与组默认元数据继承
//!   （[`RadixRouter::with_group_metadata`]，端点自己的标记优先）；
//! - 405 与根兜底使用空元数据的合成端点进入同一管线（端点/组元数据与 `RequireAuth`
//!   不适用于框架结果）；[`RouteResultKind`] 与
//!   [`MptpContext::route_kind`] / [`MptpContext::route_allowed_methods`] /
//!   [`MptpContext::route_candidates`] 提供请求内只读路由视图；[`RouteCandidates`] 与
//!   [`TrRouteMatcher::route_candidates`] 支持按路径枚举候选端点（不执行 handler）；
//! - 可复用错误边界与观测：[`ErrorBoundaryMiddleware`]（[`TrErrorResponder`] /
//!   [`ErrorResponse`] / [`InternalErrorResponder`]）、[`RequestIdMiddleware`]、
//!   [`RequestLogMiddleware`]、[`ActionTraceMiddleware`] 与 [`ActionName`] 元数据；
//! - 默认 Head 自省：[`HeadIntrospectionMiddleware`]（opt-in，调用者感知的端点级
//!   `RequireAuth` 评估，返回 `200` 无体 + 临时头 `0x009F` `Available_Methods`，
//!   不执行业务 handler、不做资源级授权）。

#![no_std]
#![feature(allocator_ext)]
#![feature(impl_trait_in_assoc_type)]

extern crate alloc;

pub mod auth;
mod bump_future_;
mod context_;
mod controller_;
mod endpoint_;
mod error_boundary_;
mod extract_;
mod head_introspection_;
mod handler_;
mod header_param_;
mod metadata_;
mod middleware_;
mod observe_;
mod req_handler_target_;
mod route_param_;
mod route_params_;
mod router_;
mod scope_;
mod serve_handler_;

pub use bump_future_::{BumpFuture, bump_future_};

/// 本 crate 默认的请求级 bump：`BigPage<SegregatedFit>` + `Global`。
///
/// `BigPage` 允许单块跨页，`SegregatedFit` 负责页内空闲块选择；因此请求级 future /
/// 位置字符串 / 请求状态等任意大小的分配都走同一个 bump，不再需要 `Global` 兜底。
pub type DefaultBump = bumplist_alloc::BumpListAlloc<
    bumplist_alloc::BigPage<bumplist_alloc::SegregatedFit>,
    alloc::alloc::Global,
>;
pub use auth::{
    AuthCredentialSource, AuthCredentials, AuthDecision, AuthExtraction, AuthIdentity,
    AuthMiddleware, RequireAuth, SyncVerifier, TrAuthVerifier, clear_auth_token_cookie_header,
    extract_credentials, issue_auth_token_cookie_header,
};
/// 请求级取消句柄：直接复用 [`cantok_rs`] 的 `Copy` 令牌，其 `cancellation()` 返回具体
/// future 而非 `Box<dyn Future>`，因此不带 `Send` / `'static` 擦除负担。
pub use cantok_rs::CancellationToken as RequestCancel;
pub use cantok_rs::{CancellationFuture, CancellationSource};
pub use context_::{MptpContext, RouteResultKind};
pub use controller_::{ControllerBase, TrController, TrControllerContext};
pub use endpoint_::Endpoint;
pub use error_boundary_::{
    ErrorBoundaryMiddleware, ErrorResponse, InternalErrorResponder, TrErrorResponder,
};
pub use extract_::{App, Conn, ExtractionError, TrExtractionRejection, TrFromRequestParts};
pub use handler_::{HandlerFuture, TrEndpointHandler, TrEndpointHandlerBumpExt};
pub use head_introspection_::HeadIntrospectionMiddleware;
pub use header_param_::{HeaderParamError, TrFromHeaderParam};
pub use metadata_::EndpointMetadata;
pub use middleware_::{MiddlewareFuture, Pipeline, TrMiddleware, TrMiddlewareNext};
/// 访问方法集合：来自 [`mptp_smux`]，本 crate 不重复定义。
pub use mptp_smux::MethodSet;
/// 服务端框架错误类型由 [`mptp_smux`] 统一定义，这里转出方便中间件/处理器直接引用。
pub use mptp_smux::ServeError;
pub use observe_::{
    ActionName, ActionTraceEvent, ActionTraceMiddleware, REQUEST_ID_HEADER_NAME, RequestId,
    RequestIdMiddleware, RequestLogMiddleware, RequestLogRecord,
};
pub use req_handler_target_::ReqHandlerTarget;
pub use route_param_::{RouteParamError, TrFromRouteParam};
pub use route_params_::RouteParams;
pub use router_::{MatchOutcome, RadixRouter, RouteCandidates, TrRouteMatcher};
pub use scope_::{
    AppServices, ConnectionServices, RequestState, TrRequestState, TrSharedServices,
    TrSharedServicesExt,
};

/// 本 crate 依赖的外部 crate 转出，供下游不必逐条声明版本。
///
/// 这不是稳定的公共 API 面；下游需要时优先使用具体模块。
pub mod x_deps {
    pub use bumplist_alloc;
    pub use cantok_rs;
    pub use matchit_route;
    pub use mptp_smux;
    pub use mptp_smux::x_deps::*;
}

#[cfg(test)]
mod tests_ {
    use core::{
        future::Future,
        pin::pin,
        task::{Context, Poll, Waker},
    };

    use crate::{CancellationSource, RequestCancel, x_deps::abs_cancel::TrCancellationToken};

    /// 测试 re-export 的 `RequestCancel` 是 `Copy`，取消 future 与底层 source 共享信号。
    /// Test that the re-exported `RequestCancel` is `Copy` and its future shares the source.
    ///
    /// - 手段：从 source 派生令牌、断言 `Copy`、poll 取消 future 后再触发 `source.cancel()`。
    /// - 判断：取消前 future 为 `Pending`；取消后 `is_cancelled` 为 `true` 且 future `Ready`。
    ///
    /// - Means: derive a token, assert `Copy`, poll its cancellation future, then cancel.
    /// - Verdict: the future is `Pending` before cancellation and `Ready` after it.
    #[test]
    fn request_cancel_is_copy_and_shares_signal_() {
        fn assert_copy_<T: Copy>() {}
        assert_copy_::<RequestCancel<'static>>();

        fn assert_token_<T: TrCancellationToken>() {}
        assert_token_::<RequestCancel<'static>>();

        let source = CancellationSource::new();
        let token: RequestCancel<'_> = source.child_token();
        assert!(!token.is_cancelled());

        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);
        let mut wait = pin!(token.cancellation());
        assert!(matches!(wait.as_mut().poll(&mut cx), Poll::Pending));

        assert!(source.cancel());
        assert!(token.is_cancelled());
        assert!(matches!(wait.as_mut().poll(&mut cx), Poll::Ready(())));
    }
}
