//! 中间件前置/后置阶段的请求、响应与错误上下文视图。
//!
//! 上下文只借用引擎拥有的一次逻辑操作状态：请求阶段给出可变头表与请求 Extensions，
//! 响应阶段给出可变回复前缀与同一份 Extensions，错误阶段给出只读错误与 Extensions。
//! 前置与后置之间不传递可变借用，因此 `next` 之后仍可安全访问最终结果。
//!
//! # `context_`: request/response/error context views for middleware
//!
//! Contexts borrow the engine-owned state of one logical operation: the request view
//! exposes mutable headers and extensions, the response view exposes the mutable response
//! prefix and the same extensions, and the error view exposes a read-only error plus the
//! extensions. No mutable borrow spans the two phases.

use core::alloc::AllocatorClone;

use alloc::alloc::Global;
use abs_mptp::{
    messaging::RequestReplayability,
    spec::{Status, StdHeaderKey, access_method::AccessMethod},
};
use mptp_wire::{Headers, ResponsePrefix};

use super::extensions_::MptpRequestExtensions;
use crate::{client_error_::MptpClientError, x_deps::{abs_mptp, mptp_wire}};

/// 逻辑请求进入时的中间件/初始化器上下文。
///
/// `host` 是连接级目标主机（若可从 Cookie 子系统获知），供按 host/path 的请求头规则
/// 匹配；`headers` 是当前请求模板的可变头表；`extensions` 跨重试与重定向保留。
///
/// Request-side context for middleware and request initialisers. `host` is the
/// connection-level target host (when known from the cookie subsystem) for host/path rules;
/// `headers` is the mutable header map of the request template; `extensions` survives
/// retries and redirects.
///
/// # Examples
///
/// ```
/// use mptp_client::middleware::MptpRequestExtensions;
///
/// // 请求扩展可以独立构造，也可在 on_request 中通过上下文写入。
/// let extensions = MptpRequestExtensions::new_in(std::alloc::Global);
/// assert!(extensions.is_empty());
/// ```
pub struct MptpRequestContext<'a, A = Global>
where
    A: AllocatorClone,
{
    /// 访问方法。
    method_: AccessMethod,

    /// 请求资源位置。
    location_: &'a str,

    /// 连接级目标主机（若已知）。
    host_: Option<&'a str>,

    /// 请求模板头表的可变借用。
    headers_: &'a mut Option<Headers<A>>,

    /// 调用方的可重放声明。
    replayability_: RequestReplayability,

    /// 请求模板的 allocator 句柄。
    alloc_: &'a A,

    /// 按请求扩展。
    extensions_: &'a mut MptpRequestExtensions<A>,

    /// 已进入的中间件条目计数（供链调度使用）。
    entered_: &'a mut usize,
}

impl<'a, A> MptpRequestContext<'a, A>
where
    A: AllocatorClone,
{
    /// 由引擎构造的请求上下文。
    ///
    /// Request context built by the client engine.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new_(
        method: AccessMethod,
        location: &'a str,
        host: Option<&'a str>,
        headers: &'a mut Option<Headers<A>>,
        replayability: RequestReplayability,
        alloc: &'a A,
        extensions: &'a mut MptpRequestExtensions<A>,
        entered: &'a mut usize,
    ) -> Self {
        MptpRequestContext {
            method_: method,
            location_: location,
            host_: host,
            headers_: headers,
            replayability_: replayability,
            alloc_: alloc,
            extensions_: extensions,
            entered_: entered,
        }
    }

    /// 本次请求的访问方法。
    ///
    /// The access method of this request.
    pub const fn method(&self) -> AccessMethod {
        self.method_
    }

    /// 本次请求的资源位置。
    ///
    /// The resource location of this request.
    pub fn location(&self) -> &'a str {
        self.location_
    }

    /// 连接级目标主机（若可获得）。
    ///
    /// The connection-level target host, when available.
    pub const fn host(&self) -> Option<&'a str> {
        self.host_
    }

    /// 调用方声明的可重放性。
    ///
    /// The replayability declared by the caller.
    pub const fn replayability(&self) -> RequestReplayability {
        self.replayability_
    }

    /// 当前请求头表；模板原本没有头时返回 `None`。
    ///
    /// The current header map, or `None` when the template had no headers.
    pub fn headers(&self) -> Option<&Headers<A>> {
        self.headers_.as_ref()
    }

    /// 可变的当前请求头表；模板原本没有头时现场创建。
    ///
    /// The mutable header map; an absent map is created on demand.
    pub fn headers_mut(&mut self) -> &mut Headers<A> {
        let alloc = self.alloc_.clone();
        self.headers_.get_or_insert_with(|| Headers::new_in(alloc))
    }

    /// 请求模板的 allocator 句柄副本。
    ///
    /// A copy of the request template's allocator handle.
    pub fn alloc(&self) -> A {
        self.alloc_.clone()
    }

    /// 当前请求是否声明了请求体。
    ///
    /// Whether the current request declares a body.
    pub fn declares_body(&self) -> bool {
        let Option::Some(headers) = self.headers_.as_ref() else {
            return false;
        };
        if let Option::Some(value) = headers.try_get_val(StdHeaderKey::Body_Size) {
            return value.as_num().is_some_and(|num| usize::from(num) > 0usize);
        }
        headers.is_chunked()
    }

    /// 按请求扩展的共享借用。
    ///
    /// A shared borrow of the per-request extensions.
    pub fn extensions(&self) -> &MptpRequestExtensions<A> {
        self.extensions_
    }

    /// 按请求扩展的可变借用。
    ///
    /// A mutable borrow of the per-request extensions.
    pub fn extensions_mut(&mut self) -> &mut MptpRequestExtensions<A> {
        self.extensions_
    }

    /// 记录一个中间件条目已进入前置阶段。
    ///
    /// Record that one middleware entry entered the request phase.
    pub(crate) fn note_entered_(&mut self) {
        *self.entered_ += 1usize;
    }
}

/// 逻辑响应确定后的中间件上下文。
///
/// 可读取/改写最终状态与回复头、访问跨重试保留的 Extensions，以及尝试/重定向计数。
///
/// Middleware context for a determined logical response. It can read or rewrite the final
/// status and response headers, access extensions retained across retries, and read the
/// attempt/redirect counters.
///
/// # Examples
///
/// ```
/// use mptp_client::middleware::MptpRequestExtensions;
///
/// let extensions = MptpRequestExtensions::new_in(std::alloc::Global);
/// assert_eq!(extensions.len(), 0usize);
/// ```
pub struct MptpResponseContext<'a, A = Global>
where
    A: AllocatorClone,
{
    /// 最终回复前缀的可变借用。
    prefix_: &'a mut ResponsePrefix<A>,

    /// 回复前缀/头表构造用 allocator 句柄。
    alloc_: A,

    /// 按请求扩展。
    extensions_: &'a mut MptpRequestExtensions<A>,

    /// 已完成的尝试次数。
    attempts_made_: u32,

    /// 已跟随的重定向跳数。
    redirect_hops_: u32,

    /// 尚可调度的已进入中间件条目数（供链逆序调度）。
    remaining_entered_: usize,
}

impl<'a, A> MptpResponseContext<'a, A>
where
    A: AllocatorClone,
{
    /// 由引擎构造的响应上下文。
    ///
    /// Response context built by the client engine.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new_(
        prefix: &'a mut ResponsePrefix<A>,
        alloc: A,
        extensions: &'a mut MptpRequestExtensions<A>,
        attempts_made: u32,
        redirect_hops: u32,
        remaining_entered: usize,
    ) -> Self {
        MptpResponseContext {
            prefix_: prefix,
            alloc_: alloc,
            extensions_: extensions,
            attempts_made_: attempts_made,
            redirect_hops_: redirect_hops,
            remaining_entered_: remaining_entered,
        }
    }

    /// 最终响应状态。
    ///
    /// The final response status.
    pub fn status(&self) -> Status {
        self.prefix_.status()
    }

    /// 最终响应头表；没有头时返回 `None`。
    ///
    /// The final response header map, or `None` when absent.
    pub fn headers(&self) -> Option<&Headers<A>> {
        self.prefix_.headers()
    }

    /// 最终响应头表的可变借用；没有头时现场创建。
    ///
    /// A mutable borrow of the final response header map, created on demand.
    pub fn headers_mut(&mut self) -> &mut Headers<A> {
        let alloc = self.alloc_.clone();
        self.prefix_.headers_mut(alloc)
    }

    /// 替换最终响应状态。
    ///
    /// Replace the final response status.
    pub fn set_status(&mut self, status: Status) {
        self.prefix_.set_status(status);
    }

    /// 整体替换最终响应头表；`None` 表示回复没有头。
    ///
    /// Replace the whole response header map; `None` means the response has no headers.
    pub fn set_headers(&mut self, headers: Option<Headers<A>>) {
        self.prefix_.set_headers(headers);
    }

    /// 按请求扩展的共享借用。
    ///
    /// A shared borrow of the per-request extensions.
    pub fn extensions(&self) -> &MptpRequestExtensions<A> {
        self.extensions_
    }

    /// 按请求扩展的可变借用。
    ///
    /// A mutable borrow of the per-request extensions.
    pub fn extensions_mut(&mut self) -> &mut MptpRequestExtensions<A> {
        self.extensions_
    }

    /// 已完成的尝试次数。
    ///
    /// The number of attempts made.
    pub const fn attempts_made(&self) -> u32 {
        self.attempts_made_
    }

    /// 已跟随的重定向跳数。
    ///
    /// The number of redirect hops followed.
    pub const fn redirect_hops(&self) -> u32 {
        self.redirect_hops_
    }

    /// 剩余可调度的已进入中间件条目数。
    ///
    /// Remaining entered middleware entries to dispatch.
    pub(crate) const fn remaining_entered_(&self) -> usize {
        self.remaining_entered_
    }

    /// 设置剩余可调度的已进入中间件条目数。
    ///
    /// Set the remaining entered middleware entries to dispatch.
    pub(crate) fn set_remaining_entered_(&mut self, remaining: usize) {
        self.remaining_entered_ = remaining;
    }
}

/// 逻辑操作以错误结束时的中间件上下文。
///
/// 错误只读观察；取消错误不触发错误钩子，避免延迟取消传播。
///
/// Middleware context when a logical operation ends with an error. The error is observed
/// read-only; cancellation does not invoke error hooks so cancellation propagates promptly.
///
/// # Examples
///
/// ```
/// use mptp_client::middleware::MptpRequestExtensions;
///
/// let extensions = MptpRequestExtensions::new_in(std::alloc::Global);
/// assert!(!extensions.contains::<u32>());
/// ```
pub struct MptpErrorContext<'a, A = Global>
where
    A: AllocatorClone,
{
    /// 最终错误。
    error_: &'a MptpClientError<A>,

    /// 按请求扩展。
    extensions_: &'a MptpRequestExtensions<A>,

    /// 已完成的尝试次数。
    attempts_made_: u32,

    /// 已跟随的重定向跳数。
    redirect_hops_: u32,

    /// 尚可调度的已进入中间件条目数（供链逆序调度）。
    remaining_entered_: usize,
}

impl<'a, A> MptpErrorContext<'a, A>
where
    A: AllocatorClone,
{
    /// 由引擎构造的错误上下文。
    ///
    /// Error context built by the client engine.
    pub(crate) fn new_(
        error: &'a MptpClientError<A>,
        extensions: &'a MptpRequestExtensions<A>,
        attempts_made: u32,
        redirect_hops: u32,
        remaining_entered: usize,
    ) -> Self {
        MptpErrorContext {
            error_: error,
            extensions_: extensions,
            attempts_made_: attempts_made,
            redirect_hops_: redirect_hops,
            remaining_entered_: remaining_entered,
        }
    }

    /// 最终错误。
    ///
    /// The final error.
    pub fn error(&self) -> &'a MptpClientError<A> {
        self.error_
    }

    /// 按请求扩展的共享借用。
    ///
    /// A shared borrow of the per-request extensions.
    pub fn extensions(&self) -> &'a MptpRequestExtensions<A> {
        self.extensions_
    }

    /// 已完成的尝试次数。
    ///
    /// The number of attempts made.
    pub const fn attempts_made(&self) -> u32 {
        self.attempts_made_
    }

    /// 已跟随的重定向跳数。
    ///
    /// The number of redirect hops followed.
    pub const fn redirect_hops(&self) -> u32 {
        self.redirect_hops_
    }

    /// 剩余可调度的已进入中间件条目数。
    ///
    /// Remaining entered middleware entries to dispatch.
    pub(crate) const fn remaining_entered_(&self) -> usize {
        self.remaining_entered_
    }

    /// 设置剩余可调度的已进入中间件条目数。
    ///
    /// Set the remaining entered middleware entries to dispatch.
    pub(crate) fn set_remaining_entered_(&mut self, remaining: usize) {
        self.remaining_entered_ = remaining;
    }
}
