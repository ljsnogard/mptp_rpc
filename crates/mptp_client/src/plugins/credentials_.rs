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

use abs_cancel::TrMayCancel;
use abs_mptp::{
    auth::TrAuthChallenge,
    spec::{Status, TrHeaders, TrHeadersMut},
};

use super::request_meta_::MptpRequestMeta;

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
/// use mptp_client::plugins::{
///     MptpRequestMeta, NoCredentials, TrMptpCredentialsPlugin,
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
