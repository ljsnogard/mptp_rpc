//! 请求上下文：把「方法 + 位置 + 路由参数 + 会话 + 作用域状态」收拢到一个对象。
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
//! # `context_`: the per-request context
//!
//! `MptpContext` is the analogue of ASP.NET Core's `HttpContext`. The session is borrowed
//! (the servlet owns it); location and route params borrow the caller's `location` clone, so
//! there is no self-reference. Application/connection services and request state are passed
//! as concrete scoped containers, not as type parameters.

use core::alloc::AllocatorClone;

use abs_buff::{TrBuffRead, buffer::TrConsumerState};
use abs_mptp::spec::{Status, access_method::AccessMethod};
use bumplist_alloc::TrBumpListAlloc;
use mptp_smux::{
    serving::{
        RequestBodyAsync, RequestSuffixAsync, ResponseBuilder, ServingSession,
        config::{ChannelRx, TrConfig},
    },
    x_deps::{abs_buff, abs_mptp},
};

use crate::DefaultBump;

use super::{
    RequestCancel,
    route_params_::RouteParams,
    scope_::{AppServices, ConnectionServices, RequestState},
};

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

    /// 应用作用域共享服务（共享借用）。
    app_services_: &'f AppServices<B>,

    /// 连接作用域共享服务（共享借用）。
    connection_services_: &'f ConnectionServices<B>,

    /// 请求级运行期状态（可变借用）：中间件写入、处理器/提取器读取。
    request_state_: &'f mut RequestState<B>,

    /// 请求级取消句柄（`Copy` 令牌，借用连接持有的取消源）。
    cancel_: RequestCancel<'f>,
}

impl<'f, C, B> MptpContext<'f, C, B>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    /// 由「方法 + 位置 + 路由参数 + 会话 + 作用域 + 取消句柄」构造。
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
        app_services: &'f AppServices<B>,
        connection_services: &'f ConnectionServices<B>,
        request_state: &'f mut RequestState<B>,
        cancel: RequestCancel<'f>,
    ) -> Self {
        MptpContext {
            method_: method,
            bump_: bump,
            location_: location,
            route_: route,
            session_: session,
            app_services_: app_services,
            connection_services_: connection_services,
            request_state_: request_state,
            cancel_: cancel,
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
        self.app_services_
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
