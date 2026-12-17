//! MPTP 级操作的请求、响应与结果类型。
//!
//! 这里的“操作”是协议层的一次请求/回复，不包含 RPC 的业务类型编解码；RPC 层可以在
//! 后续适配中复用同一组插件生命周期与结果类型。
//!
//! # `operation_`: MPTP-level request/response and outcome types
//!
//! An operation here is a protocol-level request/response exchange; RPC body codecs live in
//! the upper layer.

use alloc::{alloc::Global, string::String, vec::Vec};

use abs_mptp::spec::{Status, access_method::AccessMethod};
use mptp_wire::{Headers, auth::AuthChallenge};

use crate::{
    error_::MptpClientError,
    policy_::{AttemptFailureKind, AttemptObservation, OperationCapabilities},
};

/// 一次原始 MPTP unary 请求。
///
/// 请求体与额外头拥有所有权，因此一次逻辑操作可以按尝试次数重建请求。这里只描述 unary；
/// 流式操作与 RPC typed 操作在后续适配中接入同一插件生命周期。
///
/// # Examples
///
/// ```
/// use mptp_client::operation_::MptpUnaryRequest;
/// use mptp_client::policy_::OperationCapabilities;
/// use mptp_client::x_deps::abs_mptp::spec::access_method::AccessMethod;
///
/// let request = MptpUnaryRequest::new(
///     AccessMethod::View,
///     "/hello",
///     OperationCapabilities::unary_idempotent(),
/// );
/// assert_eq!(request.location(), "/hello");
/// ```
pub struct MptpUnaryRequest {
    /// 访问方法。
    method_: AccessMethod,

    /// 资源路径。
    location_: String,

    /// 请求体字节；空切片表示没有请求体。
    body_: Vec<u8>,

    /// 调用方额外请求头。
    extra_headers_: Option<Headers<Global>>,

    /// 操作能力声明。
    capabilities_: OperationCapabilities,
}

impl MptpUnaryRequest {
    /// 构造无请求体、无额外头的请求。
    pub fn new(method: AccessMethod, location: &str, capabilities: OperationCapabilities) -> Self {
        MptpUnaryRequest {
            method_: method,
            location_: String::from(location),
            body_: Vec::new(),
            extra_headers_: Option::None,
            capabilities_: capabilities,
        }
    }

    /// 设置请求体字节。
    pub fn with_body(mut self, body: &[u8]) -> Self {
        self.body_ = body.to_vec();
        self
    }

    /// 设置调用方额外请求头。
    pub fn with_extra_headers(mut self, headers: Headers<Global>) -> Self {
        self.extra_headers_ = Option::Some(headers);
        self
    }

    /// 访问方法。
    pub const fn method(&self) -> AccessMethod {
        self.method_
    }

    /// 资源路径。
    pub fn location(&self) -> &str {
        &self.location_
    }

    /// 请求体字节。
    pub fn body(&self) -> &[u8] {
        &self.body_
    }

    /// 调用方额外请求头。
    pub fn extra_headers(&self) -> Option<&Headers<Global>> {
        self.extra_headers_.as_ref()
    }

    /// 操作能力。
    pub const fn capabilities(&self) -> OperationCapabilities {
        self.capabilities_
    }
}

/// 一次 MPTP unary 操作的响应。
///
/// 非 200 状态也以 `Ok` 结果返回，状态与回复头保留在响应中；只有传输/取消/插件错误走
/// `Err`。
///
/// # Examples
///
/// ```
/// use mptp_client::operation_::MptpResponse;
///
/// fn assert_response(_: &MptpResponse) {}
/// ```
pub struct MptpResponse {
    /// 回复状态。
    status_: Status,

    /// 回复头快照。
    headers_: Option<Headers<Global>>,

    /// 回复体字节。
    body_: Vec<u8>,
}

impl MptpResponse {
    /// 构造响应。
    pub fn new(status: Status, headers: Option<Headers<Global>>, body: Vec<u8>) -> Self {
        MptpResponse {
            status_: status,
            headers_: headers,
            body_: body,
        }
    }

    /// 回复状态。
    pub const fn status(&self) -> Status {
        self.status_
    }

    /// 回复头快照。
    pub fn headers(&self) -> Option<&Headers<Global>> {
        self.headers_.as_ref()
    }

    /// 回复体字节。
    pub fn body(&self) -> &[u8] {
        &self.body_
    }

    /// 消费并返回回复体。
    pub fn into_body(self) -> Vec<u8> {
        self.body_
    }
}

/// 一次尝试的结果与观察。
pub struct MptpAttemptResult<Rep> {
    /// 操作结果。
    result_: Result<Rep, MptpClientError>,

    /// 尝试观察。
    observation_: AttemptObservation,
}

impl<Rep> MptpAttemptResult<Rep> {
    /// 由结果与观察构造。
    pub fn new(result: Result<Rep, MptpClientError>, observation: AttemptObservation) -> Self {
        MptpAttemptResult {
            result_: result,
            observation_: observation,
        }
    }

    /// 借出结果。
    pub fn result(&self) -> &Result<Rep, MptpClientError> {
        &self.result_
    }

    /// 尝试观察。
    pub fn observation(&self) -> &AttemptObservation {
        &self.observation_
    }

    /// 拆出结果与观察。
    pub fn into_parts(self) -> (Result<Rep, MptpClientError>, AttemptObservation) {
        (self.result_, self.observation_)
    }
}

/// 一次策略化 MPTP 调用的最终结果。
///
/// 保留最后一次尝试的观察（包括最终挑战）与尝试次数；上层 RPC 适配可以将其转换为
/// 保留挑战的 `PolicyCallOutcome`。
pub struct MptpCallOutcome<Rep> {
    /// 结果。
    result_: Result<Rep, MptpClientError>,

    /// 最后一次尝试的观察。
    observation_: AttemptObservation,

    /// 已完成的尝试次数。
    attempts_: u32,
}

impl<Rep> MptpCallOutcome<Rep> {
    /// 构造最终结果。
    pub fn new(
        result: Result<Rep, MptpClientError>,
        observation: AttemptObservation,
        attempts: u32,
    ) -> Self {
        MptpCallOutcome {
            result_: result,
            observation_: observation,
            attempts_: attempts,
        }
    }

    /// 取消时返回的结果。
    pub fn cancelled() -> Self {
        MptpCallOutcome {
            result_: Result::Err(MptpClientError::Cancelled),
            observation_: AttemptObservation::failed(AttemptFailureKind::Cancelled),
            attempts_: 0u32,
        }
    }

    /// 借出结果。
    pub fn result(&self) -> &Result<Rep, MptpClientError> {
        &self.result_
    }

    /// 消费并返回结果。
    pub fn into_result(self) -> Result<Rep, MptpClientError> {
        self.result_
    }

    /// 最后一次尝试的观察。
    pub fn observation(&self) -> &AttemptObservation {
        &self.observation_
    }

    /// 最后一次尝试的认证挑战（若有）。
    pub fn challenge(&self) -> Option<&AuthChallenge<Global>> {
        self.observation_.challenge()
    }

    /// 已完成的尝试次数。
    pub const fn attempts(&self) -> u32 {
        self.attempts_
    }
}
