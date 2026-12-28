//! 重定向策略：按 3xx 状态、Location 与已跟随的跳链返回动作。
//!
//! 策略只做决策；Location 校验、路径规范化、同方法重放、303 改无体 `View`、请求头/体
//! 重建、跳数/循环保护与取消全部由客户端引擎负责。默认策略为不跟随。
//!
//! # `redirect_`: redirect policy returning actions only
//!
//! The policy only decides. Location validation, path normalization, same-method replay,
//! 303 bodyless `View`, request rebuild, hop/loop protection and cancellation all belong
//! to the client engine. The default policy does not follow.

use abs_mptp::spec::Status;

use crate::x_deps::abs_mptp;

/// 建议的默认重定向上限（类似 reqwest / tower-http 的常见取值）。
///
/// Suggested default redirect limit, matching common reqwest / tower-http usage.
pub const DEFAULT_REDIRECT_LIMIT: u32 = 10u32;

/// 重定向策略返回的下一步动作。
///
/// The next action returned by a redirect policy.
///
/// # Examples
///
/// ```
/// use mptp_client::plugins::RedirectAction;
///
/// assert_eq!(RedirectAction::Return, RedirectAction::Return);
/// assert_eq!(RedirectAction::Stop, RedirectAction::Stop);
/// assert_eq!(RedirectAction::Error("too many redirects"), RedirectAction::Error("too many redirects"));
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RedirectAction {
    /// 不跟随，原样返回当前 3xx 响应（等同于默认策略）。
    ///
    /// Do not follow; return the current 3xx response unchanged (the default policy).
    Return,

    /// 请求跟随；引擎仍会执行全部硬门控与 Location 校验。
    ///
    /// Request following; the engine still enforces all hard gates and Location
    /// validation.
    Follow,

    /// 停止跟随链并返回当前 3xx 响应。
    ///
    /// Stop following and return the current 3xx response.
    Stop,

    /// 以策略错误终止逻辑操作。
    ///
    /// Abort the logical operation with a policy error.
    Error(&'static str),
}

/// 重定向策略的只读观察上下文。
///
/// `location` 是响应 `Location` 头的原始文本（缺失时为空串）；`target_location` 是校验
/// 通过并规范化后的同连接路径；`previous` 是已跟随的重定向目标链。
///
/// A read-only observation context for a redirect policy. `location` is the raw text of the
/// response `Location` header (empty when absent); `target_location` is the validated,
/// normalized same-connection path; `previous` is the chain of already-followed redirect
/// targets.
///
/// # Examples
///
/// ```
/// use mptp_client::plugins::RedirectContext;
///
/// fn assert_context<'a>(context: &RedirectContext<'a>) {
///     let _ = context.previous().len();
/// }
/// ```
pub struct RedirectContext<'a> {
    /// 3xx 响应状态。
    status_: Status,

    /// 原始 Location 文本。
    location_: &'a str,

    /// 校验并规范化后的目标路径。
    target_: Option<&'a str>,

    /// 已跟随的重定向目标链。
    previous_: &'a [&'a str],

    /// 已完成的尝试次数（含本次）。
    attempts_made_: u32,
}

impl<'a> RedirectContext<'a> {
    /// 由客户端引擎构造的观察上下文。
    ///
    /// Observation context built by the client engine.
    #[allow(dead_code)]
    pub(crate) const fn new_(
        status: Status,
        location: &'a str,
        target: Option<&'a str>,
        previous: &'a [&'a str],
        attempts_made: u32,
    ) -> Self {
        RedirectContext {
            status_: status,
            location_: location,
            target_: target,
            previous_: previous,
            attempts_made_: attempts_made,
        }
    }

    /// 3xx 响应状态。
    ///
    /// The 3xx response status.
    pub const fn status(&self) -> Status {
        self.status_
    }

    /// 响应 `Location` 头的原始文本；缺失时为空串。
    ///
    /// The raw `Location` header text, or an empty string when absent.
    pub const fn location(&self) -> &'a str {
        self.location_
    }

    /// 已校验并规范化的同连接目标路径；Location 缺失或非法时为 `None`。
    ///
    /// The validated, normalized same-connection target path, or `None` when Location is
    /// missing/invalid.
    pub const fn target_location(&self) -> Option<&'a str> {
        self.target_
    }

    /// 已跟随的重定向目标链。
    ///
    /// The chain of already-followed redirect targets.
    pub const fn previous(&self) -> &'a [&'a str] {
        self.previous_
    }

    /// 已完成的尝试次数（含本次）。
    ///
    /// The number of attempts made, including the current one.
    pub const fn attempts_made(&self) -> u32 {
        self.attempts_made_
    }
}

/// 重定向策略契约。
///
/// 实现只返回动作；不自行发起新请求、不修改请求、不管理跳数。上下文是非 allocator
/// 泛型的视图，方便用闭包实现自定义策略。
///
/// The redirect policy contract. Implementations return actions only; they never send new
/// requests, mutate requests or own hop budgets. The context is not allocator-generic so
/// custom policies can be written as closures.
///
/// # Examples
///
/// ```
/// use mptp_client::plugins::{
///     RedirectAction, RedirectContext, TrMptpRedirectPolicy,
/// };
///
/// struct InternalOnly_;
///
/// impl TrMptpRedirectPolicy for InternalOnly_ {
///     fn on_redirect(&self, context: &RedirectContext<'_>) -> RedirectAction {
///         if context.location().starts_with("/internal") {
///             RedirectAction::Stop
///         } else {
///             RedirectAction::Follow
///         }
///     }
/// }
/// ```
pub trait TrMptpRedirectPolicy {
    /// 根据当前 3xx 上下文返回下一步动作。
    ///
    /// Decide the next action from the current 3xx context.
    fn on_redirect(&self, context: &RedirectContext<'_>) -> RedirectAction;
}

impl<Policy> TrMptpRedirectPolicy for &Policy
where
    Policy: TrMptpRedirectPolicy + ?Sized,
{
    fn on_redirect(&self, context: &RedirectContext<'_>) -> RedirectAction {
        (*self).on_redirect(context)
    }
}

/// 内置重定向策略：默认不跟随，或最多跟随给定跳数。
///
/// `limited(max)` 在已跟随跳数达到 `max` 时返回
/// [`RedirectAction::Error`](\"too many redirects\")；`max == 0` 等价于不跟随。
///
/// The built-in redirect policy: no following by default, or at most a given number of
/// hops. `limited(max)` returns [`RedirectAction::Error`](\"too many redirects\") once the
/// number of followed hops reaches `max`; `max == 0` behaves like no-follow.
///
/// # Examples
///
/// ```
/// use mptp_client::plugins::RedirectPolicy;
///
/// let policy = RedirectPolicy::limited(10);
/// let _ = policy;
/// ```
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RedirectPolicy {
    /// 策略模式。
    mode_: RedirectMode_,
}

/// 内置重定向策略的模式。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum RedirectMode_ {
    /// 不跟随。
    #[default]
    None,

    /// 最多跟随给定跳数。
    Limited(u32),
}

impl RedirectPolicy {
    /// 不跟随任何 3xx。
    ///
    /// Do not follow any 3xx.
    pub const fn none() -> Self {
        RedirectPolicy {
            mode_: RedirectMode_::None,
        }
    }

    /// 最多跟随 `max` 跳；超过时返回策略错误。
    ///
    /// Follow at most `max` hops; exceeding it yields a policy error.
    pub const fn limited(max: u32) -> Self {
        RedirectPolicy {
            mode_: RedirectMode_::Limited(max),
        }
    }

    /// 用闭包构造自定义重定向策略。
    ///
    /// Build a custom redirect policy from a closure.
    pub fn custom<F>(policy: F) -> CustomRedirectPolicy<F>
    where
        F: for<'a, 'b> Fn(&'b RedirectContext<'a>) -> RedirectAction,
    {
        CustomRedirectPolicy { policy_: policy }
    }
}

impl TrMptpRedirectPolicy for RedirectPolicy {
    fn on_redirect(&self, context: &RedirectContext<'_>) -> RedirectAction {
        match self.mode_ {
            RedirectMode_::None => RedirectAction::Return,
            RedirectMode_::Limited(max) => {
                if max == 0u32 {
                    return RedirectAction::Return;
                }
                if context.previous().len() >= max as usize {
                    RedirectAction::Error("too many redirects")
                } else {
                    RedirectAction::Follow
                }
            }
        }
    }
}

/// 闭包实现的自定义重定向策略。
///
/// A custom redirect policy implemented by a closure.
///
/// # Examples
///
/// ```
/// use mptp_client::plugins::{RedirectAction, RedirectPolicy, RedirectContext};
///
/// let policy = RedirectPolicy::custom(|context: &RedirectContext<'_>| {
///     if context.previous().len() >= 5usize {
///         RedirectAction::Error("too many redirects")
///     } else if context.location().starts_with("/internal") {
///         RedirectAction::Stop
///     } else {
///         RedirectAction::Follow
///     }
/// });
/// let _ = policy;
/// ```
pub struct CustomRedirectPolicy<F> {
    /// 用户闭包。
    policy_: F,
}

impl<F> TrMptpRedirectPolicy for CustomRedirectPolicy<F>
where
    F: for<'a, 'b> Fn(&'b RedirectContext<'a>) -> RedirectAction,
{
    fn on_redirect(&self, context: &RedirectContext<'_>) -> RedirectAction {
        (self.policy_)(context)
    }
}

#[cfg(test)]
mod tests_ {
    use super::*;

    /// 测试默认策略不跟随、有限策略按历史跳数放行/报错。
    /// Test that the default policy does not follow and the limited policy allows/errors by
    /// history hop count.
    ///
    /// - 手段：对 none 与 limited(2) 分别传入零跳、两跳历史。
    /// - 判断：none 恒为 Return；limited 在零跳时 Follow、到达上限时 Error。
    ///
    /// - Means: feed none and limited(2) contexts with zero and two previous hops.
    /// - Verdict: none always returns Return; limited follows at zero hops and errors at the
    ///   limit.
    #[test]
    fn builtin_redirect_policies_() {
        let none = RedirectPolicy::none();
        let empty: [&str; 0] = [];
        let context = RedirectContext::new_(
            Status::MovedPermanently,
            "/new",
            Option::Some("/new"),
            &empty,
            1u32,
        );
        assert_eq!(none.on_redirect(&context), RedirectAction::Return);

        let limited = RedirectPolicy::limited(2u32);
        assert_eq!(limited.on_redirect(&context), RedirectAction::Follow);
        let history = ["/a", "/b"];
        let context = RedirectContext::new_(
            Status::Found,
            "/c",
            Option::Some("/c"),
            &history,
            3u32,
        );
        assert_eq!(
            limited.on_redirect(&context),
            RedirectAction::Error("too many redirects")
        );
        assert_eq!(RedirectPolicy::limited(0u32).on_redirect(&context), RedirectAction::Return);
    }

    /// 测试自定义闭包策略能读取状态、位置与历史。
    /// Test that a custom closure policy can read status, location and history.
    ///
    /// - 手段：用闭包拒绝 `/internal` 前缀并限制两跳，分别构造两种上下文。
    /// - 判断：内部路径返回 Stop，超限返回 Error，其余 Follow。
    ///
    /// - Means: write a closure rejecting `/internal` and limiting to two hops, then feed
    ///   two contexts.
    /// - Verdict: internal paths return Stop, over-limit returns Error, otherwise Follow.
    #[test]
    fn custom_redirect_policy_closure_() {
        let policy = RedirectPolicy::custom(|context: &RedirectContext<'_>| {
            if context.previous().len() >= 2usize {
                RedirectAction::Error("too many redirects")
            } else if context.location().starts_with("/internal") {
                RedirectAction::Stop
            } else {
                RedirectAction::Follow
            }
        });
        let empty: [&str; 0] = [];
        let internal = RedirectContext::new_(
            Status::SeeOther,
            "/internal/x",
            Option::Some("/internal/x"),
            &empty,
            1u32,
        );
        assert_eq!(policy.on_redirect(&internal), RedirectAction::Stop);
        let ok = RedirectContext::new_(
            Status::SeeOther,
            "/results",
            Option::Some("/results"),
            &empty,
            1u32,
        );
        assert_eq!(policy.on_redirect(&ok), RedirectAction::Follow);
    }
}
