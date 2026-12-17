//! 尝试策略子系统的协议词汇。
//!
//! 尝试策略只做“分类 + 决策”，不执行循环、不自行重试。预算、最多尝试次数以及
//! 协议级安全限制由客户端核心统一执行。
//!
//! # `attempt_`: attempt-policy vocabulary
//!
//! The attempt policy only classifies and decides; it does not own the loop or retry by
//! itself. Budget, maximum attempts, and protocol-level safety rules are enforced by the
//! client core.

use abs_mptp::{
    auth::{AuthChallengeError, TrAuthChallenge},
    spec::Status,
};

/// 一次响应前缀的策略观察结果。
///
/// 观察只借用 credential 插件拥有的挑战，不复制也不分配；策略插件只读。
///
/// A policy observation of one response prefix. It only borrows the challenge owned by
/// the credential plugin, without copying or allocating; policy plugins only read it.
pub struct MptpAttemptObservation<'a, C>
where
    C: TrAuthChallenge + ?Sized,
{
    /// 响应状态。
    status_: Status,

    /// 可选的认证挑战借用。
    challenge_: Option<&'a C>,
}

impl<'a, C> MptpAttemptObservation<'a, C>
where
    C: TrAuthChallenge + ?Sized,
{
    /// 由客户端构造的观察快照。
    ///
    /// Observation snapshot built by the client.
    #[allow(dead_code)] // 由后续接入的标准客户端路径使用。
    pub(crate) const fn new_(status: Status, challenge: Option<&'a C>) -> Self {
        MptpAttemptObservation {
            status_: status,
            challenge_: challenge,
        }
    }

    /// 响应状态。
    ///
    /// The response status.
    pub const fn status(&self) -> Status {
        self.status_
    }

    /// 借用的认证挑战（若有）。
    ///
    /// The borrowed authentication challenge, if any.
    pub fn challenge(&self) -> Option<&'a C> {
        self.challenge_
    }
}

/// 一次尝试的只读预算快照。
///
/// 预算由客户端创建并扣减；策略插件只能读取。
///
/// A read-only budget snapshot for one attempt. The client creates and decrements the
/// budget; policy plugins can only read it.
pub struct MptpAttemptBudget {
    /// 最大尝试次数（含首次）。
    max_attempts_: u32,

    /// 已完成的尝试次数。
    attempts_made_: u32,

    /// 是否允许认证恢复。
    auth_recovery_allowed_: bool,

    /// 是否已经使用过认证恢复。
    auth_recovery_used_: bool,
}

impl MptpAttemptBudget {
    /// 由客户端构造的预算快照。
    ///
    /// Budget snapshot built by the client.
    #[allow(dead_code)] // 由后续接入的标准客户端路径使用。
    pub(crate) const fn new_(
        max_attempts: u32,
        attempts_made: u32,
        auth_recovery_allowed: bool,
        auth_recovery_used: bool,
    ) -> Self {
        MptpAttemptBudget {
            max_attempts_: max_attempts,
            attempts_made_: attempts_made,
            auth_recovery_allowed_: auth_recovery_allowed,
            auth_recovery_used_: auth_recovery_used,
        }
    }

    /// 最大尝试次数（含首次）。
    ///
    /// The maximum number of attempts, including the first.
    pub const fn max_attempts(&self) -> u32 {
        self.max_attempts_
    }

    /// 已完成的尝试次数。
    ///
    /// The number of completed attempts.
    pub const fn attempts_made(&self) -> u32 {
        self.attempts_made_
    }

    /// 剩余尝试次数。
    ///
    /// The remaining number of attempts.
    pub const fn attempts_left(&self) -> u32 {
        self.max_attempts_.saturating_sub(self.attempts_made_)
    }

    /// 是否允许认证恢复。
    ///
    /// Whether authentication recovery is allowed.
    pub const fn auth_recovery_allowed(&self) -> bool {
        self.auth_recovery_allowed_
    }

    /// 是否已使用过认证恢复。
    ///
    /// Whether authentication recovery has already been used.
    pub const fn auth_recovery_used(&self) -> bool {
        self.auth_recovery_used_
    }
}

/// 响应结果的粗分类。
///
/// A coarse classification of a response outcome.
///
/// # Examples
///
/// ```
/// use abs_mptp::auth::AuthChallengeError;
/// use mptp_client::plugins::MptpOutcomeClass;
///
/// let class = MptpOutcomeClass::AuthChallenge {
///     error: AuthChallengeError::MissingToken,
/// };
/// assert!(matches!(class, MptpOutcomeClass::AuthChallenge { .. }));
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MptpOutcomeClass {
    /// 成功。
    Success,

    /// 401 且挑战为可恢复的 Missing/Invalid。
    AuthChallenge {
        /// 挑战错误分类。
        error: AuthChallengeError,
    },

    /// 403 或权限不足。
    Forbidden {
        /// 可选的挑战错误分类。
        error: Option<AuthChallengeError>,
    },

    /// 可重试的瞬态失败（当前客户端只返回，不重试）。
    TransientFailure,

    /// 业务错误。
    BusinessError,

    /// 未分类结果。
    Other,
}

/// 策略返回的下一步动作。
///
/// The next action returned by the policy.
///
/// # Examples
///
/// ```
/// use mptp_client::plugins::MptpAttemptAction;
///
/// let action = MptpAttemptAction::Return;
/// assert_eq!(action, MptpAttemptAction::Return);
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MptpAttemptAction {
    /// 返回当前结果。
    Return,

    /// 获取凭据后重试。
    AcquireCredentialThenRetry,
}

/// 尝试策略子系统契约。
///
/// The attempt-policy subsystem contract.
pub trait TrMptpAttemptPolicyPlugin {
    /// 把一次响应观察分类。
    ///
    /// Classify one response observation.
    fn classify<C>(
        &self,
        observation: &MptpAttemptObservation<'_, C>,
    ) -> MptpOutcomeClass
    where
        C: TrAuthChallenge + ?Sized;

    /// 根据分类与预算决定下一步动作。
    ///
    /// Decide the next action from the classification and budget.
    fn decide(
        &self,
        class: &MptpOutcomeClass,
        budget: &MptpAttemptBudget,
    ) -> MptpAttemptAction;
}

impl<Plugin> TrMptpAttemptPolicyPlugin for &Plugin
where
    Plugin: TrMptpAttemptPolicyPlugin + ?Sized,
{
    fn classify<C>(
        &self,
        observation: &MptpAttemptObservation<'_, C>,
    ) -> MptpOutcomeClass
    where
        C: TrAuthChallenge + ?Sized,
    {
        (*self).classify(observation)
    }

    fn decide(
        &self,
        class: &MptpOutcomeClass,
        budget: &MptpAttemptBudget,
    ) -> MptpAttemptAction {
        (*self).decide(class, budget)
    }
}

/// 默认认证尝试策略。
///
/// 只对 401 Missing/Invalid 挑战、允许认证恢复且仍有预算的情况选择获取凭据后重试；
/// 403、权限不足、未知挑战、瞬态失败与业务错误一律返回当前结果。
///
/// Default authentication attempt policy. It requests credential acquisition and retry
/// only for 401 Missing/Invalid challenges when authentication recovery is allowed and
/// budget remains. 403, insufficient scope, unknown challenges, transient failures and
/// business errors always return.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MptpAuthAttemptPolicy;

impl TrMptpAttemptPolicyPlugin for MptpAuthAttemptPolicy {
    fn classify<C>(
        &self,
        observation: &MptpAttemptObservation<'_, C>,
    ) -> MptpOutcomeClass
    where
        C: TrAuthChallenge + ?Sized,
    {
        let status = observation.status();
        if status == Status::Ok {
            return MptpOutcomeClass::Success;
        }
        if status == Status::Unauthorized {
            return match observation.challenge() {
                Option::Some(challenge)
                    if matches!(
                        challenge.error(),
                        AuthChallengeError::MissingToken | AuthChallengeError::InvalidToken
                    ) =>
                {
                    MptpOutcomeClass::AuthChallenge {
                        error: challenge.error(),
                    }
                }
                _ => MptpOutcomeClass::BusinessError,
            };
        }
        if status == Status::Forbidden {
            return MptpOutcomeClass::Forbidden {
                error: observation.challenge().map(|challenge| challenge.error()),
            };
        }
        if status.inner() >= 500u16 {
            return MptpOutcomeClass::TransientFailure;
        }
        MptpOutcomeClass::BusinessError
    }

    fn decide(
        &self,
        class: &MptpOutcomeClass,
        budget: &MptpAttemptBudget,
    ) -> MptpAttemptAction {
        if let MptpOutcomeClass::AuthChallenge { error } = class
            && matches!(
                error,
                AuthChallengeError::MissingToken | AuthChallengeError::InvalidToken
            )
            && budget.auth_recovery_allowed()
            && !budget.auth_recovery_used()
            && budget.attempts_left() > 0u32
        {
            return MptpAttemptAction::AcquireCredentialThenRetry;
        }
        MptpAttemptAction::Return
    }
}

/// 永远返回当前结果的默认无操作策略。
///
/// A default no-op policy that always returns the current outcome.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct NoAttemptPolicy;

impl TrMptpAttemptPolicyPlugin for NoAttemptPolicy {
    fn classify<C>(
        &self,
        _observation: &MptpAttemptObservation<'_, C>,
    ) -> MptpOutcomeClass
    where
        C: TrAuthChallenge + ?Sized,
    {
        MptpOutcomeClass::Other
    }

    fn decide(
        &self,
        _class: &MptpOutcomeClass,
        _budget: &MptpAttemptBudget,
    ) -> MptpAttemptAction {
        MptpAttemptAction::Return
    }
}

#[cfg(test)]
mod tests_ {
    use super::*;

    struct TestChallenge_ {
        error_: AuthChallengeError,
    }

    impl TrAuthChallenge for TestChallenge_ {
        fn error(&self) -> AuthChallengeError {
            self.error_
        }

        fn realm(&self) -> Option<&str> {
            Option::None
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

    /// 测试默认认证策略对 401 Missing 的分类与一次恢复决策。
    /// Test the default auth policy classification and one recovery decision for 401
    /// Missing.
    ///
    /// - 手段：构造 401 + MissingToken 观察和允许恢复的预算，调用 classify/decide。
    /// - 判断：分类为 AuthChallenge，动作是获取凭据后重试。
    ///
    /// - Means: build a 401 + MissingToken observation and an allowing budget, then call
    ///   classify/decide.
    /// - Verdict: the class is AuthChallenge and the action is acquire-then-retry.
    #[test]
    fn default_auth_policy_recovers_missing_token_() {
        let challenge = TestChallenge_ {
            error_: AuthChallengeError::MissingToken,
        };
        let observation = MptpAttemptObservation::new_(
            Status::Unauthorized,
            Option::Some(&challenge),
        );
        let budget = MptpAttemptBudget::new_(2u32, 1u32, true, false);
        let policy = MptpAuthAttemptPolicy;
        let class = policy.classify(&observation);
        assert_eq!(
            class,
            MptpOutcomeClass::AuthChallenge {
                error: AuthChallengeError::MissingToken,
            }
        );
        assert_eq!(
            policy.decide(&class, &budget),
            MptpAttemptAction::AcquireCredentialThenRetry
        );
    }

    /// 测试默认策略不会对 403 或已经用过的恢复预算再次重试。
    /// Test that the default policy never retries 403 or a consumed recovery budget.
    ///
    /// - 手段：分别构造 403 观察和已使用恢复的预算，调用决策。
    /// - 判断：两者都返回 Return。
    ///
    /// - Means: build a 403 observation and a budget with recovery already used, then
    ///   evaluate decisions.
    /// - Verdict: both return Return.
    #[test]
    fn default_auth_policy_returns_forbidden_and_used_budget_() {
        let challenge = TestChallenge_ {
            error_: AuthChallengeError::InsufficientScope,
        };
        let observation = MptpAttemptObservation::new_(
            Status::Forbidden,
            Option::Some(&challenge),
        );
        let policy = MptpAuthAttemptPolicy;
        let class = policy.classify(&observation);
        assert_eq!(
            class,
            MptpOutcomeClass::Forbidden {
                error: Option::Some(AuthChallengeError::InsufficientScope),
            }
        );
        let allowed = MptpAttemptBudget::new_(2u32, 1u32, true, false);
        assert_eq!(policy.decide(&class, &allowed), MptpAttemptAction::Return);

        let class = MptpOutcomeClass::AuthChallenge {
            error: AuthChallengeError::InvalidToken,
        };
        let used = MptpAttemptBudget::new_(2u32, 1u32, true, true);
        assert_eq!(policy.decide(&class, &used), MptpAttemptAction::Return);
    }

    /// 测试无操作策略永远返回当前结果。
    /// Test that the no-op policy always returns the current outcome.
    ///
    /// - 手段：构造其他分类与允许恢复的预算，调用 NoAttemptPolicy 的决策。
    /// - 判断：动作恒为 Return。
    ///
    /// - Means: build another class and an allowing budget, then call `NoAttemptPolicy`.
    /// - Verdict: the action is always Return.
    #[test]
    fn no_attempt_policy_returns_() {
        let policy = NoAttemptPolicy;
        let budget = MptpAttemptBudget::new_(2u32, 1u32, true, false);
        assert_eq!(
            policy.decide(&MptpOutcomeClass::Other, &budget),
            MptpAttemptAction::Return
        );
    }
}
