//! 可插拔的高层 MPTP 客户端。
//!
//! [`PluggableMptpClient`] 组合低层 `MptpClient<C, B>` 与插件管理器 `P`，只增加一个插件
//! 系统泛型参数。一次 raw MPTP unary 操作会按 `OperationCapabilities` 生成尝试计划，由
//! 插件管理器提供 cookie、credential 与尝试策略，经统一的尝试循环执行、取消与预算控制。
//!
//! # `client_`: the pluggable high-level MPTP client
//!
//! The client wraps the low-level `MptpClient` plus one plugin manager and runs raw unary
//! MPTP operations through the plugin lifecycle.

use alloc::{alloc::Global, format, vec, vec::Vec};
use core::{alloc::AllocatorClone, time::Duration};

use abs_buff::{
    Demand, TrBuffRead,
    buffer::{TrConsumerState, TrSegmRef, TrSegmView},
    error::{ReadErrTag, TrTaggedError},
};
use abs_cancel::{TrCancellationToken, TrMayCancel};
use abs_mptp::spec::{Status, StdHeaderKey};
use bumplist_alloc::TrBumpListAlloc;
use gen_mcf2::gen_may_cancel_future;
use mptp_smux::{
    DefaultBump,
    client::{
        MptpClient,
        config::{ChannelRx, TrConfig},
    },
};
use mptp_wire::{Headers, RequestPrefix, cookies::CookieRequestTarget};

use crate::{
    cookies_::TrMptpCookiesPlugin,
    credentials_::TrMptpCredentialsPlugin,
    error_::MptpClientError,
    manager_::TrMptpPluginsManager,
    operation_::{MptpAttemptResult, MptpCallOutcome, MptpResponse, MptpUnaryRequest},
    policy_::{
        AttemptAction, AttemptController, AttemptFailureKind, AttemptObservation, AttemptPlan,
    },
};

/// 可插拔的高层 MPTP 客户端。
///
/// # Examples
///
/// ```no_run
/// # #![feature(allocator_ext)]
/// # use core::time::Duration;
/// # use mptp_client::{MptpPlugins, PluggableMptpClient};
/// # use mptp_client::operation_::MptpUnaryRequest;
/// # use mptp_client::policy_::OperationCapabilities;
/// # use mptp_client::x_deps::abs_mptp::spec::access_method::AccessMethod;
/// # fn demo<C, B>(client: mptp_client::x_deps::mptp_smux::client::MptpClient<C, B>)
/// # where
/// #     C: mptp_client::x_deps::mptp_smux::client::config::TrConfig<B>,
/// #     B: mptp_client::x_deps::mptp_smux::x_deps::bumplist_alloc::TrBumpListAlloc
/// #         + core::alloc::AllocatorClone + Send + Sync,
/// # {
/// let client = PluggableMptpClient::new(client, MptpPlugins::empty());
/// let request = MptpUnaryRequest::new(
///     AccessMethod::View,
///     "/hello",
///     OperationCapabilities::unary_idempotent(),
/// );
/// let _future = client.send_unary_async(request, Duration::ZERO);
/// # }
/// ```
pub struct PluggableMptpClient<C, P, B = DefaultBump>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: TrMptpPluginsManager,
{
    /// 底层 MPTP 客户端。
    client_: MptpClient<C, B>,

    /// 插件管理器。
    plugins_: P,
}

impl<C, P, B> PluggableMptpClient<C, P, B>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: TrMptpPluginsManager,
{
    /// 由低层客户端与插件管理器构造。
    pub const fn new(client: MptpClient<C, B>, plugins: P) -> Self {
        PluggableMptpClient {
            client_: client,
            plugins_: plugins,
        }
    }

    /// 取低层客户端（绕过插件的显式逃生口）。
    pub const fn client(&self) -> &MptpClient<C, B> {
        &self.client_
    }

    /// 取插件管理器。
    pub const fn plugins(&self) -> &P {
        &self.plugins_
    }

    /// 拆出低层客户端与插件管理器。
    pub fn into_parts(self) -> (MptpClient<C, B>, P) {
        (self.client_, self.plugins_)
    }

    /// 发起一次带插件策略的原始 MPTP unary 请求。
    ///
    /// 操作按 `request.capabilities()` 生成计划：每次尝试前运行 credential/cookie 准备，
    /// 回复到达后（包括 401/403/非 200）运行 cookie 应用与 credential 观察，并由尝试策略
    /// 决定返回、重试或获取凭据后重试。取消、预算与 singleflight 语义与 #4 一致。
    pub fn send_unary_async<'f>(
        &'f self,
        request: MptpUnaryRequest,
        elapsed: Duration,
    ) -> impl TrMayCancel<'f, MayCancelOutput = MptpCallOutcome<MptpResponse>> + 'f
    where
        C: 'f,
        B: 'f,
        P: 'f,
        ChannelRx<C>: TrBuffRead<u8> + TrConsumerState,
    {
        SendUnaryAsync::new(self, request, elapsed)
    }
}

#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(SendUnary, pub(crate), new(pub(crate)))]
async fn send_unary_async_<'f, C, P, B, K>(
    client: &'f PluggableMptpClient<C, P, B>,
    request: MptpUnaryRequest,
    elapsed: Duration,
    cancel: K,
) -> MptpCallOutcome<MptpResponse>
where
    C: TrConfig<B> + 'f,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync + 'f,
    P: TrMptpPluginsManager + 'f,
    ChannelRx<C>: TrBuffRead<u8> + TrConsumerState,
    K: TrCancellationToken,
{
    let plan = AttemptPlan::from_capabilities(request.capabilities());
    let attempt_policy = client.plugins_.attempt_policy();
    let controller = AttemptController::new(plan, attempt_policy);
    let cookie_target = client.plugins_.cookies().cookie_target(request.location());
    let mut attempt_no = 0u32;
    let mut auth_retry_used = false;
    let mut last: Option<MptpCallOutcome<MptpResponse>> = Option::None;
    loop {
        if cancel.is_cancelled() {
            return match last {
                Option::Some(outcome) => outcome,
                Option::None => MptpCallOutcome::cancelled(),
            };
        }
        let seen_epoch = client.plugins_.credentials().epoch();
        attempt_no = attempt_no.saturating_add(1);
        let attempt = send_unary_attempt_async_(
            client,
            &request,
            cookie_target.as_ref(),
            elapsed,
            cancel.child_token(),
        )
        .await;
        let (result, observation) = attempt.into_parts();
        let action = controller.decide(&observation, attempt_no, auth_retry_used);
        let outcome = MptpCallOutcome::new(result, observation, attempt_no);
        match action {
            AttemptAction::Return | AttemptAction::Fallback | AttemptAction::Abort => {
                return outcome;
            }
            AttemptAction::Retry => {
                if attempt_no >= controller.plan().max_attempts() {
                    return outcome;
                }
                last = Option::Some(outcome);
            }
            AttemptAction::AcquireCredentialThenRetry {
                request: credential_request,
            }
            | AttemptAction::RefreshCredentialThenRetry {
                request: credential_request,
            } => {
                if auth_retry_used || attempt_no >= controller.plan().max_attempts() {
                    return outcome;
                }
                auth_retry_used = true;
                last = Option::Some(outcome);
                let credentials = client.plugins_.credentials();
                let acquired = credentials
                    .acquire_async(&credential_request, seen_epoch)
                    .may_cancel_with(cancel.child_token())
                    .await;
                if acquired.is_err() {
                    return match last {
                        Option::Some(outcome) => outcome,
                        Option::None => MptpCallOutcome::cancelled(),
                    };
                }
            }
        }
    }
}

/// 单次尝试：插件准备、发送请求、观察回复、读取回复体。
#[allow(clippy::needless_lifetimes, clippy::too_many_arguments)]
async fn send_unary_attempt_async_<'f, C, P, B, K>(
    client: &'f PluggableMptpClient<C, P, B>,
    request: &'f MptpUnaryRequest,
    cookie_target: Option<&'f CookieRequestTarget<Global>>,
    elapsed: Duration,
    cancel: K,
) -> MptpAttemptResult<MptpResponse>
where
    C: TrConfig<B> + 'f,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync + 'f,
    P: TrMptpPluginsManager + 'f,
    ChannelRx<C>: TrBuffRead<u8> + TrConsumerState,
    K: TrCancellationToken,
{
    let alloc = client.client_.bump().clone();
    let mut headers = Headers::new_in(alloc.clone());
    if let Option::Some(extra) = request.extra_headers() {
        for (key, value) in extra.iter() {
            headers.add(
                key.realloc_in(alloc.clone()),
                value.realloc_in(alloc.clone()),
            );
        }
    }
    let credentials = client.plugins_.credentials();
    match credentials
        .prepare_request_async(request.location(), &mut headers)
        .may_cancel_with(cancel.child_token())
        .await
    {
        Result::Ok(()) => {}
        Result::Err(error) => {
            if cancel.is_cancelled() {
                return cancelled_attempt_();
            }
            return MptpAttemptResult::new(
                Result::Err(MptpClientError::Plugin(error)),
                AttemptObservation::failed(AttemptFailureKind::Other),
            );
        }
    }
    if let Option::Some(target) = cookie_target {
        let cookies = client.plugins_.cookies();
        let attached = cookies
            .attach_cookie_async(target, elapsed, &mut headers)
            .may_cancel_with(cancel.child_token())
            .await;
        if attached.is_err() && cancel.is_cancelled() {
            return cancelled_attempt_();
        }
    }
    let prefix = RequestPrefix::with_headers_in(
        request.method(),
        request.location(),
        Option::Some(headers),
        alloc.clone(),
    );
    let builder = client.client_.request_prefix(prefix);
    let response_result = if request.body().is_empty() {
        builder
            .send_async()
            .may_cancel_with(cancel.child_token())
            .await
    } else {
        builder
            .body_bytes(request.body())
            .send_async()
            .may_cancel_with(cancel.child_token())
            .await
    };
    let mut response = match response_result {
        Result::Ok(response) => response,
        Result::Err(error) => {
            return transport_attempt_(
                format!("发送或接收 {} 失败：{error}", request.location()),
                &cancel,
            );
        }
    };
    let status = response.status();
    let headers_snapshot = response.headers().map(|headers| headers.realloc_in(Global));
    let challenge = {
        let response_headers = response.headers();
        if let (Option::Some(target), Option::Some(response_headers)) =
            (cookie_target, response_headers)
        {
            let cookies = client.plugins_.cookies();
            let applied = cookies
                .apply_set_cookie_async(target, elapsed, response_headers)
                .may_cancel_with(cancel.child_token())
                .await;
            if applied.is_err() && cancel.is_cancelled() {
                return cancelled_attempt_();
            }
        }
        let credentials = client.plugins_.credentials();
        credentials
            .observe_response(request.location(), status, response.headers())
            .into_challenge()
    };
    let mut body = Vec::new();
    let has_body = response
        .headers()
        .map(|headers| {
            headers.body_size().is_some_and(|size| size > 0usize)
                || headers.try_get_val(StdHeaderKey::Body_Transfer).is_some()
        })
        .unwrap_or(false);
    if has_body {
        let mut reader = match response
            .body_async()
            .may_cancel_with(cancel.child_token())
            .await
        {
            Result::Ok(reader) => reader,
            Result::Err(error) => {
                return transport_attempt_(
                    format!("读取 {} 回复体失败：{error}", request.location()),
                    &cancel,
                );
            }
        };
        match read_body_to_vec_async_(&mut reader, cancel.child_token()).await {
            Result::Ok(bytes) => body = bytes,
            Result::Err(error) => {
                return MptpAttemptResult::new(
                    Result::Err(error),
                    AttemptObservation::failed(AttemptFailureKind::Transport),
                );
            }
        }
    }
    let observation = if status == Status::Ok {
        AttemptObservation::success(status)
    } else {
        AttemptObservation::remote(status, challenge)
    };
    MptpAttemptResult::new(
        Result::Ok(MptpResponse::new(status, headers_snapshot, body)),
        observation,
    )
}

fn cancelled_attempt_<T>() -> MptpAttemptResult<T> {
    MptpAttemptResult::new(
        Result::Err(MptpClientError::Cancelled),
        AttemptObservation::failed(AttemptFailureKind::Cancelled),
    )
}

fn transport_attempt_<T, K>(detail: alloc::string::String, cancel: &K) -> MptpAttemptResult<T>
where
    K: TrCancellationToken,
{
    if cancel.is_cancelled() {
        return cancelled_attempt_();
    }
    MptpAttemptResult::new(
        Result::Err(MptpClientError::Transport(detail)),
        AttemptObservation::failed(AttemptFailureKind::Transport),
    )
}

/// 读取回复体直到源关闭。
#[allow(clippy::needless_lifetimes)]
async fn read_body_to_vec_async_<R, K>(
    reader: &mut R,
    cancel: K,
) -> Result<Vec<u8>, MptpClientError>
where
    R: TrBuffRead<u8>,
    K: TrCancellationToken,
{
    let mut out = Vec::new();
    loop {
        if cancel.is_cancelled() {
            return Result::Err(MptpClientError::Cancelled);
        }
        let demand = Demand::no_more_than(4096usize);
        let mut result = reader
            .read_async(&demand)
            .may_cancel_with(cancel.child_token())
            .await;
        if let Option::Some(segm) = result.as_mut().pick_left() {
            let take = segm.least_count();
            let mut chunk = vec![0u8; take];
            let moved = segm.move_items_to(chunk.as_mut_slice());
            out.extend_from_slice(&chunk[..moved]);
            if moved == 0usize {
                return Result::Err(MptpClientError::Transport(alloc::string::String::from(
                    "读取回复体没有进展：源段为空",
                )));
            }
            continue;
        }
        let Some(error) = result.pick_right() else {
            return Result::Err(MptpClientError::Transport(alloc::string::String::from(
                "读取回复体返回空结果",
            )));
        };
        if error.err_tag() == ReadErrTag::Closing {
            return Result::Ok(out);
        }
        if cancel.is_cancelled() {
            return Result::Err(MptpClientError::Cancelled);
        }
        return Result::Err(MptpClientError::Transport(format!(
            "读取回复体失败：{error}"
        )));
    }
}
