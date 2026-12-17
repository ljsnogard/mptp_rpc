//! cookie 子系统：请求 `Cookie` 头挂载与回复 `Set-Cookie` 更新。
//!
//! cookie 子系统只关心 cookie 的存储与作用域匹配，不理解认证挑战或凭据语义；它可以是
//! 一个内联插件、一个由外部持有的共享句柄，或一个远程代理，只要实现
//! [`TrMptpCookiesPlugin`] 即可。
//!
//! # `cookies_`: cookie plugin subsystem
//!
//! The cookie subsystem only mounts `Cookie` and applies `Set-Cookie`. It does not know about
//! authentication challenges or credential semantics.

use alloc::{
    alloc::Global,
    string::{String, ToString},
};
use core::{alloc::AllocatorClone, time::Duration};

use abs_cancel::TrMayCancel;
use abs_mm::CoreAlloc;
use gen_mcf2::gen_may_cancel_future;
use mm_ptr::{Shared, Weak};
use mptp_wire::{
    Headers,
    cookies::{CookieRequestTarget, InMemCookiesJar},
};

use crate::error_::MptpPluginError;

/// cookie 插件子系统契约。
///
/// 实现可以是内联状态、`Shared`/`Weak` 句柄或跨进程代理；客户端只通过该 trait 使用它。
/// 所有方法都以 `&self` 调用，内部可变状态由实现自己用协作式异步锁保护。
///
/// # Examples
///
/// ```
/// use mptp_client::cookies_::NoCookies;
///
/// let plugin = NoCookies;
/// assert!(mptp_client::cookies_::TrMptpCookiesPlugin::cookie_target(
///     &plugin,
///     "/api",
/// )
/// .is_none());
/// ```
pub trait TrMptpCookiesPlugin {
    /// 为一次请求位置生成 cookie 目标；没有默认 host（或 host 非法）时返回 `None`。
    fn cookie_target(&self, location: &str) -> Option<CookieRequestTarget<Global>>;

    /// 请求前缀写出前挂载匹配的 `Cookie` 头；已有显式 `Cookie` 时不合并。
    fn attach_cookie_async<'f, A>(
        &'f self,
        target: &'f CookieRequestTarget<Global>,
        elapsed: Duration,
        headers: &'f mut Headers<A>,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), MptpPluginError>> + 'f
    where
        A: AllocatorClone + Send + Sync;

    /// 收到回复头后应用全部 `Set-Cookie`（包括 401/403 响应）。
    fn apply_set_cookie_async<'f, A>(
        &'f self,
        target: &'f CookieRequestTarget<Global>,
        elapsed: Duration,
        response_headers: &'f Headers<A>,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), MptpPluginError>> + 'f
    where
        A: AllocatorClone + Send + Sync;
}

impl<T> TrMptpCookiesPlugin for &T
where
    T: TrMptpCookiesPlugin + ?Sized,
{
    fn cookie_target(&self, location: &str) -> Option<CookieRequestTarget<Global>> {
        (*self).cookie_target(location)
    }

    fn attach_cookie_async<'f, A>(
        &'f self,
        target: &'f CookieRequestTarget<Global>,
        elapsed: Duration,
        headers: &'f mut Headers<A>,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), MptpPluginError>> + 'f
    where
        A: AllocatorClone + Send + Sync,
    {
        (*self).attach_cookie_async(target, elapsed, headers)
    }

    fn apply_set_cookie_async<'f, A>(
        &'f self,
        target: &'f CookieRequestTarget<Global>,
        elapsed: Duration,
        response_headers: &'f Headers<A>,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), MptpPluginError>> + 'f
    where
        A: AllocatorClone + Send + Sync,
    {
        (*self).apply_set_cookie_async(target, elapsed, response_headers)
    }
}

/// 不做任何 cookie 处理的默认插件。
///
/// 当 manager 没有挂载 cookie 子系统时，用它满足类型上的槽位约束：不产生 cookie 目标、
/// 不挂头、不写 jar，所有钩子都成功且无副作用。
///
/// # Examples
///
/// ```
/// use core::time::Duration;
/// use mptp_client::cookies_::NoCookies;
///
/// fn assert_plugin<P: mptp_client::cookies_::TrMptpCookiesPlugin>(_: &P) {}
///
/// assert_plugin(&NoCookies);
/// ```
#[derive(Clone, Copy, Debug, Default)]
pub struct NoCookies;

impl TrMptpCookiesPlugin for NoCookies {
    fn cookie_target(&self, _location: &str) -> Option<CookieRequestTarget<Global>> {
        Option::None
    }

    fn attach_cookie_async<'f, A>(
        &'f self,
        _target: &'f CookieRequestTarget<Global>,
        _elapsed: Duration,
        _headers: &'f mut Headers<A>,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), MptpPluginError>> + 'f
    where
        A: AllocatorClone + Send + Sync,
    {
        core::future::ready(Result::Ok(()))
    }

    fn apply_set_cookie_async<'f, A>(
        &'f self,
        _target: &'f CookieRequestTarget<Global>,
        _elapsed: Duration,
        _response_headers: &'f Headers<A>,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), MptpPluginError>> + 'f
    where
        A: AllocatorClone + Send + Sync,
    {
        core::future::ready(Result::Ok(()))
    }
}

/// 默认 cookie 插件：包装 `InMemCookiesJar`、默认 host 与 secure 标志。
///
/// jar 句柄可以是 `Shared`（插件持有一份强引用）或 `Weak`（子系统由别的宿主持有）；
/// `Weak` 升级失败时该次操作按「没有 cookie 子系统」处理，不 panic、不报错。
///
/// # Examples
///
/// ```
/// use abs_mm::CoreAlloc;
/// use mm_ptr::Shared;
/// use mptp_client::cookies_::{MptpCookiePlugin, TrMptpCookiesPlugin};
/// use mptp_wire::cookies::InMemCookiesJar;
///
/// let jar = Shared::new(InMemCookiesJar::new(std::alloc::Global), CoreAlloc);
/// let plugin = MptpCookiePlugin::new(jar, Some("api.example.com"), true);
/// assert!(plugin.cookie_target("/api/me").is_some());
/// ```
pub struct MptpCookiePlugin {
    /// jar 句柄；可能是共享强引用或弱引用。
    jar_: CookieJarHandle_,

    /// 请求位置没有 authority 时使用的默认 host。
    default_host_: Option<String>,

    /// 当前连接是否安全。
    secure_: bool,
}

/// `MptpCookiePlugin` 持有的 jar 句柄。
enum CookieJarHandle_ {
    /// 强引用。
    Shared(Shared<InMemCookiesJar<Global>, CoreAlloc>),

    /// 弱引用；升级失败时按无 jar 处理。
    Weak(Weak<InMemCookiesJar<Global>, CoreAlloc>),
}

impl MptpCookiePlugin {
    /// 用共享 jar、默认 host 与 secure 标志构造。
    ///
    /// `default_host` 跟随 #5/#7 的路径语义：`location` 只作为 canonical path，不作为
    /// authority 解析。
    pub fn new(
        jar: Shared<InMemCookiesJar<Global>, CoreAlloc>,
        default_host: Option<&str>,
        secure: bool,
    ) -> Self {
        MptpCookiePlugin {
            jar_: CookieJarHandle_::Shared(jar),
            default_host_: default_host.map(String::from),
            secure_: secure,
        }
    }

    /// 用弱引用 jar 构造；子系统生命周期由外部持有者决定。
    pub fn from_weak(
        jar: Weak<InMemCookiesJar<Global>, CoreAlloc>,
        default_host: Option<&str>,
        secure: bool,
    ) -> Self {
        MptpCookiePlugin {
            jar_: CookieJarHandle_::Weak(jar),
            default_host_: default_host.map(String::from),
            secure_: secure,
        }
    }

    /// 当前默认 host。
    pub fn default_host(&self) -> Option<&str> {
        self.default_host_.as_deref()
    }

    /// 当前 secure 标志。
    pub const fn secure(&self) -> bool {
        self.secure_
    }

    /// 降级得到 jar 的弱引用；没有 jar 时返回 `None`。
    pub fn jar_weak(&self) -> Option<Weak<InMemCookiesJar<Global>, CoreAlloc>> {
        match &self.jar_ {
            CookieJarHandle_::Shared(shared) => Some(Shared::downgrade(shared)),
            CookieJarHandle_::Weak(weak) => Some(weak.clone()),
        }
    }

    /// 升级得到当前可用的 jar；弱引用失效时返回 `None`。
    fn jar_(&self) -> Option<Shared<InMemCookiesJar<Global>, CoreAlloc>> {
        match &self.jar_ {
            CookieJarHandle_::Shared(shared) => Some(shared.clone()),
            CookieJarHandle_::Weak(weak) => weak.try_upgrade().ok(),
        }
    }
}

impl TrMptpCookiesPlugin for MptpCookiePlugin {
    fn cookie_target(&self, location: &str) -> Option<CookieRequestTarget<Global>> {
        let host = self.default_host_.as_deref()?;
        CookieRequestTarget::from_parts(Some(host), location, self.secure_, Global).ok()
    }

    fn attach_cookie_async<'f, A>(
        &'f self,
        target: &'f CookieRequestTarget<Global>,
        elapsed: Duration,
        headers: &'f mut Headers<A>,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), MptpPluginError>> + 'f
    where
        A: AllocatorClone + Send + Sync,
    {
        AttachCookieAsync::new(self, target, elapsed, headers)
    }

    fn apply_set_cookie_async<'f, A>(
        &'f self,
        target: &'f CookieRequestTarget<Global>,
        elapsed: Duration,
        response_headers: &'f Headers<A>,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), MptpPluginError>> + 'f
    where
        A: AllocatorClone + Send + Sync,
    {
        ApplySetCookieAsync::new(self, target, elapsed, response_headers)
    }
}

#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(AttachCookie, pub(crate), new(pub(crate)))]
async fn attach_cookie_async_<'f, A, K>(
    plugin: &'f MptpCookiePlugin,
    target: &'f CookieRequestTarget<Global>,
    elapsed: Duration,
    headers: &'f mut Headers<A>,
    cancel: K,
) -> Result<(), MptpPluginError>
where
    A: AllocatorClone + Send + Sync,
    K: abs_cancel::TrCancellationToken,
{
    let Some(jar) = plugin.jar_() else {
        return Result::Ok(());
    };
    match jar
        .attach_cookie_header_async(target, elapsed, headers)
        .may_cancel_with(cancel.child_token())
        .await
    {
        Result::Ok(_) => Result::Ok(()),
        Result::Err(error) => {
            if cancel.is_cancelled() {
                Result::Err(MptpPluginError::Cancelled)
            } else {
                Result::Err(MptpPluginError::Failed(error.to_string()))
            }
        }
    }
}

#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(ApplySetCookie, pub(crate), new(pub(crate)))]
async fn apply_set_cookie_async_<'f, A, K>(
    plugin: &'f MptpCookiePlugin,
    target: &'f CookieRequestTarget<Global>,
    elapsed: Duration,
    response_headers: &'f Headers<A>,
    cancel: K,
) -> Result<(), MptpPluginError>
where
    A: AllocatorClone + Send + Sync,
    K: abs_cancel::TrCancellationToken,
{
    let Some(jar) = plugin.jar_() else {
        return Result::Ok(());
    };
    match jar
        .apply_set_cookie_header_async(target, elapsed, response_headers)
        .may_cancel_with(cancel.child_token())
        .await
    {
        Result::Ok(_) => Result::Ok(()),
        Result::Err(error) => {
            if cancel.is_cancelled() {
                Result::Err(MptpPluginError::Cancelled)
            } else {
                Result::Err(MptpPluginError::Failed(error.to_string()))
            }
        }
    }
}
