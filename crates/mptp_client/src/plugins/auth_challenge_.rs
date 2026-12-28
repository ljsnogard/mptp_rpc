//! 认证挑战策略：只返回动作，由客户端引擎决定获取凭据与重试。
//!
//! 策略看到回复状态与凭据插件解码出的挑战，返回“返回当前响应”或“获取凭据后重试”。
//! 策略不依赖 cookie jar、不自行登录、不管理重试预算；客户端引擎统一执行硬门控
//!（可重放、请求体已捕获、非流式、未开始后缀、尚未用过认证恢复、取消）。
//!
//! # `auth_challenge_`: auth-challenge policy returning actions only
//!
//! A policy sees the response status and the challenge decoded by the credential plugin
//! and returns either “return the current response” or “acquire a credential and retry”.
//! It does not touch the cookie jar, log in, or manage retry budgets; the client engine
//! enforces replayability, body capture, streaming, suffix, budget and cancellation gates.

use abs_mptp::{
    auth::{AuthChallengeError, TrAuthChallenge},
    spec::Status,
};

use crate::x_deps::abs_mptp;

/// 认证挑战策略返回的下一步动作。
///
/// The next action returned by an auth-challenge policy.
///
/// # Examples
///
/// ```
/// use mptp_client::plugins::AuthChallengeAction;
///
/// assert_eq!(AuthChallengeAction::Return, AuthChallengeAction::Return);
/// assert_ne!(
///     AuthChallengeAction::Return,
///     AuthChallengeAction::AcquireCredentialThenRetry
/// );
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AuthChallengeAction {
    /// 不恢复，返回当前响应（例如 401/403 原样交给调用者）。
    ///
    /// Do not recover; return the current response (for example the 401/403) to the
    /// caller.
    Return,

    /// 通过 credential 子系统获取/刷新凭据，然后由引擎重试一次（受硬门控约束）。
    ///
    /// Acquire/refresh a credential through the credential subsystem and retry once in the
    /// engine, subject to the hard gates.
    AcquireCredentialThenRetry,
}

/// 认证挑战策略的只读观察上下文。
///
/// 只在凭据插件确实观察到挑战时构造；挑战类型由凭据子系统决定。
///
/// A read-only observation context for an auth-challenge policy. It is only constructed
/// when the credential plugin actually observed a challenge; the challenge type is owned
/// by the credential subsystem.
///
/// # Examples
///
/// ```
/// use mptp_client::plugins::AuthChallengeAction;
///
/// let action = AuthChallengeAction::Return;
/// assert_eq!(action, AuthChallengeAction::Return);
/// ```
pub struct AuthChallengeContext<'a, C>
where
    C: TrAuthChallenge + ?Sized,
{
    /// 响应状态。
    status_: Status,

    /// 凭据插件解码出的认证挑战。
    challenge_: &'a C,

    /// 已完成的尝试次数。
    attempts_made_: u32,

    /// 已跟随的重定向跳数。
    redirect_hops_: u32,
}

impl<'a, C> AuthChallengeContext<'a, C>
where
    C: TrAuthChallenge + ?Sized,
{
    /// 由客户端引擎构造的观察上下文。
    ///
    /// Observation context built by the client engine.
    pub(crate) const fn new_(
        status: Status,
        challenge: &'a C,
        attempts_made: u32,
        redirect_hops: u32,
    ) -> Self {
        AuthChallengeContext {
            status_: status,
            challenge_: challenge,
            attempts_made_: attempts_made,
            redirect_hops_: redirect_hops,
        }
    }

    /// 本响应的状态码。
    ///
    /// The status code of this response.
    pub const fn status(&self) -> Status {
        self.status_
    }

    /// 凭据插件解码出的挑战。
    ///
    /// The challenge decoded by the credential plugin.
    pub fn challenge(&self) -> &'a C {
        self.challenge_
    }

    /// 已完成的尝试次数（含本次）。
    ///
    /// The number of attempts made, including the current one.
    pub const fn attempts_made(&self) -> u32 {
        self.attempts_made_
    }

    /// 已跟随的重定向跳数。
    ///
    /// The number of redirect hops followed.
    pub const fn redirect_hops(&self) -> u32 {
        self.redirect_hops_
    }
}

/// 认证挑战策略契约。
///
/// 实现只返回动作；不发送请求、不获取凭据、不管理循环。方法对挑战类型 `C` 泛型，因此
/// 不要求凭据插件暴露固定的挑战类型或 trait 对象。
///
/// The auth-challenge policy contract. Implementations return an action only: they never
/// send requests, acquire credentials or own loops. The method is generic over the
/// challenge type `C`, so the credential plugin does not need to expose a fixed challenge
/// type or a trait object.
///
/// # Examples
///
/// ```
/// use abs_mptp::auth::AuthChallengeError;
/// use mptp_client::{
///     plugins::{
///         AuthChallengeAction, AuthChallengeContext, TrMptpAuthChallengePolicy,
///     },
///     x_deps::abs_mptp,
/// };
///
/// struct OnlyChat_;
///
/// impl TrMptpAuthChallengePolicy for OnlyChat_ {
///     fn on_auth_challenge<C>(
///         &self,
///         context: &AuthChallengeContext<'_, C>,
///     ) -> AuthChallengeAction
///     where
///         C: abs_mptp::auth::TrAuthChallenge + ?Sized,
///     {
///         if context.challenge().realm() == Some("chat")
///             && context.challenge().error() == AuthChallengeError::MissingToken
///         {
///             AuthChallengeAction::AcquireCredentialThenRetry
///         } else {
///             AuthChallengeAction::Return
///         }
///     }
/// }
/// ```
pub trait TrMptpAuthChallengePolicy {
    /// 根据状态与挑战返回下一步动作。
    ///
    /// Decide the next action from the status and challenge.
    fn on_auth_challenge<C>(
        &self,
        context: &AuthChallengeContext<'_, C>,
    ) -> AuthChallengeAction
    where
        C: TrAuthChallenge + ?Sized;
}

impl<Policy> TrMptpAuthChallengePolicy for &Policy
where
    Policy: TrMptpAuthChallengePolicy + ?Sized,
{
    fn on_auth_challenge<C>(
        &self,
        context: &AuthChallengeContext<'_, C>,
    ) -> AuthChallengeAction
    where
        C: TrAuthChallenge + ?Sized,
    {
        (*self).on_auth_challenge(context)
    }
}

/// 内置认证挑战策略：可配置为不恢复或只在 401 Missing/Invalid 时恢复。
///
/// 默认实例（以及 [`Self::none`]）永远返回 [`AuthChallengeAction::Return`]；未在客户端
/// 安装任何登录 provider 时也不会隐式重试。
///
/// The built-in auth-challenge policy: configurable as no recovery, or recovery only for
/// 401 Missing/Invalid. The default instance (and [`Self::none`]) always returns
/// [`AuthChallengeAction::Return`]; nothing implicitly retries without an installed login
/// provider.
///
/// # Examples
///
/// ```
/// use mptp_client::plugins::AuthChallengePolicy;
///
/// let none = AuthChallengePolicy::none();
/// let retry = AuthChallengePolicy::retry_on_missing_or_invalid();
/// assert_ne!(none, retry);
/// ```
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AuthChallengePolicy {
    /// 策略模式。
    mode_: AuthChallengeMode_,
}

/// 内置认证挑战策略的模式。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum AuthChallengeMode_ {
    /// 不恢复。
    #[default]
    None,

    /// 只对 401 的 Missing/Invalid 挑战恢复。
    RetryMissingOrInvalid,
}

impl AuthChallengePolicy {
    /// 不自动恢复，原样返回当前响应。
    ///
    /// Never recover automatically; return the current response unchanged.
    pub const fn none() -> Self {
        AuthChallengePolicy {
            mode_: AuthChallengeMode_::None,
        }
    }

    /// 只对 401 MissingToken/InvalidToken 挑战请求获取凭据后重试。
    ///
    /// Request credential acquisition and retry only for 401 MissingToken/InvalidToken
    /// challenges.
    pub const fn retry_on_missing_or_invalid() -> Self {
        AuthChallengePolicy {
            mode_: AuthChallengeMode_::RetryMissingOrInvalid,
        }
    }
}

impl TrMptpAuthChallengePolicy for AuthChallengePolicy {
    fn on_auth_challenge<C>(
        &self,
        context: &AuthChallengeContext<'_, C>,
    ) -> AuthChallengeAction
    where
        C: TrAuthChallenge + ?Sized,
    {
        match self.mode_ {
            AuthChallengeMode_::None => AuthChallengeAction::Return,
            AuthChallengeMode_::RetryMissingOrInvalid => {
                if context.status() == Status::Unauthorized
                    && matches!(
                        context.challenge().error(),
                        AuthChallengeError::MissingToken | AuthChallengeError::InvalidToken
                    )
                {
                    AuthChallengeAction::AcquireCredentialThenRetry
                } else {
                    AuthChallengeAction::Return
                }
            }
        }
    }
}

#[cfg(test)]
mod tests_ {
    use abs_mptp::spec::Status;

    use super::*;

    struct TestChallenge_ {
        error_: AuthChallengeError,
        realm_: Option<&'static str>,
    }

    impl TrAuthChallenge for TestChallenge_ {
        fn error(&self) -> AuthChallengeError {
            self.error_
        }

        fn realm(&self) -> Option<&str> {
            self.realm_
        }

        fn scopes(&self) -> impl Iterator<Item = &str> {
            core::iter::empty()
        }

        fn scheme(&self) -> Option<&str> {
            Option::None
        }

        fn login_location(&self) -> Option<&str> {
            Option::None
        }
    }

    /// 测试内置策略只在 401 Missing/Invalid 时请求恢复。
    /// Test that the built-in policy requests recovery only for 401 Missing/Invalid.
    ///
    /// - 手段：分别用 401 Missing、401 Invalid、401 Unknown、403 InsufficientScope 与 500 构造上下文。
    /// - 判断：前两者返回 Acquire，其余返回 Return。
    ///
    /// - Means: build contexts for 401 Missing, 401 Invalid, 401 Unknown, 403
    ///   InsufficientScope and 500.
    /// - Verdict: the first two acquire, the rest return.
    #[test]
    fn builtin_policy_recovers_only_missing_or_invalid_401_() {
        let policy = AuthChallengePolicy::retry_on_missing_or_invalid();
        let cases = [
            (Status::Unauthorized, AuthChallengeError::MissingToken, AuthChallengeAction::AcquireCredentialThenRetry),
            (Status::Unauthorized, AuthChallengeError::InvalidToken, AuthChallengeAction::AcquireCredentialThenRetry),
            (Status::Unauthorized, AuthChallengeError::Unknown(9), AuthChallengeAction::Return),
            (Status::Forbidden, AuthChallengeError::InsufficientScope, AuthChallengeAction::Return),
            (Status::InternalServerError, AuthChallengeError::MissingToken, AuthChallengeAction::Return),
        ];
        for (status, error, expected) in cases {
            let challenge = TestChallenge_ {
                error_: error,
                realm_: Option::Some("chat"),
            };
            let context = AuthChallengeContext::new_(status, &challenge, 1u32, 0u32);
            assert_eq!(
                policy.on_auth_challenge(&context),
                expected,
                "status = {status:?}, error = {error:?}"
            );
        }
    }

    /// 测试 `none` 策略永远返回当前响应。
    /// Test that the `none` policy always returns the current response.
    ///
    /// - 手段：用 401 Missing 上下文调用 `AuthChallengePolicy::none()`。
    /// - 判断：返回 Return。
    ///
    /// - Means: call `AuthChallengePolicy::none()` with a 401 Missing context.
    /// - Verdict: it returns Return.
    #[test]
    fn none_policy_returns_() {
        let challenge = TestChallenge_ {
            error_: AuthChallengeError::MissingToken,
            realm_: Option::None,
        };
        let context = AuthChallengeContext::new_(Status::Unauthorized, &challenge, 1u32, 0u32);
        assert_eq!(
            AuthChallengePolicy::none().on_auth_challenge(&context),
            AuthChallengeAction::Return
        );
    }
}
