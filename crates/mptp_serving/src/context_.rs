//! 请求上下文：把「方法 + 位置 + 路由参数 + 会话 + 作用域状态 + 路由派发视图」收拢到一个对象。
//!
//! [`MptpContext`] 对应 ASP.NET Core 的 `HttpContext`：处理器与中间件都通过它访问请求 /
//! 回复，不直接操作两个 channel 半边。会话是**借用**的（`mptp_smux` 的 servlet 拥有它），
//! 位置与路由参数借用调用方持有的 `location` 克隆，因此不会出现自引用。
//!
//! 作用域通过具体容器而不是类型参数传入：应用/连接共享服务来自
//! [`AppServices`] / [`ConnectionServices`]，请求事实来自每请求新建的 [`RequestState`]。
//!
//! 请求级取消令牌通过 `cancel_` 字段借用连接持有的取消源。
//!
//! ## 路由派发视图
//!
//! 分派器（[`super::serve_handler_`]）在构造上下文时把这次匹配的结果收进
//! [`RouteDispatch`]：结果类别 [`RouteResultKind`]、405 的允许方法集合、以及 405 时按
//! 路径枚举出的候选端点视图 [`RouteCandidates`](super::router_::RouteCandidates)。三者
//! 以只读访问器暴露：
//!
//! - [`MptpContext::route_kind`]：`Matched` / `MethodNotAllowed` / `Root`；
//! - [`MptpContext::route_allowed_methods`]：仅 405 非空，是路径上端点方法的并集（即
//!   `Allow` 头的值）；
//! - [`MptpContext::route_candidates`]：仅 405 且匹配器提供候选查询时可用；视图借用
//!   router 与 `location`，**不**执行任何 handler。
//!
//! 405 与 Root 虽然是框架结果，也同样经过中间件管线；它们使用空元数据的合成端点，
//! 端点级元数据（例如 `RequireAuth`）与组默认元数据**不**适用于它们。
//!
//! # `context_`: the per-request context
//!
//! `MptpContext` is the analogue of ASP.NET Core's `HttpContext`. The session is borrowed
//! (the servlet owns it); location and route params borrow the caller's `location` clone, so
//! there is no self-reference. Application/connection services and request state are passed
//! as concrete scoped containers, not as type parameters.
//!
//! The router dispatcher also records a read-only dispatch view: the result kind
//! ([`RouteResultKind`]), the 405 allowed method set, and — for 405 — the borrowed candidate
//! endpoint view ([`RouteCandidates`](super::router_::RouteCandidates)). 405 and root
//! fallbacks still run through the middleware pipeline with metadata-less synthetic
//! endpoints, so endpoint-level metadata such as `RequireAuth` does not apply to them.

use core::alloc::AllocatorClone;

use abs_buff::{TrBuffRead, buffer::TrConsumerState};
use abs_mptp::spec::{Status, access_method::AccessMethod};
use bumplist_alloc::TrBumpListAlloc;
use mptp_smux::{
    MethodSet,
    serving::{
        RequestBodyAsync, RequestSuffixAsync, ResponseBuilder, ServingSession,
        config::{ChannelRx, TrConfig},
    },
    x_deps::{abs_buff, abs_mptp},
};

use super::{
    RequestCancel,
    route_params_::RouteParams,
    router_::RouteCandidates,
    scope_::{AppServices, ConnectionServices, RequestState},
};
use crate::DefaultBump;

/// 本次请求的路由结果类别。
///
/// 由分派器（[`super::serve_handler_`]）在匹配后写入上下文，供中间件 / 处理器区分：
/// 命中端点、路径命中但没有任何端点接受当前方法（框架级 405）、还是路径未命中落到根
/// 兜底。405 与 Root 同样经过中间件管线，但它们使用空元数据的合成端点：端点级元数据
/// （例如 `RequireAuth`）与组默认元数据**不**适用于框架结果。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RouteResultKind {
    /// 路径 + 方法命中端点，管线末端运行该端点处理器。
    Matched,

    /// 路径命中但没有任何端点接受当前方法；管线末端是框架级 405 终端。
    MethodNotAllowed,

    /// 路径未命中任何规则；管线末端是根兜底处理器。
    Root,
}

/// 路由派发视图：分派器构造 [`MptpContext`] 时传入的只读路由结果。
///
/// 把「结果类别 + 允许方法集合 + 候选端点视图」收成一个结构体，避免
/// [`MptpContext::new_`] 再增加三个独立参数；上下文只通过
/// [`route_kind`](MptpContext::route_kind) /
/// [`route_allowed_methods`](MptpContext::route_allowed_methods) /
/// [`route_candidates`](MptpContext::route_candidates) 暴露。
///
/// 候选视图借用 router 与 `location`，因此与上下文的 `'f` 同寿；这也是它必须放在
/// `MptpContext` 字段而不是 [`RequestState`]（要求 `'static`）里的原因。
pub(crate) struct RouteDispatch<'f, C, B = DefaultBump>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    /// 本次请求的路由结果类别。
    kind_: RouteResultKind,

    /// 仅 `MethodNotAllowed` 时非空：该路径允许的方法并集（405 的 `Allow`）。
    allowed_methods_: MethodSet,

    /// 仅 `MethodNotAllowed` 时可能可用：路径命中的候选端点视图。
    candidates_: Option<RouteCandidates<'f, C, B>>,
}

impl<'f, C, B> RouteDispatch<'f, C, B>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    /// 由「结果类别 + 允许方法集合 + 候选端点视图」构造。
    pub(crate) fn new_(
        kind: RouteResultKind,
        allowed_methods: MethodSet,
        candidates: Option<RouteCandidates<'f, C, B>>,
    ) -> Self {
        RouteDispatch {
            kind_: kind,
            allowed_methods_: allowed_methods,
            candidates_: candidates,
        }
    }
}

/// 一次请求的上下文。
///
/// `'f` 是请求生命周期：会话借用、位置借用、路由参数、作用域状态借用都活到 `'f`。
///
/// 请求状态与端点元数据分工明确：元数据是**装配期声明**（鉴权策略、超时……），
/// [`RequestState`] 是**本请求的运行期事实**（已通过鉴权、主体是谁、配额余量……）。
pub struct MptpContext<'f, C, B = DefaultBump>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    /// 本次请求的方法。
    method_: AccessMethod,

    /// 本次请求自己的 bump：位置、请求级状态与 handler / 中间件 future 从它分配。
    ///
    /// context 持有它的所有权；衍生对象可以借 [`MptpContext::bump`]，需要相对独立时
    /// 用 [`MptpContext::bump_clone`] 克隆一个句柄。
    bump_: B,

    /// 本次请求的位置（借用调用方的克隆）。
    location_: &'f str,

    /// 零拷贝路径参数（借用调用方的克隆与路由表）。
    route_: RouteParams<'f>,

    /// 服务端会话（借用自 servlet）。
    session_: &'f mut ServingSession<C, B>,

    /// 连接作用域共享服务（共享借用）。
    connection_services_: &'f ConnectionServices<B>,

    /// 请求级运行期状态（可变借用）：中间件写入、处理器/提取器读取。
    request_state_: &'f mut RequestState<B>,

    /// 请求级取消句柄（`Copy` 令牌，借用连接持有的取消源）。
    cancel_: RequestCancel<'f>,

    /// 路由派发视图（结果类别 / 允许方法集合 / 候选端点视图）。
    route_dispatch_: RouteDispatch<'f, C, B>,
}

impl<'f, C, B> MptpContext<'f, C, B>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    /// 由「方法 + 位置 + 路由参数 + 会话 + 作用域 + 取消句柄 + 路由派发视图」构造。
    ///
    // 这是 crate 内唯一的装配点：全部输入就是一次请求的全部借用，拆成结构体只会把同一组
    // 借用再包一层，因此显式允许超参数。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new_(
        bump: B,
        method: AccessMethod,
        location: &'f str,
        route: RouteParams<'f>,
        session: &'f mut ServingSession<C, B>,
        connection_services: &'f ConnectionServices<B>,
        request_state: &'f mut RequestState<B>,
        cancel: RequestCancel<'f>,
        route_dispatch: RouteDispatch<'f, C, B>,
    ) -> Self {
        MptpContext {
            method_: method,
            bump_: bump,
            location_: location,
            route_: route,
            session_: session,
            connection_services_: connection_services,
            request_state_: request_state,
            cancel_: cancel,
            route_dispatch_: route_dispatch,
        }
    }

    /// 本次请求的方法。
    pub fn method(&self) -> AccessMethod {
        self.method_
    }

    /// 本次请求 bump 的借用句柄。
    ///
    /// 由 context 衍生的短命对象应优先用它：`&B` 满足 `AllocatorClone`，可以直接作为
    /// 前缀 / `Box` 的 allocator，且不会活得比 context 更久。
    pub fn bump(&self) -> &B {
        &self.bump_
    }

    /// 克隆一个拥有所有权的 bump 句柄。
    ///
    /// 需要让衍生对象（例如装箱后的 future）比 `&MptpContext` 活得更久时用它；克隆只
    /// 增加句柄引用计数，不重新申请页。
    pub fn bump_clone(&self) -> B {
        self.bump_.clone()
    }

    /// 本次请求的位置（canonical path）。
    ///
    /// 来自请求前缀的资源路径，由请求入口按协议统一规范化后交给路由与中间件；
    /// MPTP 的 `location` 不是 RFC 3986 request target，不解析其中的 scheme / authority。
    pub fn location(&self) -> &str {
        self.location_
    }

    /// 零拷贝路径参数。
    pub fn route(&self) -> &RouteParams<'f> {
        &self.route_
    }

    /// 本次请求的路由结果类别。
    ///
    /// 中间件可用它区分普通端点命中（[`RouteResultKind::Matched`]）、框架级 405
    /// （[`RouteResultKind::MethodNotAllowed`]）与根兜底（[`RouteResultKind::Root`]）。
    /// 后两者使用空元数据的合成端点，端点级 / 组默认元数据不适用于它们。
    pub fn route_kind(&self) -> RouteResultKind {
        self.route_dispatch_.kind_
    }

    /// 该路径允许的方法并集；仅 [`RouteResultKind::MethodNotAllowed`] 时非空。
    ///
    /// 其余结果类别返回 [`MethodSet::NONE`]。该集合是命中路径上全部端点方法集合的并集，
    /// 也是框架级 405 回复 `Allow` 头的值（静态路径并集，不是调用者感知集合）。
    pub fn route_allowed_methods(&self) -> MethodSet {
        self.route_dispatch_.allowed_methods_
    }

    /// 该路径命中的候选端点视图；不执行任何 handler。
    ///
    /// 仅 [`RouteResultKind::MethodNotAllowed`] 且匹配器实现了候选查询时为 `Some`；
    /// 普通命中与根兜底返回 `None`。视图借用 router 与 `location`、不分配；候选查询的
    /// 优先级与 `match_route` 一致，详见
    /// [`TrRouteMatcher::route_candidates`](crate::TrRouteMatcher::route_candidates)。
    pub fn route_candidates(&self) -> Option<&RouteCandidates<'f, C, B>> {
        self.route_dispatch_.candidates_.as_ref()
    }

    /// 请求头表（只读）。
    ///
    /// 处理器 / 中间件经它读取请求头（例如 `#[from_header]` 参数来源）；需要改写头表时用
    /// [`headers_mut`](Self::headers_mut)。
    pub fn headers(&self) -> &mptp_smux::Headers<B> {
        self.session_.headers()
    }

    /// 请求头表（可变）。
    ///
    /// 改写的是会话持有的请求头副本，**不**写回已经解码好的请求前缀；因此可以用它做
    /// 「中间件把规范化后的头交给后续处理器」这类请求内改写。
    pub fn headers_mut(&mut self) -> &mut mptp_smux::Headers<B> {
        self.session_.headers_mut()
    }

    /// 挂起的回复头（只读）。
    ///
    /// 这些头会在任意回复前缀写出前合并（含 401/403 短路与框架兜底 500）：
    /// `Set-Cookie` 追加，其余键只在前缀未包含该键时补充。
    pub fn pending_headers(&self) -> &mptp_smux::Headers<B> {
        self.session_.pending_headers()
    }

    /// 挂起的回复头（可变）。
    ///
    /// 中间件可在业务 handler 执行前暂存挑战头或 `Set-Cookie`，即使随后短路成 401/403
    /// 也会被写出。
    pub fn pending_headers_mut(&mut self) -> &mut mptp_smux::Headers<B> {
        self.session_.pending_headers_mut()
    }

    /// 本次请求是否已经写出回复前缀（即回复已经开始）。
    ///
    /// 供中间件 / 收尾逻辑判断「处理器是否真的回复了」：返回 `false` 说明还来得及写兜底
    /// 回复（Phase E 的兜底 500 依赖它）。判定复用会话的只读查询
    /// [`ServingSession::sent_response_prefix`]，装配期零成本。
    pub fn reply_written(&self) -> bool {
        self.session_.sent_response_prefix().is_some()
    }

    /// 只读会话视图。
    pub fn session(&self) -> &ServingSession<C, B> {
        self.session_
    }

    /// 可变会话视图（读请求体 / 写回复）。
    ///
    /// 这是逃逸口：多数处理器应优先用 [`req_body_async`](Self::req_body_async) /
    /// [`req_suffix_async`](Self::req_suffix_async) / [`response`](Self::response) 这些
    /// 一级 helper，只有需要会话层面的操作（如 `finish_async`、`take_parts`）时才用它。
    pub fn session_mut(&mut self) -> &mut ServingSession<C, B> {
        self.session_
    }

    /// 按请求前缀声明的体边界取请求体读视图。
    ///
    /// 委托 [`ServingSession::req_body_async`]：返回的 future 可 `.await` 得到
    /// `RequestBodyRead`，也可经 `may_cancel_with` 施加请求级取消令牌。
    ///
    /// # Errors
    ///
    /// `await` 后可能返回 [`mptp_smux::ServeError`]：会话状态不允许读体、请求前缀缺失或
    /// 底层传输读失败。
    pub fn req_body_async<'x>(&'x mut self) -> RequestBodyAsync<'x, 'x, C, B>
    where
        C: 'x,
        ChannelRx<C>: TrBuffRead<u8> + TrConsumerState,
    {
        self.session_.req_body_async()
    }

    /// 丢弃未读完的请求体，然后把接收半边当裸后缀流交出去。
    ///
    /// 委托 [`ServingSession::req_suffix_async`]；请求级的「先排空体、再读后缀」顺序由会话
    /// 保证，处理器不需要自己处理。
    ///
    /// # Errors
    ///
    /// `await` 后可能返回 [`mptp_smux::ServeError`]：会话状态不允许读后缀、请求前缀缺失或
    /// 排空请求体时传输失败。
    pub fn req_suffix_async<'x>(&'x mut self) -> RequestSuffixAsync<'x, 'x, C, B>
    where
        C: 'x,
        ChannelRx<C>: TrBuffRead<u8> + TrConsumerState,
    {
        self.session_.req_suffix_async()
    }

    /// 构造回复 helper（状态码 + 头 + 无体 / 定长体 / 分块体 / 后缀流）。
    ///
    /// 委托 [`ServingSession::response`]；前缀在 helper 被终结时才写出，因此在 `.await`
    /// 之前都可以继续加回复头。
    ///
    /// ```text
    /// ctx.response(Status::Ok).no_body_async().await?;
    /// ```
    pub fn response(&mut self, status: Status) -> ResponseBuilder<'_, C, B> {
        self.session_.response(status)
    }

    /// 应用作用域共享服务（跨连接存活）。
    pub fn app_services(&self) -> &AppServices<B> {
        self.connection_services_.app_services()
    }

    /// 连接作用域共享服务（随连接结束）。
    pub fn connection_services(&self) -> &ConnectionServices<B> {
        self.connection_services_
    }

    /// 请求级运行期状态（只读）。
    ///
    /// 处理器/提取器用它读取中间件写入的请求事实（例如鉴权通过后的主体、配额余量）。
    pub fn request_state(&self) -> &RequestState<B> {
        self.request_state_
    }

    /// 请求级运行期状态（可变）。
    ///
    /// 中间件用它写入本请求的运行期事实；处理器通常只读。状态随请求结束丢弃，不跨请求
    /// 共享，也不写回端点元数据。
    pub fn request_state_mut(&mut self) -> &mut RequestState<B> {
        self.request_state_
    }

    /// 请求级取消句柄（`Copy`）。
    ///
    /// 处理器 / 中间件用它派生子令牌，交给需要取消的 future（`may_cancel_with`）。
    pub fn cancel(&self) -> RequestCancel<'f> {
        self.cancel_
    }
}
