//! 标准插件客户端：以 [`TrMptpClient`] 契约暴露自动 cookie、credential 与尝试策略。
//!
//! 调用者只按标准 `TrMptpClient` 流程拿会话、发请求体、收回复；请求前缀在
//! `request_roundtrip_async` 中先被快照成客户端拥有的模板，每次尝试再基于不可变模板
//! 重建插件头，因此插件不会污染下一次尝试，也不能覆盖调用方的协议必需头与已设置的
//! `Cookie` / `Authorization`。
//!
//! # `pluggable_`: the standard pluggable client
//!
//! Callers use the standard [`TrMptpClient`] and `TrRoundtripSession` flow only. The
//! request prefix is snapshotted into a client-owned template when
//! `request_roundtrip_async` is called; every attempt rebuilds plugin headers from that
//! immutable template, so plugins cannot pollute a later attempt or override the caller's
//! protocol headers and explicit `Cookie` / `Authorization`.

use alloc::boxed::Box;
use core::alloc::AllocatorClone;

use abs_buff::{TrBuffRead, buffer::TrConsumerState};
use abs_cancel::{TrCancellationToken, TrMayCancel};
use abs_mptp::{
    client::{RoundtripState, TrMptpClient, TrRoundtripSession},
    messaging::{RequestReplayability, TrMsgPrefix, TrRequestPrefix},
    spec::{
        HeaderKeyRef, HeaderValueRef, Status, StdHeaderKey, StdHeaderVal, TrHeaders, TrHeadersMut,
        TrNumOrObj, TrNumOrStr, TrTypedEnvelope, access_method::AccessMethod,
    },
};
use abs_str::str_alloc::String as AllocString;
use bumplist_alloc::TrBumpListAlloc;
use gen_mcf2::gen_may_cancel_future;
use mptp_smux::{
    ClientError, DefaultBump,
    client::{MptpClient, MptpSession, RespBodyRead, RespSuffixRead, config::TrConfig},
};
use mptp_wire::{Headers, RequestPrefix, ResponsePrefix, cookies::CookieRequestTarget};

use crate::{
    client_error_::MptpClientError,
    plugins::{
        MptpAttemptAction, MptpAttemptBudget, MptpAttemptObservation, MptpRequestMeta,
        TrMptpAttemptPolicyPlugin, TrMptpCookiesPlugin, TrMptpCredentialsPlugin,
        TrMptpPluginsManager,
    },
};

/// 带插件系统的标准 MPTP 客户端。
///
/// 它组合低层 [`MptpClient`] 与唯一的插件管理器泛型 `P`，并实现标准的
/// [`TrMptpClient`]。请求准备、回复观察与将来的认证恢复都在客户端内部完成；调用者
/// 不需要持有 policy，也不需要写 401 恢复循环。
///
/// 不提供 `Deref` 或绕过插件的低层逃生口：需要策略无关行为时直接使用低层
/// [`MptpClient`]。
///
/// A standard MPTP client with a plugin system. It combines the low-level [`MptpClient`]
/// with a single plugin-manager generic `P` and implements [`TrMptpClient`]. Request
/// preparation, response observation, and future authentication recovery happen inside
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
/// use mptp_client::plugins::MptpPlugins;
/// use mptp_client::pluggable_::PluggableMptpClient;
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
/// use abs_mptp::client::{TrRoundtripSession, TrMptpClient};
/// use core::alloc::AllocatorClone;
/// use bumplist_alloc::TrBumpListAlloc;
/// use mptp_client::plugins::TrMptpPluginsManager;
/// use mptp_client::pluggable_::{PluggableMptpClient, PluggableRoundtrip};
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
    /// 插件管理器视图所需的客户端借用。
    plugins_: &'a P,

    /// 当前尝试的低层会话。
    inner_: MptpSession<C, RequestPrefix<B>, B>,

    /// 不可变的请求模板。
    template_: RequestTemplate_<B>,

    /// 当前尝试构造出的 cookie 目标。
    target_: Option<CookieRequestTarget<B>>,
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
        self.inner_.state()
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

/// 把任意标准头表复制到 `B` 的新头表。
fn copy_headers_<B, H>(source: &H, alloc: B) -> Headers<B>
where
    B: AllocatorClone,
    H: TrHeaders + ?Sized,
{
    let mut headers = Headers::new_in(alloc);
    for (key, value) in source.iter() {
        headers.add_header(header_key_ref_(key), header_value_ref_(value));
    }
    headers
}

/// 把存储键转换为语义输入视图。
fn header_key_ref_<'a, K>(key: &'a K) -> HeaderKeyRef<'a>
where
    K: TrNumOrStr + ?Sized,
    K::NumType: Copy + Into<StdHeaderKey>,
{
    match key.try_as_num() {
        Result::Ok(num) => HeaderKeyRef::Num((*num).into().into_inner()),
        Result::Err(text) => HeaderKeyRef::Text(text),
    }
}

/// 把存储值转换为语义输入视图。
fn header_value_ref_<'a, V>(value: &'a V) -> HeaderValueRef<'a>
where
    V: TrNumOrObj + ?Sized,
    V::NumType: Copy + Into<StdHeaderVal>,
{
    match value.try_as_num() {
        Result::Ok(num) => HeaderValueRef::Num((*num).into().into_inner()),
        Result::Err(obj) => HeaderValueRef::Obj {
            type_id: TrTypedEnvelope::type_id(obj),
            data: TrTypedEnvelope::data(obj),
        },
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
            working.add_header(key_ref, header_value_ref_(value));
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

/// 回复前缀到达后的观察：cookie apply → credential observe → 分类/决策。
#[allow(clippy::needless_lifetimes)]
async fn observe_attempt_async_<'f, P, B, K>(
    plugins: &'f P,
    template: &'f RequestTemplate_<B>,
    target: Option<&'f CookieRequestTarget<B>>,
    status: Status,
    response_headers: Option<&'f Headers<B>>,
    budget: &'f MptpAttemptBudget,
    cancel: K,
) -> Result<MptpAttemptAction, MptpClientError<B>>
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
    let challenge = match response_headers {
        Option::Some(response_headers) => {
            let credentials = plugins.credentials();
            credentials.observe_response(&meta, status, response_headers)
        }
        Option::None => Option::None,
    };
    let policy = plugins.attempt_policy();
    let observation = MptpAttemptObservation::new_(status, challenge.as_ref());
    let class = policy.classify(&observation);
    Result::Ok(policy.decide(&class, budget))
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
    Result::Ok(PluggableRoundtrip {
        plugins_: &client.plugins_,
        inner_,
        template_: template,
        target_: prepared.target_,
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
    let result = session
        .inner_
        .send_req_body_async(body)
        .may_cancel_with(cancel.child_token())
        .await;
    result.map_err(|error| map_low_error_(error, &cancel))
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
    let result = session
        .inner_
        .send_req_suffix_async(suffix)
        .may_cancel_with(cancel.child_token())
        .await;
    result.map_err(|error| map_low_error_(error, &cancel))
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
    let response = session
        .inner_
        .recv_resp_prefix_async()
        .may_cancel_with(cancel.child_token())
        .await;
    let response = match response {
        Result::Ok(response) => response,
        Result::Err(error) => return Result::Err(map_low_error_(error, &cancel)),
    };
    if cancel.is_cancelled() {
        return Result::Err(MptpClientError::Cancelled);
    }

    let budget = match session.template_.replayability_ {
        RequestReplayability::Replayable => MptpAttemptBudget::new_(2u32, 1u32, true, false),
        RequestReplayability::NonReplayable => MptpAttemptBudget::new_(1u32, 1u32, false, false),
    };
    let _action = observe_attempt_async_(
        session.plugins_,
        &session.template_,
        session.target_.as_ref(),
        response.status(),
        response.headers(),
        &budget,
        cancel.child_token(),
    )
    .await?;
    Result::Ok(response)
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
    let result = session
        .inner_
        .recv_resp_body_async()
        .may_cancel_with(cancel.child_token())
        .await;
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
    let result = session
        .inner_
        .recv_resp_suffix_async()
        .may_cancel_with(cancel.child_token())
        .await;
    result.map_err(|error| map_low_error_(error, &cancel))
}

/// 测试辅助：记录插件钩子的调用顺序。
#[cfg(test)]
mod tests_ {
    use alloc::{string::ToString as _, vec, vec::Vec};
    use core::{cell::RefCell, time::Duration};
    use std::rc::Rc;

    use abs_cancel::NonCancellableToken;
    use abs_mptp::{
        auth::{AuthChallengeError, TrAuthChallenge},
        messaging::TrRequestPrefix,
        spec::{
            HeaderKeyRef, HeaderValueRef, StdHeaderKey, TrHeaders, TrHeadersMut,
            access_method::AccessMethod,
        },
    };
    use cantok_rs::CancellationSource;
    use mptp_wire::{HeaderVal, auth::AuthChallenge};

    use super::*;
    use crate::plugins::{
        MptpAuthAttemptPolicy, MptpCookieTargetSpec, MptpOutcomeClass, MptpPluginError,
        MptpPlugins, TrMptpAttemptPolicyPlugin, TrMptpCookiesPlugin, TrMptpCredentialsPlugin,
    };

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
                    HeaderValueRef::Num(999u16),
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
            _challenge: &'f Self::Challenge,
            _seen_epoch: u64,
        ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), Self::Error>> + 'f {
            record_(&self.events_, "credential_acquire");
            core::future::ready(Result::Ok(()))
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
                HeaderValueRef::Num(12u16),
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
        let credentials = TestCredentials_ {
            events_: events.clone(),
            write_auth_: false,
            write_body_size_: false,
            fail_prepare_: false,
            observed_error_: Option::Some(AuthChallengeError::MissingToken),
        };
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
            NonCancellableToken::new(),
        )
        .await
        .expect("观察应成功");
        assert_eq!(action, MptpAttemptAction::AcquireCredentialThenRetry);
        assert_eq!(
            events.borrow().as_slice(),
            &[
                "cookie_apply",
                "credential_observe",
                "policy_classify",
                "policy_decide"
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
            let credentials = TestCredentials_ {
                events_: events.clone(),
                write_auth_: false,
                write_body_size_: false,
                fail_prepare_: false,
                observed_error_: observed_error,
            };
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
                NonCancellableToken::new(),
            )
            .await
            .expect("观察应成功");
            assert_eq!(
                action,
                MptpAttemptAction::Return,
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
            NonCancellableToken::new(),
        )
        .await
        .expect("观察应成功");
        assert_eq!(action, MptpAttemptAction::Return);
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
            NonCancellableToken::new(),
        )
        .await
        .expect_err("apply 失败应报错");
        assert!(matches!(error, MptpClientError::CookiePlugin(_)));
        assert_eq!(events.borrow().as_slice(), &["cookie_apply"]);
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
