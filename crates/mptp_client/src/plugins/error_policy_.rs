//! 通用错误策略槽位（预留扩展点）。
//!
//! 本 issue 只定义槽位与引擎调用点：策略观察逻辑操作最终的非取消错误并返回动作，
//! 当前唯一动作是 [`ErrorAction::Return`]。默认实现不改变任何行为；后续重试/退避/瞬态
//! 错误策略可以在不改变客户端泛型参数的前提下接入。
//!
//! # `error_policy_`: reserved generic error-policy slot
//!
//! This issue only defines the slot and the engine call point: the policy observes the
//! final non-cancellation error of a logical operation and returns an action; the only
//! action currently is [`ErrorAction::Return`]. The default implementation changes nothing,
//! and future retry/backoff/transient-error policies can plug in without changing the
//! client's generic parameters.

use core::alloc::AllocatorClone;

use crate::middleware::MptpErrorContext;

/// 错误策略返回的下一步动作。
///
/// The next action returned by an error policy.
///
/// # Examples
///
/// ```
/// use mptp_client::plugins::ErrorAction;
///
/// assert_eq!(ErrorAction::Return, ErrorAction::Return);
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ErrorAction {
    /// 返回当前错误（当前唯一动作）。
    ///
    /// Return the current error (currently the only action).
    Return,
}

/// 通用错误策略契约（预留）。
///
/// 策略只能通过上下文只读观察错误、按请求 Extensions 与计数；不能自行重试或改写错误。
///
/// The generic error-policy contract (reserved). A policy can only observe the error
/// read-only via the context, including per-request extensions and counters; it cannot
/// retry or rewrite the error itself.
///
/// # Examples
///
/// ```
/// #![feature(allocator_ext)]
///
/// use core::alloc::AllocatorClone;
///
/// use mptp_client::{
///     middleware::MptpErrorContext,
///     plugins::{ErrorAction, TrMptpErrorPolicy},
/// };
///
/// struct Noop_;
///
/// impl TrMptpErrorPolicy for Noop_ {
///     fn on_error<A>(&self, _context: &MptpErrorContext<'_, A>) -> ErrorAction
///     where
///         A: AllocatorClone,
///     {
///         ErrorAction::Return
///     }
/// }
/// ```
pub trait TrMptpErrorPolicy {
    /// 观察逻辑操作的最终非取消错误并返回动作。
    ///
    /// Observe the final non-cancellation error of a logical operation and return an
    /// action.
    fn on_error<A>(&self, context: &MptpErrorContext<'_, A>) -> ErrorAction
    where
        A: AllocatorClone;
}

impl<Policy> TrMptpErrorPolicy for &Policy
where
    Policy: TrMptpErrorPolicy + ?Sized,
{
    fn on_error<A>(&self, context: &MptpErrorContext<'_, A>) -> ErrorAction
    where
        A: AllocatorClone,
    {
        (*self).on_error(context)
    }
}

/// 永远返回当前错误的默认无操作策略。
///
/// The default no-op policy that always returns the current error.
///
/// # Examples
///
/// ```
/// use mptp_client::plugins::NoErrorPolicy;
///
/// let _ = NoErrorPolicy;
/// ```
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct NoErrorPolicy;

impl TrMptpErrorPolicy for NoErrorPolicy {
    fn on_error<A>(&self, _context: &MptpErrorContext<'_, A>) -> ErrorAction
    where
        A: AllocatorClone,
    {
        ErrorAction::Return
    }
}

#[cfg(test)]
mod tests_ {
    use alloc::alloc::Global;

    use super::*;
    use crate::{MptpClientError, middleware::MptpRequestExtensions};

    /// 测试默认错误策略与空策略均返回当前错误。
    /// Test that both the default and no-op error policies return the current error.
    ///
    /// - 手段：构造一个取消错误上下文，分别调用 `NoErrorPolicy` 与 `&NoErrorPolicy`。
    /// - 判断：动作均为 `ErrorAction::Return`。
    ///
    /// - Means: build a cancellation-error context and call `NoErrorPolicy` and
    ///   `&NoErrorPolicy`.
    /// - Verdict: both return `ErrorAction::Return`.
    #[test]
    fn no_error_policy_returns_() {
        let error: MptpClientError<Global> = MptpClientError::Cancelled;
        let extensions = MptpRequestExtensions::new_in(Global);
        let context = MptpErrorContext::new_(&error, &extensions, 0u32, 0u32, 0usize);
        assert_eq!(NoErrorPolicy.on_error(&context), ErrorAction::Return);
        let policy = &NoErrorPolicy;
        assert_eq!(
            TrMptpErrorPolicy::on_error(&policy, &context),
            ErrorAction::Return
        );
    }
}
