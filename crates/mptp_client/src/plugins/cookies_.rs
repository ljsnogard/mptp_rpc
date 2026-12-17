//! cookie 插件的协议层契约。
//!
//! cookie 插件只负责“请求位置对应哪个目标”“请求前缀上挂什么 Cookie”“回复头里应用
//! 哪些 Set-Cookie”，不理解认证挑战或凭据获取。目标解析是 cookie 的准备阶段：客户端
//! 把插件给出的配置用自身 allocator 构造成 `TrCookieRequest`，再传入 attach/apply。
//!
//! # `cookies_`: cookie plugin contract
//!
//! The cookie plugin decides the request target, attaches `Cookie`, and applies
//! `Set-Cookie`. Target resolution is its preparation stage: the client builds a
//! `TrCookieRequest` with its own allocator and then passes it to attach/apply.

use core::time::Duration;

use abs_cancel::TrMayCancel;
use abs_mptp::{
    cookies::TrCookieRequest,
    spec::{TrHeaders, TrHeadersMut},
};

use super::request_meta_::MptpRequestMeta;

/// cookie 目标配置：只借用插件自身的 host/secure 配置，不拥有分配。
///
/// 请求 path 固定取请求 metadata 的 canonical location；真正满足
/// [`TrCookieRequest`] 的目标对象由客户端用自己的 allocator 构造。
///
/// Cookie target configuration: borrows the plugin's host/secure settings and owns no
/// allocation. The request path is the canonical location from request metadata; the
/// actual [`TrCookieRequest`] target is built by the client with its own allocator.
///
/// # Examples
///
/// ```
/// use mptp_client::plugins::MptpCookieTargetSpec;
///
/// let spec = MptpCookieTargetSpec::new(Option::Some("api.example.com"), true);
/// assert_eq!(spec.host(), Option::Some("api.example.com"));
/// assert!(spec.secure());
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MptpCookieTargetSpec<'a> {
    /// 默认 host；`None` 表示没有可用 host。
    host_: Option<&'a str>,

    /// 当前连接是否安全。
    secure_: bool,
}

impl<'a> MptpCookieTargetSpec<'a> {
    /// 由目标 host 与连接安全标志构造。
    ///
    /// Build from the target host and whether the connection is secure.
    pub const fn new(host: Option<&'a str>, secure: bool) -> Self {
        MptpCookieTargetSpec {
            host_: host,
            secure_: secure,
        }
    }

    /// 默认 host。
    ///
    /// The default host.
    pub const fn host(&self) -> Option<&'a str> {
        self.host_
    }

    /// 当前连接是否安全。
    ///
    /// Whether the connection is secure.
    pub const fn secure(&self) -> bool {
        self.secure_
    }
}

/// cookie 子系统契约。
///
/// 实现可以是内联状态、`Shared`/`Weak` 句柄或远程代理；客户端只依赖本 trait。所有方法
/// 以 `&self` 调用，内部共享状态由实现自己用协作式异步锁保护。
///
/// The cookie subsystem contract. Implementations may be inline state, shared/weak
/// handles, or remote proxies. All methods take `&self`; implementations protect shared
/// state with cooperative async locks.
///
/// # Examples
///
/// ```
/// use abs_mptp::spec::access_method::AccessMethod;
/// use mptp_client::plugins::{
///     MptpRequestMeta, NoCookies, TrMptpCookiesPlugin,
/// };
///
/// let cookies = NoCookies;
/// let meta = MptpRequestMeta::new(AccessMethod::View, "/api");
/// assert!(cookies
///     .cookie_target_spec(&meta)
///     .expect("无 cookie 子系统不应失败")
///     .is_none());
/// ```
pub trait TrMptpCookiesPlugin {
    /// cookie 子系统的错误类型。
    ///
    /// The cookie subsystem error type.
    type Error: core::error::Error + 'static;

    /// 本插件当前使用的单调经过时长。
    ///
    /// 同一共享 cookie jar 的多个插件必须返回同一时间基上的时长。
    ///
    /// The monotonic elapsed duration used by this plugin. Plugins sharing one cookie jar
    /// must return durations from the same time base.
    fn elapsed(&self) -> Duration;

    /// 解析本次请求的 cookie 目标配置。
    ///
    /// 返回 `Ok(None)` 表示本请求不使用 cookie；无默认 host 或弱引用失效时使用该结果，
    /// 不猜测 host。
    ///
    /// Resolve the cookie target configuration. `Ok(None)` means this request does not use
    /// cookies; it is used when there is no default host or a weak reference expired, and
    /// never guesses a host.
    fn cookie_target_spec(
        &self,
        request: &MptpRequestMeta<'_>,
    ) -> Result<Option<MptpCookieTargetSpec<'_>>, Self::Error>;

    /// 请求前缀写出前挂载 `Cookie` 头。
    ///
    /// 已有显式 `Cookie` 头时不得覆盖或合并；已有值时实现应直接成功返回。
    ///
    /// Attach the `Cookie` header before the request prefix is written. An explicit
    /// `Cookie` header must not be overwritten or merged; when one already exists the
    /// implementation should succeed without changing it.
    fn attach_cookie_async<'f, H, Target>(
        &'f self,
        target: &'f Target,
        elapsed: Duration,
        headers: &'f mut H,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), Self::Error>> + 'f
    where
        H: TrHeadersMut + ?Sized,
        Target: TrCookieRequest + Send + Sync + ?Sized;

    /// 回复前缀到达后应用全部 `Set-Cookie` 头。
    ///
    /// 包括 401/403、5xx 等非成功状态；单条无法解析的指令按 cookie 语义忽略，不影响
    /// 其他条目。
    ///
    /// Apply every `Set-Cookie` header after the response prefix arrives, including
    /// non-success statuses such as 401/403 and 5xx. Individual unparseable directives are
    /// ignored according to cookie semantics without affecting other entries.
    fn apply_set_cookie_async<'f, H, Target>(
        &'f self,
        target: &'f Target,
        elapsed: Duration,
        response_headers: &'f H,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), Self::Error>> + 'f
    where
        H: TrHeaders + ?Sized,
        Target: TrCookieRequest + Send + Sync + ?Sized;
}

impl<Plugin> TrMptpCookiesPlugin for &Plugin
where
    Plugin: TrMptpCookiesPlugin + ?Sized,
{
    type Error = Plugin::Error;

    fn elapsed(&self) -> Duration {
        (*self).elapsed()
    }

    fn cookie_target_spec(
        &self,
        request: &MptpRequestMeta<'_>,
    ) -> Result<Option<MptpCookieTargetSpec<'_>>, Self::Error> {
        (*self).cookie_target_spec(request)
    }

    fn attach_cookie_async<'f, H, Target>(
        &'f self,
        target: &'f Target,
        elapsed: Duration,
        headers: &'f mut H,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), Self::Error>> + 'f
    where
        H: TrHeadersMut + ?Sized,
        Target: TrCookieRequest + Send + Sync + ?Sized,
    {
        (*self).attach_cookie_async(target, elapsed, headers)
    }

    fn apply_set_cookie_async<'f, H, Target>(
        &'f self,
        target: &'f Target,
        elapsed: Duration,
        response_headers: &'f H,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), Self::Error>> + 'f
    where
        H: TrHeaders + ?Sized,
        Target: TrCookieRequest + Send + Sync + ?Sized,
    {
        (*self).apply_set_cookie_async(target, elapsed, response_headers)
    }
}

/// 不做任何 cookie 处理的默认插件。
///
/// 不产生目标、不挂头、不应用 `Set-Cookie`，所有钩子成功且无副作用。
///
/// A no-op cookie plugin: it produces no target, attaches no header, applies no
/// `Set-Cookie`, and every hook succeeds without side effects.
///
/// # Examples
///
/// ```
/// use abs_mptp::spec::access_method::AccessMethod;
/// use mptp_client::plugins::{MptpRequestMeta, NoCookies, TrMptpCookiesPlugin};
///
/// let meta = MptpRequestMeta::new(AccessMethod::View, "/api");
/// assert!(NoCookies
///     .cookie_target_spec(&meta)
///     .expect("NoCookies 永不失败")
///     .is_none());
/// ```
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct NoCookies;

impl TrMptpCookiesPlugin for NoCookies {
    type Error = core::convert::Infallible;

    fn elapsed(&self) -> Duration {
        Duration::ZERO
    }

    fn cookie_target_spec(
        &self,
        _request: &MptpRequestMeta<'_>,
    ) -> Result<Option<MptpCookieTargetSpec<'_>>, Self::Error> {
        Result::Ok(Option::None)
    }

    fn attach_cookie_async<'f, H, Target>(
        &'f self,
        _target: &'f Target,
        _elapsed: Duration,
        _headers: &'f mut H,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), Self::Error>> + 'f
    where
        H: TrHeadersMut + ?Sized,
        Target: TrCookieRequest + Send + Sync + ?Sized,
    {
        core::future::ready(Result::Ok(()))
    }

    fn apply_set_cookie_async<'f, H, Target>(
        &'f self,
        _target: &'f Target,
        _elapsed: Duration,
        _response_headers: &'f H,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), Self::Error>> + 'f
    where
        H: TrHeaders + ?Sized,
        Target: TrCookieRequest + Send + Sync + ?Sized,
    {
        core::future::ready(Result::Ok(()))
    }
}
