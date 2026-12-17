//! 协议无关的操作策略词汇与凭据管理。
//!
//! 这些类型从 `rpc_core_v1::client::policy` 抽出，供 `mptp_client` 与上层 RPC 共用；
//! `AuthManager` 的共享通知源使用 `mm_ptr::Shared`，不使用 `Arc`。
//!
//! # `policy_`: protocol-level attempt policy vocabulary and credential management
//!
//! The types are shared by the pluggable MPTP client and upper layers. The auth manager
//! uses `mm_ptr::Shared` instead of `alloc::sync::Arc` for its singleflight source.

use alloc::{alloc::Global, string::String, vec::Vec};
use core::{
    fmt,
    sync::atomic::{AtomicU64, Ordering},
};

use abs_cancel::{NonCancellableToken, TrCancellationToken, TrMayCancel};
use abs_mm::CoreAlloc;
use abs_mptp::{auth::AuthChallengeError, spec::Status};
use atomic_sync::rwlock::cooperative::{CoopRwLockError, CooperativeRwLockOwned};
use cantok_rs::CancellationSource;
use gen_mcf2::gen_may_cancel_future;
use mm_ptr::Shared;
use mptp_wire::auth::AuthChallenge;

/// 一次操作的能力声明。
///
/// 能力由调用方在构造操作时声明；框架据它生成 [`AttemptPlan`]。默认的 unary 操作是
/// `replayable = true`，但**是否幂等需要调用方明确声明**；有副作用的 `Call` 默认不自动
/// 重试。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OperationCapabilities {
    /// 请求体/参数能否在重试时重新构造并重新编码。
    replayable_: bool,

    /// 重复执行是否安全。
    idempotent_: bool,

    /// 是否为流式操作（流式默认不重试）。
    streaming_: bool,

    /// 是否带 suffix 流（带 suffix 默认不重试）。
    has_suffix_: bool,

    /// 是否响应取消。
    cancellable_: bool,

    /// 是否绕过认证策略（登录请求应声明）。
    bypass_auth_: bool,
}

impl OperationCapabilities {
    /// 显式给出全部能力。
    pub const fn new(
        replayable: bool,
        idempotent: bool,
        streaming: bool,
        has_suffix: bool,
        cancellable: bool,
        bypass_auth: bool,
    ) -> Self {
        OperationCapabilities {
            replayable_: replayable,
            idempotent_: idempotent,
            streaming_: streaming,
            has_suffix_: has_suffix,
            cancellable_: cancellable,
            bypass_auth_: bypass_auth,
        }
    }

    /// 非幂等 unary：可重放但默认不允许自动重试。
    pub const fn unary_non_idempotent() -> Self {
        OperationCapabilities::new(true, false, false, false, true, false)
    }

    /// 幂等 unary：可重放，允许认证失败后的有限重试。
    pub const fn unary_idempotent() -> Self {
        OperationCapabilities::new(true, true, false, false, true, false)
    }

    /// 流式 / 带 suffix 操作：默认不可重放、不自动重试。
    pub const fn streaming_operation() -> Self {
        OperationCapabilities::new(false, false, true, true, true, false)
    }

    /// 登录 / 刷新凭据的 unary：绕过认证策略，避免重新认证递归。
    pub const fn unary_login() -> Self {
        OperationCapabilities::new(true, true, false, false, true, true)
    }

    /// 是否可重放。
    pub const fn replayable(&self) -> bool {
        self.replayable_
    }

    /// 是否幂等。
    pub const fn idempotent(&self) -> bool {
        self.idempotent_
    }

    /// 是否流式。
    pub const fn streaming(&self) -> bool {
        self.streaming_
    }

    /// 是否带 suffix 流。
    pub const fn has_suffix(&self) -> bool {
        self.has_suffix_
    }

    /// 是否可取消。
    pub const fn cancellable(&self) -> bool {
        self.cancellable_
    }

    /// 是否绕过认证策略。
    pub const fn bypass_auth(&self) -> bool {
        self.bypass_auth_
    }

    /// 设置是否幂等。
    pub const fn with_idempotent(mut self, value: bool) -> Self {
        self.idempotent_ = value;
        self
    }

    /// 设置是否可重放。
    pub const fn with_replayable(mut self, value: bool) -> Self {
        self.replayable_ = value;
        self
    }

    /// 设置是否流式。
    pub const fn with_streaming(mut self, value: bool) -> Self {
        self.streaming_ = value;
        self
    }

    /// 设置是否带 suffix 流。
    pub const fn with_suffix(mut self, value: bool) -> Self {
        self.has_suffix_ = value;
        self
    }

    /// 设置是否可取消。
    pub const fn with_cancellable(mut self, value: bool) -> Self {
        self.cancellable_ = value;
        self
    }

    /// 设置是否绕过认证策略。
    pub const fn with_bypass_auth(mut self, value: bool) -> Self {
        self.bypass_auth_ = value;
        self
    }
}

/// 一次操作的尝试计划。
///
/// 默认只对「可重放、幂等、非流式、无 suffix、未绕过认证」的操作允许一次认证重试，因此
/// `max_attempts = 2`；其余操作 `max_attempts = 1`。瞬态重试在 v1 默认关闭。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AttemptPlan {
    /// 最大尝试次数（含首次）。
    max_attempts_: u32,

    /// 是否允许在 401 Missing/Invalid 后重新认证并重试。
    allow_auth_retry_: bool,

    /// 是否允许瞬态重试（v1 默认关闭）。
    allow_transient_retry_: bool,

    /// 生成计划时的操作能力快照。
    capabilities_: OperationCapabilities,
}

impl AttemptPlan {
    /// 由操作能力生成默认计划。
    pub const fn from_capabilities(capabilities: OperationCapabilities) -> Self {
        let allow_auth_retry = capabilities.replayable()
            && capabilities.idempotent()
            && !capabilities.streaming()
            && !capabilities.has_suffix()
            && !capabilities.bypass_auth();
        let max_attempts = if allow_auth_retry { 2u32 } else { 1u32 };
        AttemptPlan {
            max_attempts_: max_attempts,
            allow_auth_retry_: allow_auth_retry,
            allow_transient_retry_: false,
            capabilities_: capabilities,
        }
    }

    /// 最大尝试次数（含首次）。
    pub const fn max_attempts(&self) -> u32 {
        self.max_attempts_
    }

    /// 是否允许认证重试。
    pub const fn allow_auth_retry(&self) -> bool {
        self.allow_auth_retry_
    }

    /// 是否允许瞬态重试。
    pub const fn allow_transient_retry(&self) -> bool {
        self.allow_transient_retry_
    }

    /// 操作能力快照。
    pub const fn capabilities(&self) -> OperationCapabilities {
        self.capabilities_
    }

    /// 覆盖最大尝试次数；至少为 1。
    pub const fn with_max_attempts(mut self, value: u32) -> Self {
        self.max_attempts_ = if value == 0u32 { 1u32 } else { value };
        self
    }

    /// 覆盖是否允许认证重试。
    pub const fn with_auth_retry(mut self, value: bool) -> Self {
        self.allow_auth_retry_ = value;
        self
    }

    /// 覆盖是否允许瞬态重试。
    pub const fn with_transient_retry(mut self, value: bool) -> Self {
        self.allow_transient_retry_ = value;
        self
    }
}

/// 失败类别（观察结果的粗分类）。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AttemptFailureKind {
    /// 传输层失败。
    Transport,

    /// 请求编码失败。
    Encode,

    /// 回复解码失败。
    Decode,

    /// 远端返回非成功状态。
    Remote,

    /// 业务错误。
    Business,

    /// 调用被取消。
    Cancelled,

    /// 其它未知失败。
    Other,
}

/// 一次尝试的观察结果，供 [`TrOutcomeClassifier`] 分类。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AttemptObservation {
    /// 收到回复时的状态码。
    status_: Option<Status>,

    /// 回复中的结构化认证挑战。
    challenge_: Option<AuthChallenge<Global>>,

    /// 失败类别；成功时为 `None`。
    failure_: Option<AttemptFailureKind>,
}

impl AttemptObservation {
    /// 成功观察。
    pub fn success(status: Status) -> Self {
        AttemptObservation {
            status_: Some(status),
            challenge_: None,
            failure_: None,
        }
    }

    /// 远端状态观察（含可选挑战）。
    pub fn remote(status: Status, challenge: Option<AuthChallenge<Global>>) -> Self {
        AttemptObservation {
            status_: Some(status),
            challenge_: challenge,
            failure_: Some(AttemptFailureKind::Remote),
        }
    }

    /// 没有收到回复的失败观察。
    pub fn failed(kind: AttemptFailureKind) -> Self {
        AttemptObservation {
            status_: None,
            challenge_: None,
            failure_: Some(kind),
        }
    }

    /// 状态码（若收到回复）。
    pub const fn status(&self) -> Option<Status> {
        self.status_
    }

    /// 结构化认证挑战（若有）。
    pub fn challenge(&self) -> Option<&AuthChallenge<Global>> {
        self.challenge_.as_ref()
    }

    /// 失败类别。
    pub const fn failure(&self) -> Option<AttemptFailureKind> {
        self.failure_
    }
}

/// 认证挑战中与重新认证相关的信息，也是凭据提供者的请求参数。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CredentialRequest {
    /// 挑战错误分类。
    error_: AuthChallengeError,

    /// 可选认证域。
    realm_: Option<String>,

    /// 所需 scope。
    scopes_: Vec<String>,

    /// 可选认证方式名称。
    scheme_: Option<String>,

    /// 可选登录位置。
    login_location_: Option<String>,
}

impl CredentialRequest {
    /// 由挑战字段构造。
    pub fn new(
        error: AuthChallengeError,
        realm: Option<&str>,
        scopes: &[&str],
        scheme: Option<&str>,
        login_location: Option<&str>,
    ) -> Self {
        CredentialRequest {
            error_: error,
            realm_: realm.map(String::from),
            scopes_: scopes.iter().map(|scope| String::from(*scope)).collect(),
            scheme_: scheme.map(String::from),
            login_location_: login_location.map(String::from),
        }
    }

    /// 由结构化挑战构造。
    pub fn from_challenge(challenge: &AuthChallenge<Global>) -> Self {
        CredentialRequest {
            error_: challenge.error(),
            realm_: challenge.realm().map(String::from),
            scopes_: challenge.scopes().map(String::from).collect(),
            scheme_: challenge.scheme().map(String::from),
            login_location_: challenge.login_location().map(String::from),
        }
    }

    /// 挑战错误分类。
    pub const fn error(&self) -> AuthChallengeError {
        self.error_
    }

    /// 认证域。
    pub fn realm(&self) -> Option<&str> {
        self.realm_.as_deref()
    }

    /// 所需 scope。
    pub fn scopes(&self) -> impl Iterator<Item = &str> {
        self.scopes_.iter().map(String::as_str)
    }

    /// 认证方式名称。
    pub fn scheme(&self) -> Option<&str> {
        self.scheme_.as_deref()
    }

    /// 登录资源位置。
    pub fn login_location(&self) -> Option<&str> {
        self.login_location_.as_deref()
    }
}

/// 结果分类。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum OutcomeClass {
    /// 成功。
    Success,

    /// 401 且带有可识别的认证挑战（缺失/无效凭据等）。
    AuthChallenge(CredentialRequest),

    /// 403 / 权限不足（不触发重新登录）。
    Forbidden {
        /// 可选挑战信息。
        challenge: Option<CredentialRequest>,
    },

    /// 可重试的瞬态失败。
    TransientFailure,

    /// 业务错误（4xx 等）。
    BusinessError,

    /// 协议 / 编解码错误。
    ProtocolError,

    /// 被取消。
    Cancelled,

    /// 未分类结果。
    Other,
}

/// 尝试预算快照。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AttemptBudget {
    /// 已完成的尝试次数。
    attempt_no_: u32,

    /// 最大尝试次数（含首次）。
    max_attempts_: u32,

    /// 是否允许认证重试。
    allow_auth_retry_: bool,

    /// 是否已经使用过认证重试。
    auth_retry_used_: bool,
}

impl AttemptBudget {
    /// 构造预算快照。
    pub const fn new(
        attempt_no: u32,
        max_attempts: u32,
        allow_auth_retry: bool,
        auth_retry_used: bool,
    ) -> Self {
        AttemptBudget {
            attempt_no_: attempt_no,
            max_attempts_: max_attempts,
            allow_auth_retry_: allow_auth_retry,
            auth_retry_used_: auth_retry_used,
        }
    }

    /// 已完成的尝试次数。
    pub const fn attempt_no(&self) -> u32 {
        self.attempt_no_
    }

    /// 最大尝试次数（含首次）。
    pub const fn max_attempts(&self) -> u32 {
        self.max_attempts_
    }

    /// 剩余尝试次数。
    pub const fn attempts_left(&self) -> u32 {
        self.max_attempts_.saturating_sub(self.attempt_no_)
    }

    /// 是否允许认证重试。
    pub const fn allow_auth_retry(&self) -> bool {
        self.allow_auth_retry_
    }

    /// 是否已经使用过认证重试。
    pub const fn auth_retry_used(&self) -> bool {
        self.auth_retry_used_
    }
}

/// 策略返回的下一步动作。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AttemptAction {
    /// 返回当前结果。
    Return,

    /// 重试（由控制器检查预算）。
    Retry,

    /// 获取凭据后重试。
    AcquireCredentialThenRetry {
        /// 凭据请求。
        request: CredentialRequest,
    },

    /// 刷新凭据后重试。
    RefreshCredentialThenRetry {
        /// 凭据请求。
        request: CredentialRequest,
    },

    /// 回退（控制器返回当前结果）。
    Fallback,

    /// 中止（控制器返回当前结果）。
    Abort,
}

/// 结果分类器扩展点。
pub trait TrOutcomeClassifier: Send + Sync + 'static {
    /// 把一次尝试观察分类。
    fn classify(&self, observation: &AttemptObservation) -> OutcomeClass;
}

/// 默认的结果分类器：识别成功、401 认证挑战、403 与常见失败类别。
#[derive(Clone, Copy, Debug, Default)]
pub struct AuthOutcomeClassifier;

impl TrOutcomeClassifier for AuthOutcomeClassifier {
    fn classify(&self, observation: &AttemptObservation) -> OutcomeClass {
        if let Some(kind) = observation.failure() {
            match kind {
                AttemptFailureKind::Cancelled => return OutcomeClass::Cancelled,
                AttemptFailureKind::Encode | AttemptFailureKind::Decode => {
                    return OutcomeClass::ProtocolError;
                }
                AttemptFailureKind::Transport => return OutcomeClass::TransientFailure,
                AttemptFailureKind::Remote | AttemptFailureKind::Business => {}
                AttemptFailureKind::Other => return OutcomeClass::Other,
            }
        }
        let Some(status) = observation.status() else {
            return OutcomeClass::Other;
        };
        if status == Status::Ok && observation.failure().is_none() {
            return OutcomeClass::Success;
        }
        if status == Status::Unauthorized {
            if let Some(challenge) = observation.challenge() {
                return OutcomeClass::AuthChallenge(CredentialRequest::from_challenge(challenge));
            }
            return OutcomeClass::BusinessError;
        }
        if status == Status::Forbidden {
            return OutcomeClass::Forbidden {
                challenge: observation
                    .challenge()
                    .map(CredentialRequest::from_challenge),
            };
        }
        if status.inner() >= 500u16 {
            return OutcomeClass::TransientFailure;
        }
        OutcomeClass::BusinessError
    }
}

/// 尝试反应策略扩展点。
pub trait TrAttemptPolicy: Send + Sync + 'static {
    /// 根据分类与预算返回下一步动作。
    fn decide(&self, class: &OutcomeClass, budget: &AttemptBudget) -> AttemptAction;
}

/// 默认的认证反应策略。
///
/// 只在 401 挑战为 `MissingToken` / `InvalidToken`、允许认证重试、尚未使用认证重试且
/// 仍有尝试预算时返回 [`AttemptAction::AcquireCredentialThenRetry`]；403 / 权限不足与
/// 未知挑战一律返回当前结果。
#[derive(Clone, Copy, Debug, Default)]
pub struct AuthRetryPolicy;

impl TrAttemptPolicy for AuthRetryPolicy {
    fn decide(&self, class: &OutcomeClass, budget: &AttemptBudget) -> AttemptAction {
        match class {
            OutcomeClass::Success => AttemptAction::Return,
            OutcomeClass::AuthChallenge(request) => {
                let retryable = matches!(
                    request.error(),
                    AuthChallengeError::MissingToken | AuthChallengeError::InvalidToken
                );
                if retryable
                    && budget.allow_auth_retry()
                    && !budget.auth_retry_used()
                    && budget.attempts_left() > 0u32
                {
                    AttemptAction::AcquireCredentialThenRetry {
                        request: request.clone(),
                    }
                } else {
                    AttemptAction::Return
                }
            }
            OutcomeClass::Forbidden { .. } => AttemptAction::Return,
            OutcomeClass::Cancelled => AttemptAction::Abort,
            OutcomeClass::TransientFailure
            | OutcomeClass::BusinessError
            | OutcomeClass::ProtocolError
            | OutcomeClass::Other => AttemptAction::Return,
        }
    }
}

/// 凭据管理错误。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CredentialError {
    /// 未配置凭据管理器。
    Unavailable,

    /// 登录 / 刷新失败。
    Failed(String),

    /// 等待或刷新被取消。
    Cancelled,
}

impl fmt::Display for CredentialError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CredentialError::Unavailable => f.write_str("未配置凭据管理器"),
            CredentialError::Failed(detail) => write!(f, "获取凭据失败：{detail}"),
            CredentialError::Cancelled => f.write_str("获取凭据被取消"),
        }
    }
}

impl core::error::Error for CredentialError {}

/// 凭据管理器扩展点。
///
/// `epoch` 是凭据版本：控制器在每次尝试前读取它，并在 401 后把它作为 `seen_epoch`
/// 传给 `acquire_async`，避免并发刷新后仍重复登录。实现必须可被取消（返回的 future 支持
/// `may_cancel_with`），并且不对不可重放的请求做重试。
pub trait TrCredentialManager: Send + Sync + 'static {
    /// 当前凭据版本。
    fn epoch(&self) -> u64;

    /// 在凭据版本仍为 `seen_epoch` 时获取/刷新凭据；若版本已推进则直接成功。
    fn acquire_async<'f>(
        &'f self,
        request: &'f CredentialRequest,
        seen_epoch: u64,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), CredentialError>>;
}

/// 凭据提供者：实际执行登录 / 刷新，并把新凭据写入共享存储（例如 cookie jar）。
///
/// 提供者发起的登录请求应使用 [`OperationCapabilities::unary_login`]（`bypass_auth`）或
/// 独立的不带凭据管理器的策略，避免重新认证递归。登录响应中的 `Set-Cookie` 由同一策略化
/// 入口消费到共享 jar，提供者不需要手动拼装凭据。
pub trait TrCredentialProvider: Send + Sync + 'static {
    /// 执行一次登录 / 刷新。
    fn login_async<'f>(
        &'f self,
        request: &'f CredentialRequest,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), CredentialError>>;
}

/// 没有凭据管理器的默认实现：任何获取请求都返回 `Unavailable`。
#[derive(Clone, Copy, Debug, Default)]
pub struct NoCredentialManager;

impl TrCredentialManager for NoCredentialManager {
    fn epoch(&self) -> u64 {
        0u64
    }

    fn acquire_async<'f>(
        &'f self,
        _request: &'f CredentialRequest,
        _seen_epoch: u64,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), CredentialError>> {
        core::future::ready(Result::Err(CredentialError::Unavailable))
    }
}

/// 一次认证域的 singleflight 状态。
struct AuthState_ {
    /// 当前进行中的登录轮次与通知源。
    in_flight_: Option<(u64, Shared<CancellationSource, CoreAlloc>)>,

    /// 最近完成轮次的结果，供同一轮的等待者复用。
    last_round_: Option<(u64, Result<(), CredentialError>)>,

    /// 下一轮的序号。
    next_round_: u64,
}

enum StateDecision_ {
    /// 可以直接返回。
    Done(Result<(), CredentialError>),

    /// 等待进行中的轮次。
    Wait(u64, Shared<CancellationSource, CoreAlloc>),

    /// 由本调用发起新一轮登录。
    BecomeLeader,
}

enum AcquireStep_ {
    /// 流程结束。
    Done(Result<(), CredentialError>),

    /// 等待轮次通知后重试状态检查。
    Wait(Shared<CancellationSource, CoreAlloc>),

    /// 本调用是新一轮的 leader。
    Lead(u64),
}

fn decide_auth_state_(
    state: &AuthState_,
    current_epoch: u64,
    seen_epoch: u64,
    waited_round: Option<u64>,
) -> StateDecision_ {
    if current_epoch > seen_epoch {
        return StateDecision_::Done(Result::Ok(()));
    }
    if let Some(round) = waited_round
        && let Some((last_round, result)) = &state.last_round_
        && *last_round == round
    {
        return StateDecision_::Done(result.clone());
    }
    if let Some((flight_round, source)) = &state.in_flight_ {
        return StateDecision_::Wait(*flight_round, source.clone());
    }
    StateDecision_::BecomeLeader
}

/// 等待进行中轮次的通知，同时响应调用方自己的取消令牌。
async fn wait_for_source_<K>(
    source: Shared<CancellationSource, CoreAlloc>,
    cancel: &K,
) -> Result<(), CredentialError>
where
    K: TrCancellationToken,
{
    let token = source.child_token();
    let leader_fut = token.cancellation();
    let cancel_token = cancel.child_token();
    let cancel_fut = cancel_token.cancellation();
    let mut leader_fut = core::pin::pin!(leader_fut);
    let mut cancel_fut = core::pin::pin!(cancel_fut);
    core::future::poll_fn(|cx| {
        if core::future::Future::poll(cancel_fut.as_mut(), cx).is_ready() {
            return core::task::Poll::Ready(Result::Err(CredentialError::Cancelled));
        }
        if core::future::Future::poll(leader_fut.as_mut(), cx).is_ready() {
            return core::task::Poll::Ready(Result::Ok(()));
        }
        core::task::Poll::Pending
    })
    .await
}

/// 带 singleflight 与凭据版本的认证管理者。
///
/// 同一认证域的并发获取共用一个进行中的通知源：只创建一个登录任务，其余等待者等待该
/// 通知源后又重新检查 epoch 与轮次结果。状态锁只在同步检查/更新时短暂持有，**不在持锁
/// 期间 await**；等待通知或等待登录本身都不持锁，并可被调用方的取消令牌中止。
pub struct AuthManager<P> {
    /// 凭据提供者。
    provider_: P,

    /// singleflight 状态锁。
    state_: CooperativeRwLockOwned<AuthState_>,

    /// 凭据版本。
    epoch_: AtomicU64,
}

impl<P> AuthManager<P> {
    /// 用凭据提供者构造认证管理者。
    pub fn new(provider: P) -> Self {
        AuthManager {
            provider_: provider,
            state_: CooperativeRwLockOwned::new_owned(AuthState_ {
                in_flight_: Option::None,
                last_round_: Option::None,
                next_round_: 0u64,
            }),
            epoch_: AtomicU64::new(0u64),
        }
    }

    /// 取回凭据提供者。
    pub const fn provider(&self) -> &P {
        &self.provider_
    }

    /// 当前凭据版本。
    pub fn epoch(&self) -> u64 {
        self.epoch_.load(Ordering::Acquire)
    }
}

impl<P> TrCredentialManager for AuthManager<P>
where
    P: TrCredentialProvider,
{
    fn epoch(&self) -> u64 {
        AuthManager::epoch(self)
    }

    fn acquire_async<'f>(
        &'f self,
        request: &'f CredentialRequest,
        seen_epoch: u64,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), CredentialError>> {
        AcquireCredentialAsync::new(self, request, seen_epoch)
    }
}

#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(AcquireCredential, pub(crate), new(pub(crate)))]
async fn acquire_credential_async_<'f, P, K>(
    manager: &'f AuthManager<P>,
    request: &'f CredentialRequest,
    seen_epoch: u64,
    cancel: K,
) -> Result<(), CredentialError>
where
    P: TrCredentialProvider,
    K: TrCancellationToken,
{
    let mut waited_round: Option<u64> = None;
    loop {
        let step = {
            let mut session = manager.state_.acquire_session();
            let mut guard = session
                .write_async()
                .may_cancel_with(cancel.child_token())
                .await
                .map_err(|err| match err {
                    CoopRwLockError::Cancelled => CredentialError::Cancelled,
                    _ => CredentialError::Failed(String::from("auth state lock failed")),
                })?;
            let state = &mut *guard;
            match decide_auth_state_(
                state,
                manager.epoch_.load(Ordering::Acquire),
                seen_epoch,
                waited_round,
            ) {
                StateDecision_::Done(result) => AcquireStep_::Done(result),
                StateDecision_::Wait(round, source) => {
                    waited_round = Option::Some(round);
                    AcquireStep_::Wait(source)
                }
                StateDecision_::BecomeLeader => {
                    let round = state.next_round_;
                    state.next_round_ = state.next_round_.wrapping_add(1);
                    let source = Shared::new(CancellationSource::new(), CoreAlloc);
                    state.in_flight_ = Option::Some((round, source.clone()));
                    AcquireStep_::Lead(round)
                }
            }
        };
        match step {
            AcquireStep_::Done(result) => return result,
            AcquireStep_::Wait(source) => {
                wait_for_source_(source, &cancel).await?;
            }
            AcquireStep_::Lead(round) => {
                let login_result = manager
                    .provider_
                    .login_async(request)
                    .may_cancel_with(cancel.child_token())
                    .await;
                let cleanup_source = {
                    let mut session = manager.state_.acquire_session();
                    let mut guard = session
                        .write_async()
                        .may_cancel_with(NonCancellableToken::new())
                        .await
                        .map_err(|err| match err {
                            CoopRwLockError::Cancelled => CredentialError::Cancelled,
                            _ => CredentialError::Failed(String::from("auth state cleanup failed")),
                        })?;
                    let state = &mut *guard;
                    if login_result.is_ok() {
                        let _ = manager.epoch_.fetch_add(1u64, Ordering::AcqRel);
                    }
                    state.last_round_ = Option::Some((round, login_result.clone()));
                    state.in_flight_.take().map(|(_, source)| source)
                };
                if let Option::Some(source) = cleanup_source {
                    let _ = source.cancel();
                }
                return login_result;
            }
        }
    }
}

/// 尝试策略插件：把结果分类与下一步动作合成一个子系统。
///
/// 客户端核心只负责按动作执行、检查预算与取消；具体「什么结果要重试 / 要不要取凭据 /
/// 要不要放弃」由该子系统决定。
pub trait TrMptpAttemptPolicyPlugin {
    /// 把一次尝试观察分类。
    fn classify(&self, observation: &AttemptObservation) -> OutcomeClass;

    /// 根据分类与预算返回下一步动作。
    fn decide(&self, class: &OutcomeClass, budget: &AttemptBudget) -> AttemptAction;
}

/// 默认尝试策略：复用 #4 的认证分类器与认证重试策略。
#[derive(Clone, Copy, Debug, Default)]
pub struct AuthAttemptPolicyPlugin;

impl TrMptpAttemptPolicyPlugin for AuthAttemptPolicyPlugin {
    fn classify(&self, observation: &AttemptObservation) -> OutcomeClass {
        TrOutcomeClassifier::classify(&AuthOutcomeClassifier, observation)
    }

    fn decide(&self, class: &OutcomeClass, budget: &AttemptBudget) -> AttemptAction {
        TrAttemptPolicy::decide(&AuthRetryPolicy, class, budget)
    }
}

impl<T> TrMptpAttemptPolicyPlugin for &T
where
    T: TrMptpAttemptPolicyPlugin + ?Sized,
{
    fn classify(&self, observation: &AttemptObservation) -> OutcomeClass {
        (*self).classify(observation)
    }

    fn decide(&self, class: &OutcomeClass, budget: &AttemptBudget) -> AttemptAction {
        (*self).decide(class, budget)
    }
}

/// 操作期尝试控制器：持有不可变计划与尝试策略子系统视图。
///
/// 与 `rpc_core_v1` 旧控制器不同，这里只负责「分类 + 决策」；具体传播体与响应解码由
/// `PluggableMptpClient` 的操作执行器负责。
pub struct AttemptController<Ap> {
    /// 操作计划。
    plan_: AttemptPlan,

    /// 尝试策略子系统视图。
    policy_: Ap,
}

impl<Ap> AttemptController<Ap>
where
    Ap: TrMptpAttemptPolicyPlugin,
{
    /// 由计划与尝试策略视图构造。
    pub const fn new(plan: AttemptPlan, policy: Ap) -> Self {
        AttemptController {
            plan_: plan,
            policy_: policy,
        }
    }

    /// 当前计划。
    pub const fn plan(&self) -> &AttemptPlan {
        &self.plan_
    }

    /// 分类并决定下一步动作。
    pub fn decide(
        &self,
        observation: &AttemptObservation,
        attempt_no: u32,
        auth_retry_used: bool,
    ) -> AttemptAction {
        let class = self.policy_.classify(observation);
        let budget = AttemptBudget::new(
            attempt_no,
            self.plan_.max_attempts(),
            self.plan_.allow_auth_retry(),
            auth_retry_used,
        );
        self.policy_.decide(&class, &budget)
    }
}
