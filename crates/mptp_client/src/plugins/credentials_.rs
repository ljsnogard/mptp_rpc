//! credential 插件的协议层契约。
//!
//! credential 与 cookie 是两个独立子系统：cookie 处理请求/响应头的存储与匹配，
//! credential 处理挑战观察与凭据获取。通过 cookie 携带 token 时，挂载仍由 cookie 插件
//! 负责；credential 插件只在需要时提供自己的头部凭据。
//!
//! # `credentials_`: credential plugin contract
//!
//! Credential and cookie are independent subsystems. A credential plugin observes
//! challenges and acquires credentials; when a token is carried by a cookie, the cookie
//! plugin still performs the wire attachment.

use alloc::alloc::Global;
use core::{
    alloc::AllocatorClone,
    fmt::Write as _,
    sync::atomic::{AtomicU64, Ordering},
};

use abs_cancel::{NonCancellableToken, TrCancellationToken, TrMayCancel};
use abs_mm::CoreAlloc;
use abs_mptp::{
    auth::TrAuthChallenge,
    spec::{Status, StdHeaderKey, TrHeaders, TrHeadersMut},
};
use abs_str::str_alloc::String;
use atomic_sync::rwlock::cooperative::{CoopRwLockError, CooperativeRwLockOwned};
use cantok_rs::CancellationSource;
use gen_mcf2::gen_may_cancel_future;
use mm_ptr::{Shared, Weak};
use mptp_wire::auth::{AuthChallenge, auth_challenge_from_header_value_in};

use crate::x_deps::{abs_cancel, abs_mm, abs_mptp, abs_str, gen_mcf2, mm_ptr, mptp_wire};
use super::{error_::MptpPluginError, request_meta_::MptpRequestMeta};

/// credential 登录提供者契约。
///
/// provider 只执行一次登录/刷新，不管理重试循环、预算或 cookie jar。它通过独立客户端
/// （通常共享 cookie jar、禁用 credential 恢复）完成登录；成功后由 credential 插件
/// 推进 epoch 并唤醒 singleflight 等待者。
///
/// The credential login-provider contract. A provider performs one login/refresh and does
/// not own retries, budgets, or the cookie jar. It uses an independent client (usually
/// sharing the cookie jar and disabling credential recovery) to log in; on success the
/// credential plugin advances the epoch and wakes singleflight waiters.
pub trait TrMptpCredentialProvider {
    /// provider 的错误类型。
    ///
    /// The provider error type.
    type Error: core::error::Error + 'static;

    /// 用给定认证挑战执行一次登录/刷新。
    ///
    /// Perform one login or refresh for the given authentication challenge.
    fn login_async<'f, C>(
        &'f self,
        challenge: &'f C,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), Self::Error>> + 'f
    where
        C: TrAuthChallenge + ?Sized;
}

/// credential 子系统契约。
///
/// `Challenge` 是插件拥有的关联类型，其分配策略由实现自己决定；客户端只借用它做策略
/// 分类和获取，不把它复制进客户端 allocator。
///
/// The credential subsystem contract. `Challenge` is an owned associated type whose
/// allocation strategy belongs to the implementation; the client only borrows it for
/// policy classification and acquisition.
///
/// # Examples
///
/// ```
/// use abs_mptp::spec::access_method::AccessMethod;
/// use abs_mptp::spec::Status;
/// use mptp_client::{
///     plugins::{MptpRequestMeta, NoCredentials, TrMptpCredentialsPlugin},
///     x_deps::{abs_mptp, mptp_wire},
/// };
/// use mptp_wire::Headers;
///
/// let credentials = NoCredentials;
/// let meta = MptpRequestMeta::new(AccessMethod::View, "/api");
/// let headers = Headers::new_in(std::alloc::Global);
/// assert!(credentials
///     .observe_response(&meta, Status::Ok, &headers)
///     .is_none());
/// ```
pub trait TrMptpCredentialsPlugin {
    /// 本插件产生的、拥有所有权的挑战视图。
    ///
    /// An owned challenge view produced by this plugin.
    type Challenge: TrAuthChallenge + 'static;

    /// 本插件的错误类型。
    ///
    /// The plugin's error type.
    type Error: core::error::Error + 'static;

    /// 当前凭据版本，用于 singleflight 的 epoch 判定。
    ///
    /// The current credential epoch for singleflight decisions.
    fn epoch(&self) -> u64;

    /// 请求前缀写出前附加本子系统自己的非 cookie 凭据。
    ///
    /// 已有显式 `Authorization` 等头时不覆盖；token 通过 cookie 携带时可以是无操作。
    ///
    /// Attach this subsystem's non-cookie credential before the request prefix is written.
    /// Existing explicit headers such as `Authorization` are not overwritten; when the
    /// token travels in a cookie this hook may be a no-op.
    fn prepare_request_async<'f, H>(
        &'f self,
        request: &'f MptpRequestMeta<'_>,
        headers: &'f mut H,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), Self::Error>> + 'f
    where
        H: TrHeadersMut + ?Sized;

    /// 观察回复状态与头，返回拥有的认证挑战或 `None`。
    ///
    /// 解码失败或没有挑战时返回 `None`，不产生重试。
    ///
    /// Observe response status/headers and return an owned authentication challenge or
    /// `None`. Decode failures or absent challenges yield `None` and do not trigger a retry.
    fn observe_response<H>(
        &self,
        request: &MptpRequestMeta<'_>,
        status: Status,
        headers: &H,
    ) -> Option<Self::Challenge>
    where
        H: TrHeaders + ?Sized;

    /// 根据挑战获取/刷新凭据。
    ///
    /// singleflight、并发合并与取消由实现负责；它不自行开始新的客户端尝试。
    ///
    /// Acquire or refresh credentials for a challenge. The implementation owns
    /// singleflight, coalescing and cancellation; it must not start client attempts by
    /// itself.
    fn acquire_async<'f>(
        &'f self,
        challenge: &'f Self::Challenge,
        seen_epoch: u64,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), Self::Error>> + 'f;
}

impl<Plugin> TrMptpCredentialsPlugin for &Plugin
where
    Plugin: TrMptpCredentialsPlugin + ?Sized,
{
    type Challenge = Plugin::Challenge;
    type Error = Plugin::Error;

    fn epoch(&self) -> u64 {
        (*self).epoch()
    }

    fn prepare_request_async<'f, H>(
        &'f self,
        request: &'f MptpRequestMeta<'_>,
        headers: &'f mut H,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), Self::Error>> + 'f
    where
        H: TrHeadersMut + ?Sized,
    {
        (*self).prepare_request_async(request, headers)
    }

    fn observe_response<H>(
        &self,
        request: &MptpRequestMeta<'_>,
        status: Status,
        headers: &H,
    ) -> Option<Self::Challenge>
    where
        H: TrHeaders + ?Sized,
    {
        (*self).observe_response(request, status, headers)
    }

    fn acquire_async<'f>(
        &'f self,
        challenge: &'f Self::Challenge,
        seen_epoch: u64,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), Self::Error>> + 'f {
        (*self).acquire_async(challenge, seen_epoch)
    }
}

/// 不处理任何凭据的默认插件。
///
/// 它不挂凭据头、不观察挑战、不获取凭据；安全客户端不会在无挑战时调用 acquire。
///
/// A no-op credential plugin. It attaches no credential header, observes no challenge,
/// and acquires no credential; a safe client does not call acquire without a challenge.
///
/// # Examples
///
/// ```
/// use mptp_client::plugins::{NoCredentials, TrMptpCredentialsPlugin};
///
/// assert_eq!(NoCredentials.epoch(), 0u64);
/// ```
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct NoCredentials;

impl TrMptpCredentialsPlugin for NoCredentials {
    type Challenge = mptp_wire::auth::AuthChallenge<alloc::alloc::Global>;
    type Error = core::convert::Infallible;

    fn epoch(&self) -> u64 {
        0u64
    }

    fn prepare_request_async<'f, H>(
        &'f self,
        _request: &'f MptpRequestMeta<'_>,
        _headers: &'f mut H,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), Self::Error>> + 'f
    where
        H: TrHeadersMut + ?Sized,
    {
        core::future::ready(Result::Ok(()))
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
        Option::None
    }

    fn acquire_async<'f>(
        &'f self,
        _challenge: &'f Self::Challenge,
        _seen_epoch: u64,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), Self::Error>> + 'f {
        core::future::ready(Result::Ok(()))
    }
}

/// token credential 插件持有的 provider 句柄。
enum ProviderHandle_<Provider> {
    /// 强引用。
    Shared(Shared<Provider, CoreAlloc>),

    /// 弱引用；升级失败时按未配置凭据处理。
    Weak(Weak<Provider, CoreAlloc>),
}

/// 一次认证域的 singleflight 状态。
struct AuthState_<A: AllocatorClone> {
    /// 当前进行中的登录轮次与通知源。
    in_flight_: Option<(u64, Shared<CancellationSource, CoreAlloc>)>,

    /// 最近完成轮次的结果，供同一轮的等待者复用。
    last_round_: Option<(u64, Result<(), MptpPluginError<A>>)>,

    /// 下一轮的序号。
    next_round_: u64,
}

enum StateDecision_<A: AllocatorClone> {
    /// 可以直接返回。
    Done(Result<(), MptpPluginError<A>>),

    /// 等待进行中的轮次。
    Wait(u64, Shared<CancellationSource, CoreAlloc>),

    /// 由本调用发起新一轮登录。
    BecomeLeader,
}

enum AcquireStep_<A: AllocatorClone> {
    /// 流程结束。
    Done(Result<(), MptpPluginError<A>>),

    /// 等待轮次通知后重试状态检查。
    Wait(Shared<CancellationSource, CoreAlloc>),

    /// 本调用是新一轮的 leader。
    Lead(u64, Shared<CancellationSource, CoreAlloc>),
}

/// leader future 被丢弃时取消当前轮次，唤醒等待者重新检查状态。
struct RoundGuard_ {
    /// 当前轮次的通知源。
    source_: Shared<CancellationSource, CoreAlloc>,
}

impl Drop for RoundGuard_ {
    fn drop(&mut self) {
        let _ = self.source_.cancel();
    }
}

fn decide_auth_state_<A: AllocatorClone>(
    state: &mut AuthState_<A>,
    current_epoch: u64,
    seen_epoch: u64,
    waited_round: Option<u64>,
) -> StateDecision_<A> {
    if current_epoch > seen_epoch {
        return StateDecision_::Done(Result::Ok(()));
    }
    if let Option::Some(round) = waited_round
        && let Option::Some((last_round, result)) = &state.last_round_
        && *last_round == round
    {
        return StateDecision_::Done(result.clone());
    }
    if let Option::Some((flight_round, source)) = state
        .in_flight_
        .as_ref()
        .map(|(round, source)| (*round, source.clone()))
    {
        let has_result = state
            .last_round_
            .as_ref()
            .is_some_and(|(last_round, _)| *last_round == flight_round);
        if source.is_cancelled() && !has_result {
            state.in_flight_ = Option::None;
        } else {
            return StateDecision_::Wait(flight_round, source);
        }
    }
    StateDecision_::BecomeLeader
}

async fn wait_for_source_<A, K>(
    source: Shared<CancellationSource, CoreAlloc>,
    cancel: &K,
) -> Result<(), MptpPluginError<A>>
where
    A: AllocatorClone,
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
            return core::task::Poll::Ready(Result::Err(MptpPluginError::Cancelled));
        }
        if core::future::Future::poll(leader_fut.as_mut(), cx).is_ready() {
            return core::task::Poll::Ready(Result::Ok(()));
        }
        core::task::Poll::Pending
    })
    .await
}

/// 默认 token credential 插件：解析认证挑战、保护 epoch 并串行化同一认证域的登录。
///
/// provider 由 `Shared` / `Weak` 持有，登录失败或取消不会推进 epoch。singleflight
/// 状态由插件实例持有；等待者被 leader 的完成/取消唤醒后重新检查 epoch 与轮次结果。
///
/// The default token credential plugin. It parses authentication challenges, guards the
/// epoch, and serializes logins for one authentication domain. The provider is held
/// through `Shared` / `Weak`; failed or cancelled logins do not advance the epoch. The
/// singleflight state belongs to the plugin instance, and waiters recheck the epoch and
/// round result after being woken by leader completion or cancellation.
///
/// # Examples
///
/// ```
/// use core::convert::Infallible;
///
/// use abs_cancel::TrMayCancel;
/// use mptp_client::{
///     plugins::{MptpTokenCredentialsPlugin, TrMptpCredentialProvider,
///     TrMptpCredentialsPlugin},
///     x_deps::{abs_cancel, abs_mptp},
/// };
///
/// struct Provider;
///
/// impl TrMptpCredentialProvider for Provider {
///     type Error = Infallible;
///
///     fn login_async<'f, C>(
///         &'f self,
///         _challenge: &'f C,
///     ) -> impl 'f + TrMayCancel<'f, MayCancelOutput = Result<(), Self::Error>>
///     where
///         C: abs_mptp::auth::TrAuthChallenge + ?Sized,
///     {
///         core::future::ready(Ok(()))
///     }
/// }
///
/// let plugin = MptpTokenCredentialsPlugin::new(Provider, std::alloc::Global);
/// assert_eq!(plugin.epoch(), 0u64);
/// ```
pub struct MptpTokenCredentialsPlugin<Provider, A = Global>
where
    Provider: TrMptpCredentialProvider,
    A: AllocatorClone + Send + Sync + 'static,
{
    /// provider 句柄。
    provider_: ProviderHandle_<Provider>,

    /// 挑战与错误文本的 allocator。
    alloc_: A,

    /// 当前凭据版本。
    epoch_: AtomicU64,

    /// singleflight 状态锁。
    state_: CooperativeRwLockOwned<AuthState_<A>>,
}

impl<Provider, A> MptpTokenCredentialsPlugin<Provider, A>
where
    Provider: TrMptpCredentialProvider,
    A: AllocatorClone + Send + Sync + 'static,
{
    /// 用拥有所有权的 provider 与插件 allocator 构造。
    ///
    /// Construct from an owned provider and plugin allocator.
    pub fn new(provider: Provider, alloc: A) -> Self {
        let provider_ = ProviderHandle_::Shared(Shared::new(provider, CoreAlloc));
        Self::from_parts(provider_, alloc)
    }

    /// 用共享 provider 句柄与插件 allocator 构造。
    ///
    /// Construct from a shared provider handle and plugin allocator.
    pub fn from_shared(provider: Shared<Provider, CoreAlloc>, alloc: A) -> Self {
        Self::from_parts(ProviderHandle_::Shared(provider), alloc)
    }

    /// 用弱 provider 句柄与插件 allocator 构造；失效时按未配置凭据处理。
    ///
    /// Construct from a weak provider handle and plugin allocator; an expired handle
    /// degrades to no credentials.
    pub fn from_weak(provider: Weak<Provider, CoreAlloc>, alloc: A) -> Self {
        Self::from_parts(ProviderHandle_::Weak(provider), alloc)
    }

    fn from_parts(provider_: ProviderHandle_<Provider>, alloc: A) -> Self {
        MptpTokenCredentialsPlugin {
            provider_,
            alloc_: alloc,
            epoch_: AtomicU64::new(0u64),
            state_: CooperativeRwLockOwned::new_owned(AuthState_ {
                in_flight_: Option::None,
                last_round_: Option::None,
                next_round_: 0u64,
            }),
        }
    }

    fn provider_(&self) -> Option<Shared<Provider, CoreAlloc>> {
        match &self.provider_ {
            ProviderHandle_::Shared(shared) => Option::Some(shared.clone()),
            ProviderHandle_::Weak(weak) => weak.try_upgrade().ok(),
        }
    }

    fn failed_(&self, error: impl core::fmt::Display) -> MptpPluginError<A> {
        let mut detail = String::new_in(self.alloc_.clone());
        let _ = write!(&mut detail, "{error}");
        MptpPluginError::Failed(detail)
    }
}

impl<Provider, A> TrMptpCredentialsPlugin for MptpTokenCredentialsPlugin<Provider, A>
where
    Provider: TrMptpCredentialProvider,
    A: AllocatorClone + Send + Sync + 'static,
{
    type Challenge = AuthChallenge<A>;
    type Error = MptpPluginError<A>;

    fn epoch(&self) -> u64 {
        self.epoch_.load(Ordering::Acquire)
    }

    fn prepare_request_async<'f, H>(
        &'f self,
        _request: &'f MptpRequestMeta<'_>,
        _headers: &'f mut H,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), Self::Error>> + 'f
    where
        H: TrHeadersMut + ?Sized,
    {
        core::future::ready(Result::Ok(()))
    }

    fn observe_response<H>(
        &self,
        _request: &MptpRequestMeta<'_>,
        _status: Status,
        headers: &H,
    ) -> Option<Self::Challenge>
    where
        H: TrHeaders + ?Sized,
    {
        self.provider_()?;
        let values = headers.try_get_std_headers(StdHeaderKey::Auth_Challenge)?;
        for value in values {
            if let Result::Ok(challenge) =
                auth_challenge_from_header_value_in(value, self.alloc_.clone())
            {
                return Option::Some(challenge);
            }
        }
        Option::None
    }

    fn acquire_async<'f>(
        &'f self,
        challenge: &'f Self::Challenge,
        seen_epoch: u64,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), Self::Error>> + 'f {
        AcquireTokenAsync::new(self, challenge, seen_epoch)
    }
}

#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(AcquireToken, pub(crate), new(pub(crate)))]
async fn acquire_token_async_<'f, Provider, A, K>(
    plugin: &'f MptpTokenCredentialsPlugin<Provider, A>,
    challenge: &'f AuthChallenge<A>,
    seen_epoch: u64,
    cancel: K,
) -> Result<(), MptpPluginError<A>>
where
    Provider: TrMptpCredentialProvider,
    A: AllocatorClone + Send + Sync + 'static,
    K: TrCancellationToken,
{
    let Some(provider) = plugin.provider_() else {
        return Result::Err(MptpPluginError::Unavailable);
    };
    let mut waited_round: Option<u64> = Option::None;
    loop {
        if cancel.is_cancelled() {
            return Result::Err(MptpPluginError::Cancelled);
        }
        let step = {
            let mut session = plugin.state_.acquire_session();
            let mut guard = session
                .write_async()
                .may_cancel_with(cancel.child_token())
                .await
                .map_err(|error| match error {
                    CoopRwLockError::Cancelled => MptpPluginError::Cancelled,
                    _ => plugin.failed_("凭据状态锁失败"),
                })?;
            let state = &mut *guard;
            match decide_auth_state_(
                state,
                plugin.epoch_.load(Ordering::Acquire),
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
                    AcquireStep_::Lead(round, source)
                }
            }
        };
        match step {
            AcquireStep_::Done(result) => return result,
            AcquireStep_::Wait(source) => {
                wait_for_source_(source, &cancel).await?;
            }
            AcquireStep_::Lead(round, source) => {
                let round_guard = RoundGuard_ {
                    source_: source.clone(),
                };
                let login_result = match provider
                    .login_async(challenge)
                    .may_cancel_with(cancel.child_token())
                    .await
                {
                    Result::Ok(()) => Result::Ok(()),
                    Result::Err(_) if cancel.is_cancelled() => {
                        Result::Err(MptpPluginError::Cancelled)
                    }
                    Result::Err(error) => Result::Err(plugin.failed_(error)),
                };
                let cleanup_source = {
                    let mut session = plugin.state_.acquire_session();
                    let mut guard = session
                        .write_async()
                        .may_cancel_with(NonCancellableToken::new())
                        .await
                        .map_err(|_| plugin.failed_("凭据状态清理锁失败"))?;
                    let state = &mut *guard;
                    if login_result.is_ok() {
                        let _ = plugin.epoch_.fetch_add(1u64, Ordering::AcqRel);
                    }
                    state.last_round_ = Option::Some((round, login_result.clone()));
                    state.in_flight_.take().map(|(_, source)| source)
                };
                if let Option::Some(source) = cleanup_source {
                    let _ = source.cancel();
                }
                drop(round_guard);
                return login_result;
            }
        }
    }
}

#[cfg(test)]
mod tests_ {
    use core::{
        convert::Infallible,
        sync::atomic::{AtomicBool, AtomicUsize},
        time::Duration,
    };

    use abs_cancel::{NonCancellableToken, TrMayCancel};
    use abs_mptp::{auth::AuthChallengeError, spec::access_method::AccessMethod};
    use cantok_rs::CancellationSource;
    use gen_mcf2::gen_may_cancel_future;
    use mptp_wire::{Headers, auth::auth_challenge_to_header_val};

    use super::*;

    struct CountingProvider_ {
        calls_: Shared<AtomicUsize, CoreAlloc>,
    }

    impl TrMptpCredentialProvider for CountingProvider_ {
        type Error = Infallible;

        fn login_async<'f, C>(
            &'f self,
            _challenge: &'f C,
        ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), Self::Error>> + 'f
        where
            C: TrAuthChallenge + ?Sized,
        {
            self.calls_.fetch_add(1usize, Ordering::SeqCst);
            core::future::ready(Result::Ok(()))
        }
    }

    struct GateProvider_ {
        calls_: Shared<AtomicUsize, CoreAlloc>,
        release_: Shared<AtomicBool, CoreAlloc>,
    }

    #[derive(Debug)]
    pub(crate) struct GateError_;

    impl core::fmt::Display for GateError_ {
        fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            formatter.write_str("gate login cancelled")
        }
    }

    impl core::error::Error for GateError_ {}

    #[allow(clippy::needless_lifetimes)]
    #[gen_may_cancel_future(GateLogin, pub(crate), new(pub(crate)))]
    async fn gate_login_async_<'f, K>(
        provider: &'f GateProvider_,
        cancel: K,
    ) -> Result<(), GateError_>
    where
        K: TrCancellationToken,
    {
        provider.calls_.fetch_add(1usize, Ordering::SeqCst);
        while !provider.release_.load(Ordering::Acquire) {
            if cancel.is_cancelled() {
                return Result::Err(GateError_);
            }
            tokio::task::yield_now().await;
        }
        Result::Ok(())
    }

    impl TrMptpCredentialProvider for GateProvider_ {
        type Error = GateError_;

        fn login_async<'f, C>(
            &'f self,
            _challenge: &'f C,
        ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), Self::Error>> + 'f
        where
            C: TrAuthChallenge + ?Sized,
        {
            GateLoginAsync::new(self)
        }
    }

    /// 测试 token 插件解析 Auth_Challenge 后按 epoch 跳过重复登录。
    /// Test that the token plugin parses Auth_Challenge and skips duplicate logins by epoch.
    ///
    /// - 手段：构造带 `Auth_Challenge` 的回复头，观察挑战并以 `seen_epoch = 0` 获取两次。
    /// - 判断：首次触发一次 provider 登录并把 epoch 推进到 1；第二次直接成功且不再登录。
    ///
    /// - Means: observe a response with `Auth_Challenge`, then acquire twice with
    ///   `seen_epoch = 0`.
    /// - Verdict: the first call performs one provider login and advances epoch to 1; the
    ///   second succeeds directly without another login.
    #[tokio::test]
    async fn token_plugin_parses_challenge_and_respects_epoch_() {
        let calls = Shared::new(AtomicUsize::new(0usize), CoreAlloc);
        let provider = CountingProvider_ {
            calls_: calls.clone(),
        };
        let plugin = MptpTokenCredentialsPlugin::new(provider, Global);

        let challenge_wire = AuthChallenge::new(AuthChallengeError::MissingToken, Global);
        let value =
            auth_challenge_to_header_val(&challenge_wire, Global).expect("认证挑战应能编码");
        let mut headers = Headers::new_in(Global);
        headers.add(StdHeaderKey::Auth_Challenge, value);
        let meta = MptpRequestMeta::new(AccessMethod::View, "/api");
        let challenge = plugin
            .observe_response(&meta, Status::Unauthorized, &headers)
            .expect("应能观察认证挑战");
        assert_eq!(challenge.error(), AuthChallengeError::MissingToken);

        plugin
            .acquire_async(&challenge, 0u64)
            .may_cancel_with(NonCancellableToken::new())
            .await
            .expect("首次获取凭据应成功");
        assert_eq!(calls.load(Ordering::SeqCst), 1usize);
        assert_eq!(plugin.epoch(), 1u64);

        plugin
            .acquire_async(&challenge, 0u64)
            .may_cancel_with(NonCancellableToken::new())
            .await
            .expect("epoch 已推进时应直接成功");
        assert_eq!(calls.load(Ordering::SeqCst), 1usize);
    }

    /// 测试并发获取凭据时只有一个 leader 调用 provider。
    /// Test that concurrent credential acquisitions invoke the provider only once.
    ///
    /// - 手段：让两个 acquire future 并发运行，provider 等待 release 标志；第三个 future
    ///   在登录开始后释放。
    /// - 判断：两个 future 都成功，provider 只被调用一次，epoch 推进到 1。
    ///
    /// - Means: run two acquire futures concurrently while the provider waits for a
    ///   release flag; a third future releases it after login starts.
    /// - Verdict: both futures succeed, the provider is invoked once, and epoch advances to
    ///   1.
    #[tokio::test]
    async fn token_plugin_singleflights_concurrent_logins_() {
        let calls = Shared::new(AtomicUsize::new(0usize), CoreAlloc);
        let release = Shared::new(AtomicBool::new(false), CoreAlloc);
        let provider = GateProvider_ {
            calls_: calls.clone(),
            release_: release.clone(),
        };
        let plugin = MptpTokenCredentialsPlugin::new(provider, Global);
        let challenge = AuthChallenge::new(AuthChallengeError::MissingToken, Global);

        let first = plugin
            .acquire_async(&challenge, 0u64)
            .may_cancel_with(NonCancellableToken::new());
        let second = plugin
            .acquire_async(&challenge, 0u64)
            .may_cancel_with(NonCancellableToken::new());
        let release_future = async {
            while calls.load(Ordering::SeqCst) == 0usize {
                tokio::task::yield_now().await;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
            release.store(true, Ordering::Release);
        };

        let (first_result, second_result, _) = tokio::join!(first, second, release_future);
        first_result.expect("第一个获取应成功");
        second_result.expect("第二个获取应成功");
        assert_eq!(calls.load(Ordering::SeqCst), 1usize);
        assert_eq!(plugin.epoch(), 1u64);
    }

    /// 测试弱 provider 失效后观察不到挑战且 acquire 返回不可用。
    /// Test that an expired weak provider yields no challenge and acquire reports
    /// unavailable.
    ///
    /// - 手段：创建弱 provider 句柄后丢弃强引用，再用插件观察回复头并尝试 acquire。
    /// - 判断：观察返回 `None`，acquire 返回 `Unavailable`。
    ///
    /// - Means: create a weak provider handle, drop the strong one, then observe headers
    ///   and attempt acquire.
    /// - Verdict: observation returns `None` and acquire returns `Unavailable`.
    #[tokio::test]
    async fn weak_provider_degrades_() {
        let calls = Shared::new(AtomicUsize::new(0usize), CoreAlloc);
        let provider = CountingProvider_ { calls_: calls };
        let shared = Shared::new(provider, CoreAlloc);
        let weak = Shared::downgrade(&shared);
        drop(shared);
        let plugin = MptpTokenCredentialsPlugin::from_weak(weak, Global);
        let headers = Headers::new_in(Global);
        let meta = MptpRequestMeta::new(AccessMethod::View, "/api");
        assert!(
            plugin
                .observe_response(&meta, Status::Unauthorized, &headers)
                .is_none()
        );

        let challenge = AuthChallenge::new(AuthChallengeError::MissingToken, Global);
        let result = plugin
            .acquire_async(&challenge, 0u64)
            .may_cancel_with(NonCancellableToken::new())
            .await;
        assert!(matches!(result, Err(MptpPluginError::Unavailable)));
    }

    /// 测试 leader 取消会结束当前轮次但不会推进 epoch，后续请求可重新登录。
    /// Test that leader cancellation ends the round without advancing the epoch and a
    /// later request can log in again.
    ///
    /// - 手段：让 gated provider 开始登录后用取消源取消 leader；随后释放 provider 并发起
    ///   新的 acquire。
    /// - 判断：第一次返回 `Cancelled` 且 epoch 不变；第二次成功，epoch 推进且 provider
    ///   被调用两次。
    ///
    /// - Means: cancel the leader after a gated provider starts logging in, then release
    ///   the provider and start a new acquire.
    /// - Verdict: the first call returns `Cancelled` with unchanged epoch; the second
    ///   succeeds, advances epoch, and invokes the provider twice in total.
    #[tokio::test]
    async fn leader_cancellation_ends_round_without_epoch_() {
        let calls = Shared::new(AtomicUsize::new(0usize), CoreAlloc);
        let release = Shared::new(AtomicBool::new(false), CoreAlloc);
        let provider = GateProvider_ {
            calls_: calls.clone(),
            release_: release.clone(),
        };
        let plugin = MptpTokenCredentialsPlugin::new(provider, Global);
        let challenge = AuthChallenge::new(AuthChallengeError::MissingToken, Global);
        let source = CancellationSource::new();
        let acquire = plugin
            .acquire_async(&challenge, 0u64)
            .may_cancel_with(source.child_token());
        let cancel_future = async {
            while calls.load(Ordering::SeqCst) == 0usize {
                tokio::task::yield_now().await;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
            source.cancel();
        };

        let (result, _) = tokio::join!(acquire, cancel_future);
        assert!(matches!(result, Err(MptpPluginError::Cancelled)));
        assert_eq!(plugin.epoch(), 0u64);

        release.store(true, Ordering::Release);
        plugin
            .acquire_async(&challenge, 0u64)
            .may_cancel_with(NonCancellableToken::new())
            .await
            .expect("取消后应可重新登录");
        assert_eq!(calls.load(Ordering::SeqCst), 2usize);
        assert_eq!(plugin.epoch(), 1u64);
    }
}
