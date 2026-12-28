//! 通用客户端中间件 trait、组合链与默认 no-op 实现。
//!
//! 中间件按一次逻辑操作执行：`on_request` 按注册顺序运行一次，最终响应确定性后
//! `on_response` 按注册顺序的逆序运行一次，不可恢复错误时 `on_error` 逆序运行一次。
//! 内部认证重试与重定向不会重复触发这些钩子。前置阶段的短路会停止尚未进入的中间件；
//! 后置阶段只向已进入的条目派发。
//!
//! # `trait_`: generic client middleware, chain and no-op default
//!
//! Middleware runs once per logical operation: `on_request` in registration order, then
//! `on_response` in reverse order once the final response is determined (or `on_error`
//! for non-cancellation failures). Internal authentication retries and redirects do not
//! re-trigger the hooks. A request-phase short circuit stops not-yet-entered entries, and
//! post-phase hooks are dispatched only to entries that entered.

use core::alloc::AllocatorClone;

use abs_mptp::spec::Status;

use super::context_::{MptpErrorContext, MptpRequestContext, MptpResponseContext};
use crate::{client_error_::MptpClientError, x_deps::abs_mptp};

/// 请求前置阶段的决定。
///
/// The decision returned by a middleware's request phase.
///
/// # Examples
///
/// ```
/// use abs_mptp::spec::Status;
/// use mptp_client::middleware::MptpMiddlewareAction;
/// use mptp_client::x_deps::abs_mptp;
///
/// assert_eq!(MptpMiddlewareAction::Continue, MptpMiddlewareAction::Continue);
/// assert_ne!(
///     MptpMiddlewareAction::ShortCircuit(Status::Forbidden),
///     MptpMiddlewareAction::Continue
/// );
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MptpMiddlewareAction {
    /// 继续执行后续中间件与客户端引擎。
    ///
    /// Continue into the remaining middleware and the client engine.
    Continue,

    /// 短路：不发送请求，直接以给定状态合成最终响应。
    ///
    /// Short-circuit: send nothing and synthesize the final response with the given status.
    ShortCircuit(Status),
}

/// 通用客户端中间件契约。
///
/// 中间件只返回请求处理动作或改写上下文，不自行发送请求、不管理重试与重定向循环。
/// 方法对 allocator `A` 泛型，调用者可以选择自己的请求分配器。
///
/// The generic client middleware contract. A middleware only returns a request decision or
/// mutates the provided context; it never sends requests or owns retry/redirect loops.
/// Methods are generic over the request allocator `A`.
///
/// # Examples
///
/// ```
/// #![feature(allocator_ext)]
///
/// use mptp_client::{
///     middleware::{
///         MptpMiddlewareAction, MptpRequestContext, TrMptpClientMiddleware,
///     },
///     MptpClientError,
/// };
///
/// struct TagMiddleware;
///
/// impl TrMptpClientMiddleware for TagMiddleware {
///     fn on_request<A>(
///         &self,
///         request: &mut MptpRequestContext<'_, A>,
///     ) -> Result<MptpMiddlewareAction, MptpClientError<A>>
///     where
///         A: core::alloc::AllocatorClone,
///     {
///         request.extensions_mut().insert(7u32);
///         Ok(MptpMiddlewareAction::Continue)
///     }
/// }
/// ```
pub trait TrMptpClientMiddleware {
    /// 本中间件在一次逻辑链中占用的条目数；组合链会自动求和。
    ///
    /// Number of entries this middleware occupies in a logical chain; composite chains sum
    /// this automatically.
    const ENTRY_COUNT: usize = 1usize;

    /// 逻辑请求开始时调用，可按注册顺序修改请求/Extensions 或短路。
    ///
    /// Called at the start of a logical request in registration order; may mutate the
    /// request/extensions or short-circuit.
    fn on_request<A>(
        &self,
        request: &mut MptpRequestContext<'_, A>,
    ) -> Result<MptpMiddlewareAction, MptpClientError<A>>
    where
        A: AllocatorClone;

    /// 最终响应确定后按逆序调用，可观察或改写最终状态与回复头。
    ///
    /// Called in reverse order after the final response is determined; may observe or
    /// rewrite the final status and response headers.
    fn on_response<A>(
        &self,
        _response: &mut MptpResponseContext<'_, A>,
    ) -> Result<(), MptpClientError<A>>
    where
        A: AllocatorClone,
    {
        Result::Ok(())
    }

    /// 逻辑操作以非取消错误结束时按逆序调用，只读观察错误与 Extensions。
    ///
    /// Called in reverse order when a logical operation ends with a non-cancellation error;
    /// observes the error and extensions read-only.
    fn on_error<A>(
        &self,
        _error: &MptpErrorContext<'_, A>,
    ) -> Result<(), MptpClientError<A>>
    where
        A: AllocatorClone,
    {
        Result::Ok(())
    }

    /// 引擎前置调度入口：默认实现先记录进入再调用 [`Self::on_request`]。
    ///
    /// Engine request-dispatch entry: the default records entry before calling
    /// [`Self::on_request`].
    #[doc(hidden)]
    fn dispatch_request<A>(
        &self,
        request: &mut MptpRequestContext<'_, A>,
    ) -> Result<MptpMiddlewareAction, MptpClientError<A>>
    where
        A: AllocatorClone,
    {
        request.note_entered_();
        self.on_request(request)
    }

    /// 引擎后置调度入口：默认直接调用 [`Self::on_response`]。
    ///
    /// Engine response-dispatch entry: defaults to [`Self::on_response`].
    #[doc(hidden)]
    fn dispatch_response<A>(
        &self,
        response: &mut MptpResponseContext<'_, A>,
    ) -> Result<(), MptpClientError<A>>
    where
        A: AllocatorClone,
    {
        self.on_response(response)
    }

    /// 引擎错误调度入口：默认直接调用 [`Self::on_error`]。
    ///
    /// Engine error-dispatch entry: defaults to [`Self::on_error`].
    #[doc(hidden)]
    fn dispatch_error<A>(
        &self,
        error: &mut MptpErrorContext<'_, A>,
    ) -> Result<(), MptpClientError<A>>
    where
        A: AllocatorClone,
    {
        self.on_error(error)
    }
}

impl<Middleware> TrMptpClientMiddleware for &Middleware
where
    Middleware: TrMptpClientMiddleware + ?Sized,
{
    const ENTRY_COUNT: usize = Middleware::ENTRY_COUNT;

    fn on_request<A>(
        &self,
        request: &mut MptpRequestContext<'_, A>,
    ) -> Result<MptpMiddlewareAction, MptpClientError<A>>
    where
        A: AllocatorClone,
    {
        (*self).on_request(request)
    }

    fn on_response<A>(
        &self,
        response: &mut MptpResponseContext<'_, A>,
    ) -> Result<(), MptpClientError<A>>
    where
        A: AllocatorClone,
    {
        (*self).on_response(response)
    }

    fn on_error<A>(
        &self,
        error: &MptpErrorContext<'_, A>,
    ) -> Result<(), MptpClientError<A>>
    where
        A: AllocatorClone,
    {
        (*self).on_error(error)
    }

    fn dispatch_request<A>(
        &self,
        request: &mut MptpRequestContext<'_, A>,
    ) -> Result<MptpMiddlewareAction, MptpClientError<A>>
    where
        A: AllocatorClone,
    {
        (*self).dispatch_request(request)
    }

    fn dispatch_response<A>(
        &self,
        response: &mut MptpResponseContext<'_, A>,
    ) -> Result<(), MptpClientError<A>>
    where
        A: AllocatorClone,
    {
        (*self).dispatch_response(response)
    }

    fn dispatch_error<A>(
        &self,
        error: &mut MptpErrorContext<'_, A>,
    ) -> Result<(), MptpClientError<A>>
    where
        A: AllocatorClone,
    {
        (*self).dispatch_error(error)
    }
}

/// 不做任何事情的默认中间件。
///
/// 不占用条目、不修改上下文，前置始终继续，后置与错误钩子为空。
///
/// The default no-op middleware. It occupies no entry, mutates nothing, always continues
/// the request phase, and has empty response/error hooks.
///
/// # Examples
///
/// ```
/// use mptp_client::middleware::{NoClientMiddleware, TrMptpClientMiddleware};
///
/// assert_eq!(NoClientMiddleware.entry_count_(), 0usize);
/// ```
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct NoClientMiddleware;

impl NoClientMiddleware {
    /// 本默认中间件占用的链条目数（恒为零）。
    ///
    /// The chain entry count of this default middleware (always zero).
    pub const fn entry_count_(&self) -> usize {
        <Self as TrMptpClientMiddleware>::ENTRY_COUNT
    }
}

impl TrMptpClientMiddleware for NoClientMiddleware {
    const ENTRY_COUNT: usize = 0usize;

    fn on_request<A>(
        &self,
        _request: &mut MptpRequestContext<'_, A>,
    ) -> Result<MptpMiddlewareAction, MptpClientError<A>>
    where
        A: AllocatorClone,
    {
        Result::Ok(MptpMiddlewareAction::Continue)
    }

    fn dispatch_request<A>(
        &self,
        _request: &mut MptpRequestContext<'_, A>,
    ) -> Result<MptpMiddlewareAction, MptpClientError<A>>
    where
        A: AllocatorClone,
    {
        Result::Ok(MptpMiddlewareAction::Continue)
    }
}

/// 两个中间件/链的组合：`First` 先注册、先进入，`Second` 后注册、后进入。
///
/// 前置按 First → Second 顺序执行，遇到短路停止；后置与错误钩子按 Second → First
/// 逆序执行，并只派发到实际进入过的条目。
///
/// A composition of two middlewares/chains: `First` is registered/entered first and
/// `Second` second. The request phase runs First → Second and stops on a short circuit;
/// post/error hooks run Second → First and only reach entries that actually entered.
///
/// # Examples
///
/// ```
/// use mptp_client::middleware::{MptpMiddlewareChain, NoClientMiddleware};
///
/// let chain = MptpMiddlewareChain::new(NoClientMiddleware, NoClientMiddleware);
/// assert_eq!(
///     <MptpMiddlewareChain<NoClientMiddleware, NoClientMiddleware> as mptp_client::middleware::TrMptpClientMiddleware>::ENTRY_COUNT,
///     0usize
/// );
/// ```
pub struct MptpMiddlewareChain<First, Second> {
    /// 先注册的外层中间件/链。
    first_: First,

    /// 后注册的内层中间件/链。
    second_: Second,
}

impl<First, Second> MptpMiddlewareChain<First, Second> {
    /// 按注册顺序组合两个中间件/链。
    ///
    /// Compose two middlewares/chains in registration order.
    pub const fn new(first: First, second: Second) -> Self {
        MptpMiddlewareChain {
            first_: first,
            second_: second,
        }
    }

    /// 逆序派发响应钩子到已进入的条目。
    fn dispatch_response_impl_<A>(
        &self,
        response: &mut MptpResponseContext<'_, A>,
    ) -> Result<(), MptpClientError<A>>
    where
        A: AllocatorClone,
        First: TrMptpClientMiddleware,
        Second: TrMptpClientMiddleware,
    {
        let total = response.remaining_entered_();
        if total == 0usize {
            return Result::Ok(());
        }
        let first_count = First::ENTRY_COUNT;
        let second_count = Second::ENTRY_COUNT;
        let second_entered = total.saturating_sub(first_count).min(second_count);
        let first_entered = total.min(first_count);
        if second_entered > 0usize {
            response.set_remaining_entered_(second_entered);
            self.second_.dispatch_response(response)?;
        }
        if first_entered > 0usize {
            response.set_remaining_entered_(first_entered);
            self.first_.dispatch_response(response)?;
        }
        Result::Ok(())
    }

    /// 逆序派发错误钩子到已进入的条目。
    fn dispatch_error_impl_<A>(
        &self,
        error: &mut MptpErrorContext<'_, A>,
    ) -> Result<(), MptpClientError<A>>
    where
        A: AllocatorClone,
        First: TrMptpClientMiddleware,
        Second: TrMptpClientMiddleware,
    {
        let total = error.remaining_entered_();
        if total == 0usize {
            return Result::Ok(());
        }
        let first_count = First::ENTRY_COUNT;
        let second_count = Second::ENTRY_COUNT;
        let second_entered = total.saturating_sub(first_count).min(second_count);
        let first_entered = total.min(first_count);
        if second_entered > 0usize {
            error.set_remaining_entered_(second_entered);
            self.second_.dispatch_error(error)?;
        }
        if first_entered > 0usize {
            error.set_remaining_entered_(first_entered);
            self.first_.dispatch_error(error)?;
        }
        Result::Ok(())
    }
}

impl<First, Second> TrMptpClientMiddleware for MptpMiddlewareChain<First, Second>
where
    First: TrMptpClientMiddleware,
    Second: TrMptpClientMiddleware,
{
    const ENTRY_COUNT: usize = First::ENTRY_COUNT + Second::ENTRY_COUNT;

    fn on_request<A>(
        &self,
        request: &mut MptpRequestContext<'_, A>,
    ) -> Result<MptpMiddlewareAction, MptpClientError<A>>
    where
        A: AllocatorClone,
    {
        let action = self.first_.dispatch_request(request)?;
        if matches!(action, MptpMiddlewareAction::ShortCircuit(_)) {
            return Result::Ok(action);
        }
        self.second_.dispatch_request(request)
    }

    fn on_response<A>(
        &self,
        response: &mut MptpResponseContext<'_, A>,
    ) -> Result<(), MptpClientError<A>>
    where
        A: AllocatorClone,
    {
        self.dispatch_response_impl_(response)
    }

    fn dispatch_request<A>(
        &self,
        request: &mut MptpRequestContext<'_, A>,
    ) -> Result<MptpMiddlewareAction, MptpClientError<A>>
    where
        A: AllocatorClone,
    {
        self.on_request(request)
    }

    fn dispatch_response<A>(
        &self,
        response: &mut MptpResponseContext<'_, A>,
    ) -> Result<(), MptpClientError<A>>
    where
        A: AllocatorClone,
    {
        self.dispatch_response_impl_(response)
    }

    fn dispatch_error<A>(
        &self,
        error: &mut MptpErrorContext<'_, A>,
    ) -> Result<(), MptpClientError<A>>
    where
        A: AllocatorClone,
    {
        self.dispatch_error_impl_(error)
    }
}

#[cfg(test)]
mod tests_ {
    use alloc::{string::String, vec::Vec};
    use core::cell::RefCell;

    use std::rc::Rc;

    use super::*;
    use crate::{
        middleware::{MptpMiddlewareAction, MptpRequestContext},
        x_deps::{abs_mptp, mptp_wire},
    };

    type Events_ = Rc<RefCell<Vec<String>>>;

    /// 测试中间件前置按注册顺序、后置按逆序执行且共享 Extensions。
    /// Test that middleware runs request phase in registration order and response phase in
    /// reverse order while sharing extensions.
    ///
    /// - 手段：组合两个记录事件的中间件，在请求前置写入扩展并在响应后置读取。
    /// - 判断：事件顺序为 `a-pre, b-pre, b-post, a-post`，且后置能读到共享扩展。
    ///
    /// - Means: compose two recording middlewares, write an extension in the request phase
    ///   and read it in the response phase.
    /// - Verdict: events are `a-pre, b-pre, b-post, a-post` and the post phase sees the
    ///   shared extension.
    #[test]
    fn chain_runs_onion_order_() {
        struct Recorder_ {
            name_: &'static str,
            events_: Events_,
        }

        impl TrMptpClientMiddleware for Recorder_ {
            fn on_request<A>(
                &self,
                request: &mut MptpRequestContext<'_, A>,
            ) -> Result<MptpMiddlewareAction, MptpClientError<A>>
            where
                A: AllocatorClone,
            {
                self.events_.borrow_mut().push(alloc::format!("{}-pre", self.name_));
                if self.name_ == "a" {
                    request.extensions_mut().insert(5u32);
                }
                Result::Ok(MptpMiddlewareAction::Continue)
            }

            fn on_response<A>(
                &self,
                response: &mut MptpResponseContext<'_, A>,
            ) -> Result<(), MptpClientError<A>>
            where
                A: AllocatorClone,
            {
                let seen = response.extensions().get::<u32>().copied();
                assert_eq!(seen, Some(5u32));
                self.events_.borrow_mut().push(alloc::format!("{}-post", self.name_));
                Result::Ok(())
            }
        }

        let events = Rc::new(RefCell::new(Vec::new()));
        let chain = MptpMiddlewareChain::new(
            Recorder_ {
                name_: "a",
                events_: events.clone(),
            },
            Recorder_ {
                name_: "b",
                events_: events.clone(),
            },
        );
        let mut template = Option::Some(mptp_wire::Headers::new_in(
            std::alloc::Global,
        ));
        let alloc = std::alloc::Global;
        let mut extensions = crate::middleware::MptpRequestExtensions::new_in(alloc);
        let mut entered = 0usize;
        {
            let mut request = MptpRequestContext::new_(
                abs_mptp::spec::access_method::AccessMethod::View,
                "/",
                Option::None,
                &mut template,
                abs_mptp::messaging::RequestReplayability::NonReplayable,
                &alloc,
                &mut extensions,
                &mut entered,
            );
            let action = chain.dispatch_request(&mut request).expect("前置应成功");
            assert_eq!(action, MptpMiddlewareAction::Continue);
        }
        assert_eq!(entered, 2usize);
        let mut prefix = mptp_wire::ResponsePrefix::new(abs_mptp::spec::Status::Ok);
        let remaining_entered =
            <MptpMiddlewareChain<Recorder_, Recorder_> as TrMptpClientMiddleware>::ENTRY_COUNT;
        {
            let mut response = MptpResponseContext::new_(
                &mut prefix,
                alloc,
                &mut extensions,
                1u32,
                0u32,
                remaining_entered,
            );
            chain.dispatch_response(&mut response).expect("后置应成功");
        }
        assert_eq!(
            events.borrow().as_slice(),
            &[
                String::from("a-pre"),
                String::from("b-pre"),
                String::from("b-post"),
                String::from("a-post")
            ]
        );
    }

    /// 测试前置短路会停止后续中间件且只向后置派发已进入条目。
    /// Test that a request short circuit stops later middleware and dispatches post hooks
    /// only to entries that entered.
    ///
    /// - 手段：先放一个记录中间件，再放一个返回短路的中间件，组合执行前置与后置。
    /// - 判断：只出现外层的前置与后置，短路中间件之后的条目没有执行。
    ///
    /// - Means: combine a recording middleware with a short-circuiting middleware, then run
    ///   request and response phases.
    /// - Verdict: only the outer middleware's pre/post hooks run; entries after the short
    ///   circuit are skipped.
    #[test]
    fn short_circuit_stops_later_entries_() {
        struct Short_;
        impl TrMptpClientMiddleware for Short_ {
            fn on_request<A>(
                &self,
                _request: &mut MptpRequestContext<'_, A>,
            ) -> Result<MptpMiddlewareAction, MptpClientError<A>>
            where
                A: AllocatorClone,
            {
                Result::Ok(MptpMiddlewareAction::ShortCircuit(
                    abs_mptp::spec::Status::Forbidden,
                ))
            }

            fn on_response<A>(
                &self,
                response: &mut MptpResponseContext<'_, A>,
            ) -> Result<(), MptpClientError<A>>
            where
                A: AllocatorClone,
            {
                response.set_status(abs_mptp::spec::Status::Ok);
                Result::Ok(())
            }
        }
        struct Observe_ {
            events_: Events_,
        }
        impl TrMptpClientMiddleware for Observe_ {
            fn on_request<A>(
                &self,
                _request: &mut MptpRequestContext<'_, A>,
            ) -> Result<MptpMiddlewareAction, MptpClientError<A>>
            where
                A: AllocatorClone,
            {
                self.events_.borrow_mut().push(String::from("pre"));
                Result::Ok(MptpMiddlewareAction::Continue)
            }
            fn on_response<A>(
                &self,
                _response: &mut MptpResponseContext<'_, A>,
            ) -> Result<(), MptpClientError<A>>
            where
                A: AllocatorClone,
            {
                self.events_.borrow_mut().push(String::from("post"));
                Result::Ok(())
            }
        }
        let events = Rc::new(RefCell::new(Vec::new()));
        let outer = Observe_ {
            events_: events.clone(),
        };
        let inner_chain = MptpMiddlewareChain::new(Short_, Observe_ {
            events_: events.clone(),
        });
        let chain = MptpMiddlewareChain::new(outer, inner_chain);
        let mut template = Option::None;
        let alloc = std::alloc::Global;
        let mut extensions = crate::middleware::MptpRequestExtensions::new_in(alloc);
        let mut entered = 0usize;
        {
            let mut request = MptpRequestContext::new_(
                abs_mptp::spec::access_method::AccessMethod::View,
                "/",
                Option::None,
                &mut template,
                abs_mptp::messaging::RequestReplayability::NonReplayable,
                &alloc,
                &mut extensions,
                &mut entered,
            );
            let action = chain.dispatch_request(&mut request).expect("前置应成功");
            assert_eq!(
                action,
                MptpMiddlewareAction::ShortCircuit(abs_mptp::spec::Status::Forbidden)
            );
        }
        assert_eq!(entered, 2usize);
        let mut prefix = mptp_wire::ResponsePrefix::new(abs_mptp::spec::Status::Forbidden);
        {
            let mut response = MptpResponseContext::new_(
                &mut prefix,
                alloc,
                &mut extensions,
                0u32,
                0u32,
                2usize,
            );
            chain.dispatch_response(&mut response).expect("后置应成功");
        }
        assert_eq!(prefix.status(), abs_mptp::spec::Status::Ok);
        assert_eq!(
            events.borrow().as_slice(),
            &[String::from("pre"), String::from("post")]
        );
    }
}
