//! credential 子系统：凭据版本、挑战观察与凭据获取。
//!
//! credential 与 cookie 是两个独立子系统：默认的 token 凭据可以通过 cookie jar 携带
//! （此时 cookie 插件负责请求头挂载），也可以完全不用 cookie（由
//! [`TrMptpCredentialsPlugin::prepare_request_async`] 自行携带证书、签名等）。
//!
//! # `credentials_`: credential plugin subsystem
//!
//! The credential subsystem is independent from cookies. A default token plugin may rely on
//! the cookie plugin for wire attachment, while other implementations can attach their own
//! credentials in [`TrMptpCredentialsPlugin::prepare_request_async`].

use core::alloc::AllocatorClone;

use abs_cancel::TrMayCancel;
use abs_mm::CoreAlloc;
use abs_mptp::spec::{Status, StdHeaderKey};
use gen_mcf2::gen_may_cancel_future;
use mm_ptr::{Shared, Weak};
use mptp_wire::{
    Headers,
    auth::{AuthChallenge, auth_challenge_from_header_val_in},
};

use crate::{
    error_::MptpPluginError,
    policy_::{CredentialError, CredentialRequest, TrCredentialManager},
};

/// 一次回复中 credential 子系统观察到的信息。
///
/// 当前只包含结构化认证挑战；将来其他凭据方式可以扩展该类型或使用自定义实现。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MptpCredentialObservation {
    /// 没有需要处理的凭据观察。
    None,

    /// 收到结构化认证挑战。
    Challenge(AuthChallenge<alloc::alloc::Global>),
}

impl MptpCredentialObservation {
    /// 取挑战引用。
    pub fn challenge(&self) -> Option<&AuthChallenge<alloc::alloc::Global>> {
        match self {
            MptpCredentialObservation::None => Option::None,
            MptpCredentialObservation::Challenge(challenge) => Option::Some(challenge),
        }
    }

    /// 取出挑战。
    pub fn into_challenge(self) -> Option<AuthChallenge<alloc::alloc::Global>> {
        match self {
            MptpCredentialObservation::None => Option::None,
            MptpCredentialObservation::Challenge(challenge) => Option::Some(challenge),
        }
    }
}

/// credential 插件子系统契约。
///
/// # Examples
///
/// ```
/// use mptp_client::credentials_::NoCredentials;
///
/// let plugin = NoCredentials;
/// assert_eq!(
///     mptp_client::credentials_::TrMptpCredentialsPlugin::epoch(&plugin),
///     0,
/// );
/// ```
pub trait TrMptpCredentialsPlugin {
    /// 当前凭据版本，用于并发刷新判定。
    fn epoch(&self) -> u64;

    /// 请求发出前附加本子系统自己的非 cookie 凭据。
    ///
    /// token 通过 cookie 携带时该实现可以是无操作，由 cookie 子系统负责挂载。
    fn prepare_request_async<'f, A>(
        &'f self,
        location: &'f str,
        headers: &'f mut Headers<A>,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), MptpPluginError>> + 'f
    where
        A: AllocatorClone + Send + Sync;

    /// 观察响应状态与头，返回需要处理的凭据信息。
    fn observe_response<A>(
        &self,
        location: &str,
        status: Status,
        headers: Option<&Headers<A>>,
    ) -> MptpCredentialObservation
    where
        A: AllocatorClone;

    /// 获取/刷新凭据；singleflight 与并发合并由实现负责。
    fn acquire_async<'f>(
        &'f self,
        request: &'f CredentialRequest,
        seen_epoch: u64,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), CredentialError>> + 'f;
}

impl<T> TrMptpCredentialsPlugin for &T
where
    T: TrMptpCredentialsPlugin + ?Sized,
{
    fn epoch(&self) -> u64 {
        (*self).epoch()
    }

    fn prepare_request_async<'f, A>(
        &'f self,
        location: &'f str,
        headers: &'f mut Headers<A>,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), MptpPluginError>> + 'f
    where
        A: AllocatorClone + Send + Sync,
    {
        (*self).prepare_request_async(location, headers)
    }

    fn observe_response<A>(
        &self,
        location: &str,
        status: Status,
        headers: Option<&Headers<A>>,
    ) -> MptpCredentialObservation
    where
        A: AllocatorClone,
    {
        (*self).observe_response(location, status, headers)
    }

    fn acquire_async<'f>(
        &'f self,
        request: &'f CredentialRequest,
        seen_epoch: u64,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), CredentialError>> + 'f {
        (*self).acquire_async(request, seen_epoch)
    }
}

/// 不处理任何凭据的默认插件。
///
/// 不附加请求头、不观察挑战、不触发登录；`acquire_async` 返回未配置错误，但客户端只在
/// 尝试策略要求获取凭据时才会调用它，因此默认情况下不会产生登录或重试。
///
/// # Examples
///
/// ```
/// use mptp_client::credentials_::NoCredentials;
///
/// fn assert_plugin<P: mptp_client::credentials_::TrMptpCredentialsPlugin>(_: &P) {}
///
/// assert_plugin(&NoCredentials);
/// ```
#[derive(Clone, Copy, Debug, Default)]
pub struct NoCredentials;

impl TrMptpCredentialsPlugin for NoCredentials {
    fn epoch(&self) -> u64 {
        0u64
    }

    fn prepare_request_async<'f, A>(
        &'f self,
        _location: &'f str,
        _headers: &'f mut Headers<A>,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), MptpPluginError>> + 'f
    where
        A: AllocatorClone + Send + Sync,
    {
        core::future::ready(Result::Ok(()))
    }

    fn observe_response<A>(
        &self,
        _location: &str,
        _status: Status,
        _headers: Option<&Headers<A>>,
    ) -> MptpCredentialObservation
    where
        A: AllocatorClone,
    {
        MptpCredentialObservation::None
    }

    fn acquire_async<'f>(
        &'f self,
        _request: &'f CredentialRequest,
        _seen_epoch: u64,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), CredentialError>> + 'f {
        core::future::ready(Result::Err(CredentialError::Unavailable))
    }
}

/// 默认 token 凭据插件：包装 `TrCredentialManager`。
///
/// 管理器以 `Shared` 持有，可在多个客户端之间共享 singleflight 状态；`manager_weak`
/// 提供对应的弱引用。挑战观察使用标准 `Auth_Challenge` 头；token 本身是否通过 cookie
/// 携带由共享的 cookie 插件或具体 provider 决定。
///
/// # Examples
///
/// ```
/// use mptp_client::credentials_::MptpTokenCredentialsPlugin;
/// use mptp_client::policy_::NoCredentialManager;
///
/// let plugin = MptpTokenCredentialsPlugin::new(NoCredentialManager);
/// assert_eq!(mptp_client::credentials_::TrMptpCredentialsPlugin::epoch(&plugin), 0);
/// ```
pub struct MptpTokenCredentialsPlugin<M> {
    /// 凭据管理器共享句柄。
    manager_: Shared<M, CoreAlloc>,
}

impl<M> MptpTokenCredentialsPlugin<M> {
    /// 由凭据管理器构造并放进 `Shared`。
    pub fn new(manager: M) -> Self {
        MptpTokenCredentialsPlugin {
            manager_: Shared::new(manager, CoreAlloc),
        }
    }

    /// 由已有共享句柄构造，便于跨客户端共享 singleflight。
    pub fn from_shared(manager: Shared<M, CoreAlloc>) -> Self {
        MptpTokenCredentialsPlugin { manager_: manager }
    }

    /// 借出管理器。
    pub fn manager(&self) -> &M {
        &self.manager_
    }

    /// 降级得到管理器的弱引用。
    pub fn manager_weak(&self) -> Weak<M, CoreAlloc> {
        Shared::downgrade(&self.manager_)
    }

    /// 升级得到管理器的共享句柄；弱引用失效时返回 `None`。
    pub fn manager_shared(&self) -> Option<Shared<M, CoreAlloc>> {
        Some(self.manager_.clone())
    }
}

impl<M> TrMptpCredentialsPlugin for MptpTokenCredentialsPlugin<M>
where
    M: TrCredentialManager,
{
    fn epoch(&self) -> u64 {
        self.manager_.epoch()
    }

    fn prepare_request_async<'f, A>(
        &'f self,
        _location: &'f str,
        _headers: &'f mut Headers<A>,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), MptpPluginError>> + 'f
    where
        A: AllocatorClone + Send + Sync,
    {
        core::future::ready(Result::Ok(()))
    }

    fn observe_response<A>(
        &self,
        _location: &str,
        _status: Status,
        headers: Option<&Headers<A>>,
    ) -> MptpCredentialObservation
    where
        A: AllocatorClone,
    {
        let Some(headers) = headers else {
            return MptpCredentialObservation::None;
        };
        let Some(values) = headers.try_get_vals(StdHeaderKey::Auth_Challenge) else {
            return MptpCredentialObservation::None;
        };
        for value in values {
            if let Result::Ok(challenge) = auth_challenge_from_header_val_in::<
                A,
                alloc::alloc::Global,
            >(value, alloc::alloc::Global)
            {
                return MptpCredentialObservation::Challenge(challenge);
            }
        }
        MptpCredentialObservation::None
    }

    fn acquire_async<'f>(
        &'f self,
        request: &'f CredentialRequest,
        seen_epoch: u64,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), CredentialError>> + 'f {
        AcquireTokenAsync::new(self, request, seen_epoch)
    }
}

#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(AcquireToken, pub(crate), new(pub(crate)))]
async fn acquire_token_async_<'f, M, K>(
    plugin: &'f MptpTokenCredentialsPlugin<M>,
    request: &'f CredentialRequest,
    seen_epoch: u64,
    cancel: K,
) -> Result<(), CredentialError>
where
    M: TrCredentialManager,
    K: abs_cancel::TrCancellationToken,
{
    plugin
        .manager_
        .acquire_async(request, seen_epoch)
        .may_cancel_with(cancel.child_token())
        .await
}
