//! 标准插件客户端：以 [`TrMptpClient`] 契约暴露自动 cookie、credential 与尝试策略。
//!
//! 调用者只按标准 `TrMptpClient` 流程拿会话、发请求体、收回复；请求前缀在
//! `request_roundtrip_async` 中先被快照成客户端拥有的模板，每次尝试再基于不可变模板
//! 重建插件头，因此插件不会污染下一次尝试，也不能覆盖调用方的协议必需头与已设置的
//! `Cookie` / `Authorization`。
//! 当回复是可恢复的 401、请求可重放且请求体已完整捕获、未发送请求后缀且仍有尝试
//! 额度时，会话内部获取凭据并重放一次；其余情况原样返回当前回复。
//!
//! # `pluggable_`: the standard pluggable client
//!
//! Callers use the standard [`TrMptpClient`] and `TrRoundtripSession` flow only. The
//! request prefix is snapshotted into a client-owned template when
//! `request_roundtrip_async` is called; every attempt rebuilds plugin headers from that
//! immutable template, so plugins cannot pollute a later attempt or override the caller's
//! protocol headers and explicit `Cookie` / `Authorization`. For a recoverable 401 on a
//! replayable request whose body was fully captured and whose suffix has not started, the
//! session acquires credentials and replays once; otherwise it returns the current response.

use alloc::{boxed::Box, vec::Vec};
use core::alloc::AllocatorClone;

use abs_buff::{SliceBuffRead, TrBuffRead, buffer::TrConsumerState};
use abs_cancel::{TrCancellationToken, TrMayCancel};
use abs_mptp::{
    auth::{AuthChallengeError, TrAuthChallenge},
    client::{RoundtripState, TrMptpClient, TrMptpCloseReqSession, TrRoundtripSession},
    messaging::{RequestReplayability, TrMsgPrefix, TrRequestPrefix},
    spec::{
        HeaderKeyRef, HeaderValueRef, Status, StdHeaderKey, StdHeaderVal, TrHeaders, TrHeadersMut,
        TrNumOrObj, TrNumOrStr, TrTypedEnvelope, access_method::AccessMethod,
    },
};
use abs_str::str_alloc::String as AllocString;
use bumplist_alloc::TrBumpListAlloc;
use gen_mcf2::gen_may_cancel_future;
use mptp_msging::TrMptpClientBumpExt;
use mptp_smux::{
    ClientError, DefaultBump, StateError,
    client::{
        MptpClient, MptpSession, RequestSuffixStream, RespBodyRead, RespSuffixRead,
        config::{ChannelRx, TrConfig},
    },
};
use mptp_wire::{HeaderVal, Headers, RequestPrefix, ResponsePrefix, cookies::CookieRequestTarget};

use crate::{
    capture_::CaptureReader_,
    client_error_::MptpClientError,
    plugins::{
        MptpAttemptAction, MptpAttemptBudget, MptpAttemptObservation, MptpRequestMeta,
        TrMptpAttemptPolicyPlugin, TrMptpCookiesPlugin, TrMptpCredentialsPlugin,
        TrMptpPluginsManager,
    },
    x_deps::{abs_buff, abs_cancel, abs_mptp, abs_str, gen_mcf2, mptp_wire},
};

/// 带插件系统的标准 MPTP 客户端。
///
/// 它组合低层 [`MptpClient`] 与唯一的插件管理器泛型 `P`，并实现标准的
/// [`TrMptpClient`]。请求准备、回复观察与自动认证恢复都在客户端内部完成；调用者
/// 不需要持有 policy，也不需要写 401 恢复循环。
///
/// 不提供 `Deref` 或绕过插件的低层逃生口：需要策略无关行为时直接使用低层
/// [`MptpClient`]。
///
/// A standard MPTP client with a plugin system. It combines the low-level [`MptpClient`]
/// with a single plugin-manager generic `P` and implements [`TrMptpClient`]. Request
/// preparation, response observation, and automatic authentication recovery happen inside
/// the client; callers need neither a policy nor a 401 recovery loop.
///
/// # Examples
///
/// ```
/// #![feature(allocator_ext)]
///
/// use core::alloc::AllocatorClone;
///
/// use abs_mptp::{client::TrMptpClient, spec::access_method::AccessMethod};
/// use bumplist_alloc::TrBumpListAlloc;
/// use mptp_client::{
///     PluggableMptpClient,
///     plugins::MptpPlugins,
///     x_deps::*,
/// };
/// use mptp_smux::client::{MptpClient, config::TrConfig};
/// use mptp_wire::RequestPrefix;
///
/// fn use_standard_client<C, B>(low: MptpClient<C, B>)
/// where
///     C: TrConfig<B>,
///     B: TrBumpListAlloc + AllocatorClone + Send + Sync,
/// {
///     let alloc = low.bump().clone();
///     let prefix = RequestPrefix::new_in(AccessMethod::View, "/api/me", alloc);
///     let client = PluggableMptpClient::new(low, MptpPlugins::empty());
///     let _future = TrMptpClient::request_roundtrip_async(&client, prefix);
/// }
/// ```
pub struct PluggableMptpClient<C, P, B = DefaultBump>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: TrMptpPluginsManager,
{
    /// 底层策略无关客户端。
    client_: MptpClient<C, B>,

    /// 唯一的插件管理器。
    plugins_: P,
}

impl<C, P, B> PluggableMptpClient<C, P, B>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: TrMptpPluginsManager,
{
    /// 由低层客户端与插件管理器构造。
    ///
    /// Construct from the low-level client and the plugin manager.
    pub const fn new(client: MptpClient<C, B>, plugins: P) -> Self {
        PluggableMptpClient {
            client_: client,
            plugins_: plugins,
        }
    }
}

impl<C, P, B> TrMptpClient for PluggableMptpClient<C, P, B>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: TrMptpPluginsManager,
{
    type Config = C;

    type Err = MptpClientError<B>;

    type Roundtrip<'f, R>
        = PluggableRoundtrip<'f, C, P, B>
    where
        R: 'f + TrRequestPrefix,
        Self: 'f;

    type RequestAsync<'f, R>
        = PluggableRequestAsync<'f, 'f, C, P, B>
    where
        R: 'f + TrRequestPrefix,
        Self: 'f;

    fn request_roundtrip_async<'f, R>(&'f self, prefix: R) -> Self::RequestAsync<'f, R>
    where
        R: 'f + TrRequestPrefix,
    {
        let alloc = self.client_.bump().clone();
        let template = RequestTemplate_::snapshot_(prefix, alloc);
        PluggableRequestAsync::<'f, 'f, C, P, B>::new(self, template)
    }
}

impl<C, P, B> core::borrow::Borrow<B> for PluggableMptpClient<C, P, B>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: TrMptpPluginsManager,
{
    fn borrow(&self) -> &B {
        self.client_.bump()
    }
}

impl<C, P, B> TrMptpClientBumpExt for PluggableMptpClient<C, P, B>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: TrMptpPluginsManager,
{
    type Bump = B;
}

/// 标准插件客户端的一次请求会话。
///
/// 该类型由 [`TrMptpClient::Roundtrip`] 关联类型给出，普通调用者只通过
/// `TrRoundtripSession` 驱动它，不需要直接命名或构造。
///
/// A request session of the standard pluggable client. It is provided through the
/// [`TrMptpClient::Roundtrip`] associated type; ordinary callers drive it via
/// `TrRoundtripSession` and neither name nor construct it directly.
///
/// # Examples
///
/// ```
/// #![feature(allocator_ext)]
///
/// use core::alloc::AllocatorClone;
///
/// use bumplist_alloc::TrBumpListAlloc;
/// use abs_mptp::client::{TrRoundtripSession, TrMptpClient};
/// use mptp_client::{
///     PluggableMptpClient, PluggableRoundtrip,
///     plugins::TrMptpPluginsManager,
///     x_deps::{abs_mptp, mptp_smux},
/// };
/// use mptp_smux::client::config::TrConfig;
///
/// fn assert_roundtrip<'f, C, P, B, R>()
/// where
///     C: TrConfig<B>,
///     B: TrBumpListAlloc + AllocatorClone + Send + Sync,
///     P: TrMptpPluginsManager,
///     R: 'f + abs_mptp::messaging::TrRequestPrefix,
///     PluggableRoundtrip<'f, C, P, B>: TrRoundtripSession<'f, C>,
///     PluggableMptpClient<C, P, B>: TrMptpClient<Config = C>,
/// {
/// }
/// ```
pub struct PluggableRoundtrip<'a, C, P, B>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: TrMptpPluginsManager,
{
    /// 客户端借用，用于重新准备并重试。
    client_: &'a PluggableMptpClient<C, P, B>,

    /// 当前尝试的低层会话；重试释放旧会话后、建立新会话前为 `None`。
    inner_: Option<MptpSession<C, RequestPrefix<B>, B>>,

    /// 不可变的请求模板。
    template_: RequestTemplate_<B>,

    /// 当前尝试构造出的 cookie 目标。
    target_: Option<CookieRequestTarget<B>>,

    /// 请求是否声明了请求体。
    body_declared_: bool,

    /// 请求体是否已完整发出。
    body_sent_: bool,

    /// 请求体是否已完整捕获，可用于重放。
    body_captured_: bool,

    /// 请求体捕获缓冲区。
    capture_: Vec<u8, B>,

    /// 捕获缓冲区中已被外层消费的字节数。
    capture_consumed_: usize,

    /// 是否已经开始发送请求后缀；一旦开始就永久禁止重试。
    suffix_started_: bool,

    /// 已开始的尝试次数。
    attempts_made_: u32,

    /// 是否已经使用过认证恢复。
    auth_recovery_used_: bool,

    /// 本次尝试准备时观察到的凭据 epoch。
    seen_epoch_: u64,
}

impl<'a, C, P, B> TrRoundtripSession<'a, C> for PluggableRoundtrip<'a, C, P, B>
where
    C: 'a + TrConfig<B>,
    B: 'a + TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: 'a + TrMptpPluginsManager,
{
    type RespBodyRead<'f>
        = RespBodyRead<'f, C>
    where
        Self: 'f;

    type RespSuffixRead<'f>
        = RespSuffixRead<'f, C>
    where
        Self: 'f;

    type Err = MptpClientError<B>;

    fn state(&self) -> RoundtripState {
        match self.inner_.as_ref() {
            Option::Some(inner_) => inner_.state(),
            Option::None => RoundtripState::Terminated,
        }
    }

    type SendReqBodyAsync<'f, R>
        = PluggableSendReqBodyAsync<'a, 'f, 'f, C, P, B, R>
    where
        R: 'f + TrBuffRead<u8> + TrConsumerState,
        Self: 'f;

    fn send_req_body_async<'f, R>(&'f mut self, body: &'f mut R) -> Self::SendReqBodyAsync<'f, R>
    where
        R: TrBuffRead<u8> + TrConsumerState,
    {
        PluggableSendReqBodyAsync::<'a, 'f, 'f, C, P, B, R>::new(self, body)
    }

    type SendReqSuffixAsync<'f, R>
        = PluggableSendReqSuffixAsync<'a, 'f, 'f, C, P, B, R>
    where
        R: 'f + TrBuffRead<u8> + TrConsumerState,
        Self: 'f;

    fn send_req_suffix_async<'f, R>(
        &'f mut self,
        suffix: &'f mut R,
    ) -> Self::SendReqSuffixAsync<'f, R>
    where
        R: TrBuffRead<u8> + TrConsumerState,
    {
        PluggableSendReqSuffixAsync::<'a, 'f, 'f, C, P, B, R>::new(self, suffix)
    }

    type RecvRespPrefixAsync<'f>
        = PluggableRecvRespPrefixAsync<'a, 'f, 'f, C, P, B>
    where
        Self: 'f,
        'a: 'f;

    fn recv_resp_prefix_async<'f>(&'f mut self) -> Self::RecvRespPrefixAsync<'f>
    where
        'a: 'f,
    {
        PluggableRecvRespPrefixAsync::<'a, 'f, 'f, C, P, B>::new(self)
    }

    type RecvRespBodyAsync<'f>
        = PluggableRecvRespBodyAsync<'a, 'f, 'f, C, P, B>
    where
        Self: 'f;

    fn recv_resp_body_async<'f>(&'f mut self) -> Self::RecvRespBodyAsync<'f> {
        PluggableRecvRespBodyAsync::<'a, 'f, 'f, C, P, B>::new(self)
    }

    type RecvSuffixAsync<'f>
        = PluggableRecvRespSuffixAsync<'a, 'f, 'f, C, P, B>
    where
        Self: 'f;

    fn recv_resp_suffix_async<'f>(&'f mut self) -> Self::RecvSuffixAsync<'f> {
        PluggableRecvRespSuffixAsync::<'a, 'f, 'f, C, P, B>::new(self)
    }
}

impl<'a, C, P, B> TrMptpCloseReqSession<'a, C> for PluggableRoundtrip<'a, C, P, B>
where
    C: 'a + TrConfig<B>,
    B: 'a + TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: 'a + TrMptpPluginsManager,
{
    type CloseReqAsync<'f>
        = PluggableCloseReqAsync<'a, 'f, 'f, C, P, B>
    where
        Self: 'f;

    fn close_req_async<'f>(&'f mut self) -> Self::CloseReqAsync<'f> {
        PluggableCloseReqAsync::<'a, 'f, 'f, C, P, B>::new(self)
    }
}

impl<'a, C, P, B> PluggableRoundtrip<'a, C, P, B>
where
    C: 'a + TrConfig<B>,
    B: 'a + TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: 'a + TrMptpPluginsManager,
{
    /// 在收到 `200` 回复前缀后，交出拥有所有权的回复后缀读端。
    ///
    /// 这是 RPC typed Pull 所需的持有型适配：插件会话在等待回复前缀期间已经完成
    /// cookie / 凭据观察与必要的 401 重试；拿到成功前缀后，后缀流不再允许自动重放，
    /// 因此可以把底层 `MptpSession` 的接收半边交给上层直接读取。调用者必须已经通过
    /// [`TrRoundtripSession::recv_resp_prefix_async`] 收到并检查回复前缀。
    ///
    /// # Examples
    ///
    /// ```ignore
    /// // 在 typed Pull 的 RPC 层中：先由插件会话收到 200 前缀，再拥有 suffix reader。
    /// let reader = session.into_resp_suffix_async().await?;
    /// ```
    pub fn into_resp_suffix_async(
        self,
    ) -> impl TrMayCancel<'a, MayCancelOutput = Result<ChannelRx<C>, ClientError>> + 'a
    where
        C: 'a,
    {
        PluggableIntoRespSuffixAsync::new(self)
    }

    /// 在请求前缀已发出、尚未开始后缀时，交出拥有所有权的请求后缀写端。
    ///
    /// 这是 RPC typed Push 所需的持有型适配。调用后插件会话的所有权被移交，后续不再
    /// 经过插件重试路径；对 Push 来说后缀一经开始本来就不允许重放。
    ///
    /// # Errors
    ///
    /// 当前没有活动的底层会话，或底层会话不在可开始后缀的状态时返回 [`ClientError`]。
    ///
    /// # Examples
    ///
    /// ```ignore
    /// // 在 typed Push 的 RPC 层中：请求前缀发出后拥有 suffix 写端。
    /// let stream = session.into_request_suffix_stream()?;
    /// ```
    pub fn into_request_suffix_stream(
        self,
    ) -> Result<RequestSuffixStream<C, RequestPrefix<B>, B>, ClientError> {
        let inner = self
            .inner_
            .ok_or(ClientError::State(StateError::ChannelTaken))?;
        RequestSuffixStream::new(inner)
    }
}

/// 插件会话交出回复后缀读端的 step 函数（持有型，支持取消）。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(PluggableIntoRespSuffix, pub, new(pub(crate)))]
async fn pluggable_into_resp_suffix_async_<'a, C, P, B, K>(
    session: PluggableRoundtrip<'a, C, P, B>,
    cancel: K,
) -> Result<ChannelRx<C>, ClientError>
where
    C: 'a + TrConfig<B>,
    B: 'a + TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: 'a + TrMptpPluginsManager,
    K: TrCancellationToken,
{
    let inner = session
        .inner_
        .ok_or(ClientError::State(StateError::ChannelTaken))?;
    inner
        .into_resp_suffix_async()
        .may_cancel_with(cancel.child_token())
        .await
}

/// 一次请求的不可变快照。
///
/// 方法、位置、头表与可重放声明在 `request_roundtrip_async` 返回 future 前同步复制；
/// 会话不再保存调用方的前缀类型 `R`。头表保留 `None` 与「有空表」的区别。
struct RequestTemplate_<B>
where
    B: AllocatorClone,
{
    /// 请求模板与工作的 allocator。
    alloc_: B,

    /// 访问方法。
    method_: AccessMethod,

    /// 资源位置。
    location_: AllocString<B>,

    /// 原始头表快照；`None` 表示原前缀没有头表。
    headers_: Option<Headers<B>>,

    /// 调用方的静态可重放声明。
    replayability_: RequestReplayability,
}

impl<B> RequestTemplate_<B>
where
    B: AllocatorClone,
{
    /// 把任意标准请求前缀复制成客户端拥有的模板。
    fn snapshot_<R>(prefix: R, alloc: B) -> Self
    where
        R: TrRequestPrefix,
    {
        let method_ = prefix.method();
        let replayability_ = prefix.replayability();
        let location_ = AllocString::from_str_in(prefix.location(), alloc.clone());
        let headers_ =
            TrMsgPrefix::headers(&prefix).map(|headers| copy_headers_(headers, alloc.clone()));
        RequestTemplate_ {
            alloc_: alloc,
            method_,
            location_,
            headers_,
            replayability_,
        }
    }

    /// 本模板的 allocator 句柄副本。
    fn alloc_handle_(&self) -> B {
        self.alloc_.clone()
    }
}

/// 单次尝试准备好的头表与 cookie 目标。
struct PreparedAttempt_<B>
where
    B: AllocatorClone,
{
    /// 工作后的头表；模板没有头且插件没有写入时为 `None`。
    headers_: Option<Headers<B>>,

    /// 插件解析并用客户端 allocator 构造出的目标。
    target_: Option<CookieRequestTarget<B>>,
}

/// 一次尝试后用于策略与硬限制的预算/重试门控。
struct RetryGate_ {
    /// 传给尝试策略的只读预算快照。
    budget_: MptpAttemptBudget,

    /// 客户端是否允许在策略要求时执行认证恢复。
    retry_permitted_: bool,
}

/// 一次回复观察后的客户端动作。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AttemptDecision_ {
    /// 返回当前回复（可能是最终 401/403 等）。
    Return,

    /// 凭据已获取，应释放旧会话并重试一次。
    Retry,
}

/// 方法是否属于流式操作（不参与自动认证重试）。
fn is_streaming_method_(method: AccessMethod) -> bool {
    matches!(method, AccessMethod::Pull | AccessMethod::Push)
}

/// 模板是否声明了请求体；判据与 `TrMsgPrefix::body_info` 的默认实现一致。
fn body_declared_<B>(template: &RequestTemplate_<B>) -> bool
where
    B: AllocatorClone,
{
    let Option::Some(headers) = template.headers_.as_ref() else {
        return false;
    };
    if let Option::Some(value) = headers.try_get_val(StdHeaderKey::Body_Size) {
        return value.as_num().is_some_and(|num| usize::from(num) > 0usize);
    }
    headers.is_chunked()
}

/// 根据当前会话状态计算策略预算与客户端硬性重试门控。
fn retry_gate_<B>(
    template: &RequestTemplate_<B>,
    body_sent: bool,
    body_captured: bool,
    suffix_started: bool,
    attempts_made: u32,
    auth_recovery_used: bool,
) -> RetryGate_
where
    B: AllocatorClone,
{
    let streaming = is_streaming_method_(template.method_);
    let replayable = template.replayability_ == RequestReplayability::Replayable;
    let max_attempts = if replayable && !streaming { 2u32 } else { 1u32 };
    let auth_recovery_allowed =
        replayable && !streaming && !suffix_started && body_sent && body_captured;
    let budget_ = MptpAttemptBudget::new_(
        max_attempts,
        attempts_made,
        auth_recovery_allowed,
        auth_recovery_used,
    );
    let retry_permitted_ =
        auth_recovery_allowed && !auth_recovery_used && attempts_made < max_attempts;
    RetryGate_ {
        budget_,
        retry_permitted_,
    }
}

/// 把任意标准头表复制到 `B` 的新头表。
///
/// 源表的数字键 / 数字值经 `StdHeaderKey::try_from` / `StdHeaderVal::try_from` 转成语义
/// 类型；未登记编码无法表示成 `HeaderKeyRef` / `HeaderValueRef`，会被跳过——它们本来也
/// 不能合法上线。文本键、文本值与对象值原样复制。
///
/// Copy an arbitrary standard header map onto a new `B` header map. Numeric keys / values
/// go through `StdHeaderKey::try_from` / `StdHeaderVal::try_from`; unregistered codes
/// cannot be represented as `HeaderKeyRef` / `HeaderValueRef` and are skipped — they could
/// not legally go on the wire anyway. Textual keys, textual values and object values are
/// copied as-is.
fn copy_headers_<B, H>(source: &H, alloc: B) -> Headers<B>
where
    B: AllocatorClone,
    H: TrHeaders + ?Sized,
{
    let mut headers = Headers::new_in(alloc);
    for (key, value) in source.iter() {
        let (Option::Some(key_ref), Option::Some(value_ref)) =
            (header_key_ref_(key), header_value_ref_(value))
        else {
            continue;
        };
        headers.add_header(key_ref, value_ref);
    }
    headers
}

/// 把存储键转换为语义输入视图；未登记的数字键返回 `None`。
///
/// Convert a stored key into the semantic input view; an unregistered numeric key yields
/// `None`.
fn header_key_ref_<'a, K>(key: &'a K) -> Option<HeaderKeyRef<'a>>
where
    K: TrNumOrStr + ?Sized,
    K::NumType: Copy + Into<u16>,
{
    match key.try_as_num() {
        Result::Ok(num) => {
            let raw: u16 = (*num).into();
            StdHeaderKey::try_from(raw).ok().map(HeaderKeyRef::Num)
        }
        Result::Err(text) => Option::Some(HeaderKeyRef::Text(text)),
    }
}

/// 把存储值转换为语义输入视图；未登记的数字值返回 `None`。
///
/// Convert a stored value into the semantic input view; an unregistered numeric value
/// yields `None`.
fn header_value_ref_<'a, V>(value: &'a V) -> Option<HeaderValueRef<'a>>
where
    V: TrNumOrObj + ?Sized,
    V::NumType: Copy + Into<u16>,
{
    match value.try_as_num() {
        Result::Ok(num) => {
            let raw: u16 = (*num).into();
            StdHeaderVal::try_from(raw).ok().map(HeaderValueRef::Std)
        }
        Result::Err(obj) => Option::Some(HeaderValueRef::Obj {
            type_id: TrTypedEnvelope::type_id(obj),
            data: TrTypedEnvelope::data(obj),
        }),
    }
}

/// 把工作头表中的某个键恢复成模板中的全部值。
fn restore_header_<B>(working: &mut Headers<B>, template: Option<&Headers<B>>, key: StdHeaderKey)
where
    B: AllocatorClone,
{
    let key_ref = HeaderKeyRef::from(key);
    let _ = working.remove_header(key_ref);
    if let Option::Some(template) = template
        && let Option::Some(values) = template.try_get_std_headers(key)
    {
        for value in values {
            let value_ref = match value {
                HeaderVal::Std(val) => HeaderValueRef::Std(*val),
                HeaderVal::Num(num) => HeaderValueRef::Num(*num),
                HeaderVal::Obj(obj) => HeaderValueRef::Obj {
                    type_id: obj.type_id(),
                    data: obj.data(),
                },
            };
            working.add_header(key_ref, value_ref);
        }
    }
}

/// 恢复协议必需头，并在模板已有值时保护调用方的 `Cookie` / `Authorization`。
fn restore_protected_headers_<B>(working: &mut Headers<B>, template: Option<&Headers<B>>)
where
    B: AllocatorClone,
{
    for key in [
        StdHeaderKey::Body_Size,
        StdHeaderKey::Body_Transfer,
        StdHeaderKey::Body_Type,
        StdHeaderKey::Data_Type_Id,
        StdHeaderKey::Accept,
    ] {
        restore_header_(working, template, key);
    }
    for key in [StdHeaderKey::Cookie, StdHeaderKey::Authorization] {
        if template.is_some_and(|template| template.try_get_std_headers(key).is_some()) {
            restore_header_(working, template, key);
        }
    }
}

/// 把低层错误映射到标准客户端的错误边界。
fn map_low_error_<A, K>(error: ClientError, cancel: &K) -> MptpClientError<A>
where
    A: core::alloc::Allocator,
    K: TrCancellationToken,
{
    if cancel.is_cancelled() || matches!(error, ClientError::Cancelled) {
        MptpClientError::Cancelled
    } else {
        MptpClientError::Transport(error)
    }
}

/// 单次尝试的请求准备：credential prepare → cookie 目标/attach → 恢复受保护头。
#[allow(clippy::needless_lifetimes)]
async fn prepare_attempt_async_<'f, P, B, K>(
    plugins: &'f P,
    template: &'f RequestTemplate_<B>,
    cancel: K,
) -> Result<PreparedAttempt_<B>, MptpClientError<B>>
where
    P: TrMptpPluginsManager,
    B: AllocatorClone + Send + Sync,
    K: TrCancellationToken,
{
    if cancel.is_cancelled() {
        return Result::Err(MptpClientError::Cancelled);
    }
    let alloc = template.alloc_handle_();
    let meta = MptpRequestMeta::new(template.method_, template.location_.as_str());
    let mut headers = match &template.headers_ {
        Option::Some(headers) => headers.realloc_in(alloc.clone()),
        Option::None => Headers::new_in(alloc.clone()),
    };

    let credentials = plugins.credentials();
    let prepared = credentials
        .prepare_request_async(&meta, &mut headers)
        .may_cancel_with(cancel.child_token())
        .await;
    if let Result::Err(error) = prepared {
        if cancel.is_cancelled() {
            return Result::Err(MptpClientError::Cancelled);
        }
        return Result::Err(MptpClientError::CredentialPlugin(Box::new_in(
            error,
            alloc.clone(),
        )));
    }
    if cancel.is_cancelled() {
        return Result::Err(MptpClientError::Cancelled);
    }

    let cookies = plugins.cookies();
    let target = {
        let spec = match cookies.cookie_target_spec(&meta) {
            Result::Ok(spec) => spec,
            Result::Err(error) => {
                if cancel.is_cancelled() {
                    return Result::Err(MptpClientError::Cancelled);
                }
                return Result::Err(MptpClientError::CookiePlugin(Box::new_in(
                    error,
                    alloc.clone(),
                )));
            }
        };
        match spec {
            Option::Some(spec) => Option::Some(
                CookieRequestTarget::from_parts(
                    spec.host(),
                    template.location_.as_str(),
                    spec.secure(),
                    alloc.clone(),
                )
                .map_err(MptpClientError::InvalidCookieTarget)?,
            ),
            Option::None => Option::None,
        }
    };

    if let Option::Some(target_ref) = target.as_ref() {
        let elapsed = cookies.elapsed();
        let attached = cookies
            .attach_cookie_async(target_ref, elapsed, &mut headers)
            .may_cancel_with(cancel.child_token())
            .await;
        if let Result::Err(error) = attached {
            if cancel.is_cancelled() {
                return Result::Err(MptpClientError::Cancelled);
            }
            return Result::Err(MptpClientError::CookiePlugin(Box::new_in(
                error,
                alloc.clone(),
            )));
        }
    }
    if cancel.is_cancelled() {
        return Result::Err(MptpClientError::Cancelled);
    }

    restore_protected_headers_(&mut headers, template.headers_.as_ref());
    let headers_ = if template.headers_.is_none() && headers.is_empty() {
        Option::None
    } else {
        Option::Some(headers)
    };
    Result::Ok(PreparedAttempt_ {
        headers_,
        target_: target,
    })
}

/// 回复前缀到达后的观察：cookie apply → credential observe → 分类/决策 → 满足硬限制时
/// 获取凭据。
// 观察流水线需要同时携带插件、模板、目标、状态/头、预算、epoch 与取消门控；
// 拆成参数结构会掩盖“这是一个完整观察”的语义，因此保留完整参数列表。
#[allow(clippy::too_many_arguments)]
#[allow(clippy::needless_lifetimes)]
async fn observe_attempt_async_<'f, P, B, K>(
    plugins: &'f P,
    template: &'f RequestTemplate_<B>,
    target: Option<&'f CookieRequestTarget<B>>,
    status: Status,
    response_headers: Option<&'f Headers<B>>,
    budget: &'f MptpAttemptBudget,
    seen_epoch: u64,
    retry_permitted: bool,
    cancel: K,
) -> Result<AttemptDecision_, MptpClientError<B>>
where
    P: TrMptpPluginsManager,
    B: AllocatorClone + Send + Sync,
    K: TrCancellationToken,
{
    if cancel.is_cancelled() {
        return Result::Err(MptpClientError::Cancelled);
    }
    if let (Option::Some(target), Option::Some(response_headers)) = (target, response_headers) {
        let cookies = plugins.cookies();
        let elapsed = cookies.elapsed();
        let applied = cookies
            .apply_set_cookie_async(target, elapsed, response_headers)
            .may_cancel_with(cancel.child_token())
            .await;
        if let Result::Err(error) = applied {
            if cancel.is_cancelled() {
                return Result::Err(MptpClientError::Cancelled);
            }
            return Result::Err(MptpClientError::CookiePlugin(Box::new_in(
                error,
                template.alloc_handle_(),
            )));
        }
    }
    if cancel.is_cancelled() {
        return Result::Err(MptpClientError::Cancelled);
    }

    let meta = MptpRequestMeta::new(template.method_, template.location_.as_str());
    let credentials = plugins.credentials();
    let challenge = match response_headers {
        Option::Some(response_headers) => {
            credentials.observe_response(&meta, status, response_headers)
        }
        Option::None => Option::None,
    };
    let policy = plugins.attempt_policy();
    let observation = MptpAttemptObservation::new_(status, challenge.as_ref());
    let class = policy.classify(&observation);
    let action = policy.decide(&class, budget);
    if !retry_permitted || action != MptpAttemptAction::AcquireCredentialThenRetry {
        return Result::Ok(AttemptDecision_::Return);
    }
    let Option::Some(challenge) = challenge.as_ref() else {
        return Result::Ok(AttemptDecision_::Return);
    };
    if status != Status::Unauthorized
        || !matches!(
            challenge.error(),
            AuthChallengeError::MissingToken | AuthChallengeError::InvalidToken
        )
    {
        return Result::Ok(AttemptDecision_::Return);
    }
    if cancel.is_cancelled() {
        return Result::Err(MptpClientError::Cancelled);
    }
    let acquired = credentials
        .acquire_async(challenge, seen_epoch)
        .may_cancel_with(cancel.child_token())
        .await;
    match acquired {
        Result::Ok(()) if cancel.is_cancelled() => Result::Err(MptpClientError::Cancelled),
        Result::Ok(()) => Result::Ok(AttemptDecision_::Retry),
        Result::Err(_) if cancel.is_cancelled() => Result::Err(MptpClientError::Cancelled),
        Result::Err(_) => Result::Ok(AttemptDecision_::Return),
    }
}

/// 由模板构造 low-level 前缀并打开第一次尝试。
#[allow(clippy::needless_lifetimes)]
async fn pluggable_request_async_<'f, C, P, B, K>(
    client: &'f PluggableMptpClient<C, P, B>,
    template: RequestTemplate_<B>,
    cancel: K,
) -> Result<PluggableRoundtrip<'f, C, P, B>, MptpClientError<B>>
where
    C: 'f + TrConfig<B>,
    B: 'f + TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: 'f + TrMptpPluginsManager,
    K: TrCancellationToken,
{
    let seen_epoch = client.plugins_.credentials().epoch();
    let prepared =
        prepare_attempt_async_(&client.plugins_, &template, cancel.child_token()).await?;
    if cancel.is_cancelled() {
        return Result::Err(MptpClientError::Cancelled);
    }
    let alloc = template.alloc_handle_();
    let prefix = RequestPrefix::with_headers_in(
        template.method_,
        template.location_.as_str(),
        prepared.headers_,
        alloc,
    );
    let session = client
        .client_
        .request_roundtrip_async(prefix)
        .may_cancel_with(cancel.child_token())
        .await;
    let inner_ = match session {
        Result::Ok(inner_) => inner_,
        Result::Err(error) => return Result::Err(map_low_error_(error, &cancel)),
    };
    let body_declared_ = body_declared_(&template);
    let capture_ = Vec::new_in(template.alloc_handle_());
    Result::Ok(PluggableRoundtrip {
        client_: client,
        inner_: Option::Some(inner_),
        template_: template,
        target_: prepared.target_,
        body_declared_,
        body_sent_: !body_declared_,
        body_captured_: !body_declared_,
        capture_,
        capture_consumed_: 0usize,
        suffix_started_: false,
        attempts_made_: 1u32,
        auth_recovery_used_: false,
        seen_epoch_: seen_epoch,
    })
}

/// 由请求模板同步创建请求 future。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(PluggableRequest, pub, new(pub(crate)))]
async fn pluggable_request_<'f, C, P, B, K>(
    client: &'f PluggableMptpClient<C, P, B>,
    template: RequestTemplate_<B>,
    cancel: K,
) -> Result<PluggableRoundtrip<'f, C, P, B>, MptpClientError<B>>
where
    C: 'f + TrConfig<B>,
    B: 'f + TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: 'f + TrMptpPluginsManager,
    K: TrCancellationToken,
{
    pluggable_request_async_(client, template, cancel).await
}

/// 标准会话的请求体转发。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(PluggableSendReqBody, pub, new(pub(crate)))]
async fn pluggable_send_req_body_async_<'a, 'f, C, P, B, R, K>(
    session: &'f mut PluggableRoundtrip<'a, C, P, B>,
    body: &'f mut R,
    cancel: K,
) -> Result<RoundtripState, MptpClientError<B>>
where
    C: 'a + TrConfig<B>,
    B: 'a + TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: 'a + TrMptpPluginsManager,
    R: 'f + TrBuffRead<u8> + TrConsumerState,
    K: TrCancellationToken,
    'a: 'f,
{
    if session.inner_.is_none() {
        return Result::Err(MptpClientError::Cancelled);
    }
    if cancel.is_cancelled() {
        return Result::Err(MptpClientError::Cancelled);
    }
    let capture_enabled = session.template_.replayability_ == RequestReplayability::Replayable
        && !is_streaming_method_(session.template_.method_)
        && session.body_declared_
        && !session.body_captured_;
    let result = if capture_enabled {
        session.capture_.clear();
        session.capture_consumed_ = 0usize;
        let session_ref = &mut *session;
        let mut reader = CaptureReader_::new_(
            &mut *body,
            &mut session_ref.capture_,
            &mut session_ref.capture_consumed_,
        );
        let inner = session_ref
            .inner_
            .as_mut()
            .ok_or(MptpClientError::Cancelled)?;
        inner
            .send_req_body_async(&mut reader)
            .may_cancel_with(cancel.child_token())
            .await
    } else {
        let inner = session.inner_.as_mut().ok_or(MptpClientError::Cancelled)?;
        inner
            .send_req_body_async(body)
            .may_cancel_with(cancel.child_token())
            .await
    };
    let state = match result {
        Result::Ok(state) => state,
        Result::Err(error) => return Result::Err(map_low_error_(error, &cancel)),
    };
    if cancel.is_cancelled() {
        return Result::Err(MptpClientError::Cancelled);
    }
    session.body_sent_ = true;
    if capture_enabled {
        session.body_captured_ = session.capture_consumed_ == session.capture_.len();
        if !session.body_captured_ {
            session.capture_.clear();
            session.capture_consumed_ = 0usize;
        }
    }
    Result::Ok(state)
}

/// 标准会话的请求后缀转发。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(PluggableSendReqSuffix, pub, new(pub(crate)))]
async fn pluggable_send_req_suffix_async_<'a, 'f, C, P, B, R, K>(
    session: &'f mut PluggableRoundtrip<'a, C, P, B>,
    suffix: &'f mut R,
    cancel: K,
) -> Result<RoundtripState, MptpClientError<B>>
where
    C: 'a + TrConfig<B>,
    B: 'a + TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: 'a + TrMptpPluginsManager,
    R: 'f + TrBuffRead<u8> + TrConsumerState,
    K: TrCancellationToken,
    'a: 'f,
{
    // 后缀一旦开始发送，即使第一次写入就被取消，也永久禁止认证重试与重放。
    session.suffix_started_ = true;
    let result = {
        let inner = session.inner_.as_mut().ok_or(MptpClientError::Cancelled)?;
        inner
            .send_req_suffix_async(suffix)
            .may_cancel_with(cancel.child_token())
            .await
    };
    result.map_err(|error| map_low_error_(error, &cancel))
}

/// 显式半关闭插件会话的请求写端。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(PluggableCloseReq, pub, new(pub(crate)))]
async fn pluggable_close_req_async_<'a, 'f, C, P, B, K>(
    session: &'f mut PluggableRoundtrip<'a, C, P, B>,
    cancel: K,
) -> Result<RoundtripState, MptpClientError<B>>
where
    C: 'a + TrConfig<B>,
    B: 'a + TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: 'a + TrMptpPluginsManager,
    K: TrCancellationToken,
{
    if cancel.is_cancelled() {
        return Result::Err(MptpClientError::Cancelled);
    }
    let inner = session.inner_.as_mut().ok_or(MptpClientError::Cancelled)?;
    inner
        .close_req_async()
        .may_cancel_with(cancel.child_token())
        .await
        .map_err(|error| map_low_error_(error, &cancel))
}

/// 标准会话读取回复前缀并运行回复观察。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(PluggableRecvRespPrefix, pub, new(pub(crate)))]
async fn pluggable_recv_resp_prefix_async_<'a, 'f, C, P, B, K>(
    session: &'f mut PluggableRoundtrip<'a, C, P, B>,
    cancel: K,
) -> Result<ResponsePrefix<B>, MptpClientError<B>>
where
    C: 'a + TrConfig<B>,
    B: 'a + TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: 'a + TrMptpPluginsManager,
    K: TrCancellationToken,
    'a: 'f,
{
    loop {
        if cancel.is_cancelled() {
            return Result::Err(MptpClientError::Cancelled);
        }
        let response = {
            let inner = session.inner_.as_mut().ok_or(MptpClientError::Cancelled)?;
            // 标准 `TrRoundtripSession` 没有单独的关闭请求写端入口；在等待回复前缀前，
            // 请求体与可选 suffix 都已经发送完毕，此时半关闭写端，避免服务端收尾时一直
            // 等待对端 EOF，也保证旧会话在获取凭据期间不会再阻塞服务端接收新会话。
            if matches!(
                inner.state(),
                RoundtripState::WaitingResp | RoundtripState::SendingSuffix
            ) {
                inner
                    .close_req_async()
                    .may_cancel_with(cancel.child_token())
                    .await
                    .map_err(|error| map_low_error_(error, &cancel))?;
            }
            inner
                .recv_resp_prefix_async()
                .may_cancel_with(cancel.child_token())
                .await
        };
        let response = match response {
            Result::Ok(response) => response,
            Result::Err(error) => return Result::Err(map_low_error_(error, &cancel)),
        };
        if cancel.is_cancelled() {
            return Result::Err(MptpClientError::Cancelled);
        }

        let gate = retry_gate_(
            &session.template_,
            session.body_sent_,
            session.body_captured_,
            session.suffix_started_,
            session.attempts_made_,
            session.auth_recovery_used_,
        );
        let client = session.client_;
        let decision = observe_attempt_async_(
            &client.plugins_,
            &session.template_,
            session.target_.as_ref(),
            response.status(),
            response.headers(),
            &gate.budget_,
            session.seen_epoch_,
            gate.retry_permitted_,
            cancel.child_token(),
        )
        .await?;
        if decision == AttemptDecision_::Return {
            return Result::Ok(response);
        }
        if cancel.is_cancelled() {
            return Result::Err(MptpClientError::Cancelled);
        }

        // 认证恢复已经成功；释放旧会话（不等待/不排空其回复体），再建立唯一一次重试。
        session.auth_recovery_used_ = true;
        drop(response);
        session.inner_ = Option::None;
        if cancel.is_cancelled() {
            return Result::Err(MptpClientError::Cancelled);
        }

        session.seen_epoch_ = client.plugins_.credentials().epoch();
        let prepared =
            prepare_attempt_async_(&client.plugins_, &session.template_, cancel.child_token())
                .await?;
        if cancel.is_cancelled() {
            return Result::Err(MptpClientError::Cancelled);
        }
        let alloc = session.template_.alloc_handle_();
        let prefix = RequestPrefix::with_headers_in(
            session.template_.method_,
            session.template_.location_.as_str(),
            prepared.headers_,
            alloc,
        );
        let opened = client
            .client_
            .request_roundtrip_async(prefix)
            .may_cancel_with(cancel.child_token())
            .await;
        let inner_ = match opened {
            Result::Ok(inner_) => inner_,
            Result::Err(error) => return Result::Err(map_low_error_(error, &cancel)),
        };
        session.inner_ = Option::Some(inner_);
        session.target_ = prepared.target_;
        session.attempts_made_ = session.attempts_made_.saturating_add(1u32);
        if session.body_declared_ {
            let captured: &[u8] = &session.capture_[..session.capture_consumed_];
            let mut replay = SliceBuffRead::new(captured);
            let sent = {
                let inner = session.inner_.as_mut().ok_or(MptpClientError::Cancelled)?;
                inner
                    .send_req_body_async(&mut replay)
                    .may_cancel_with(cancel.child_token())
                    .await
            };
            if let Result::Err(error) = sent {
                return Result::Err(map_low_error_(error, &cancel));
            }
            if cancel.is_cancelled() {
                return Result::Err(MptpClientError::Cancelled);
            }
            session.body_sent_ = true;
        }
    }
}

/// 标准会话的回复体转发。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(PluggableRecvRespBody, pub, new(pub(crate)))]
async fn pluggable_recv_resp_body_async_<'a, 'f, C, P, B, K>(
    session: &'f mut PluggableRoundtrip<'a, C, P, B>,
    cancel: K,
) -> Result<RespBodyRead<'f, C>, MptpClientError<B>>
where
    C: 'a + TrConfig<B>,
    B: 'a + TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: 'a + TrMptpPluginsManager,
    K: TrCancellationToken,
    'a: 'f,
{
    let result = {
        let inner = session.inner_.as_mut().ok_or(MptpClientError::Cancelled)?;
        inner
            .recv_resp_body_async()
            .may_cancel_with(cancel.child_token())
            .await
    };
    result.map_err(|error| map_low_error_(error, &cancel))
}

/// 标准会话的回复后缀转发。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(PluggableRecvRespSuffix, pub, new(pub(crate)))]
async fn pluggable_recv_resp_suffix_async_<'a, 'f, C, P, B, K>(
    session: &'f mut PluggableRoundtrip<'a, C, P, B>,
    cancel: K,
) -> Result<RespSuffixRead<'f, C>, MptpClientError<B>>
where
    C: 'a + TrConfig<B>,
    B: 'a + TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: 'a + TrMptpPluginsManager,
    K: TrCancellationToken,
    'a: 'f,
{
    let result = {
        let inner = session.inner_.as_mut().ok_or(MptpClientError::Cancelled)?;
        inner
            .recv_resp_suffix_async()
            .may_cancel_with(cancel.child_token())
            .await
    };
    result.map_err(|error| map_low_error_(error, &cancel))
}

/// 测试辅助：记录插件钩子的调用顺序。
#[cfg(test)]
mod tests_ {
    use alloc::{string::ToString as _, vec, vec::Vec};
    use core::{cell::RefCell, time::Duration};
    use std::{
        rc::Rc,
        sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    use abs_cancel::{NonCancellableToken, TrCancellationToken, TrMayCancel};
    use abs_mm::CoreAlloc;
    use abs_mptp::{
        auth::{AuthChallengeError, TrAuthChallenge},
        messaging::TrRequestPrefix,
        spec::{
            HeaderKeyRef, HeaderValueRef, StdHeaderKey, StdHeaderVal, TrHeaders, TrHeadersMut,
            access_method::AccessMethod,
        },
    };
    use cantok_rs::CancellationSource;
    use mm_ptr::Shared;
    use mptp_wire::{
        HeaderVal,
        auth::{AuthChallenge, auth_challenge_to_header_val},
    };

    use super::*;
    use crate::{
        plugins::{
            MptpAuthAttemptPolicy, MptpCookieTargetSpec, MptpOutcomeClass, MptpPluginError,
            MptpPlugins, MptpTokenCredentialsPlugin, TrMptpAttemptPolicyPlugin,
            TrMptpCookiesPlugin, TrMptpCredentialProvider, TrMptpCredentialsPlugin,
        },
        x_deps::{abs_mm, mm_ptr},
    };

    /// 测试用：从已登记的裸 `u16` 构造 `StdHeaderVal`（未登记则 panic）。
    /// Test helper: build `StdHeaderVal` from a registered raw `u16` (panics otherwise).
    fn std_val_(num: u16) -> StdHeaderVal {
        StdHeaderVal::try_from(num).expect("测试头值必须已登记进白名单")
    }

    type Events_ = Rc<RefCell<Vec<&'static str>>>;

    fn events_() -> Events_ {
        Rc::new(RefCell::new(Vec::new()))
    }

    fn record_(events: &Events_, event: &'static str) {
        events.borrow_mut().push(event);
    }

    /// 自定义 credential 插件错误：测试插件错误自持与客户端装箱。
    #[derive(Debug)]
    struct CredentialFailure_;

    impl core::fmt::Display for CredentialFailure_ {
        fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            formatter.write_str("测试凭据失败")
        }
    }

    impl core::error::Error for CredentialFailure_ {}

    /// 测试 credential 插件：记录 prepare，按配置写头或失败。
    struct TestCredentials_ {
        events_: Events_,

        /// 是否在 prepare 中写 `Authorization`。
        write_auth_: bool,

        /// 是否在 prepare 中写协议头 `Body_Size`。
        write_body_size_: bool,

        /// 是否让 prepare 失败。
        fail_prepare_: bool,

        /// 观察时返回的挑战错误；`None` 表示不产生挑战。
        observed_error_: Option<AuthChallengeError>,

        /// 是否让 acquire 失败。
        fail_acquire_: bool,

        /// 可选 acquire 门：为 `true` 时完成 acquire；否则一直等待。
        acquire_gate_: Option<Shared<AtomicBool, CoreAlloc>>,

        /// 可选 acquire 调用计数。
        acquire_calls_: Option<Shared<AtomicUsize, CoreAlloc>>,
    }

    impl TrMptpCredentialsPlugin for TestCredentials_ {
        type Challenge = AuthChallenge<alloc::alloc::Global>;
        type Error = CredentialFailure_;

        fn epoch(&self) -> u64 {
            0u64
        }

        fn prepare_request_async<'f, H>(
            &'f self,
            _request: &'f MptpRequestMeta<'_>,
            headers: &'f mut H,
        ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), Self::Error>> + 'f
        where
            H: TrHeadersMut + ?Sized,
        {
            record_(&self.events_, "credential_prepare");
            if self.write_body_size_ {
                headers.add_header(
                    HeaderKeyRef::from(StdHeaderKey::Body_Size),
                    HeaderValueRef::Std(std_val_(999u16)),
                );
            }
            if self.write_auth_ {
                headers.add_header(
                    HeaderKeyRef::from(StdHeaderKey::Authorization),
                    HeaderValueRef::Text("Bearer plugin"),
                );
            }
            if self.fail_prepare_ {
                core::future::ready(Result::Err(CredentialFailure_))
            } else {
                core::future::ready(Result::Ok(()))
            }
        }

        fn observe_response<H>(
            &self,
            _request: &MptpRequestMeta<'_>,
            _status: Status,
            _headers: &H,
        ) -> Option<Self::Challenge>
        where
            H: TrHeaders + ?Sized,
        {
            record_(&self.events_, "credential_observe");
            self.observed_error_
                .map(|error| AuthChallenge::new(error, alloc::alloc::Global))
        }

        fn acquire_async<'f>(
            &'f self,
            challenge: &'f Self::Challenge,
            seen_epoch: u64,
        ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), Self::Error>> + 'f {
            TestAcquireAsync::new(self, challenge, seen_epoch)
        }
    }

    /// 测试用异步 acquire：可被门阻塞并观察取消令牌。
    #[allow(clippy::needless_lifetimes)]
    #[gen_may_cancel_future(TestAcquire)]
    async fn test_acquire_async_<'f, K>(
        plugin: &'f TestCredentials_,
        challenge: &'f AuthChallenge<alloc::alloc::Global>,
        seen_epoch: u64,
        cancel: K,
    ) -> Result<(), CredentialFailure_>
    where
        K: TrCancellationToken,
    {
        record_(&plugin.events_, "credential_acquire");
        if let Some(calls) = &plugin.acquire_calls_ {
            calls.fetch_add(1usize, Ordering::SeqCst);
        }
        let _ = (challenge, seen_epoch);
        if let Some(gate) = &plugin.acquire_gate_ {
            while !gate.load(Ordering::Acquire) {
                if cancel.is_cancelled() {
                    return Result::Err(CredentialFailure_);
                }
                tokio::task::yield_now().await;
            }
        }
        if plugin.fail_acquire_ {
            Result::Err(CredentialFailure_)
        } else {
            Result::Ok(())
        }
    }

    /// 测试用单飞 provider：记录登录次数，并可被门阻塞。
    struct SingleflightProvider_ {
        /// provider 登录调用次数。
        calls_: Shared<AtomicUsize, CoreAlloc>,

        /// 为 `true` 时允许登录完成。
        release_: Shared<AtomicBool, CoreAlloc>,
    }

    #[allow(clippy::needless_lifetimes)]
    #[gen_may_cancel_future(ProviderLogin)]
    async fn provider_login_async_<'f, K>(
        provider: &'f SingleflightProvider_,
        cancel: K,
    ) -> Result<(), CredentialFailure_>
    where
        K: TrCancellationToken,
    {
        provider.calls_.fetch_add(1usize, Ordering::SeqCst);
        while !provider.release_.load(Ordering::Acquire) {
            if cancel.is_cancelled() {
                return Result::Err(CredentialFailure_);
            }
            tokio::task::yield_now().await;
        }
        Result::Ok(())
    }

    impl TrMptpCredentialProvider for SingleflightProvider_ {
        type Error = CredentialFailure_;

        fn login_async<'f, C>(
            &'f self,
            challenge: &'f C,
        ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), Self::Error>> + 'f
        where
            C: TrAuthChallenge + ?Sized,
        {
            let _ = challenge;
            ProviderLoginAsync::new(self)
        }
    }

    /// 测试 cookie 插件：记录目标/挂载/应用，按配置写头或失败。
    struct TestCookies_ {
        events_: Events_,

        /// 目标 host；`None` 表示本请求不使用 cookie。
        host_: Option<&'static str>,

        /// 构造目标时的 secure 标志。
        secure_: bool,

        /// 是否在 attach 中写 `Cookie`。
        write_cookie_: bool,

        /// 是否让目标解析失败。
        fail_target_: bool,

        /// 是否让 apply 失败。
        fail_apply_: bool,
    }

    impl TrMptpCookiesPlugin for TestCookies_ {
        type Error = MptpPluginError<alloc::alloc::Global>;

        fn elapsed(&self) -> Duration {
            Duration::from_secs(0u64)
        }

        fn cookie_target_spec(
            &self,
            _request: &MptpRequestMeta<'_>,
        ) -> Result<Option<MptpCookieTargetSpec<'_>>, Self::Error> {
            record_(&self.events_, "cookie_target");
            if self.fail_target_ {
                return Result::Err(MptpPluginError::Unavailable);
            }
            Result::Ok(
                self.host_
                    .map(|host| MptpCookieTargetSpec::new(Option::Some(host), self.secure_)),
            )
        }

        fn attach_cookie_async<'f, H, Target>(
            &'f self,
            _target: &'f Target,
            _elapsed: Duration,
            headers: &'f mut H,
        ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), Self::Error>> + 'f
        where
            H: TrHeadersMut + Send + ?Sized,
            Target: abs_mptp::cookies::TrCookieRequest + Send + Sync + ?Sized,
        {
            record_(&self.events_, "cookie_attach");
            if self.write_cookie_ {
                headers.add_header(
                    HeaderKeyRef::from(StdHeaderKey::Cookie),
                    HeaderValueRef::Text("sid=plugin"),
                );
            }
            core::future::ready(Result::Ok(()))
        }

        fn apply_set_cookie_async<'f, H, Target>(
            &'f self,
            _target: &'f Target,
            _elapsed: Duration,
            _response_headers: &'f H,
        ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), Self::Error>> + 'f
        where
            H: TrHeaders + Sync + ?Sized,
            Target: abs_mptp::cookies::TrCookieRequest + Send + Sync + ?Sized,
        {
            record_(&self.events_, "cookie_apply");
            if self.fail_apply_ {
                return core::future::ready(Result::Err(MptpPluginError::Unavailable));
            }
            core::future::ready(Result::Ok(()))
        }
    }

    /// 测试策略：记录分类/决策并委托给默认认证策略。
    struct TestPolicy_ {
        events_: Events_,
    }

    impl TrMptpAttemptPolicyPlugin for TestPolicy_ {
        fn classify<C>(&self, observation: &MptpAttemptObservation<'_, C>) -> MptpOutcomeClass
        where
            C: TrAuthChallenge + ?Sized,
        {
            record_(&self.events_, "policy_classify");
            TrMptpAttemptPolicyPlugin::classify(&MptpAuthAttemptPolicy, observation)
        }

        fn decide(
            &self,
            class: &MptpOutcomeClass,
            budget: &MptpAttemptBudget,
        ) -> MptpAttemptAction {
            record_(&self.events_, "policy_decide");
            TrMptpAttemptPolicyPlugin::decide(&MptpAuthAttemptPolicy, class, budget)
        }
    }

    /// 测试策略：不管观察与预算如何都要求获取凭据后重试。
    struct AlwaysAcquirePolicy_;

    impl TrMptpAttemptPolicyPlugin for AlwaysAcquirePolicy_ {
        fn classify<C>(&self, _observation: &MptpAttemptObservation<'_, C>) -> MptpOutcomeClass
        where
            C: TrAuthChallenge + ?Sized,
        {
            MptpOutcomeClass::AuthChallenge {
                error: AuthChallengeError::MissingToken,
            }
        }

        fn decide(
            &self,
            _class: &MptpOutcomeClass,
            _budget: &MptpAttemptBudget,
        ) -> MptpAttemptAction {
            MptpAttemptAction::AcquireCredentialThenRetry
        }
    }

    fn credentials_(
        events: &Events_,
        write_auth: bool,
        write_body_size: bool,
        fail_prepare: bool,
    ) -> TestCredentials_ {
        TestCredentials_ {
            events_: events.clone(),
            write_auth_: write_auth,
            write_body_size_: write_body_size,
            fail_prepare_: fail_prepare,
            observed_error_: Option::None,
            fail_acquire_: false,
            acquire_gate_: Option::None,
            acquire_calls_: Option::None,
        }
    }

    fn cookies_(events: &Events_, host: Option<&'static str>) -> TestCookies_ {
        TestCookies_ {
            events_: events.clone(),
            host_: host,
            secure_: true,
            write_cookie_: true,
            fail_target_: false,
            fail_apply_: false,
        }
    }

    fn policy_(events: &Events_) -> TestPolicy_ {
        TestPolicy_ {
            events_: events.clone(),
        }
    }

    fn template_<R>(prefix: R) -> RequestTemplate_<alloc::alloc::Global>
    where
        R: TrRequestPrefix,
    {
        RequestTemplate_::snapshot_(prefix, alloc::alloc::Global)
    }

    fn prefix_() -> RequestPrefix<alloc::alloc::Global> {
        let mut prefix = RequestPrefix::new_in(AccessMethod::View, "/api/me", alloc::alloc::Global);
        {
            let headers = prefix.headers_mut(alloc::alloc::Global);
            headers.add_header(
                HeaderKeyRef::from(StdHeaderKey::Cookie),
                HeaderValueRef::Text("sid=caller"),
            );
            headers.add_header(
                HeaderKeyRef::from(StdHeaderKey::Authorization),
                HeaderValueRef::Text("Bearer caller"),
            );
            headers.add_header(
                HeaderKeyRef::from(StdHeaderKey::Body_Size),
                HeaderValueRef::Std(std_val_(12u16)),
            );
            headers.add_header(
                HeaderKeyRef::from(StdHeaderKey::Accept),
                HeaderValueRef::Text("caller-accept"),
            );
            headers.add_header(
                HeaderKeyRef::Text("x-custom"),
                HeaderValueRef::Text("caller-custom"),
            );
        }
        prefix
    }

    /// 测试前缀：覆盖方法与可重放声明以验证客户端硬限制。
    struct TestPrefix_ {
        /// 底层前缀只提供位置与头表。
        inner_: RequestPrefix<alloc::alloc::Global>,

        /// 对外声明的方法。
        method_: AccessMethod,

        /// 对外声明的可重放性。
        replayability_: RequestReplayability,
    }

    impl TrMsgPrefix for TestPrefix_ {
        type Headers<'f>
            = Headers<alloc::alloc::Global>
        where
            Self: 'f;

        fn headers(&self) -> Option<&Self::Headers<'_>> {
            self.inner_.headers()
        }
    }

    impl TrRequestPrefix for TestPrefix_ {
        fn method(&self) -> AccessMethod {
            self.method_
        }

        fn location(&self) -> &str {
            self.inner_.location()
        }

        fn replayability(&self) -> RequestReplayability {
            self.replayability_
        }
    }

    fn method_template_(
        method: AccessMethod,
        replayability: RequestReplayability,
    ) -> RequestTemplate_<alloc::alloc::Global> {
        template_(TestPrefix_ {
            inner_: RequestPrefix::new_in(method, "/rpc", alloc::alloc::Global),
            method_: method,
            replayability_: replayability,
        })
    }

    /// 测试请求模板快照保留方法、位置、重复头、对象值与可重放覆盖。
    /// Test that the request snapshot keeps method, location, repeated/object headers and
    /// the replayability override.
    ///
    /// - 手段：用带显式头与对象头的 `Call` 前缀及一个覆盖为可重放的包装前缀做快照。
    /// - 判断：字段与头值完全保留，默认 `Call` 不可重放，而包装后的声明可重放。
    ///
    /// - Means: snapshot a `Call` prefix with explicit and object headers, plus a wrapper
    ///   prefix that overrides replayability.
    /// - Verdict: fields and header values are preserved; plain `Call` is non-replayable
    ///   while the wrapper is replayable.
    #[test]
    fn snapshot_preserves_request_and_replayability_() {
        let mut prefix = prefix_();
        {
            let headers = prefix.headers_mut(alloc::alloc::Global);
            headers.add_header(HeaderKeyRef::Text("x-multi"), HeaderValueRef::Text("one"));
            headers.add_header(HeaderKeyRef::Text("x-multi"), HeaderValueRef::Text("two"));
            headers.add_header(
                HeaderKeyRef::Text("x-obj"),
                HeaderValueRef::Obj {
                    type_id: 42u32,
                    data: &[1u8, 2u8, 3u8],
                },
            );
        }
        let template = template_(prefix);
        assert_eq!(template.method_, AccessMethod::View);
        assert_eq!(template.location_.as_str(), "/api/me");
        assert_eq!(template.replayability_, RequestReplayability::Replayable);
        let headers = template.headers_.as_ref().expect("模板应保留头表");
        assert_eq!(
            headers
                .try_get_std_header(StdHeaderKey::Cookie)
                .and_then(HeaderVal::as_text),
            Option::Some("sid=caller")
        );
        let values: Vec<&str> = headers
            .try_get_headers(HeaderKeyRef::Text("x-multi"))
            .expect("重复头应保留")
            .filter_map(HeaderVal::as_text)
            .collect();
        assert_eq!(values, vec!["one", "two"]);
        let object = headers
            .try_get_header(HeaderKeyRef::Text("x-obj"))
            .expect("对象头应保留");
        assert_eq!(object.type_id(), Option::Some(42u32));
        assert_eq!(object.data(), Option::Some(&[1u8, 2u8, 3u8][..]));

        struct ReplayableCallPrefix_ {
            inner_: RequestPrefix<alloc::alloc::Global>,
        }

        impl TrMsgPrefix for ReplayableCallPrefix_ {
            type Headers<'f>
                = Headers<alloc::alloc::Global>
            where
                Self: 'f;

            fn headers(&self) -> Option<&Self::Headers<'_>> {
                self.inner_.headers()
            }
        }

        impl TrRequestPrefix for ReplayableCallPrefix_ {
            fn method(&self) -> AccessMethod {
                AccessMethod::Call
            }

            fn location(&self) -> &str {
                "/rpc"
            }

            fn replayability(&self) -> RequestReplayability {
                RequestReplayability::Replayable
            }
        }

        let call = RequestPrefix::new_in(AccessMethod::Call, "/rpc", alloc::alloc::Global);
        assert_eq!(
            template_(call).replayability_,
            RequestReplayability::NonReplayable
        );
        let wrapped = ReplayableCallPrefix_ {
            inner_: RequestPrefix::new_in(AccessMethod::Call, "/rpc", alloc::alloc::Global),
        };
        assert_eq!(
            template_(wrapped).replayability_,
            RequestReplayability::Replayable
        );
    }

    /// 测试准备阶段按 credential → cookie 目标 → cookie attach 的顺序执行并保护调用方头。
    /// Test that preparation runs credential → cookie target → cookie attach in order and
    /// protects caller headers.
    ///
    /// - 手段：用会改写协议头与认证/cookie 头的测试插件处理带显式头的模板。
    /// - 判断：事件顺序正确；协议必需头与已有 Cookie/Authorization 恢复为调用方值；
    ///   cookie 目标使用请求路径与插件 host/secure 构造。
    ///
    /// - Means: run test plugins that try to rewrite protected/auth headers over a template
    ///   with explicit headers.
    /// - Verdict: events are ordered; protocol headers and existing Cookie/Authorization are
    ///   restored to caller values; the target uses the request path and plugin host/secure.
    #[tokio::test]
    async fn prepare_runs_credential_then_cookie_and_protects_headers_() {
        let events = events_();
        let template = template_(prefix_());
        let plugins = MptpPlugins::new(
            cookies_(&events, Option::Some("api.example.com")),
            credentials_(&events, true, true, false),
            policy_(&events),
        );
        let prepared = prepare_attempt_async_(&plugins, &template, NonCancellableToken::new())
            .await
            .expect("准备应成功");
        assert_eq!(
            events.borrow().as_slice(),
            &["credential_prepare", "cookie_target", "cookie_attach"]
        );
        let target = prepared.target_.as_ref().expect("应构造 cookie 目标");
        assert_eq!(target.host_str(), Option::Some("api.example.com"));
        assert_eq!(target.path_str(), "/api/me");
        assert!(target.is_secure());
        let headers = prepared.headers_.as_ref().expect("应保留头表");
        assert_eq!(
            headers
                .try_get_std_header(StdHeaderKey::Cookie)
                .and_then(HeaderVal::as_text),
            Option::Some("sid=caller")
        );
        assert_eq!(
            headers
                .try_get_std_header(StdHeaderKey::Authorization)
                .and_then(HeaderVal::as_text),
            Option::Some("Bearer caller")
        );
        assert_eq!(
            headers
                .try_get_std_header(StdHeaderKey::Body_Size)
                .and_then(HeaderVal::as_u64),
            Option::Some(12u64)
        );
        assert_eq!(
            headers
                .try_get_std_header(StdHeaderKey::Accept)
                .and_then(HeaderVal::as_text),
            Option::Some("caller-accept")
        );
        assert_eq!(
            headers
                .try_get_header(HeaderKeyRef::Text("x-custom"))
                .and_then(HeaderVal::as_text),
            Option::Some("caller-custom")
        );
    }

    /// 测试插件在调用方没有 Cookie/Authorization 时可以补齐，但协议头必须被移除且无头模板保持为空。
    /// Test that plugins may add missing Cookie/Authorization while protocol headers are
    /// removed and a header-less template stays header-less when nothing remains.
    ///
    /// - 手段：用头表为 `None` 的模板分别执行：只写协议头的 credential 插件，以及写
    ///   Cookie/Authorization 的插件。
    /// - 判断：前者结果头表仍为 `None`；后者只保留插件补充的 Cookie/Authorization。
    ///
    /// - Means: run a header-less template against a credential plugin writing only a
    ///   protocol header, then against plugins writing Cookie/Authorization.
    /// - Verdict: the first result is still `None`; the second keeps only the added
    ///   Cookie/Authorization.
    #[tokio::test]
    async fn prepare_removes_protocol_headers_and_keeps_plugin_auth_() {
        let headerless = RequestPrefix::new_in(AccessMethod::View, "/plain", alloc::alloc::Global);
        let template = template_(headerless);

        let protocol_only_events = events_();
        let protocol_only = MptpPlugins::new(
            cookies_(&protocol_only_events, Option::None),
            credentials_(&protocol_only_events, false, true, false),
            policy_(&protocol_only_events),
        );
        let prepared =
            prepare_attempt_async_(&protocol_only, &template, NonCancellableToken::new())
                .await
                .expect("准备应成功");
        assert!(
            prepared.headers_.is_none(),
            "没有插件写入普通头时，无头模板应保持 None"
        );
        assert!(prepared.target_.is_none());

        let auth_events = events_();
        let auth_plugins = MptpPlugins::new(
            cookies_(&auth_events, Option::Some("api.example.com")),
            credentials_(&auth_events, true, false, false),
            policy_(&auth_events),
        );
        let prepared = prepare_attempt_async_(&auth_plugins, &template, NonCancellableToken::new())
            .await
            .expect("准备应成功");
        let headers = prepared.headers_.as_ref().expect("应创建头表");
        assert_eq!(
            headers
                .try_get_std_header(StdHeaderKey::Authorization)
                .and_then(HeaderVal::as_text),
            Option::Some("Bearer plugin")
        );
        assert_eq!(
            headers
                .try_get_std_header(StdHeaderKey::Cookie)
                .and_then(HeaderVal::as_text),
            Option::Some("sid=plugin")
        );
    }

    /// 测试准备阶段失败时返回对应的插件错误或目标错误，而取消优先返回取消。
    /// Test that preparation reports plugin/target errors and prefers cancellation.
    ///
    /// - 手段：分别让 credential 失败、cookie 目标失败、目标 host 非法与预先取消。
    /// - 判断：错误变体可区分；取消时插件钩子不再执行。
    ///
    /// - Means: fail credential preparation, fail cookie target resolution, use an invalid
    ///   target host, and pre-cancel separately.
    /// - Verdict: error variants are distinct and cancelled preparation skips plugin hooks.
    #[tokio::test]
    async fn prepare_reports_plugin_and_target_errors_() {
        let template = template_(prefix_());

        let credential_failure = events_();
        let plugins = MptpPlugins::new(
            cookies_(&credential_failure, Option::None),
            credentials_(&credential_failure, false, false, true),
            policy_(&credential_failure),
        );
        let error = prepare_attempt_async_(&plugins, &template, NonCancellableToken::new())
            .await
            .err()
            .expect("credential 失败应报错");
        assert!(matches!(error, MptpClientError::CredentialPlugin(_)));
        assert!(error.to_string().contains("测试凭据失败"));

        let target_failure = events_();
        let plugins = MptpPlugins::new(
            TestCookies_ {
                events_: target_failure.clone(),
                host_: Option::None,
                secure_: true,
                write_cookie_: false,
                fail_target_: true,
                fail_apply_: false,
            },
            credentials_(&target_failure, false, false, false),
            policy_(&target_failure),
        );
        let error = prepare_attempt_async_(&plugins, &template, NonCancellableToken::new())
            .await
            .err()
            .expect("cookie 目标失败应报错");
        assert!(matches!(error, MptpClientError::CookiePlugin(_)));

        let invalid_target = events_();
        let plugins = MptpPlugins::new(
            cookies_(&invalid_target, Option::Some("")),
            credentials_(&invalid_target, false, false, false),
            policy_(&invalid_target),
        );
        let error = prepare_attempt_async_(&plugins, &template, NonCancellableToken::new())
            .await
            .err()
            .expect("非法 host 应报错");
        assert!(matches!(error, MptpClientError::InvalidCookieTarget(_)));

        let cancelled_events = events_();
        let plugins = MptpPlugins::new(
            cookies_(&cancelled_events, Option::Some("api.example.com")),
            credentials_(&cancelled_events, false, false, false),
            policy_(&cancelled_events),
        );
        let source = CancellationSource::new();
        source.cancel();
        let error = prepare_attempt_async_(&plugins, &template, source.child_token())
            .await
            .err()
            .expect("已取消应返回取消");
        assert!(matches!(error, MptpClientError::Cancelled));
        assert!(
            cancelled_events.borrow().is_empty(),
            "预先取消后不应调用插件钩子"
        );
    }

    /// 测试回复观察顺序为 cookie apply → credential observe → policy classify/decide。
    /// Test that response observation runs cookie apply → credential observe → policy
    /// classify/decide in order.
    ///
    /// - 手段：构造带 401 MissingToken 挑战的测试插件与策略，在回复前缀路径调用观察助手。
    /// - 判断：事件顺序正确，预算允许时决策为获取凭据后重试。
    ///
    /// - Means: run the observe helper with test plugins producing a 401 MissingToken
    ///   challenge and a recording policy.
    /// - Verdict: event order is correct and the decision is acquire-then-retry when budget
    ///   allows.
    #[tokio::test]
    async fn observe_applies_cookie_before_challenge_and_policy_() {
        let events = events_();
        let template = template_(prefix_());
        let cookies = cookies_(&events, Option::Some("api.example.com"));
        let mut credentials = credentials_(&events, false, false, false);
        credentials.observed_error_ = Option::Some(AuthChallengeError::MissingToken);
        let plugins = MptpPlugins::new(cookies, credentials, policy_(&events));
        let target = CookieRequestTarget::from_parts(
            Option::Some("api.example.com"),
            "/api/me",
            true,
            alloc::alloc::Global,
        )
        .expect("目标应合法");
        let response_headers = Headers::new_in(alloc::alloc::Global);
        let budget = MptpAttemptBudget::new_(2u32, 1u32, true, false);
        let action = observe_attempt_async_(
            &plugins,
            &template,
            Option::Some(&target),
            Status::Unauthorized,
            Option::Some(&response_headers),
            &budget,
            0u64,
            true,
            NonCancellableToken::new(),
        )
        .await
        .expect("观察应成功");
        assert_eq!(action, AttemptDecision_::Retry);
        assert_eq!(
            events.borrow().as_slice(),
            &[
                "cookie_apply",
                "credential_observe",
                "policy_classify",
                "policy_decide",
                "credential_acquire"
            ]
        );
    }

    /// 测试 403/5xx/无挑战与无响应头时默认策略不会要求认证恢复，且无响应头不调用观察钩子。
    /// Test that 403/5xx/absent challenge and header-less responses do not request auth
    /// recovery, and a header-less response skips the observation hook.
    ///
    /// - 手段：对多种状态/挑战组合调用观察助手，并额外传入 `None` 回复头。
    /// - 判断：动作均为 Return；无响应头时没有 `credential_observe` 事件。
    ///
    /// - Means: call the observe helper across status/challenge combinations and once with
    ///   `None` response headers.
    /// - Verdict: every action is Return and no `credential_observe` event appears for the
    ///   header-less case.
    #[tokio::test]
    async fn observe_does_not_retry_forbidden_transient_or_missing_headers_() {
        let cases = [
            (
                Status::Forbidden,
                Option::Some(AuthChallengeError::InsufficientScope),
            ),
            (
                Status::InternalServerError,
                Option::Some(AuthChallengeError::MissingToken),
            ),
            (Status::Unauthorized, Option::None),
        ];
        for (status, observed_error) in cases {
            let events = events_();
            let template = template_(prefix_());
            let cookies = cookies_(&events, Option::Some("api.example.com"));
            let mut credentials = credentials_(&events, false, false, false);
            credentials.observed_error_ = observed_error;
            let plugins = MptpPlugins::new(cookies, credentials, policy_(&events));
            let target = CookieRequestTarget::from_parts(
                Option::Some("api.example.com"),
                "/api/me",
                true,
                alloc::alloc::Global,
            )
            .expect("目标应合法");
            let response_headers = Headers::new_in(alloc::alloc::Global);
            let budget = MptpAttemptBudget::new_(2u32, 1u32, true, false);
            let action = observe_attempt_async_(
                &plugins,
                &template,
                Option::Some(&target),
                status,
                Option::Some(&response_headers),
                &budget,
                0u64,
                true,
                NonCancellableToken::new(),
            )
            .await
            .expect("观察应成功");
            assert_eq!(
                action,
                AttemptDecision_::Return,
                "status = {status:?}, challenge = {observed_error:?}"
            );
        }

        let events = events_();
        let template = template_(prefix_());
        let plugins = MptpPlugins::new(
            cookies_(&events, Option::Some("api.example.com")),
            credentials_(&events, false, false, false),
            policy_(&events),
        );
        let target = CookieRequestTarget::from_parts(
            Option::Some("api.example.com"),
            "/api/me",
            true,
            alloc::alloc::Global,
        )
        .expect("目标应合法");
        let budget = MptpAttemptBudget::new_(2u32, 1u32, true, false);
        let action = observe_attempt_async_(
            &plugins,
            &template,
            Option::Some(&target),
            Status::Unauthorized,
            Option::None,
            &budget,
            0u64,
            true,
            NonCancellableToken::new(),
        )
        .await
        .expect("观察应成功");
        assert_eq!(action, AttemptDecision_::Return);
        assert!(
            !events.borrow().contains(&"credential_observe"),
            "没有回复头时不应调用 credential observe"
        );
        assert!(
            !events.borrow().contains(&"cookie_apply"),
            "没有回复头时不应调用 cookie apply"
        );
    }

    /// 测试观察阶段 cookie apply 失败时立即返回插件错误，不继续观察或决策。
    /// Test that a cookie apply failure returns a plugin error immediately without
    /// observing or deciding.
    ///
    /// - 手段：让测试 cookie 插件在 apply 时失败，再调用观察助手。
    /// - 判断：返回 `CookiePlugin` 错误，事件中没有 credential observe/policy。
    ///
    /// - Means: make the test cookie plugin fail on apply, then call the observe helper.
    /// - Verdict: a `CookiePlugin` error is returned and no credential observe or policy
    ///   events occur.
    #[tokio::test]
    async fn observe_cookie_apply_error_stops_pipeline_() {
        let events = events_();
        let template = template_(prefix_());
        let cookies = TestCookies_ {
            events_: events.clone(),
            host_: Option::Some("api.example.com"),
            secure_: true,
            write_cookie_: false,
            fail_target_: false,
            fail_apply_: true,
        };
        let plugins = MptpPlugins::new(
            cookies,
            credentials_(&events, false, false, false),
            policy_(&events),
        );
        let target = CookieRequestTarget::from_parts(
            Option::Some("api.example.com"),
            "/api/me",
            true,
            alloc::alloc::Global,
        )
        .expect("目标应合法");
        let response_headers = Headers::new_in(alloc::alloc::Global);
        let budget = MptpAttemptBudget::new_(2u32, 1u32, true, false);
        let error = observe_attempt_async_(
            &plugins,
            &template,
            Option::Some(&target),
            Status::Ok,
            Option::Some(&response_headers),
            &budget,
            0u64,
            true,
            NonCancellableToken::new(),
        )
        .await
        .expect_err("apply 失败应报错");
        assert!(matches!(error, MptpClientError::CookiePlugin(_)));
        assert_eq!(events.borrow().as_slice(), &["cookie_apply"]);
    }

    /// 测试重试门控对可重放、流式、请求体、suffix、尝试次数与恢复次数的限制。
    /// Test the retry gate's limits for replayability, streaming, request body, suffix,
    /// attempt count, and recovery count.
    ///
    /// - 手段：构造可重放/不可重放/流式模板，并对各状态组合调用门控计算。
    /// - 判断：只有可重放非流式、请求体完整发送且捕获、未发 suffix、尚有尝试额度且未用
    ///   恢复时才允许重试；其它组合的预算与实际门控都拒绝恢复。
    ///
    /// - Means: build replayable, non-replayable, and streaming templates and evaluate the
    ///   gate across state combinations.
    /// - Verdict: retry is allowed only for replayable non-streaming requests with a fully
    ///   sent and captured body, no suffix, attempt budget, and unused recovery; other
    ///   combinations reject recovery in both budget and gate.
    #[test]
    fn retry_gate_enforces_replay_and_budget_limits_() {
        let view = template_(prefix_());
        let allowed = retry_gate_(&view, true, true, false, 1u32, false);
        assert_eq!(allowed.budget_.max_attempts(), 2u32);
        assert_eq!(allowed.budget_.attempts_made(), 1u32);
        assert_eq!(allowed.budget_.attempts_left(), 1u32);
        assert!(allowed.budget_.auth_recovery_allowed());
        assert!(!allowed.budget_.auth_recovery_used());
        assert!(allowed.retry_permitted_);

        let cases = [
            (true, true, true, 1u32, false, "已开始发送 suffix"),
            (true, true, false, 1u32, true, "认证恢复已使用"),
            (true, true, false, 2u32, false, "尝试次数已用尽"),
            (false, true, false, 1u32, false, "请求体尚未完整发出"),
            (true, false, false, 1u32, false, "请求体尚未完整捕获"),
        ];
        for (sent, captured, suffix, attempts, used, label) in cases {
            let gate = retry_gate_(&view, sent, captured, suffix, attempts, used);
            assert!(!gate.retry_permitted_, "{label}");
        }

        let call = template_(RequestPrefix::new_in(
            AccessMethod::Call,
            "/rpc",
            alloc::alloc::Global,
        ));
        let gate = retry_gate_(&call, true, true, false, 1u32, false);
        assert_eq!(gate.budget_.max_attempts(), 1u32);
        assert_eq!(gate.budget_.attempts_left(), 0u32);
        assert!(!gate.budget_.auth_recovery_allowed());
        assert!(!gate.retry_permitted_);

        let pull = method_template_(AccessMethod::Pull, RequestReplayability::Replayable);
        let gate = retry_gate_(&pull, true, true, false, 1u32, false);
        assert_eq!(gate.budget_.max_attempts(), 1u32);
        assert!(!gate.budget_.auth_recovery_allowed());
        assert!(!gate.retry_permitted_);
    }

    /// 测试请求体声明判据与默认 `body_info` 规则一致。
    /// Test that the body-declaration predicate matches the default `body_info` rules.
    ///
    /// - 手段：分别构造无体、数字 `Body_Size`、零长度与分块声明（外加已有 `prefix_`）。
    /// - 判断：仅真正声明非零定长体或分块体时为真。
    ///
    /// - Means: construct header-less, numeric `Body_Size`, zero-sized, and chunked
    ///   declarations (plus the existing `prefix_`).
    /// - Verdict: true only for a real non-zero sized or chunked body declaration.
    #[test]
    fn body_declared_matches_default_body_info_() {
        let headerless =
            RequestPrefix::new_in(AccessMethod::View, "/no-body", alloc::alloc::Global);
        assert!(!body_declared_(&template_(headerless)));
        assert!(body_declared_(&template_(prefix_())));

        let mut zero = RequestPrefix::new_in(AccessMethod::View, "/zero", alloc::alloc::Global);
        zero.headers_mut(alloc::alloc::Global)
            .set_num(StdHeaderKey::Body_Size, std_val_(0u16));
        assert!(!body_declared_(&template_(zero)));

        let mut chunked =
            RequestPrefix::new_in(AccessMethod::View, "/chunked", alloc::alloc::Global);
        chunked.headers_mut(alloc::alloc::Global).set_num(
            StdHeaderKey::Body_Transfer,
            StdHeaderVal::Body_Transfer_Chunked,
        );
        assert!(body_declared_(&template_(chunked)));
    }

    /// 测试策略要求获取凭据时，客户端仍按协议硬性限制拒绝非 401 或不可恢复挑战。
    /// Test that even when the policy requests credential acquisition, the client still
    /// rejects non-401 or non-recoverable challenges by protocol hard limits.
    ///
    /// - 手段：使用总是返回 acquire 动作的策略与固定挑战，遍历 403、未知范围、未知挑战与
    ///   5xx 组合。
    /// - 判断：全部返回 Return，且 acquire 钩子从未被调用。
    ///
    /// - Means: use an always-acquire policy with fixed challenges across 403, insufficient
    ///   scope, unknown challenge, and 5xx combinations.
    /// - Verdict: every combination returns Return and the acquire hook is never called.
    #[tokio::test]
    async fn observe_policy_cannot_bypass_hard_limits_() {
        let cases = [
            (Status::Forbidden, AuthChallengeError::MissingToken),
            (Status::Unauthorized, AuthChallengeError::InsufficientScope),
            (Status::Unauthorized, AuthChallengeError::Unknown(99u8)),
            (
                Status::InternalServerError,
                AuthChallengeError::MissingToken,
            ),
        ];
        for (status, challenge_error) in cases {
            let events = events_();
            let template = template_(prefix_());
            let mut credentials = credentials_(&events, false, false, false);
            credentials.observed_error_ = Option::Some(challenge_error);
            let plugins = MptpPlugins::new(
                cookies_(&events, Option::Some("api.example.com")),
                credentials,
                AlwaysAcquirePolicy_,
            );
            let target = CookieRequestTarget::from_parts(
                Option::Some("api.example.com"),
                "/api/me",
                true,
                alloc::alloc::Global,
            )
            .expect("目标应合法");
            let response_headers = Headers::new_in(alloc::alloc::Global);
            let budget = MptpAttemptBudget::new_(2u32, 1u32, true, false);
            let decision = observe_attempt_async_(
                &plugins,
                &template,
                Option::Some(&target),
                status,
                Option::Some(&response_headers),
                &budget,
                0u64,
                true,
                NonCancellableToken::new(),
            )
            .await
            .expect("观察应成功");
            assert_eq!(
                decision,
                AttemptDecision_::Return,
                "status = {status:?}, challenge = {challenge_error:?}"
            );
            assert!(
                !events.borrow().contains(&"credential_acquire"),
                "协议硬限制下不应调用 acquire"
            );
        }
    }

    /// 测试凭据获取失败时返回当前回复，而不是把失败当作重试或客户端错误。
    /// Test that a failed credential acquisition returns the current response instead of
    /// retrying or becoming a client error.
    ///
    /// - 手段：让测试 credential 插件在 acquire 时失败，调用观察助手。
    /// - 判断：返回 Return，且 acquire 已被调用一次。
    ///
    /// - Means: make the test credential plugin fail during acquire, then call the observe
    ///   helper.
    /// - Verdict: Return is returned and acquire was invoked once.
    #[tokio::test]
    async fn observe_acquire_failure_returns_current_decision_() {
        let events = events_();
        let template = template_(prefix_());
        let mut credentials = credentials_(&events, false, false, false);
        credentials.observed_error_ = Option::Some(AuthChallengeError::MissingToken);
        credentials.fail_acquire_ = true;
        let plugins = MptpPlugins::new(
            cookies_(&events, Option::Some("api.example.com")),
            credentials,
            policy_(&events),
        );
        let target = CookieRequestTarget::from_parts(
            Option::Some("api.example.com"),
            "/api/me",
            true,
            alloc::alloc::Global,
        )
        .expect("目标应合法");
        let response_headers = Headers::new_in(alloc::alloc::Global);
        let budget = MptpAttemptBudget::new_(2u32, 1u32, true, false);
        let decision = observe_attempt_async_(
            &plugins,
            &template,
            Option::Some(&target),
            Status::Unauthorized,
            Option::Some(&response_headers),
            &budget,
            0u64,
            true,
            NonCancellableToken::new(),
        )
        .await
        .expect("获取失败应返回当前回复而不是错误");
        assert_eq!(decision, AttemptDecision_::Return);
        assert_eq!(
            events
                .borrow()
                .iter()
                .filter(|event| **event == "credential_acquire")
                .count(),
            1usize
        );
    }

    /// 测试 acquire 等待期间取消时返回取消错误，而不是把旧 401 当作结果返回。
    /// Test that cancellation while acquire is waiting returns a cancellation error
    /// instead of treating the stale 401 as the result.
    ///
    /// - 手段：让测试 acquire 阻塞在门后，等待其开始后取消传入的取消源。
    /// - 判断：观察助手返回 `MptpClientError::Cancelled`。
    ///
    /// - Means: block the test acquire on a gate, then cancel the source passed to the
    ///   helper once acquire starts.
    /// - Verdict: the observe helper returns `MptpClientError::Cancelled`.
    #[tokio::test]
    async fn observe_acquire_cancellation_returns_cancelled_() {
        let events = events_();
        let template = template_(prefix_());
        let gate = Shared::new(AtomicBool::new(false), CoreAlloc);
        let calls = Shared::new(AtomicUsize::new(0usize), CoreAlloc);
        let mut credentials = credentials_(&events, false, false, false);
        credentials.observed_error_ = Option::Some(AuthChallengeError::MissingToken);
        credentials.acquire_gate_ = Option::Some(gate);
        credentials.acquire_calls_ = Option::Some(calls.clone());
        let plugins = MptpPlugins::new(
            cookies_(&events, Option::Some("api.example.com")),
            credentials,
            policy_(&events),
        );
        let target = CookieRequestTarget::from_parts(
            Option::Some("api.example.com"),
            "/api/me",
            true,
            alloc::alloc::Global,
        )
        .expect("目标应合法");
        let response_headers = Headers::new_in(alloc::alloc::Global);
        let budget = MptpAttemptBudget::new_(2u32, 1u32, true, false);
        let source = CancellationSource::new();
        let observe_fut = observe_attempt_async_(
            &plugins,
            &template,
            Option::Some(&target),
            Status::Unauthorized,
            Option::Some(&response_headers),
            &budget,
            0u64,
            true,
            source.child_token(),
        );
        let cancel_fut = async {
            while calls.load(Ordering::SeqCst) == 0usize {
                tokio::task::yield_now().await;
            }
            source.cancel();
        };
        let (result, _) = tokio::join!(observe_fut, cancel_fut);
        assert!(
            matches!(result, Result::Err(MptpClientError::Cancelled)),
            "acquire 期间取消应返回 Cancelled，实际 {result:?}"
        );
    }

    /// 测试两个观察路径共享同一 credential 插件时，acquire 仍经由插件的 singleflight 合并。
    /// Test that when two observation paths share one credential plugin, acquire still
    /// coalesces through the plugin's singleflight.
    ///
    /// - 手段：用真实 token credential 插件与可阻塞的 provider，并发运行两次观察助手。
    /// - 判断：两次都返回 Retry，且 provider 只被调用一次。
    ///
    /// - Means: run two observe helpers concurrently with the real token credential plugin
    ///   and a gated provider.
    /// - Verdict: both return Retry and the provider is invoked once.
    #[tokio::test]
    async fn observe_acquire_singleflights_concurrent_helpers_() {
        let events = events_();
        let calls = Shared::new(AtomicUsize::new(0usize), CoreAlloc);
        let release = Shared::new(AtomicBool::new(false), CoreAlloc);
        let provider = SingleflightProvider_ {
            calls_: calls.clone(),
            release_: release.clone(),
        };
        let credentials = MptpTokenCredentialsPlugin::new(provider, alloc::alloc::Global);
        let plugins = MptpPlugins::new(
            cookies_(&events, Option::None),
            credentials,
            policy_(&events),
        );
        let template = template_(prefix_());
        let mut headers = Headers::new_in(alloc::alloc::Global);
        let challenge = AuthChallenge::new(AuthChallengeError::MissingToken, alloc::alloc::Global);
        let challenge_header =
            auth_challenge_to_header_val(&challenge, alloc::alloc::Global).expect("挑战应可编码");
        headers.add(StdHeaderKey::Auth_Challenge, challenge_header);
        let budget = MptpAttemptBudget::new_(2u32, 1u32, true, false);

        let first = observe_attempt_async_(
            &plugins,
            &template,
            Option::None,
            Status::Unauthorized,
            Option::Some(&headers),
            &budget,
            0u64,
            true,
            NonCancellableToken::new(),
        );
        let second = observe_attempt_async_(
            &plugins,
            &template,
            Option::None,
            Status::Unauthorized,
            Option::Some(&headers),
            &budget,
            0u64,
            true,
            NonCancellableToken::new(),
        );
        let release_fut = async {
            while calls.load(Ordering::SeqCst) == 0usize {
                tokio::task::yield_now().await;
            }
            tokio::task::yield_now().await;
            release.store(true, Ordering::Release);
        };
        let (first, second, _) = tokio::join!(first, second, release_fut);
        assert_eq!(first.expect("第一个观察应成功"), AttemptDecision_::Retry);
        assert_eq!(second.expect("第二个观察应成功"), AttemptDecision_::Retry);
        assert_eq!(calls.load(Ordering::SeqCst), 1usize);
    }

    /// 测试客户端门控不允许重试时，即使策略要求获取凭据也不调用 acquire。
    /// Test that when the client gate disallows retry, acquire is not called even if the
    /// policy asks for it.
    ///
    /// - 手段：401 MissingToken 下把 `retry_permitted` 设为假，调用观察助手。
    /// - 判断：返回 Return 且没有 acquire 事件。
    ///
    /// - Means: set `retry_permitted` false for a 401 MissingToken response, then call the
    ///   observe helper.
    /// - Verdict: Return is returned and no acquire event occurs.
    #[tokio::test]
    async fn observe_skips_acquire_when_retry_not_permitted_() {
        let events = events_();
        let template = template_(prefix_());
        let mut credentials = credentials_(&events, false, false, false);
        credentials.observed_error_ = Option::Some(AuthChallengeError::MissingToken);
        let plugins = MptpPlugins::new(
            cookies_(&events, Option::Some("api.example.com")),
            credentials,
            policy_(&events),
        );
        let target = CookieRequestTarget::from_parts(
            Option::Some("api.example.com"),
            "/api/me",
            true,
            alloc::alloc::Global,
        )
        .expect("目标应合法");
        let response_headers = Headers::new_in(alloc::alloc::Global);
        let budget = MptpAttemptBudget::new_(2u32, 1u32, true, false);
        let decision = observe_attempt_async_(
            &plugins,
            &template,
            Option::Some(&target),
            Status::Unauthorized,
            Option::Some(&response_headers),
            &budget,
            0u64,
            false,
            NonCancellableToken::new(),
        )
        .await
        .expect("观察应成功");
        assert_eq!(decision, AttemptDecision_::Return);
        assert!(!events.borrow().contains(&"credential_acquire"));
    }

    /// 测试标准客户端类型实现 `TrMptpClient`，无需具体连接即可完成类型级验证。
    /// Test at the type level that the standard client implements `TrMptpClient` without a
    /// concrete connection.
    ///
    /// - 手段：在满足约束的泛型函数中要求 `PluggableMptpClient` 实现标准 trait。
    /// - 判断：编译通过即证明关联类型与 trait 形状成立。
    ///
    /// - Means: require the client to implement the standard trait inside a generic
    ///   function with the corresponding bounds.
    /// - Verdict: successful compilation proves the associated types and trait shape.
    #[test]
    fn standard_client_implements_tr_mptp_client_() {
        #[allow(dead_code)]
        fn assert_client<C, P, B>()
        where
            C: TrConfig<B>,
            B: TrBumpListAlloc + AllocatorClone + Send + Sync,
            P: TrMptpPluginsManager,
        {
            fn require<T: TrMptpClient>() {}
            require::<PluggableMptpClient<C, P, B>>();
        }
    }
}
