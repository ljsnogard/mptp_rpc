//! 标准插件客户端：以 [`TrMptpClient`] 契约暴露 cookie、凭据、中间件链与可注入策略。
//!
//! 调用者只按标准 `TrMptpClient` 流程拿会话、发请求体、收回复；请求前缀在
//! `request_roundtrip_async` 中先被快照成客户端拥有的模板。逻辑操作开始时按注册顺序
//! 运行请求初始化器与通用中间件的 `on_request`（可改头/写 Extensions/短路），再进入
//! 内部尝试循环：每次尝试基于不可变模板重建插件头，因此插件不会污染下一次尝试，也不能
//! 覆盖调用方的协议必需头与已设置的 `Cookie` / `Authorization`。回复前缀到达后先应用
//! `Set-Cookie` 与 credential 观察，再交给 `on_auth_challenge`（以及后续的 `on_redirect`）
//! 决定动作；引擎统一执行凭据获取、请求重建、重放、重定向与预算/取消/循环门控。逻辑
//! 响应或错误最终返回外层中间件链的逆序后置钩子，随后交给调用者读取体/后缀。
//!
//! # `pluggable_`: the standard pluggable client
//!
//! Callers use the standard [`TrMptpClient`] and `TrRoundtripSession` flow only. Request
//! initialisers and middleware `on_request` run once at the start of a logical operation in
//! registration order, then the engine runs its attempt loop. Each attempt rebuilds plugin
//! headers from the immutable template so plugins cannot pollute a later attempt or override
//! caller protocol headers and explicit `Cookie` / `Authorization`. When a response prefix
//! arrives, `Set-Cookie` and credential observation run first, then `on_auth_challenge` (and
//! later `on_redirect`) choose an action; the engine executes credential acquisition,
//! request rebuilding, replay, redirection and budget/cancellation/loop gates. The final
//! response or error passes through the middleware post hooks in reverse order before the
//! caller reads the body/suffix.

use alloc::{boxed::Box, vec::Vec};
use core::alloc::AllocatorClone;

use abs_buff::{SliceBuffRead, TrBuffRead, buffer::TrConsumerState};
use abs_cancel::{TrCancellationToken, TrMayCancel};
use abs_mptp::{
    client::{RoundtripState, TrMptpClient, TrMptpCloseReqSession, TrRoundtripSession},
    messaging::{RequestReplayability, TrMsgPrefix, TrRequestPrefix},
    spec::{
        HeaderKeyRef, HeaderValueRef, Status, StdHeaderKey, TrHeaders, TrHeadersMut,
        access_method::AccessMethod,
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
use mptp_wire::{
    HeaderVal, Headers, RequestPrefix, ResponsePrefix,
    cookies::{CookieRequestTarget, normalize_path},
};

use crate::{
    capture_::CaptureReader_,
    client_error_::MptpClientError,
    middleware::{
        MptpErrorContext, MptpMiddlewareAction, MptpRequestContext, MptpRequestExtensions,
        MptpResponseContext, TrMptpClientMiddleware,
    },
    plugins::{
        AuthChallengeAction, AuthChallengeContext, MptpRequestMeta, RedirectAction,
        RedirectContext, TrMptpAuthChallengePolicy, TrMptpCookiesPlugin, TrMptpCredentialsPlugin,
        TrMptpErrorPolicy, TrMptpPluginsManager, TrMptpRedirectPolicy,
        TrMptpRequestInitialiser,
    },
    util_::copy_headers_,
    x_deps::{abs_buff, abs_cancel, abs_mptp, abs_str, gen_mcf2, mptp_wire},
};

/// 带插件系统的标准 MPTP 客户端。
///
/// 它组合低层 [`MptpClient`] 与唯一的插件管理器泛型 `P`，并实现标准的
/// [`TrMptpClient`]。请求初始化器、通用中间件、cookie/credential、认证挑战策略与重定向
/// 策略都在构造时装配，并由客户端引擎统一驱动；调用者不需要持有 policy，也不需要写
/// 401 恢复或 3xx 跟随循环。
///
/// 不提供 `Deref` 或绕过插件的低层逃生口：需要策略无关行为时直接使用低层
/// [`MptpClient`]。
///
/// A standard MPTP client with a plugin system. It combines the low-level [`MptpClient`]
/// with a single plugin-manager generic `P` and implements [`TrMptpClient`]. Request
/// initialisers, generic middleware, cookie/credential plugins, auth-challenge and redirect
/// policies are all assembled at construction and driven by the client engine; callers need
/// neither a policy nor 401/3xx loops.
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

    type Roundtrip<'f, R> = PluggableRoundtrip<'f, C, P, B>
    where
        R: 'f + TrRequestPrefix,
        Self: 'f;

    type RequestAsync<'f, R> = PluggableRequestAsync<'f, 'f, C, P, B>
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
    /// 客户端借用，用于重新准备并重试/重定向。
    client_: &'a PluggableMptpClient<C, P, B>,

    /// 当前尝试的低层会话；重试释放旧会话后、建立新会话前为 `None`。
    inner_: Option<MptpSession<C, RequestPrefix<B>, B>>,

    /// 不可变的请求模板（重定向时更新方法/位置/体声明）。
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

    /// 是否已经开始发送请求后缀；一旦开始就永久禁止认证重试与同方法重定向。
    suffix_started_: bool,

    /// 已开始的尝试次数。
    attempts_made_: u32,

    /// 是否已经使用过认证恢复。
    auth_recovery_used_: bool,

    /// 本次尝试准备时观察到的凭据 epoch。
    seen_epoch_: u64,

    /// 按请求扩展，跨重试与重定向保留。
    extensions_: MptpRequestExtensions<B>,

    /// 已进入前置阶段的中间件条目数。
    middleware_entered_: usize,

    /// 中间件短路响应；存在时不做任何网络发送。
    short_circuit_: Option<ResponsePrefix<B>>,

    /// 本次逻辑操作是否由中间件短路。
    short_circuited_: bool,

    /// 中间件后置（响应或错误）钩子是否已经执行。
    post_done_: bool,

    /// 已跟随的重定向跳数。
    redirect_hops_: u32,

    /// 已跟随的重定向目标链（方法与规范化路径），用于策略上下文与循环检测。
    redirect_history_: Vec<RedirectHop_<B>, B>,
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
        if self.short_circuit_.is_some() {
            return RoundtripState::PrefixReady;
        }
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

    /// 为已进入的中间件条目调度错误后置钩子并返回原错误。
    ///
    /// 取消不触发错误钩子；钩子自身返回的错误不覆盖原错误；每个逻辑操作最多一次。
    fn finish_error_(&mut self, error: MptpClientError<B>) -> MptpClientError<B> {
        let client = self.client_;
        finish_error_for_(
            &client.plugins_,
            &self.extensions_,
            self.attempts_made_,
            self.redirect_hops_,
            self.middleware_entered_,
            &mut self.post_done_,
            error,
        )
    }

    /// 为已进入的中间件条目逆序调度响应后置钩子。
    fn finish_response_(
        &mut self,
        mut response: ResponsePrefix<B>,
    ) -> Result<ResponsePrefix<B>, MptpClientError<B>> {
        if self.post_done_ {
            return Result::Ok(response);
        }
        self.post_done_ = true;
        let client = self.client_;
        let alloc = self.template_.alloc_handle_();
        let middleware = client.plugins_.middleware();
        let remaining = self.middleware_entered_;
        let attempts_made = self.attempts_made_;
        let redirect_hops = self.redirect_hops_;
        let mut context = MptpResponseContext::new_(
            &mut response,
            alloc,
            &mut self.extensions_,
            attempts_made,
            redirect_hops,
            remaining,
        );
        middleware.dispatch_response(&mut context)?;
        Result::Ok(response)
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

/// 一次请求的不可变/可更新快照。
///
/// 方法、位置、头表与可重放声明在 `request_roundtrip_async` 返回 future 前同步复制；
/// 会话不再保存调用方的前缀类型 `R`。头表保留 `None` 与「有空表」的区别。重定向时
/// 客户端会更新方法、位置并按需移除体声明头。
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

    /// 由本模板构造请求上下文。
    fn request_context_<'a>(
        &'a mut self,
        host: Option<&'a str>,
        extensions: &'a mut MptpRequestExtensions<B>,
        entered: &'a mut usize,
    ) -> MptpRequestContext<'a, B> {
        MptpRequestContext::new_(
            self.method_,
            self.location_.as_str(),
            host,
            &mut self.headers_,
            self.replayability_,
            &self.alloc_,
            extensions,
            entered,
        )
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

/// 一次回复观察后的客户端动作。
enum AttemptDecision_<B>
where
    B: AllocatorClone,
{
    /// 返回当前回复（可能是最终 401/403/3xx 等）。
    Return,

    /// 凭据已获取，应释放旧会话并重试一次。
    Retry,

    /// 按 3xx 语义重建请求并跟随到新的同连接路径。
    Redirect {
        /// 新请求方法（303 为 `View`，301/302 保持原方法）。
        method_: AccessMethod,

        /// 规范化的同连接目标路径。
        location_: AllocString<B>,

        /// 是否丢弃请求体/请求后缀（303）。
        drop_body_: bool,
    },
}

impl<B> PartialEq for AttemptDecision_<B>
where
    B: AllocatorClone,
{
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (AttemptDecision_::Return, AttemptDecision_::Return) => true,
            (AttemptDecision_::Retry, AttemptDecision_::Retry) => true,
            (
                AttemptDecision_::Redirect {
                    method_: left_method,
                    location_: left_location,
                    drop_body_: left_drop_body,
                },
                AttemptDecision_::Redirect {
                    method_: right_method,
                    location_: right_location,
                    drop_body_: right_drop_body,
                },
            ) => {
                left_method == right_method
                    && left_location.as_str() == right_location.as_str()
                    && left_drop_body == right_drop_body
            }
            _ => false,
        }
    }
}

impl<B> Eq for AttemptDecision_<B> where B: AllocatorClone {}

impl<B> core::fmt::Debug for AttemptDecision_<B>
where
    B: AllocatorClone,
{
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            AttemptDecision_::Return => formatter.write_str("Return"),
            AttemptDecision_::Retry => formatter.write_str("Retry"),
            AttemptDecision_::Redirect {
                method_,
                location_,
                drop_body_,
            } => formatter
                .debug_struct("Redirect")
                .field("method", method_)
                .field("location", &location_.as_str())
                .field("drop_body", drop_body_)
                .finish(),
        }
    }
}

/// 一次已跟随的重定向目标记录。
struct RedirectHop_<B>
where
    B: AllocatorClone,
{
    /// 跟随后的请求方法。
    method_: AccessMethod,

    /// 跟随后的规范化目标路径。
    location_: AllocString<B>,
}

/// 方法是否属于流式操作（不参与自动认证重试与同方法重定向重放）。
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

/// 引擎允许跟随 301/302/303 的硬上限；策略无法绕过该上限无限重定向。
const K_REDIRECT_HARD_LIMIT_: u32 = 64u32;

/// 计算当前请求是否允许按原方法重放（认证恢复与 301/302 共用）。
///
/// 只有可重放、非流式、请求体已完整发出且已捕获、未开始请求后缀时才允许。
fn replay_request_permitted_<B>(
    template: &RequestTemplate_<B>,
    body_sent: bool,
    body_captured: bool,
    suffix_started: bool,
) -> bool
where
    B: AllocatorClone,
{
    let streaming = is_streaming_method_(template.method_);
    let replayable = template.replayability_ == RequestReplayability::Replayable;
    replayable && !streaming && !suffix_started && body_sent && body_captured
}

/// 计算客户端是否允许按认证挑战恢复重试。
///
/// 在重放硬门控之外，还要求尚未用过认证恢复；这是策略无法绕过的硬门控。
fn auth_recovery_permitted_<B>(
    template: &RequestTemplate_<B>,
    body_sent: bool,
    body_captured: bool,
    suffix_started: bool,
    auth_recovery_used: bool,
) -> bool
where
    B: AllocatorClone,
{
    replay_request_permitted_(template, body_sent, body_captured, suffix_started)
        && !auth_recovery_used
}

/// 校验并规范化 `Location` 文本为同连接路径。
///
/// 空串、不以 `/` 开头、以 `//` 开头（authority 形态）或包含 NUL/CR/LF 的值都视为非法
/// 并返回 `None`；不解析 scheme/authority/绝对 URI。
fn redirect_target_path_<B>(raw: &str, alloc: B) -> Option<AllocString<B>>
where
    B: AllocatorClone,
{
    if raw.is_empty() || !raw.starts_with('/') || raw.starts_with("//") {
        return Option::None;
    }
    if raw.bytes().any(|byte| byte == 0u8 || byte == b'\r' || byte == b'\n') {
        return Option::None;
    }
    Option::Some(normalize_path(raw, alloc))
}

/// 目标（方法 + 规范化路径）是否已在当前逻辑操作的访问序列中出现过。
///
/// 访问序列包含当前模板请求与已跟随的重定向目标；命中即视为循环，引擎退化为返回当前
/// 3xx 响应而不是继续跟随。
fn redirect_would_loop_<B>(
    template: &RequestTemplate_<B>,
    history: &[RedirectHop_<B>],
    method: AccessMethod,
    location: &str,
) -> bool
where
    B: AllocatorClone,
{
    if template.method_ == method && template.location_.as_str() == location {
        return true;
    }
    history
        .iter()
        .any(|hop| hop.method_ == method && hop.location_.as_str() == location)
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

/// 运行请求初始化器与中间件前置阶段（都只执行一次）。
fn run_pre_phase_<P, B>(
    plugins: &P,
    template: &mut RequestTemplate_<B>,
    extensions: &mut MptpRequestExtensions<B>,
    host: Option<&str>,
    entered: &mut usize,
) -> Result<MptpMiddlewareAction, MptpClientError<B>>
where
    P: TrMptpPluginsManager,
    B: AllocatorClone,
{
    {
        let initialiser = plugins.request_initialiser();
        let mut context = template.request_context_(host, extensions, entered);
        TrMptpRequestInitialiser::init_request(&initialiser, &mut context)?;
    }
    let middleware = plugins.middleware();
    let mut context = template.request_context_(host, extensions, entered);
    middleware.dispatch_request(&mut context)
}

/// 在逻辑操作以错误结束且尚未构造会话时调度中间件错误钩子。
fn notify_error_<P, B>(
    plugins: &P,
    extensions: &MptpRequestExtensions<B>,
    entered: usize,
    attempts_made: u32,
    redirect_hops: u32,
    error: &MptpClientError<B>,
) where
    P: TrMptpPluginsManager,
    B: AllocatorClone,
{
    if matches!(error, MptpClientError::Cancelled) {
        return;
    }
    let middleware = plugins.middleware();
    let mut context = MptpErrorContext::new_(
        error,
        extensions,
        attempts_made,
        redirect_hops,
        entered,
    );
    // 预留的通用错误策略调用点：当前唯一动作是返回当前错误。
    let _action = plugins.error_policy().on_error(&context);
    if entered == 0usize {
        return;
    }
    let _ = middleware.dispatch_error(&mut context);
}

/// 调度中间件错误后置钩子并返回原错误。
///
/// 独立于会话方法以便在回复体/后缀读端借用会话底层会话时仍能借用其余字段。
fn finish_error_for_<P, B>(
    plugins: &P,
    extensions: &MptpRequestExtensions<B>,
    attempts_made: u32,
    redirect_hops: u32,
    entered: usize,
    post_done: &mut bool,
    error: MptpClientError<B>,
) -> MptpClientError<B>
where
    P: TrMptpPluginsManager,
    B: AllocatorClone,
{
    if *post_done {
        return error;
    }
    *post_done = true;
    if matches!(error, MptpClientError::Cancelled) {
        return error;
    }
    let middleware = plugins.middleware();
    let mut context = MptpErrorContext::new_(
        &error,
        extensions,
        attempts_made,
        redirect_hops,
        entered,
    );
    // 预留的通用错误策略调用点：当前唯一动作是返回当前错误。
    let _action = plugins.error_policy().on_error(&context);
    let _ = middleware.dispatch_error(&mut context);
    error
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

/// 回复前缀到达后的观察：cookie apply → credential observe → 3xx/认证策略。
///
/// 3xx 优先走重定向策略（Location 校验、规范化、策略动作与硬门控都在这里判定）；
/// 其它状态在凭据插件观察到挑战时交给认证挑战策略。策略决定后，请求重建、凭据获取、
/// 重放与重定向循环由调用它的引擎循环执行。
// 观察流水线需要同时携带插件、模板、目标、状态/头、计数/历史、epoch 与取消门控；
// 拆成参数结构会掩盖“这是一个完整观察”的语义，因此保留完整参数列表。
#[allow(clippy::too_many_arguments)]
#[allow(clippy::needless_lifetimes)]
async fn observe_response_async_<'f, P, B, K>(
    plugins: &'f P,
    template: &'f RequestTemplate_<B>,
    target: Option<&'f CookieRequestTarget<B>>,
    status: Status,
    response_headers: Option<&'f Headers<B>>,
    attempts_made: u32,
    redirect_hops: u32,
    redirect_history: &[RedirectHop_<B>],
    seen_epoch: u64,
    auth_permitted: bool,
    replay_permitted: bool,
    cancel: K,
) -> Result<AttemptDecision_<B>, MptpClientError<B>>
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

    if status == Status::MovedPermanently
        || status == Status::Found
        || status == Status::SeeOther
    {
        let raw_location = response_headers
            .and_then(|headers| headers.try_get_std_header(StdHeaderKey::Location))
            .and_then(HeaderVal::as_text)
            .unwrap_or("");
        let target_path = redirect_target_path_(raw_location, template.alloc_handle_());
        let mut previous_locations = Vec::new_in(template.alloc_handle_());
        for hop in redirect_history {
            previous_locations.push(hop.location_.as_str());
        }
        let action = {
            let policy = plugins.redirect_policy();
            let context = RedirectContext::new_(
                status,
                raw_location,
                target_path.as_ref().map(|path| path.as_str()),
                &previous_locations,
                attempts_made,
            );
            policy.on_redirect(&context)
        };
        match action {
            RedirectAction::Return | RedirectAction::Stop => {
                return Result::Ok(AttemptDecision_::Return);
            }
            RedirectAction::Error(message) => {
                return Result::Err(MptpClientError::Redirect(message));
            }
            RedirectAction::Follow => {
                let Option::Some(target_path) = target_path else {
                    return Result::Ok(AttemptDecision_::Return);
                };
                if redirect_hops >= K_REDIRECT_HARD_LIMIT_ {
                    return Result::Ok(AttemptDecision_::Return);
                }
                let (method_, drop_body_) = if status == Status::SeeOther {
                    (AccessMethod::View, true)
                } else {
                    (template.method_, false)
                };
                if !drop_body_ && !replay_permitted {
                    return Result::Ok(AttemptDecision_::Return);
                }
                if redirect_would_loop_(template, redirect_history, method_, target_path.as_str()) {
                    return Result::Ok(AttemptDecision_::Return);
                }
                return Result::Ok(AttemptDecision_::Redirect {
                    method_,
                    location_: target_path,
                    drop_body_,
                });
            }
        }
    }

    let Option::Some(challenge) = challenge.as_ref() else {
        return Result::Ok(AttemptDecision_::Return);
    };
    let action = {
        let policy = plugins.auth_challenge_policy();
        let context = AuthChallengeContext::new_(status, challenge, attempts_made, redirect_hops);
        policy.on_auth_challenge(&context)
    };
    if !auth_permitted || action != AuthChallengeAction::AcquireCredentialThenRetry {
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
    mut template: RequestTemplate_<B>,
    cancel: K,
) -> Result<PluggableRoundtrip<'f, C, P, B>, MptpClientError<B>>
where
    C: 'f + TrConfig<B>,
    B: 'f + TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: 'f + TrMptpPluginsManager,
    K: TrCancellationToken,
{
    if cancel.is_cancelled() {
        return Result::Err(MptpClientError::Cancelled);
    }
    let alloc = template.alloc_handle_();
    let mut extensions = MptpRequestExtensions::new_in(alloc);
    let mut entered = 0usize;
    let pre = {
        let cookies = client.plugins_.cookies();
        let meta = MptpRequestMeta::new(template.method_, template.location_.as_str());
        let host_spec = cookies.cookie_target_spec(&meta).ok().flatten();
        let host = host_spec.as_ref().and_then(|spec| spec.host());
        run_pre_phase_(
            &client.plugins_,
            &mut template,
            &mut extensions,
            host,
            &mut entered,
        )
    };
    let action = match pre {
        Result::Ok(action) => action,
        Result::Err(error) => {
            notify_error_(&client.plugins_, &extensions, entered, 0u32, 0u32, &error);
            return Result::Err(error);
        }
    };
    let alloc = template.alloc_handle_();
    if let MptpMiddlewareAction::ShortCircuit(status) = action {
        let redirect_history_ = Vec::new_in(alloc.clone());
        let capture_ = Vec::new_in(alloc);
        let seen_epoch = client.plugins_.credentials().epoch();
        return Result::Ok(PluggableRoundtrip {
            client_: client,
            inner_: Option::None,
            template_: template,
            target_: Option::None,
            body_declared_: false,
            body_sent_: true,
            body_captured_: true,
            capture_,
            capture_consumed_: 0usize,
            suffix_started_: false,
            attempts_made_: 0u32,
            auth_recovery_used_: false,
            seen_epoch_: seen_epoch,
            extensions_: extensions,
            middleware_entered_: entered,
            short_circuit_: Option::Some(ResponsePrefix::new(status)),
            short_circuited_: true,
            post_done_: false,
            redirect_hops_: 0u32,
            redirect_history_,
        });
    }

    let seen_epoch = client.plugins_.credentials().epoch();
    let prepared = match prepare_attempt_async_(&client.plugins_, &template, cancel.child_token())
        .await
    {
        Result::Ok(prepared) => prepared,
        Result::Err(error) => {
            notify_error_(&client.plugins_, &extensions, entered, 0u32, 0u32, &error);
            return Result::Err(error);
        }
    };
    if cancel.is_cancelled() {
        let error = MptpClientError::Cancelled;
        notify_error_(&client.plugins_, &extensions, entered, 0u32, 0u32, &error);
        return Result::Err(error);
    }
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
        Result::Err(error) => {
            let mapped = map_low_error_(error, &cancel);
            notify_error_(&client.plugins_, &extensions, entered, 0u32, 0u32, &mapped);
            return Result::Err(mapped);
        }
    };
    let body_declared_ = body_declared_(&template);
    let capture_ = Vec::new_in(template.alloc_handle_());
    let redirect_history_ = Vec::new_in(template.alloc_handle_());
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
        extensions_: extensions,
        middleware_entered_: entered,
        short_circuit_: Option::None,
        short_circuited_: false,
        post_done_: false,
        redirect_hops_: 0u32,
        redirect_history_,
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
    if cancel.is_cancelled() {
        let error = MptpClientError::Cancelled;
        return Result::Err(session.finish_error_(error));
    }
    if session.short_circuit_.is_some() {
        return Result::Ok(session.state());
    }
    if session.short_circuited_ {
        let error = MptpClientError::ShortCircuit;
        return Result::Err(session.finish_error_(error));
    }
    if session.inner_.is_none() {
        let error = MptpClientError::Cancelled;
        return Result::Err(session.finish_error_(error));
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
        Result::Err(error) => {
            let mapped = map_low_error_(error, &cancel);
            return Result::Err(session.finish_error_(mapped));
        }
    };
    if cancel.is_cancelled() {
        let error = MptpClientError::Cancelled;
        return Result::Err(session.finish_error_(error));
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
    if cancel.is_cancelled() {
        let error = MptpClientError::Cancelled;
        return Result::Err(session.finish_error_(error));
    }
    if session.short_circuit_.is_some() {
        return Result::Ok(session.state());
    }
    if session.short_circuited_ {
        let error = MptpClientError::ShortCircuit;
        return Result::Err(session.finish_error_(error));
    }
    // 后缀一旦开始发送，即使第一次写入就被取消，也永久禁止认证重试与重放。
    session.suffix_started_ = true;
    let result = {
        let inner = session.inner_.as_mut().ok_or(MptpClientError::Cancelled)?;
        inner
            .send_req_suffix_async(suffix)
            .may_cancel_with(cancel.child_token())
            .await
    };
    match result {
        Result::Ok(state) => Result::Ok(state),
        Result::Err(error) => {
            let mapped = map_low_error_(error, &cancel);
            Result::Err(session.finish_error_(mapped))
        }
    }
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
        let error = MptpClientError::Cancelled;
        return Result::Err(session.finish_error_(error));
    }
    if session.short_circuit_.is_some() {
        return Result::Ok(session.state());
    }
    if session.short_circuited_ {
        let error = MptpClientError::ShortCircuit;
        return Result::Err(session.finish_error_(error));
    }
    let inner = session.inner_.as_mut().ok_or(MptpClientError::Cancelled)?;
    let result = inner
        .close_req_async()
        .may_cancel_with(cancel.child_token())
        .await;
    match result {
        Result::Ok(state) => Result::Ok(state),
        Result::Err(error) => {
            let mapped = map_low_error_(error, &cancel);
            Result::Err(session.finish_error_(mapped))
        }
    }
}

/// 标准会话读取回复前缀并运行回复观察、认证恢复与 3xx 跟随。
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
    if cancel.is_cancelled() {
        let error = MptpClientError::Cancelled;
        return Result::Err(session.finish_error_(error));
    }
    if let Option::Some(response) = session.short_circuit_.take() {
        return session.finish_response_(response);
    }
    loop {
        if cancel.is_cancelled() {
            let error = MptpClientError::Cancelled;
            return Result::Err(session.finish_error_(error));
        }
        let response = {
            let inner = match session.inner_.as_mut() {
                Option::Some(inner_) => inner_,
                Option::None => {
                    let error = MptpClientError::Cancelled;
                    return Result::Err(session.finish_error_(error));
                }
            };
            // 标准 `TrRoundtripSession` 没有单独的关闭请求写端入口；在等待回复前缀前，
            // 请求体与可选 suffix 都已经发送完毕，此时半关闭写端，避免服务端收尾时一直
            // 等待对端 EOF，也保证旧会话在获取凭据期间不会再阻塞服务端接收新会话。
            if matches!(
                inner.state(),
                RoundtripState::WaitingResp | RoundtripState::SendingSuffix
            ) && let Result::Err(error) = inner
                .close_req_async()
                .may_cancel_with(cancel.child_token())
                .await
            {
                let mapped = map_low_error_(error, &cancel);
                return Result::Err(session.finish_error_(mapped));
            }
            inner
                .recv_resp_prefix_async()
                .may_cancel_with(cancel.child_token())
                .await
        };
        let response = match response {
            Result::Ok(response) => response,
            Result::Err(error) => {
                let mapped = map_low_error_(error, &cancel);
                return Result::Err(session.finish_error_(mapped));
            }
        };
        if cancel.is_cancelled() {
            let error = MptpClientError::Cancelled;
            return Result::Err(session.finish_error_(error));
        }

        let replay_permitted = replay_request_permitted_(
            &session.template_,
            session.body_sent_,
            session.body_captured_,
            session.suffix_started_,
        );
        let auth_permitted = auth_recovery_permitted_(
            &session.template_,
            session.body_sent_,
            session.body_captured_,
            session.suffix_started_,
            session.auth_recovery_used_,
        );
        let client = session.client_;
        let decision = observe_response_async_(
            &client.plugins_,
            &session.template_,
            session.target_.as_ref(),
            response.status(),
            response.headers(),
            session.attempts_made_,
            session.redirect_hops_,
            &session.redirect_history_,
            session.seen_epoch_,
            auth_permitted,
            replay_permitted,
            cancel.child_token(),
        )
        .await;
        let decision = match decision {
            Result::Ok(decision) => decision,
            Result::Err(error) => return Result::Err(session.finish_error_(error)),
        };
        let redirect_plan_ = match decision {
            AttemptDecision_::Return => return session.finish_response_(response),
            AttemptDecision_::Retry => {
                session.auth_recovery_used_ = true;
                Option::None
            }
            AttemptDecision_::Redirect {
                method_,
                location_,
                drop_body_,
            } => Option::Some((method_, location_, drop_body_)),
        };
        if cancel.is_cancelled() {
            let error = MptpClientError::Cancelled;
            return Result::Err(session.finish_error_(error));
        }

        // 释放旧会话（不等待/不排空其回复体），再按动作更新请求模板并建立新尝试。
        drop(response);
        session.inner_ = Option::None;
        if let Option::Some((method_, location_, drop_body_)) = redirect_plan_ {
            if drop_body_ {
                session.template_.method_ = method_;
                session.template_.replayability_ = RequestReplayability::Replayable;
                if let Option::Some(headers) = session.template_.headers_.as_mut() {
                    let _ = headers.remove(StdHeaderKey::Body_Size);
                    let _ = headers.remove(StdHeaderKey::Body_Transfer);
                }
                session.body_declared_ = false;
                session.body_sent_ = true;
                session.body_captured_ = true;
                session.capture_.clear();
                session.capture_consumed_ = 0usize;
                session.suffix_started_ = false;
            }
            let redirect_hop_ = RedirectHop_ {
                method_,
                location_: location_.clone(),
            };
            session.template_.location_ = location_;
            session.redirect_history_.push(redirect_hop_);
            session.redirect_hops_ = session.redirect_hops_.saturating_add(1u32);
        }
        if cancel.is_cancelled() {
            let error = MptpClientError::Cancelled;
            return Result::Err(session.finish_error_(error));
        }

        session.seen_epoch_ = client.plugins_.credentials().epoch();
        let prepared = match prepare_attempt_async_(
            &client.plugins_,
            &session.template_,
            cancel.child_token(),
        )
        .await
        {
            Result::Ok(prepared) => prepared,
            Result::Err(error) => return Result::Err(session.finish_error_(error)),
        };
        if cancel.is_cancelled() {
            let error = MptpClientError::Cancelled;
            return Result::Err(session.finish_error_(error));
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
            Result::Err(error) => {
                let mapped = map_low_error_(error, &cancel);
                return Result::Err(session.finish_error_(mapped));
            }
        };
        session.inner_ = Option::Some(inner_);
        session.target_ = prepared.target_;
        session.attempts_made_ = session.attempts_made_.saturating_add(1u32);
        if session.body_declared_ {
            let captured: &[u8] = &session.capture_[..session.capture_consumed_];
            let mut replay = SliceBuffRead::new(captured);
            let sent = {
                let inner = match session.inner_.as_mut() {
                    Option::Some(inner_) => inner_,
                    Option::None => {
                        let error = MptpClientError::Cancelled;
                        return Result::Err(session.finish_error_(error));
                    }
                };
                inner
                    .send_req_body_async(&mut replay)
                    .may_cancel_with(cancel.child_token())
                    .await
            };
            if let Result::Err(error) = sent {
                let mapped = map_low_error_(error, &cancel);
                return Result::Err(session.finish_error_(mapped));
            }
            if cancel.is_cancelled() {
                let error = MptpClientError::Cancelled;
                return Result::Err(session.finish_error_(error));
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
    if session.short_circuited_ {
        let error = MptpClientError::ShortCircuit;
        return Result::Err(session.finish_error_(error));
    }
    let Some(inner) = session.inner_.as_mut() else {
        let error = MptpClientError::Cancelled;
        return Result::Err(session.finish_error_(error));
    };
    match inner
        .recv_resp_body_async()
        .may_cancel_with(cancel.child_token())
        .await
    {
        Result::Ok(body) => Result::Ok(body),
        Result::Err(error) => {
            let mapped = map_low_error_(error, &cancel);
            let client = session.client_;
            Result::Err(finish_error_for_(
                &client.plugins_,
                &session.extensions_,
                session.attempts_made_,
                session.redirect_hops_,
                session.middleware_entered_,
                &mut session.post_done_,
                mapped,
            ))
        }
    }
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
    if session.short_circuited_ {
        let error = MptpClientError::ShortCircuit;
        return Result::Err(session.finish_error_(error));
    }
    let Some(inner) = session.inner_.as_mut() else {
        let error = MptpClientError::Cancelled;
        return Result::Err(session.finish_error_(error));
    };
    match inner
        .recv_resp_suffix_async()
        .may_cancel_with(cancel.child_token())
        .await
    {
        Result::Ok(suffix) => Result::Ok(suffix),
        Result::Err(error) => {
            let mapped = map_low_error_(error, &cancel);
            let client = session.client_;
            Result::Err(finish_error_for_(
                &client.plugins_,
                &session.extensions_,
                session.attempts_made_,
                session.redirect_hops_,
                session.middleware_entered_,
                &mut session.post_done_,
                mapped,
            ))
        }
    }
}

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
            AuthChallengeAction, AuthChallengeContext, AuthChallengePolicy, HeaderRule,
            MptpCookieTargetSpec, MptpPluginError, MptpPlugins, MptpTokenCredentialsPlugin,
            RedirectPolicy, TrMptpAuthChallengePolicy, TrMptpCookiesPlugin,
            TrMptpCredentialProvider, TrMptpCredentialsPlugin,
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

    /// 测试策略：记录挑战观察并委托给内置 Missing/Invalid 恢复策略。
    struct TestPolicy_ {
        events_: Events_,
    }

    impl TrMptpAuthChallengePolicy for TestPolicy_ {
        fn on_auth_challenge<C>(
            &self,
            context: &AuthChallengeContext<'_, C>,
        ) -> AuthChallengeAction
        where
            C: TrAuthChallenge + ?Sized,
        {
            record_(&self.events_, "auth_policy");
            AuthChallengePolicy::retry_on_missing_or_invalid().on_auth_challenge(context)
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

    fn plugins_<C, Cr, A>(
        cookies: C,
        credentials: Cr,
        auth_policy: A,
    ) -> MptpPlugins<C, Cr, A>
    where
        C: TrMptpCookiesPlugin,
        Cr: TrMptpCredentialsPlugin,
        A: TrMptpAuthChallengePolicy,
    {
        MptpPlugins::empty()
            .with_cookies(cookies)
            .with_credentials(credentials)
            .with_auth_challenge_policy(auth_policy)
    }

    fn template_<R>(prefix: R) -> RequestTemplate_<alloc::alloc::Global>
    where
        R: TrRequestPrefix,
    {
        RequestTemplate_::snapshot_(prefix, alloc::alloc::Global)
    }

    /// 测试用观察助手：以固定尝试/重定向计数调用引擎的回复观察流程。
    /// Test helper that drives the engine response observation with fixed counters.
    ///
    /// - 手段：直接调用 `observe_response_async_`，传入 1 次尝试、0 次重定向。
    /// - 判断：返回值与引擎观察一致，供上面的观察测试复用。
    ///
    /// - Means: call `observe_response_async_` with one attempt and zero redirects.
    /// - Verdict: the result matches the engine observation and is reused by the tests
    ///   above.
    #[allow(clippy::too_many_arguments)]
    async fn observe_test_async_<'f, P, B, K>(
        plugins: &'f P,
        template: &'f RequestTemplate_<B>,
        target: Option<&'f CookieRequestTarget<B>>,
        status: Status,
        response_headers: Option<&'f Headers<B>>,
        seen_epoch: u64,
        retry_permitted: bool,
        cancel: K,
    ) -> Result<AttemptDecision_<B>, MptpClientError<B>>
    where
        P: TrMptpPluginsManager,
        B: AllocatorClone + Send + Sync,
        K: TrCancellationToken,
    {
        observe_response_async_(
            plugins,
            template,
            target,
            status,
            response_headers,
            1u32,
            0u32,
            &[],
            seen_epoch,
            retry_permitted,
            retry_permitted,
            cancel,
        )
        .await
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
        let plugins = plugins_(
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
        let protocol_only = plugins_(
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
        let auth_plugins = plugins_(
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
        let plugins = plugins_(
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
        let plugins = plugins_(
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
        let plugins = plugins_(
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
        let plugins = plugins_(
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

    /// 测试回复观察顺序为 cookie apply → credential observe → 认证策略 → acquire。
    /// Test that response observation runs cookie apply → credential observe → auth policy
    /// → acquire in order.
    ///
    /// - 手段：构造带 401 MissingToken 挑战的测试插件与策略，在回复前缀路径调用观察助手。
    /// - 判断：事件顺序正确，策略要求获取凭据时决策为重试。
    ///
    /// - Means: run the observe helper with test plugins producing a 401 MissingToken
    ///   challenge and a recording policy.
    /// - Verdict: event order is correct and the decision is acquire-then-retry when the
    ///   policy asks for it.
    #[tokio::test]
    async fn observe_applies_cookie_before_challenge_and_policy_() {
        let events = events_();
        let template = template_(prefix_());
        let cookies = cookies_(&events, Option::Some("api.example.com"));
        let mut credentials = credentials_(&events, false, false, false);
        credentials.observed_error_ = Option::Some(AuthChallengeError::MissingToken);
        let plugins = plugins_(cookies, credentials, policy_(&events));
        let target = CookieRequestTarget::from_parts(
            Option::Some("api.example.com"),
            "/api/me",
            true,
            alloc::alloc::Global,
        )
        .expect("目标应合法");
        let response_headers = Headers::new_in(alloc::alloc::Global);
        let action = observe_test_async_(
            &plugins,
            &template,
            Option::Some(&target),
            Status::Unauthorized,
            Option::Some(&response_headers),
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
                "auth_policy",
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
            let plugins = plugins_(cookies, credentials, policy_(&events));
            let target = CookieRequestTarget::from_parts(
                Option::Some("api.example.com"),
                "/api/me",
                true,
                alloc::alloc::Global,
            )
            .expect("目标应合法");
            let response_headers = Headers::new_in(alloc::alloc::Global);
            let action = observe_test_async_(
                &plugins,
                &template,
                Option::Some(&target),
                status,
                Option::Some(&response_headers),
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
        let plugins = plugins_(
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
        let action = observe_test_async_(
            &plugins,
            &template,
            Option::Some(&target),
            Status::Unauthorized,
            Option::None,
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
        let plugins = plugins_(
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
        let error = observe_test_async_(
            &plugins,
            &template,
            Option::Some(&target),
            Status::Ok,
            Option::Some(&response_headers),
            0u64,
            true,
            NonCancellableToken::new(),
        )
        .await
        .expect_err("apply 失败应报错");
        assert!(matches!(error, MptpClientError::CookiePlugin(_)));
        assert_eq!(events.borrow().as_slice(), &["cookie_apply"]);
    }

    /// 测试认证恢复硬门控对可重放、流式、请求体、suffix 与恢复次数的限制。
    /// Test the auth-recovery hard gate for replayability, streaming, request body,
    /// suffix, and recovery count.
    ///
    /// - 手段：构造可重放/不可重放/流式模板，并对各状态组合调用门控计算。
    /// - 判断：只有可重放非流式、请求体完整发送且捕获、未发 suffix、尚未用恢复时才允许
    ///   重试；其它组合拒绝恢复。
    ///
    /// - Means: build replayable, non-replayable, and streaming templates and evaluate the
    ///   gate across state combinations.
    /// - Verdict: retry is allowed only for replayable non-streaming requests with a fully
    ///   sent and captured body, no suffix, and unused recovery; other combinations reject
    ///   recovery.
    #[test]
    fn retry_gate_enforces_replay_and_budget_limits_() {
        let view = template_(prefix_());
        assert!(auth_recovery_permitted_(&view, true, true, false, false));

        let cases = [
            (true, true, true, false, "已开始发送 suffix"),
            (true, true, false, true, "认证恢复已使用"),
            (false, true, false, false, "请求体尚未完整发出"),
            (true, false, false, false, "请求体尚未完整捕获"),
        ];
        for (sent, captured, suffix, used, label) in cases {
            assert!(
                !auth_recovery_permitted_(&view, sent, captured, suffix, used),
                "{label}"
            );
        }

        let call = template_(RequestPrefix::new_in(
            AccessMethod::Call,
            "/rpc",
            alloc::alloc::Global,
        ));
        assert!(!auth_recovery_permitted_(&call, true, true, false, false));

        let pull = method_template_(AccessMethod::Pull, RequestReplayability::Replayable);
        assert!(!auth_recovery_permitted_(&pull, true, true, false, false));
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

    /// 测试内置恢复策略只对 401 Missing/Invalid 要求获取凭据，其它状态或挑战不恢复。
    /// Test that the built-in recovery policy requests acquisition only for 401
    /// Missing/Invalid and does not recover other statuses or challenges.
    ///
    /// - 手段：使用内置 `AuthChallengePolicy::retry_on_missing_or_invalid()` 与固定挑战，
    ///   遍历 403、权限不足、未知挑战与 5xx 组合。
    /// - 判断：全部返回 Return，且 acquire 钩子从未被调用。
    ///
    /// - Means: use the built-in `AuthChallengePolicy::retry_on_missing_or_invalid()` with
    ///   fixed challenges across 403, insufficient scope, unknown challenge, and 5xx.
    /// - Verdict: every combination returns Return and the acquire hook is never called.
    #[tokio::test]
    async fn observe_builtin_policy_does_not_recover_non_recoverable_challenges_() {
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
            let plugins = plugins_(
                cookies_(&events, Option::Some("api.example.com")),
                credentials,
                AuthChallengePolicy::retry_on_missing_or_invalid(),
            );
            let target = CookieRequestTarget::from_parts(
                Option::Some("api.example.com"),
                "/api/me",
                true,
                alloc::alloc::Global,
            )
            .expect("目标应合法");
            let response_headers = Headers::new_in(alloc::alloc::Global);
            let decision = observe_test_async_(
                &plugins,
                &template,
                Option::Some(&target),
                status,
                Option::Some(&response_headers),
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
                "内置策略不应为非可恢复挑战调用 acquire"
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
        let plugins = plugins_(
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
        let decision = observe_test_async_(
            &plugins,
            &template,
            Option::Some(&target),
            Status::Unauthorized,
            Option::Some(&response_headers),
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
        let plugins = plugins_(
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
        let source = CancellationSource::new();
        let observe_fut = observe_test_async_(
            &plugins,
            &template,
            Option::Some(&target),
            Status::Unauthorized,
            Option::Some(&response_headers),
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
        let plugins = plugins_(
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

        let first = observe_test_async_(
            &plugins,
            &template,
            Option::None,
            Status::Unauthorized,
            Option::Some(&headers),
            0u64,
            true,
            NonCancellableToken::new(),
        );
        let second = observe_test_async_(
            &plugins,
            &template,
            Option::None,
            Status::Unauthorized,
            Option::Some(&headers),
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
        let plugins = plugins_(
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
        let decision = observe_test_async_(
            &plugins,
            &template,
            Option::Some(&target),
            Status::Unauthorized,
            Option::Some(&response_headers),
            0u64,
            false,
            NonCancellableToken::new(),
        )
        .await
        .expect("观察应成功");
        assert_eq!(decision, AttemptDecision_::Return);
        assert!(!events.borrow().contains(&"credential_acquire"));
    }

    /// 测试引擎前置阶段按注册顺序运行请求初始化器与中间件，中间件可改头并写 Extensions。
    /// Test that the engine pre-phase runs request initialisers then middleware in
    /// registration order, and that middleware can change headers and write extensions.
    ///
    /// - 手段：装配 HeaderRule 初始化器与一个记录型中间件，调用引擎前置助手处理模板。
    /// - 判断：中间件事件出现一次，规则头与中间件头都进入模板头表，Extensions 可读。
    ///
    /// - Means: assemble a HeaderRule initialiser and a recording middleware, then run the
    ///   engine pre-phase helper on a template.
    /// - Verdict: the middleware event appears once, both headers enter the template map,
    ///   and the extension is readable.
    #[tokio::test]
    async fn pre_phase_runs_initialiser_and_middleware_() {
        struct RecordA_ {
            events_: Events_,
        }

        impl TrMptpClientMiddleware for RecordA_ {
            fn on_request<A>(
                &self,
                request: &mut MptpRequestContext<'_, A>,
            ) -> Result<MptpMiddlewareAction, MptpClientError<A>>
            where
                A: AllocatorClone,
            {
                record_(&self.events_, "mw");
                request.extensions_mut().insert(7u32);
                request.headers_mut().add_header(
                    HeaderKeyRef::Text("x-mw"),
                    HeaderValueRef::Text("from-mw"),
                );
                Result::Ok(MptpMiddlewareAction::Continue)
            }
        }

        let events = events_();
        let plugins = MptpPlugins::empty()
            .with_request_initialiser(
                HeaderRule::host("api.example.com")
                    .path_prefix("/api")
                    .header("x-rule", "from-rule"),
            )
            .with_middleware(RecordA_ {
                events_: events.clone(),
            });
        let mut template = template_(prefix_());
        let alloc = alloc::alloc::Global;
        let mut extensions = MptpRequestExtensions::new_in(alloc);
        let mut entered = 0usize;
        let action = run_pre_phase_(
            &plugins,
            &mut template,
            &mut extensions,
            Option::Some("api.example.com"),
            &mut entered,
        )
        .expect("前置阶段应成功");
        assert_eq!(action, MptpMiddlewareAction::Continue);
        assert_eq!(entered, 1usize);
        assert_eq!(events.borrow().as_slice(), &["mw"]);
        let headers = template.headers_.as_ref().expect("应保留头表");
        assert_eq!(
            headers
                .try_get_header(HeaderKeyRef::Text("x-rule"))
                .and_then(HeaderVal::as_text),
            Option::Some("from-rule")
        );
        assert_eq!(
            headers
                .try_get_header(HeaderKeyRef::Text("x-mw"))
                .and_then(HeaderVal::as_text),
            Option::Some("from-mw")
        );
        assert_eq!(extensions.get::<u32>(), Option::Some(&7u32));
    }

    /// 测试中间件前置失败时引擎为已进入条目逆序调度错误钩子。
    /// Test that when middleware request phase fails, the engine dispatches error hooks in
    /// reverse order for entries that entered.
    ///
    /// - 手段：组合两个记录型中间件，后者在前置返回错误，再调用引擎错误钩子助手。
    /// - 判断：事件为 a_pre、b_pre、b_error、a_error，且只向已进入条目派发。
    ///
    /// - Means: compose two recording middlewares where the second fails in the request
    ///   phase, then call the engine error-hook helper.
    /// - Verdict: events are a_pre, b_pre, b_error, a_error and only entered entries receive
    ///   hooks.
    #[test]
    fn middleware_error_runs_error_hooks_in_reverse_() {
        struct RecordA_ {
            events_: Events_,
        }
        impl TrMptpClientMiddleware for RecordA_ {
            fn on_request<A>(
                &self,
                _request: &mut MptpRequestContext<'_, A>,
            ) -> Result<MptpMiddlewareAction, MptpClientError<A>>
            where
                A: AllocatorClone,
            {
                record_(&self.events_, "a_pre");
                Result::Ok(MptpMiddlewareAction::Continue)
            }

            fn on_error<A>(
                &self,
                _error: &MptpErrorContext<'_, A>,
            ) -> Result<(), MptpClientError<A>>
            where
                A: AllocatorClone,
            {
                record_(&self.events_, "a_error");
                Result::Ok(())
            }
        }
        struct FailB_ {
            events_: Events_,
        }
        impl TrMptpClientMiddleware for FailB_ {
            fn on_request<A>(
                &self,
                _request: &mut MptpRequestContext<'_, A>,
            ) -> Result<MptpMiddlewareAction, MptpClientError<A>>
            where
                A: AllocatorClone,
            {
                record_(&self.events_, "b_pre");
                Result::Err(MptpClientError::Redirect("boom"))
            }

            fn on_error<A>(
                &self,
                _error: &MptpErrorContext<'_, A>,
            ) -> Result<(), MptpClientError<A>>
            where
                A: AllocatorClone,
            {
                record_(&self.events_, "b_error");
                Result::Ok(())
            }
        }

        let events = events_();
        let plugins = MptpPlugins::empty()
            .with_middleware(RecordA_ {
                events_: events.clone(),
            })
            .with_middleware(FailB_ {
                events_: events.clone(),
            });
        let mut template = template_(prefix_());
        let alloc = alloc::alloc::Global;
        let mut extensions = MptpRequestExtensions::new_in(alloc);
        let mut entered = 0usize;
        let error = run_pre_phase_(
            &plugins,
            &mut template,
            &mut extensions,
            Option::None,
            &mut entered,
        )
        .expect_err("前置应失败");
        assert!(matches!(error, MptpClientError::Redirect("boom")));
        assert_eq!(entered, 2usize);

        let mut post_done = false;
        let error = finish_error_for_(
            &plugins,
            &extensions,
            0u32,
            0u32,
            entered,
            &mut post_done,
            error,
        );
        assert!(post_done);
        assert!(matches!(error, MptpClientError::Redirect("boom")));
        assert_eq!(
            events.borrow().as_slice(),
            &["a_pre", "b_pre", "b_error", "a_error"]
        );
    }

    /// 测试取消错误不触发中间件错误钩子，且同一逻辑操作只派发一次。
    /// Test that cancellation errors do not trigger middleware error hooks and only one
    /// dispatch happens per logical operation.
    ///
    /// - 手段：对同一记录型中间件先传入取消错误，再传普通错误并检查 `post_done`。
    /// - 判断：取消时无事件且标记已完成；标记完成后普通错误也不再触发钩子。
    ///
    /// - Means: pass a cancellation error then a normal error to the same recording
    ///   middleware and inspect `post_done`.
    /// - Verdict: cancellation produces no event and sets the flag; after the flag is set a
    ///   normal error also triggers nothing.
    #[test]
    fn error_hooks_skip_cancelled_and_run_once_() {
        struct RecordError_ {
            events_: Events_,
        }
        impl TrMptpClientMiddleware for RecordError_ {
            fn on_request<A>(
                &self,
                _request: &mut MptpRequestContext<'_, A>,
            ) -> Result<MptpMiddlewareAction, MptpClientError<A>>
            where
                A: AllocatorClone,
            {
                Result::Ok(MptpMiddlewareAction::Continue)
            }

            fn on_error<A>(
                &self,
                _error: &MptpErrorContext<'_, A>,
            ) -> Result<(), MptpClientError<A>>
            where
                A: AllocatorClone,
            {
                record_(&self.events_, "error");
                Result::Ok(())
            }
        }
        let events = events_();
        let plugins = MptpPlugins::empty().with_middleware(RecordError_ {
            events_: events.clone(),
        });
        let extensions = MptpRequestExtensions::new_in(alloc::alloc::Global);
        let mut post_done = false;
        let mapped = finish_error_for_(
            &plugins,
            &extensions,
            0u32,
            0u32,
            1usize,
            &mut post_done,
            MptpClientError::Cancelled,
        );
        assert!(matches!(mapped, MptpClientError::Cancelled));
        assert!(post_done);
        assert!(events.borrow().is_empty());

        let mut post_done = false;
        let mapped = finish_error_for_(
            &plugins,
            &extensions,
            0u32,
            0u32,
            1usize,
            &mut post_done,
            MptpClientError::Redirect("first"),
        );
        assert!(matches!(mapped, MptpClientError::Redirect("first")));
        assert_eq!(events.borrow().as_slice(), &["error"]);
        let mapped = finish_error_for_(
            &plugins,
            &extensions,
            0u32,
            0u32,
            1usize,
            &mut post_done,
            MptpClientError::Redirect("second"),
        );
        assert!(matches!(mapped, MptpClientError::Redirect("second")));
        assert_eq!(events.borrow().as_slice(), &["error"]);
    }

    /// 用给定 Location 文本对观察函数执行一次 3xx 观察。
    #[allow(clippy::too_many_arguments)]
    async fn observe_redirect_async_<P>(
        plugins: &P,
        template: &RequestTemplate_<alloc::alloc::Global>,
        status: Status,
        location: &str,
        history: &[RedirectHop_<alloc::alloc::Global>],
        redirect_hops: u32,
        auth_permitted: bool,
        replay_permitted: bool,
    ) -> Result<AttemptDecision_<alloc::alloc::Global>, MptpClientError<alloc::alloc::Global>>
    where
        P: TrMptpPluginsManager,
    {
        let mut headers = Headers::new_in(alloc::alloc::Global);
        headers.add(
            StdHeaderKey::Location,
            HeaderVal::from_text(location, alloc::alloc::Global),
        );
        observe_response_async_(
            plugins,
            template,
            Option::None,
            status,
            Option::Some(&headers),
            1u32,
            redirect_hops,
            history,
            0u64,
            auth_permitted,
            replay_permitted,
            NonCancellableToken::new(),
        )
        .await
    }

    /// 测试 Location 校验只接受同连接路径并做 canonical path 规范化。
    /// Test that Location validation accepts only same-connection paths and normalizes
    /// them with the canonical path rule.
    ///
    /// - 手段：对合法路径、相对路径、authority 形态、绝对 URI 与含控制字符的文本调用校验助手。
    /// - 判断：合法路径按 `normalize_path` 规范化；其余返回 `None`。
    ///
    /// - Means: call the validation helper on valid paths, relative paths, authority-like
    ///   values, absolute URIs and control characters.
    /// - Verdict: valid paths are normalized by `normalize_path`; everything else is `None`.
    #[test]
    fn redirect_location_validation_and_normalization_() {
        let alloc = alloc::alloc::Global;
        assert_eq!(
            redirect_target_path_("/a/../b", alloc).expect("合法").as_str(),
            "/b"
        );
        assert_eq!(
            redirect_target_path_("/a//b/", alloc).expect("合法").as_str(),
            "/a/b/"
        );
        assert_eq!(redirect_target_path_("/", alloc).expect("合法").as_str(), "/");
        assert!(redirect_target_path_("", alloc).is_none());
        assert!(redirect_target_path_("relative", alloc).is_none());
        assert!(redirect_target_path_("//host/path", alloc).is_none());
        assert!(redirect_target_path_("http://host/x", alloc).is_none());
        assert!(redirect_target_path_("/bad\r\n", alloc).is_none());
    }

    /// 测试 301/302/303 的策略动作、可重放门控、循环与跳数保护。
    /// Test policy actions, replay gating, loop and hop protection for 301/302/303.
    ///
    /// - 手段：分别对默认策略、limited 策略、301/302/303、不可重放请求、循环目标与硬上限
    ///   调用 3xx 观察。
    /// - 判断：默认不跟随；302 保持方法；303 改无体 View（不要求原请求可重放）；不可重放
    ///   的 301/302 退化为返回；循环与超过硬上限也退化为返回；超过 limited 返回策略错误。
    ///
    /// - Means: call the 3xx observation for the default policy, limited policy,
    ///   301/302/303, non-replayable requests, a loop target and the hard limit.
    /// - Verdict: default does not follow; 302 keeps the method; 303 becomes a bodyless
    ///   View without requiring replayability; non-replayable 301/302 degrade to return;
    ///   loops and the hard limit also degrade; exceeding limited yields a policy error.
    #[tokio::test]
    async fn redirect_policy_actions_and_gates_in_observation_() {
        let events = events_();
        let credentials = || credentials_(&events, false, false, false);

        // 默认策略不跟随。
        let default_plugins = plugins_(
            cookies_(&events, Option::None),
            credentials(),
            AuthChallengePolicy::none(),
        );
        let view_template = template_(prefix_());
        let decision = observe_redirect_async_(
            &default_plugins,
            &view_template,
            Status::Found,
            "/next",
            &[],
            0u32,
            false,
            true,
        )
        .await
        .expect("观察应成功");
        assert_eq!(decision, AttemptDecision_::Return);

        // limited 策略跟随 302，保持原方法。
        let follow_plugins = plugins_(
            cookies_(&events, Option::None),
            credentials(),
            AuthChallengePolicy::none(),
        )
        .with_redirect_policy(RedirectPolicy::limited(2));
        let decision = observe_redirect_async_(
            &follow_plugins,
            &view_template,
            Status::Found,
            "/a/../next",
            &[],
            0u32,
            false,
            true,
        )
        .await
        .expect("观察应成功");
        match decision {
            AttemptDecision_::Redirect {
                method_,
                location_,
                drop_body_,
            } => {
                assert_eq!(method_, AccessMethod::View);
                assert_eq!(location_.as_str(), "/next");
                assert!(!drop_body_);
            }
            other => panic!("应返回 Redirect，实际 {other:?}"),
        }

        // 303 即使原请求不可重放也改为无体 View。
        let call_template = template_(RequestPrefix::new_in(
            AccessMethod::Call,
            "/submit",
            alloc::alloc::Global,
        ));
        let decision = observe_redirect_async_(
            &follow_plugins,
            &call_template,
            Status::SeeOther,
            "/result",
            &[],
            0u32,
            false,
            false,
        )
        .await
        .expect("观察应成功");
        match decision {
            AttemptDecision_::Redirect {
                method_,
                location_,
                drop_body_,
            } => {
                assert_eq!(method_, AccessMethod::View);
                assert_eq!(location_.as_str(), "/result");
                assert!(drop_body_);
            }
            other => panic!("应返回 Redirect，实际 {other:?}"),
        }

        // 不可重放的 301/302 退化为返回。
        let decision = observe_redirect_async_(
            &follow_plugins,
            &call_template,
            Status::MovedPermanently,
            "/result",
            &[],
            0u32,
            false,
            false,
        )
        .await
        .expect("观察应成功");
        assert_eq!(decision, AttemptDecision_::Return);

        // 非法 Location 不跟随。
        let decision = observe_redirect_async_(
            &follow_plugins,
            &view_template,
            Status::Found,
            "//other-host/path",
            &[],
            0u32,
            false,
            true,
        )
        .await
        .expect("观察应成功");
        assert_eq!(decision, AttemptDecision_::Return);

        // 循环目标（与当前模板相同）不跟随。
        let loop_template = template_(RequestPrefix::new_in(
            AccessMethod::View,
            "/loop",
            alloc::alloc::Global,
        ));
        let decision = observe_redirect_async_(
            &follow_plugins,
            &loop_template,
            Status::Found,
            "/loop",
            &[],
            0u32,
            false,
            true,
        )
        .await
        .expect("观察应成功");
        assert_eq!(decision, AttemptDecision_::Return);

        // 已跟随历史中出现过的目标也视为循环。
        let history = vec![RedirectHop_ {
            method_: AccessMethod::View,
            location_: AllocString::from_str_in("/loop", alloc::alloc::Global),
        }];
        let other_template = template_(RequestPrefix::new_in(
            AccessMethod::View,
            "/start",
            alloc::alloc::Global,
        ));
        let decision = observe_redirect_async_(
            &follow_plugins,
            &other_template,
            Status::Found,
            "/loop",
            &history,
            1u32,
            false,
            true,
        )
        .await
        .expect("观察应成功");
        assert_eq!(decision, AttemptDecision_::Return);

        // limited 策略达到上限时返回策略错误。
        let mut history = Vec::new();
        for index in 0..2usize {
            let mut location = AllocString::new_in(alloc::alloc::Global);
            location.push_str(if index == 0usize { "/a" } else { "/b" });
            history.push(RedirectHop_ {
                method_: AccessMethod::View,
                location_: location,
            });
        }
        let error = observe_redirect_async_(
            &follow_plugins,
            &other_template,
            Status::Found,
            "/c",
            &history,
            2u32,
            false,
            true,
        )
        .await
        .expect_err("超过 limited 应报错");
        assert!(matches!(error, MptpClientError::Redirect("too many redirects")));

        // 策略允许但超过引擎硬上限时退化为返回。
        let open_plugins = plugins_(
            cookies_(&events, Option::None),
            credentials(),
            AuthChallengePolicy::none(),
        )
        .with_redirect_policy(RedirectPolicy::limited(1000));
        let decision = observe_redirect_async_(
            &open_plugins,
            &other_template,
            Status::Found,
            "/c",
            &[],
            K_REDIRECT_HARD_LIMIT_,
            false,
            true,
        )
        .await
        .expect("观察应成功");
        assert_eq!(decision, AttemptDecision_::Return);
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
