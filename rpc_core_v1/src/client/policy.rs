//! 客户端 RPC 操作层的最小通用策略框架。
//!
//! 这里把「一次操作」拆成三个时间尺度：装配期的策略对象（分类器、反应策略、凭据管理器）、
//! 操作期的[`AttemptPlan`] 与尝试期的单一控制器循环。认证只是第一个策略插件；策略只返回
//! [`AttemptAction`]，不自行重试。
//!
//! 当前落地的操作形状是 typed unary 调用；策略扩展点已经按类别分离，后续的流式/传输重试/
//! 超时/限流等可以在同一个控制器预算下增加新的分类器与策略。
//!
//! # `policy`: client-side operation policy framework
//!
//! Assembly-time strategies, an operation-time [`AttemptPlan`] and one attempt controller that
//! owns the loop, budget and cancellation. Strategies only return [`AttemptAction`] values.

use alloc::{
    alloc::Global,
    format,
    string::{String, ToString},
    sync::Arc,
    vec::Vec,
};
use core::{
    alloc::AllocatorClone,
    fmt,
    mem::MaybeUninit,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use abs_cancel::{NonCancellableToken, TrCancellationToken, TrMayCancel};
use abs_mptp::{
    auth::AuthChallengeError,
    client::{TrMptpClient, TrRoundtripSession},
    spec::{Status, StdHeaderKey, StdHeaderVal, access_method::AccessMethod},
};
use atomic_sync::rwlock::cooperative::{CoopRwLockError, CooperativeRwLockOwned};
use cantok_rs::CancellationSource;
use gen_mcf2::gen_may_cancel_future;
use mptp_smux::client::MptpClient;
use mptp_wire::{
    Headers, RequestPrefix,
    auth::{AuthChallenge, auth_challenge_from_header_val_in},
    cookies::{CookieRequestTarget, InMemCookiesJar},
};

use crate::{
    client as rpc_client,
    codec_::TrBodyCodec,
    messaging::{
        RpcError, RpcResult,
        body_::{
            BodyRing_, K_BODY_RING_CAP_, decode_from_async_, encode_into_async_, read_body_async_,
        },
    },
    stream::{
        RpcDataTypeInfo, apply_request_type_headers, validate_response_types, write_accept,
    },
    x_deps::{abs_cancel, abs_mptp, gen_mcf2},
};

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

/// 一次操作的请求工厂，供策略规划读取能力。
pub trait TrOperationFactory {
    /// 请求类型。
    type Request;

    /// 访问方法。
    fn method(&self) -> AccessMethod;

    /// 目标位置。
    fn location(&self) -> &str;

    /// 操作能力。
    fn capabilities(&self) -> OperationCapabilities;

    /// 借出请求。
    fn request(&self) -> &Self::Request;

    /// 附加请求头（可选）。
    fn extra_headers(&self) -> Option<&Headers<Global>> {
        Option::None
    }
}

/// 一次 unary 操作的请求视图。
pub struct UnaryOperation<'a, Req> {
    /// 访问方法。
    method_: AccessMethod,

    /// 目标位置。
    location_: &'a str,

    /// 请求。
    request_: &'a Req,

    /// 能力。
    capabilities_: OperationCapabilities,

    /// 附加头。
    extra_headers_: Option<&'a Headers<Global>>,
}

impl<'a, Req> UnaryOperation<'a, Req> {
    /// 由方法、位置、请求与能力构造。
    pub const fn new(
        method: AccessMethod,
        location: &'a str,
        request: &'a Req,
        capabilities: OperationCapabilities,
    ) -> Self {
        UnaryOperation {
            method_: method,
            location_: location,
            request_: request,
            capabilities_: capabilities,
            extra_headers_: Option::None,
        }
    }

    /// 设置附加请求头。
    pub const fn with_headers(mut self, headers: Option<&'a Headers<Global>>) -> Self {
        self.extra_headers_ = headers;
        self
    }
}

impl<Req> TrOperationFactory for UnaryOperation<'_, Req> {
    type Request = Req;

    fn method(&self) -> AccessMethod {
        self.method_
    }

    fn location(&self) -> &str {
        self.location_
    }

    fn capabilities(&self) -> OperationCapabilities {
        self.capabilities_
    }

    fn request(&self) -> &Self::Request {
        self.request_
    }

    fn extra_headers(&self) -> Option<&Headers<Global>> {
        self.extra_headers_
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
    in_flight_: Option<(u64, Arc<CancellationSource>)>,

    /// 最近完成轮次的结果，供同一轮的等待者复用。
    last_round_: Option<(u64, Result<(), CredentialError>)>,

    /// 下一轮的序号。
    next_round_: u64,
}

enum StateDecision_ {
    /// 可以直接返回。
    Done(Result<(), CredentialError>),

    /// 等待进行中的轮次。
    Wait(u64, Arc<CancellationSource>),

    /// 由本调用发起新一轮登录。
    BecomeLeader,
}

enum AcquireStep_ {
    /// 流程结束。
    Done(Result<(), CredentialError>),

    /// 等待轮次通知后重试状态检查。
    Wait(Arc<CancellationSource>),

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
        return StateDecision_::Wait(*flight_round, Arc::clone(source));
    }
    StateDecision_::BecomeLeader
}

/// 等待进行中轮次的通知，同时响应调用方自己的取消令牌。
async fn wait_for_source_<K>(
    source: Arc<CancellationSource>,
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
                    let source = Arc::new(CancellationSource::new());
                    state.in_flight_ = Option::Some((round, Arc::clone(&source)));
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
                            _ => CredentialError::Failed(String::from(
                                "auth state cleanup failed",
                            )),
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

/// 尝试结果：RPC 结果 + 用于分类的观察。
pub struct AttemptResult<Rep> {
    /// RPC 结果。
    result_: RpcResult<Rep>,

    /// 观察结果。
    observation_: AttemptObservation,
}

impl<Rep> AttemptResult<Rep> {
    /// 由 RPC 结果与观察构造。
    pub fn new(result: RpcResult<Rep>, observation: AttemptObservation) -> Self {
        AttemptResult {
            result_: result,
            observation_: observation,
        }
    }

    /// 借出 RPC 结果。
    pub fn result(&self) -> &RpcResult<Rep> {
        &self.result_
    }

    /// 借出观察。
    pub fn observation(&self) -> &AttemptObservation {
        &self.observation_
    }

    /// 拆出结果与观察。
    pub fn into_parts(self) -> (RpcResult<Rep>, AttemptObservation) {
        (self.result_, self.observation_)
    }
}

/// 一次策略化调用的最终结果。
///
/// 结果本身保持 [`RpcResult`] 形状；最后收到的结构化认证挑战单独保留，避免在最终
/// 401/403 时丢失挑战信息。
pub struct PolicyCallOutcome<Rep> {
    /// RPC 结果。
    result_: RpcResult<Rep>,

    /// 最后一次尝试的观察。
    observation_: AttemptObservation,

    /// 完成的尝试次数。
    attempts_: u32,
}

impl<Rep> PolicyCallOutcome<Rep> {
    /// 构造最终结果。
    pub fn new(result: RpcResult<Rep>, observation: AttemptObservation, attempts: u32) -> Self {
        PolicyCallOutcome {
            result_: result,
            observation_: observation,
            attempts_: attempts,
        }
    }

    fn cancelled() -> Self {
        PolicyCallOutcome {
            result_: Result::Err(RpcError::Cancelled),
            observation_: AttemptObservation::failed(AttemptFailureKind::Cancelled),
            attempts_: 0u32,
        }
    }

    /// 借出 RPC 结果。
    pub fn result(&self) -> &RpcResult<Rep> {
        &self.result_
    }

    /// 消费并返回 RPC 结果。
    pub fn into_result(self) -> RpcResult<Rep> {
        self.result_
    }

    /// 最后一次尝试的观察。
    pub fn observation(&self) -> &AttemptObservation {
        &self.observation_
    }

    /// 最后一次尝试中的认证挑战（若有）。
    pub fn challenge(&self) -> Option<&AuthChallenge<Global>> {
        self.observation_.challenge()
    }

    /// 完成的尝试次数。
    pub const fn attempts(&self) -> u32 {
        self.attempts_
    }
}

/// 操作期的尝试控制器。
///
/// 它持有不可变计划、分类器与反应策略；唯一的尝试循环由
/// [`AttemptController::run_typed_unary_with_cancel_`]（以及公开的
/// [`call_endpoint_typed_with_policy_async`]）驱动。策略只返回动作，凭据获取由控制器调用。
pub struct AttemptController {
    /// 操作计划。
    plan_: AttemptPlan,

    /// 结果分类器。
    classifier_: Arc<dyn TrOutcomeClassifier>,

    /// 反应策略。
    policy_: Arc<dyn TrAttemptPolicy>,
}

impl AttemptController {
    /// 由计划、分类器与反应策略构造。
    pub fn new(
        plan: AttemptPlan,
        classifier: Arc<dyn TrOutcomeClassifier>,
        policy: Arc<dyn TrAttemptPolicy>,
    ) -> Self {
        AttemptController {
            plan_: plan,
            classifier_: classifier,
            policy_: policy,
        }
    }

    /// 操作计划。
    pub const fn plan(&self) -> &AttemptPlan {
        &self.plan_
    }

    /// 对一个观察结果调用分类器与策略，返回下一步动作。
    pub fn decide(
        &self,
        observation: &AttemptObservation,
        attempt_no: u32,
        auth_retry_used: bool,
    ) -> AttemptAction {
        let class = self.classifier_.classify(observation);
        let budget = AttemptBudget::new(
            attempt_no,
            self.plan_.max_attempts(),
            self.plan_.allow_auth_retry(),
            auth_retry_used,
        );
        self.policy_.decide(&class, &budget)
    }

    /// 驱动 typed unary 的单一尝试循环。
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn run_typed_unary_with_cancel_<'f, C, Req, Rep, M, K>(
        &'f self,
        client: &'f MptpClient<C>,
        method: AccessMethod,
        location: &'f str,
        info: &'static RpcDataTypeInfo,
        request: &'f Req,
        extra_headers: Option<&'f Headers<Global>>,
        policy: &'f ClientPolicy<M>,
        cookie_target: Option<&'f CookieRequestTarget<Global>>,
        elapsed: Duration,
        cancel: K,
    ) -> PolicyCallOutcome<Rep>
    where
        C: rpc_client::TrRpcClientConfig + 'f,
        Req: TrBodyCodec + 'f,
        Rep: TrBodyCodec + 'f,
        M: TrCredentialManager,
        K: TrCancellationToken,
    {
        let mut attempt_no = 0u32;
        let mut auth_retry_used = false;
        let mut last: Option<PolicyCallOutcome<Rep>> = None;
        loop {
            if cancel.is_cancelled() {
                return match last {
                    Option::Some(outcome) => outcome,
                    Option::None => PolicyCallOutcome::cancelled(),
                };
            }
            let seen_epoch = policy.credentials_.epoch();
            attempt_no = attempt_no.saturating_add(1);
            let context = AttemptContext::new(attempt_no);
            let result = typed_unary_attempt_async_(
                client,
                method,
                location,
                info,
                request,
                extra_headers,
                policy,
                cookie_target,
                elapsed,
                &context,
                cancel.child_token(),
            )
            .await;
            let (rpc_result, observation) = result.into_parts();
            let action = self.decide(&observation, attempt_no, auth_retry_used);
            let outcome = PolicyCallOutcome::new(rpc_result, observation, attempt_no);
            match action {
                AttemptAction::Return | AttemptAction::Fallback | AttemptAction::Abort => {
                    return outcome;
                }
                AttemptAction::Retry => {
                    if attempt_no >= self.plan_.max_attempts() {
                        return outcome;
                    }
                    last = Option::Some(outcome);
                }
                AttemptAction::AcquireCredentialThenRetry { request }
                | AttemptAction::RefreshCredentialThenRetry { request } => {
                    if auth_retry_used || attempt_no >= self.plan_.max_attempts() {
                        return outcome;
                    }
                    auth_retry_used = true;
                    last = Option::Some(outcome);
                    let acquired = policy
                        .credentials_
                        .acquire_async(&request, seen_epoch)
                        .may_cancel_with(cancel.child_token())
                        .await;
                    if acquired.is_err() {
                        return match last {
                            Option::Some(outcome) => outcome,
                            Option::None => PolicyCallOutcome::cancelled(),
                        };
                    }
                }
            }
        }
    }
}

/// 一次尝试的上下文。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AttemptContext {
    /// 1-based 尝试序号。
    attempt_no_: u32,
}

impl AttemptContext {
    /// 构造尝试上下文。
    pub const fn new(attempt_no: u32) -> Self {
        AttemptContext { attempt_no_: attempt_no }
    }

    /// 1-based 尝试序号。
    pub const fn attempt_no(&self) -> u32 {
        self.attempt_no_
    }
}

fn cancelled_result_<Rep>() -> AttemptResult<Rep> {
    AttemptResult::new(
        Result::Err(RpcError::Cancelled),
        AttemptObservation::failed(AttemptFailureKind::Cancelled),
    )
}

fn failure_from_cancel_<Rep, K>(error: RpcError, cancel: &K) -> AttemptResult<Rep>
where
    K: TrCancellationToken,
{
    if cancel.is_cancelled() {
        return cancelled_result_();
    }
    let kind = match &error {
        RpcError::Encode(_) => AttemptFailureKind::Encode,
        RpcError::Decode(_) => AttemptFailureKind::Decode,
        RpcError::Cancelled => AttemptFailureKind::Cancelled,
        _ => AttemptFailureKind::Transport,
    };
    AttemptResult::new(Result::Err(error), AttemptObservation::failed(kind))
}

fn extract_challenge_<B>(headers: Option<&Headers<B>>) -> Option<AuthChallenge<Global>>
where
    B: AllocatorClone,
{
    let headers = headers?;
    let values = headers.try_get_vals(StdHeaderKey::Auth_Challenge)?;
    for value in values {
        if let Result::Ok(challenge) = auth_challenge_from_header_val_in::<B, Global>(value, Global) {
            return Option::Some(challenge);
        }
    }
    Option::None
}

/// 执行一次 typed unary 尝试并返回结果与观察。
///
/// 它负责请求头（额外头、cookie jar 挂载、协议头）、请求体发送、回复前缀读取、回复里的
/// `Set-Cookie` 更新（所有最终响应）以及 401/403 挑战提取。
#[allow(clippy::too_many_arguments)]
async fn typed_unary_attempt_async_<'f, C, Req, Rep, M, K>(
    client: &'f MptpClient<C>,
    method: AccessMethod,
    location: &'f str,
    info: &'static RpcDataTypeInfo,
    request: &'f Req,
    extra_headers: Option<&'f Headers<Global>>,
    policy: &'f ClientPolicy<M>,
    cookie_target: Option<&'f CookieRequestTarget<Global>>,
    elapsed: Duration,
    context: &AttemptContext,
    cancel: K,
) -> AttemptResult<Rep>
where
    C: rpc_client::TrRpcClientConfig + 'f,
    Req: TrBodyCodec + 'f,
    Rep: TrBodyCodec + 'f,
    M: TrCredentialManager,
    K: TrCancellationToken,
{
    let _ = context;
    let alloc = client.bump().clone();
    let mut headers = Headers::new_in(alloc.clone());
    if let Option::Some(extra) = extra_headers {
        for (key, value) in extra.iter() {
            headers.add(
                key.realloc_in(alloc.clone()),
                value.realloc_in(alloc.clone()),
            );
        }
    }
    if let Option::Some(target) = cookie_target {
        let cookie_result = policy
            .cookies_
            .attach_cookie_header_async(target, elapsed, &mut headers)
            .may_cancel_with(cancel.child_token())
            .await;
        if cookie_result.is_err() && cancel.is_cancelled() {
            return cancelled_result_();
        }
    }
    headers.set_num(
        StdHeaderKey::Body_Transfer,
        StdHeaderVal::Body_Transfer_Chunked.into_inner(),
    );
    apply_request_type_headers(&mut headers, method, info);
    if let Option::Some(accept) = info.accept() {
        write_accept(&mut headers, accept);
    }
    let prefix =
        RequestPrefix::with_headers_in(method, location, Option::Some(headers), alloc.clone());
    let mut session = match client
        .request_roundtrip_async(prefix)
        .may_cancel_with(cancel.child_token())
        .await
    {
        Result::Ok(session) => session,
        Result::Err(err) => {
            return failure_from_cancel_(
                RpcError::Transport(format!("发起 {location} 失败：{err}")),
                &cancel,
            );
        }
    };

    let mut ring = BodyRing_::new_unchecked([MaybeUninit::uninit(); K_BODY_RING_CAP_]);
    let (mut writer, mut reader) = BodyRing_::split(&mut ring);
    let encode_cancel = cancel.child_token();
    let encode_fut = async move {
        let result = encode_into_async_(request, &mut writer, encode_cancel).await;
        writer.close();
        result
    };
    let send_fut = session
        .send_req_body_async(&mut reader)
        .may_cancel_with(cancel.child_token());
    let (encode_res, send_res) = futures::future::join(encode_fut, send_fut).await;
    if let Result::Err(err) = encode_res {
        return failure_from_cancel_(err, &cancel);
    }
    if let Result::Err(err) = send_res {
        return failure_from_cancel_(
            RpcError::Transport(format!("发送 {location} 请求体失败：{err}")),
            &cancel,
        );
    }

    let response = match session
        .recv_resp_prefix_async()
        .may_cancel_with(cancel.child_token())
        .await
    {
        Result::Ok(response) => response,
        Result::Err(err) => {
            return failure_from_cancel_(
                RpcError::Transport(format!("接收 {location} 回复前缀失败：{err}")),
                &cancel,
            );
        }
    };
    let challenge = extract_challenge_(response.headers());
    if let (Option::Some(target), Option::Some(response_headers)) =
        (cookie_target, response.headers())
    {
        let cookie_result = policy
            .cookies_
            .apply_set_cookie_header_async(target, elapsed, response_headers)
            .may_cancel_with(cancel.child_token())
            .await;
        if cookie_result.is_err() && cancel.is_cancelled() {
            return cancelled_result_();
        }
    }
    let status = response.status();
    let mut body_read = match session
        .recv_resp_body_async()
        .may_cancel_with(cancel.child_token())
        .await
    {
        Result::Ok(body_read) => body_read,
        Result::Err(err) => {
            return failure_from_cancel_(
                RpcError::Transport(format!("取 {location} 回复体失败：{err}")),
                &cancel,
            );
        }
    };
    if status != Status::Ok {
        let size = response
            .headers()
            .and_then(|headers| headers.body_size())
            .unwrap_or(0usize);
        let body = match read_body_async_(&mut body_read, size, cancel.child_token()).await {
            Result::Ok(body) => body,
            Result::Err(err) => {
                return AttemptResult::new(
                    Result::Err(err),
                    AttemptObservation::remote(status, challenge),
                );
            }
        };
        return AttemptResult::new(
            Result::Err(RpcError::Remote { status, body }),
            AttemptObservation::remote(status, challenge),
        );
    }

    let empty_headers = Headers::new_in(alloc.clone());
    let response_headers = response.headers().unwrap_or(&empty_headers);
    if let Result::Err(rejection) = validate_response_types(method, response_headers, info) {
        let status = rejection.status();
        let body = rejection.to_string().into_bytes();
        return AttemptResult::new(
            Result::Err(RpcError::Remote { status, body }),
            AttemptObservation::remote(status, Option::None),
        );
    }
    match decode_from_async_::<Rep, _, _>(&mut body_read, cancel.child_token()).await {
        Result::Ok(reply) => {
            AttemptResult::new(Result::Ok(reply), AttemptObservation::success(Status::Ok))
        }
        Result::Err(err) => failure_from_cancel_(err, &cancel),
    }
}

/// 客户端操作策略的装配结果。
///
/// 它持有 cookie jar（共享给凭据提供者）、cookie 目标配置、分类器、反应策略与凭据管理器。
/// 用法：先装配（[`ClientPolicy::new`] 与消费式 builder），再通过
/// [`call_endpoint_typed_with_policy_async`] 发起操作。
pub struct ClientPolicy<M = NoCredentialManager> {
    /// 共享的 cookie jar 实例。
    cookies_: Arc<InMemCookiesJar<Global>>,

    /// 请求 target 没有 authority 时使用的默认 host。
    cookie_default_host_: Option<String>,

    /// 当前连接是否安全（用于 cookie 的 Secure 判断）。
    cookie_secure_: bool,

    /// 结果分类器。
    classifier_: Arc<dyn TrOutcomeClassifier>,

    /// 反应策略。
    attempt_policy_: Arc<dyn TrAttemptPolicy>,

    /// 凭据管理器。
    credentials_: M,
}

impl ClientPolicy<NoCredentialManager> {
    /// 构造默认策略：内存 cookie jar、默认分类器、认证重试策略、无凭据管理器。
    pub fn new() -> Self {
        ClientPolicy {
            cookies_: Arc::new(InMemCookiesJar::new(Global)),
            cookie_default_host_: Option::None,
            cookie_secure_: false,
            classifier_: Arc::new(AuthOutcomeClassifier),
            attempt_policy_: Arc::new(AuthRetryPolicy),
            credentials_: NoCredentialManager,
        }
    }
}

impl Default for ClientPolicy<NoCredentialManager> {
    fn default() -> Self {
        Self::new()
    }
}

impl<M> ClientPolicy<M> {
    /// 使用共享 cookie jar（例如凭据提供者也持有同一实例）。
    pub fn with_cookie_jar(mut self, jar: Arc<InMemCookiesJar<Global>>) -> Self {
        self.cookies_ = jar;
        self
    }

    /// 设置无 authority 请求 target 使用的默认 host。
    pub fn with_cookie_default_host(mut self, host: &str) -> Self {
        self.cookie_default_host_ = Option::Some(String::from(host));
        self
    }

    /// 设置当前连接是否安全。
    pub fn with_cookie_secure(mut self, secure: bool) -> Self {
        self.cookie_secure_ = secure;
        self
    }

    /// 替换结果分类器。
    pub fn with_classifier(mut self, classifier: Arc<dyn TrOutcomeClassifier>) -> Self {
        self.classifier_ = classifier;
        self
    }

    /// 替换反应策略。
    pub fn with_attempt_policy(mut self, policy: Arc<dyn TrAttemptPolicy>) -> Self {
        self.attempt_policy_ = policy;
        self
    }

    /// 替换凭据管理器。
    pub fn with_auth<M2>(self, credentials: M2) -> ClientPolicy<M2> {
        ClientPolicy {
            cookies_: self.cookies_,
            cookie_default_host_: self.cookie_default_host_,
            cookie_secure_: self.cookie_secure_,
            classifier_: self.classifier_,
            attempt_policy_: self.attempt_policy_,
            credentials_: credentials,
        }
    }

    /// 共享 cookie jar。
    pub fn cookie_jar(&self) -> &Arc<InMemCookiesJar<Global>> {
        &self.cookies_
    }

    /// 无 authority 时的默认 host。
    pub fn cookie_default_host(&self) -> Option<&str> {
        self.cookie_default_host_.as_deref()
    }

    /// 当前连接是否安全。
    pub const fn cookie_secure(&self) -> bool {
        self.cookie_secure_
    }

    /// 结果分类器。
    pub fn classifier(&self) -> &Arc<dyn TrOutcomeClassifier> {
        &self.classifier_
    }

    /// 反应策略。
    pub fn attempt_policy(&self) -> &Arc<dyn TrAttemptPolicy> {
        &self.attempt_policy_
    }

    /// 凭据管理器。
    pub const fn credential_manager(&self) -> &M {
        &self.credentials_
    }

    /// 为一次操作位置构造 cookie 请求目标。
    ///
    /// 当前 MPTP 的 `location` 是资源路径，不是 RFC 3986 request target：这里只把
    /// `location` 当作 canonical path 处理（见 [`mptp_wire::path::normalize_path`]），
    /// host 只来自 [`cookie_default_host`](Self::cookie_default_host) 或未来的显式连接
    /// 字段，不会从 `location` 解析 authority。未配置默认 host（或 host 非法）时返回
    /// `None`（不猜 host）；path 规范化不会失败，也不影响 RPC 本身继续执行。
    pub fn cookie_request_target(&self, location: &str) -> Option<CookieRequestTarget<Global>> {
        let default_host = self.cookie_default_host_.as_deref()?;
        CookieRequestTarget::from_parts(
            Option::Some(default_host),
            location,
            self.cookie_secure_,
            Global,
        )
        .ok()
    }
}

/// 发起一次带操作策略的 typed unary 调用。
///
/// 这是 P2 的新入口；`#[rpc]` 宏暂不传递策略句柄。它使用
/// [`ClientPolicy`] 的 cookie jar 自动挂载与更新 `Set-Cookie`，按 `capabilities` 生成计划，
/// 并由单一 [`AttemptController`] 处理认证挑战重试、预算与取消。
///
/// 返回 [`PolicyCallOutcome`]，最终 401/403 的挑战不会被丢弃；只要结果可写
/// `outcome.into_result()`。
#[allow(clippy::too_many_arguments)]
pub fn call_endpoint_typed_with_policy_async<'f, C, Req, Rep, M>(
    client: &'f MptpClient<C>,
    method: AccessMethod,
    path: &'static str,
    info: &'static RpcDataTypeInfo,
    request: Req,
    extra_headers: Option<&'f Headers<Global>>,
    policy: &'f ClientPolicy<M>,
    capabilities: OperationCapabilities,
    elapsed: Duration,
) -> impl TrMayCancel<'f, MayCancelOutput = PolicyCallOutcome<Rep>> + 'f
where
    C: rpc_client::TrRpcClientConfig + 'f,
    Req: TrBodyCodec + 'f,
    Rep: TrBodyCodec + 'f,
    M: TrCredentialManager + 'f,
{
    EndpointCallPolicyAsync::new(
        client,
        method,
        path,
        info,
        request,
        extra_headers,
        policy,
        capabilities,
        elapsed,
    )
}

#[allow(clippy::needless_lifetimes, clippy::too_many_arguments)]
#[gen_may_cancel_future(EndpointCallPolicy, pub(crate), new(pub(crate)))]
async fn endpoint_call_policy_async_<'f, C, Req, Rep, M, K>(
    client: &'f MptpClient<C>,
    method: AccessMethod,
    location: &'f str,
    info: &'static RpcDataTypeInfo,
    request: Req,
    extra_headers: Option<&'f Headers<Global>>,
    policy: &'f ClientPolicy<M>,
    capabilities: OperationCapabilities,
    elapsed: Duration,
    cancel: K,
) -> PolicyCallOutcome<Rep>
where
    C: rpc_client::TrRpcClientConfig + 'f,
    Req: TrBodyCodec + 'f,
    Rep: TrBodyCodec + 'f,
    M: TrCredentialManager + 'f,
    K: TrCancellationToken,
{
    let operation =
        UnaryOperation::new(method, location, &request, capabilities).with_headers(extra_headers);
    let plan = AttemptPlan::from_capabilities(operation.capabilities());
    let controller = AttemptController::new(
        plan,
        Arc::clone(policy.classifier()),
        Arc::clone(policy.attempt_policy()),
    );
    let cookie_target = policy.cookie_request_target(location);
    controller
        .run_typed_unary_with_cancel_(
            client,
            method,
            location,
            info,
            &request,
            extra_headers,
            policy,
            cookie_target.as_ref(),
            elapsed,
            cancel,
        )
        .await
}

#[cfg(test)]
mod tests_ {
    use alloc::{alloc::Global, sync::Arc};
    use core::{
        sync::atomic::{AtomicUsize, Ordering},
        time::Duration,
    };

    use crate::x_deps::abs_mptp::{
        auth::AuthChallengeError,
        spec::{Status, access_method::AccessMethod},
    };
    use gen_mcf2::gen_may_cancel_future;
    use mptp_wire::{
        auth::AuthChallenge,
        cookies::{CookieRequestTarget, InMemCookiesJar},
    };

    use super::{
        AttemptController, AttemptPlan, AttemptResult, AuthManager, AuthOutcomeClassifier,
        AuthRetryPolicy, ClientPolicy, CredentialError, CredentialRequest, NoCredentialManager,
        OperationCapabilities, OutcomeClass, PolicyCallOutcome, TrAttemptPolicy,
        TrCredentialManager, TrCredentialProvider, TrOutcomeClassifier, UnaryOperation,
        AttemptAction, AttemptObservation,
    };
    use crate::x_deps::abs_cancel::{
        NonCancellableToken, TrCancellationToken, TrMayCancel,
    };

    fn challenge_(error: AuthChallengeError) -> AuthChallenge<Global> {
        AuthChallenge::new(error, Global)
            .with_realm("realm-a", Global)
            .with_scopes(["read"], Global)
            .with_scheme("session", Global)
            .with_login_location("/login", Global)
    }

    /// 测试能力到尝试计划的默认映射：只有可重放且幂等的 unary 获得一次认证重试预算。
    /// Test the default capability-to-plan mapping: only replayable idempotent unary
    /// operations get one auth-retry budget.
    ///
    /// - 手段：分别对幂等 unary、非幂等 unary、流式、绕过认证的能力生成 `AttemptPlan`。
    /// - 判断：只有幂等 unary 的 `max_attempts == 2` 且允许认证重试，其余均为 1 且不允许。
    ///
    /// - Means: build plans for idempotent unary, non-idempotent unary, streaming and
    ///   auth-bypass capabilities.
    /// - Verdict: only the idempotent unary gets `max_attempts == 2` and auth retry; the
    ///   others get 1 and no auth retry.
    #[test]
    fn plan_from_capabilities_() {
        let idempotent = AttemptPlan::from_capabilities(OperationCapabilities::unary_idempotent());
        assert_eq!(idempotent.max_attempts(), 2u32);
        assert!(idempotent.allow_auth_retry());
        for capabilities in [
            OperationCapabilities::unary_non_idempotent(),
            OperationCapabilities::streaming_operation(),
            OperationCapabilities::unary_idempotent().with_bypass_auth(true),
        ] {
            let plan = AttemptPlan::from_capabilities(capabilities);
            assert_eq!(plan.max_attempts(), 1u32);
            assert!(!plan.allow_auth_retry());
        }
        assert_eq!(
            AttemptPlan::from_capabilities(OperationCapabilities::unary_idempotent())
                .with_max_attempts(0)
                .max_attempts(),
            1u32
        );
    }

    /// 测试默认分类器与认证重试策略对成功、401 挑战、403 和取消的分类与动作。
    /// Test how the default classifier and auth retry policy classify and act on success,
    /// 401 challenges, 403 and cancellation.
    ///
    /// - 手段：构造不同 `AttemptObservation`，经 `AttemptController::decide` 与
    ///   `AuthRetryPolicy::decide` 得到动作。
    /// - 判断：MissingToken/InvalidToken 在预算内返回获取凭据动作；InsufficientScope/403/
    ///   未知挑战/成功/取消不触发登录；取消返回 Abort。
    ///
    /// - Means: build different `AttemptObservation` values and call
    ///   `AttemptController::decide` and `AuthRetryPolicy::decide`.
    /// - Verdict: MissingToken/InvalidToken inside budget request credentials;
    ///   InsufficientScope/403/unknown/success do not; cancellation returns Abort.
    #[test]
    fn classification_and_auth_retry_policy_() {
        let controller = AttemptController::new(
            AttemptPlan::from_capabilities(OperationCapabilities::unary_idempotent()),
            Arc::new(AuthOutcomeClassifier),
            Arc::new(AuthRetryPolicy),
        );

        let missing = AttemptObservation::remote(
            Status::Unauthorized,
            Some(challenge_(AuthChallengeError::MissingToken)),
        );
        assert!(matches!(
            controller.decide(&missing, 1u32, false),
            AttemptAction::AcquireCredentialThenRetry { .. }
        ));
        assert!(matches!(
            controller.decide(&missing, 2u32, false),
            AttemptAction::Return
        ));
        assert!(matches!(
            controller.decide(&missing, 1u32, true),
            AttemptAction::Return
        ));

        let invalid = AttemptObservation::remote(
            Status::Unauthorized,
            Some(challenge_(AuthChallengeError::InvalidToken)),
        );
        assert!(matches!(
            controller.decide(&invalid, 1u32, false),
            AttemptAction::AcquireCredentialThenRetry { .. }
        ));

        let unknown = AttemptObservation::remote(
            Status::Unauthorized,
            Some(challenge_(AuthChallengeError::Unknown(77u8))),
        );
        assert!(matches!(
            controller.decide(&unknown, 1u32, false),
            AttemptAction::Return
        ));

        let forbidden = AttemptObservation::remote(
            Status::Forbidden,
            Some(challenge_(AuthChallengeError::InsufficientScope)),
        );
        assert!(matches!(
            controller.decide(&forbidden, 1u32, false),
            AttemptAction::Return
        ));

        let success = AttemptObservation::success(Status::Ok);
        assert!(matches!(
            controller.decide(&success, 1u32, false),
            AttemptAction::Return
        ));
        assert!(matches!(
            AuthOutcomeClassifier.classify(&success),
            OutcomeClass::Success
        ));

        let cancelled = AttemptObservation::failed(super::AttemptFailureKind::Cancelled);
        assert!(matches!(
            controller.decide(&cancelled, 1u32, false),
            AttemptAction::Abort
        ));

        let non_idempotent = AttemptController::new(
            AttemptPlan::from_capabilities(OperationCapabilities::unary_non_idempotent()),
            Arc::new(AuthOutcomeClassifier),
            Arc::new(AuthRetryPolicy),
        );
        assert!(matches!(
            non_idempotent.decide(&missing, 1u32, false),
            AttemptAction::Return
        ));
    }

    /// 测试 `UnaryOperation` 通过 `TrOperationFactory` 暴露目标、请求与能力。
    /// Test that `UnaryOperation` exposes method, location, request and capabilities through
    /// `TrOperationFactory`.
    ///
    /// - 手段：构造 `UnaryOperation` 并调用 trait 方法。
    /// - 判断：方法、位置、请求引用与能力值一致。
    ///
    /// - Means: construct a `UnaryOperation` and call the trait methods.
    /// - Verdict: method, location, request reference and capabilities match.
    #[test]
    fn unary_operation_exposes_factory_view_() {
        use super::TrOperationFactory;

        let request = 42u64;
        let operation = UnaryOperation::new(
            AccessMethod::Call,
            "/api/v1",
            &request,
            OperationCapabilities::unary_idempotent(),
        );
        assert_eq!(
            operation.method(),
            AccessMethod::Call
        );
        assert_eq!(operation.location(), "/api/v1");
        assert_eq!(*operation.request(), 42u64);
        assert!(operation.capabilities().idempotent());
        assert!(operation.extra_headers().is_none());
    }

    /// 测试策略构建器共享 cookie jar、默认 host/secure 与路径语义的 cookie 目标构造。
    /// Test that the policy builder shares the cookie jar and builds cookie request
    /// targets from path semantics with the default host and secure flag.
    ///
    /// - 手段：用 `ClientPolicy::new` 装配 jar、默认 host 与 secure，再构造普通路径、
    ///   带 authority 形态的路径与含 dot-segment 的路径；无默认 host 时再构造一次；
    ///   同时验证 `CookieRequestTarget::from_target` 的通用解析能力仍可用。
    /// - 判断：jar 是同一实例；host 始终来自默认 host（不采用 authority 形态里的
    ///   host）；path 经 canonical 规则规范化；无默认 host 时返回 `None`。
    ///
    /// - Means: build a policy with a shared jar, default host and secure flag, then build
    ///   targets for a plain path, an authority-shaped path and a dot-segment path; repeat
    ///   without a default host; also check that `CookieRequestTarget::from_target` still
    ///   provides the generic parser.
    /// - Verdict: the jar is the same instance; the host always comes from the default host
    ///   (never from an authority-shaped path); the path is canonicalized; without a default
    ///   host the target is `None`.
    #[test]
    fn policy_cookie_targets_and_builder_() {
        let jar = Arc::new(InMemCookiesJar::new(Global));
        let policy = ClientPolicy::new()
            .with_cookie_jar(Arc::clone(&jar))
            .with_cookie_default_host("api.example.com")
            .with_cookie_secure(true);
        assert!(Arc::ptr_eq(policy.cookie_jar(), &jar));
        assert_eq!(policy.cookie_default_host(), Some("api.example.com"));
        assert!(policy.cookie_secure());

        let path_only = policy
            .cookie_request_target("/api/v1")
            .expect("有默认 host 应能构造目标");
        assert_eq!(path_only.host_str(), Some("api.example.com"));
        assert_eq!(path_only.path_str(), "/api/v1");

        let authority_shaped = policy
            .cookie_request_target("//other.example.com/api/v1")
            .expect("路径形态仍应能构造目标");
        assert_eq!(authority_shaped.host_str(), Some("api.example.com"));
        assert_eq!(
            authority_shaped.path_str(),
            "/other.example.com/api/v1"
        );

        let dot_segments = policy
            .cookie_request_target("/api//x/../v1/")
            .expect("dot-segment 路径应能构造目标");
        assert_eq!(dot_segments.host_str(), Some("api.example.com"));
        assert_eq!(dot_segments.path_str(), "/api/v1/");
        assert!(dot_segments.is_secure());

        assert!(ClientPolicy::new().cookie_request_target("/api/v1").is_none());
        assert!(ClientPolicy::new()
            .cookie_request_target("//other.example.com/api/v1")
            .is_none());

        let policy_with_auth = policy.with_auth(NoCredentialManager);
        assert!(Arc::ptr_eq(policy_with_auth.cookie_jar(), &jar));

        let generic = CookieRequestTarget::from_target("//other.example.com/api/v1", false, Global)
            .expect("通用 request-target 解析能力仍可用");
        assert_eq!(generic.host_str(), Some("other.example.com"));
        assert_eq!(generic.path_str(), "/api/v1");
    }

    /// 测试默认无凭据管理器立即返回 `Unavailable` 且版本为 0。
    /// Test that the default no-credential manager reports epoch 0 and returns
    /// `Unavailable`.
    ///
    /// - 手段：构造 `NoCredentialManager` 并调用 `epoch` / `acquire_async`。
    /// - 判断：版本为 0，获取返回 `Unavailable`。
    ///
    /// - Means: construct `NoCredentialManager` and call `epoch` / `acquire_async`.
    /// - Verdict: epoch is 0 and acquisition yields `Unavailable`.
    #[tokio::test]
    async fn no_credential_manager_is_unavailable_() {
        let manager = NoCredentialManager;
        assert_eq!(manager.epoch(), 0u64);
        let request =
            CredentialRequest::new(AuthChallengeError::MissingToken, None, &[], None, None);
        let result = manager
            .acquire_async(&request, 0u64)
            .may_cancel_with(NonCancellableToken::new())
            .await;
        assert_eq!(result, Err(CredentialError::Unavailable));
    }

    struct TestProvider {
        count_: Arc<AtomicUsize>,
        delay_: Duration,
    }

    impl TrCredentialProvider for TestProvider {
        fn login_async<'f>(
            &'f self,
            _request: &'f CredentialRequest,
        ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), CredentialError>> {
            TestLoginAsync::new(self)
        }
    }

    #[allow(clippy::needless_lifetimes)]
    #[gen_may_cancel_future(TestLogin, pub(crate), new(pub(crate)))]
    async fn test_login_async_<'f, K>(
        provider: &'f TestProvider,
        cancel: K,
    ) -> Result<(), CredentialError>
    where
        K: TrCancellationToken,
    {
        let _ = cancel;
        tokio::time::sleep(provider.delay_).await;
        let _ = provider.count_.fetch_add(1usize, Ordering::SeqCst);
        Result::Ok(())
    }

    /// 测试 AuthManager 的单飞、凭据版本推进与跳过重复登录。
    /// Test AuthManager singleflight, epoch advancement and skipping duplicate logins.
    ///
    /// - 手段：用带延迟的测试提供者并发调用三次 `acquire_async`（同一 `seen_epoch=0`），
    ///   再分别用旧/新版本调用。
    /// - 判断：三个并发调用只触发一次登录；旧版本调用跳过；新版本调用触发第二次登录；版本递增。
    ///
    /// - Means: run three concurrent `acquire_async` calls with `seen_epoch = 0` against a
    ///   delayed test provider, then call with the old and new epochs.
    /// - Verdict: concurrent calls trigger one login; the stale epoch skips; the new epoch
    ///   triggers a second login and the epoch advances.
    #[tokio::test]
    async fn auth_manager_singleflight_and_epoch_() {
        let count = Arc::new(AtomicUsize::new(0usize));
        let provider = TestProvider {
            count_: Arc::clone(&count),
            delay_: Duration::from_millis(20),
        };
        let manager = AuthManager::new(provider);
        let request = CredentialRequest::new(
            AuthChallengeError::MissingToken,
            Some("realm-a"),
            &["read"],
            Some("session"),
            Some("/login"),
        );

        let first = async {
            manager
                .acquire_async(&request, 0u64)
                .may_cancel_with(NonCancellableToken::new())
                .await
        };
        let second = async {
            manager
                .acquire_async(&request, 0u64)
                .may_cancel_with(NonCancellableToken::new())
                .await
        };
        let third = async {
            manager
                .acquire_async(&request, 0u64)
                .may_cancel_with(NonCancellableToken::new())
                .await
        };
        let (r1, r2, r3) = tokio::join!(first, second, third);
        r1.expect("第一次获取应成功");
        r2.expect("单飞等待者应成功");
        r3.expect("单飞等待者应成功");
        assert_eq!(count.load(Ordering::SeqCst), 1usize);
        assert_eq!(manager.epoch(), 1u64);

        manager
            .acquire_async(&request, 0u64)
            .may_cancel_with(NonCancellableToken::new())
            .await
            .expect("旧版本应直接跳过");
        assert_eq!(count.load(Ordering::SeqCst), 1usize);

        manager
            .acquire_async(&request, 1u64)
            .may_cancel_with(NonCancellableToken::new())
            .await
            .expect("新版本应触发登录");
        assert_eq!(count.load(Ordering::SeqCst), 2usize);
        assert_eq!(manager.epoch(), 2u64);
    }

    /// 测试等待进行中登录的通知源时可被取消，且不产生额外登录。
    /// Test that waiting for the in-flight login notification can be cancelled without
    /// starting an extra login.
    ///
    /// - 手段：让 leader 的登录延迟 50ms；另一个等待者用 10ms 后触发的取消源中止。
    /// - 判断：leader 成功且 epoch 推进；等待者返回 `Cancelled`；提供者只被调用一次。
    ///
    /// - Means: make the leader's login take 50ms while a waiter is cancelled after 10ms.
    /// - Verdict: the leader succeeds and advances the epoch; the waiter returns
    ///   `Cancelled`; the provider is called once.
    #[tokio::test]
    async fn auth_manager_waiter_can_be_cancelled_() {
        let count = Arc::new(AtomicUsize::new(0usize));
        let manager = AuthManager::new(TestProvider {
            count_: Arc::clone(&count),
            delay_: Duration::from_millis(50),
        });
        let request = CredentialRequest::new(
            AuthChallengeError::MissingToken,
            Some("realm-a"),
            &["read"],
            Some("session"),
            Some("/login"),
        );
        let cancel_source = cantok_rs::CancellationSource::new();
        let cancel_token = cancel_source.child_token();

        let leader = async {
            manager
                .acquire_async(&request, 0u64)
                .may_cancel_with(NonCancellableToken::new())
                .await
        };
        let waiter = async {
            manager
                .acquire_async(&request, 0u64)
                .may_cancel_with(cancel_token)
                .await
        };
        let canceller = async {
            tokio::time::sleep(Duration::from_millis(10)).await;
            let _ = cancel_source.cancel();
        };
        let (leader_result, waiter_result, ()) = tokio::join!(leader, waiter, canceller);
        leader_result.expect("leader 应成功");
        assert_eq!(waiter_result, Err(CredentialError::Cancelled));
        assert_eq!(count.load(Ordering::SeqCst), 1usize);
        assert_eq!(manager.epoch(), 1u64);
    }

    /// 测试 `PolicyCallOutcome` 保留最终挑战与尝试次数。
    /// Test that `PolicyCallOutcome` preserves the final challenge and attempt count.
    ///
    /// - 手段：构造带挑战的 `PolicyCallOutcome` 并调用访问器。
    /// - 判断：挑战、尝试次数与结果引用一致；`into_result` 返回原始错误。
    ///
    /// - Means: build a `PolicyCallOutcome` with a challenge and inspect its accessors.
    /// - Verdict: challenge, attempt count and result reference match; `into_result`
    ///   returns the original error.
    #[test]
    fn policy_outcome_preserves_challenge_() {
        let challenge = challenge_(AuthChallengeError::InvalidToken);
        let observation = AttemptObservation::remote(Status::Unauthorized, Some(challenge.clone()));
        let result: crate::messaging::RpcResult<()> = Result::Err(
            crate::messaging::RpcError::Remote {
                status: Status::Unauthorized,
                body: alloc::vec![1u8, 2u8],
            },
        );
        let outcome = PolicyCallOutcome::new(result, observation, 2u32);
        assert_eq!(outcome.attempts(), 2u32);
        assert_eq!(outcome.challenge(), Some(&challenge));
        assert!(outcome.result().is_err());
        assert!(outcome.into_result().is_err());
    }

    /// 测试 `AttemptResult` 组合结果与观察。
    /// Test `AttemptResult` combines a result with an observation.
    ///
    /// - 手段：构造 `AttemptResult` 并调用 `result` / `observation` / `into_parts`。
    /// - 判断：各访问器返回一致内容。
    ///
    /// - Means: build an `AttemptResult` and call `result`, `observation` and `into_parts`.
    /// - Verdict: every accessor returns matching content.
    #[test]
    fn attempt_result_exposes_parts_() {
        let result: crate::messaging::RpcResult<u32> = Result::Ok(7u32);
        let observation = AttemptObservation::success(Status::Ok);
        let attempt = AttemptResult::new(result, observation.clone());
        assert_eq!(attempt.result().as_ref().ok(), Some(&7u32));
        assert_eq!(attempt.observation(), &observation);
        let (result, observation) = attempt.into_parts();
        assert_eq!(result.as_ref().ok(), Some(&7u32));
        assert_eq!(observation, observation);
    }

    /// 测试 `AuthRetryPolicy` 对 403 / 未知挑战与预算耗尽的分类动作。
    /// Test `AuthRetryPolicy` decisions for 403 / unknown challenge and exhausted budget.
    ///
    /// - 手段：直接用 `TrAttemptPolicy::decide` 传入 `OutcomeClass` 与 `AttemptBudget`。
    /// - 判断：403、未知挑战与预算耗尽都返回 `Return`。
    ///
    /// - Means: call `TrAttemptPolicy::decide` with `OutcomeClass` and `AttemptBudget`.
    /// - Verdict: 403, unknown challenge and exhausted budget all return `Return`.
    #[test]
    fn auth_retry_policy_budget_edges_() {
        let policy = AuthRetryPolicy;
        let forbidden = OutcomeClass::Forbidden { challenge: None };
        let budget = super::AttemptBudget::new(1u32, 2u32, true, false);
        assert_eq!(policy.decide(&forbidden, &budget), AttemptAction::Return);

        let unknown = OutcomeClass::AuthChallenge(CredentialRequest::new(
            AuthChallengeError::Unknown(9u8),
            None,
            &[],
            None,
            None,
        ));
        assert_eq!(policy.decide(&unknown, &budget), AttemptAction::Return);

        let missing = OutcomeClass::AuthChallenge(CredentialRequest::new(
            AuthChallengeError::MissingToken,
            None,
            &[],
            None,
            None,
        ));
        let exhausted = super::AttemptBudget::new(2u32, 2u32, true, false);
        assert_eq!(policy.decide(&missing, &exhausted), AttemptAction::Return);
    }
}
