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

use alloc::alloc::Global;
use core::{alloc::AllocatorClone, fmt::Write as _, time::Duration};

use abs_cancel::{TrCancellationToken, TrMayCancel};
use abs_mm::CoreAlloc;
use abs_mptp::{
    cookies::TrCookieRequest,
    spec::{TrHeaders, TrHeadersMut},
};
use abs_str::str_alloc::String;
use gen_mcf2::gen_may_cancel_future;
use mm_ptr::{Shared, Weak};
use mptp_wire::cookies::{CookieError, InMemCookiesJar};

use super::{error_::MptpPluginError, request_meta_::MptpRequestMeta};
use crate::{
    clock_::TrMptpElapsedClock,
    x_deps::{abs_cancel, abs_mm, abs_mptp, abs_str, gen_mcf2, mm_ptr, mptp_wire},
};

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
/// use mptp_client::{
///     plugins::{MptpRequestMeta, NoCookies, TrMptpCookiesPlugin},
///     x_deps::abs_mptp,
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
        H: TrHeadersMut + Send + ?Sized,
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
        H: TrHeaders + Sync + ?Sized,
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
        H: TrHeadersMut + Send + ?Sized,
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
        H: TrHeaders + Sync + ?Sized,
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
/// use mptp_client::{
///     plugins::{MptpRequestMeta, NoCookies, TrMptpCookiesPlugin},
///     x_deps::abs_mptp,
/// };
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
        H: TrHeadersMut + Send + ?Sized,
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
        H: TrHeaders + Sync + ?Sized,
        Target: TrCookieRequest + Send + Sync + ?Sized,
    {
        core::future::ready(Result::Ok(()))
    }
}

/// 默认 cookie 插件持有的 jar 句柄。
enum CookieJarHandle_<JarAlloc>
where
    JarAlloc: AllocatorClone + Send + Sync + 'static,
{
    /// 强引用。
    Shared(Shared<InMemCookiesJar<JarAlloc>, CoreAlloc>),

    /// 弱引用；升级失败时按无 cookie 子系统处理。
    Weak(Weak<InMemCookiesJar<JarAlloc>, CoreAlloc>),
}

/// 默认 cookie 插件：包装内存 jar、共享 elapsed 时钟与默认 host/secure 配置。
///
/// jar 的 allocator 与插件配置/错误文本的 allocator 是独立的：前者由 `JarAlloc`
/// 决定，后者由 `A` 决定。`Weak` jar 失效时按没有 cookie 子系统处理。
///
/// The default cookie plugin wraps an in-memory jar, a shared elapsed clock, and default
/// host/secure configuration. The jar allocator and the plugin configuration/error
/// allocator are independent. An expired weak jar degrades to no cookie subsystem.
///
/// # Examples
///
/// ```
/// use abs_art_mock_clock::ManualClock;
/// use abs_mm::CoreAlloc;
/// use mm_ptr::Shared;
/// use mptp_client::{
///     MptpElapsedClock, TrMptpElapsedClock,
///     plugins::MptpCookiePlugin,
///     x_deps::{abs_mm, mm_ptr, mptp_wire},
/// };
/// use mptp_wire::cookies::InMemCookiesJar;
///
/// let jar = Shared::new(InMemCookiesJar::new(std::alloc::Global), CoreAlloc);
/// let clock: Shared<dyn TrMptpElapsedClock, CoreAlloc> =
///     Shared::new(MptpElapsedClock::new(ManualClock::new()), CoreAlloc);
/// let plugin = MptpCookiePlugin::new(
///     jar,
///     clock,
///     std::alloc::Global,
///     Option::Some("api.example.com"),
///     true,
/// );
/// # let _ = plugin;
/// ```
pub struct MptpCookiePlugin<JarAlloc = Global, A = Global>
where
    JarAlloc: AllocatorClone + Send + Sync + 'static,
    A: AllocatorClone + Send + Sync + 'static,
{
    /// jar 句柄。
    jar_: CookieJarHandle_<JarAlloc>,

    /// 共享 elapsed 时钟。
    clock_: Shared<dyn TrMptpElapsedClock, CoreAlloc>,

    /// 插件配置与错误文本的 allocator。
    alloc_: A,

    /// 默认 host。
    default_host_: Option<String<A>>,

    /// 当前连接是否安全。
    secure_: bool,
}

impl<JarAlloc, A> MptpCookiePlugin<JarAlloc, A>
where
    JarAlloc: AllocatorClone + Send + Sync + 'static,
    A: AllocatorClone + Send + Sync + 'static,
{
    /// 用强 jar 句柄、共享时钟、插件 allocator、默认 host 与 secure 标志构造。
    ///
    /// Construct from a strong jar handle, shared elapsed clock, plugin allocator, default
    /// host, and secure flag.
    pub fn new(
        jar: Shared<InMemCookiesJar<JarAlloc>, CoreAlloc>,
        clock: Shared<dyn TrMptpElapsedClock, CoreAlloc>,
        alloc: A,
        default_host: Option<&str>,
        secure: bool,
    ) -> Self {
        let default_host_ = default_host.map(|host| String::from_str_in(host, alloc.clone()));
        MptpCookiePlugin {
            jar_: CookieJarHandle_::Shared(jar),
            clock_: clock,
            alloc_: alloc,
            default_host_,
            secure_: secure,
        }
    }

    /// 用弱 jar 句柄构造；子系统失效时按无 cookie 处理。
    ///
    /// Construct from a weak jar handle; an expired subsystem degrades to no cookies.
    pub fn from_weak(
        jar: Weak<InMemCookiesJar<JarAlloc>, CoreAlloc>,
        clock: Shared<dyn TrMptpElapsedClock, CoreAlloc>,
        alloc: A,
        default_host: Option<&str>,
        secure: bool,
    ) -> Self {
        let default_host_ = default_host.map(|host| String::from_str_in(host, alloc.clone()));
        MptpCookiePlugin {
            jar_: CookieJarHandle_::Weak(jar),
            clock_: clock,
            alloc_: alloc,
            default_host_,
            secure_: secure,
        }
    }

    /// 升级当前 jar 句柄；弱引用失效或强引用不存在时返回 `None`。
    fn jar_(&self) -> Option<Shared<InMemCookiesJar<JarAlloc>, CoreAlloc>> {
        match &self.jar_ {
            CookieJarHandle_::Shared(shared) => Option::Some(shared.clone()),
            CookieJarHandle_::Weak(weak) => weak.try_upgrade().ok(),
        }
    }

    /// 把 cookie jar 的错误映射为插件错误，文本由插件 allocator 持有。
    fn cookie_error_(&self, error: CookieError) -> MptpPluginError<A> {
        let mut detail = String::new_in(self.alloc_.clone());
        let _ = write!(&mut detail, "{error}");
        MptpPluginError::Failed(detail)
    }
}

impl<JarAlloc, A> TrMptpCookiesPlugin for MptpCookiePlugin<JarAlloc, A>
where
    JarAlloc: AllocatorClone + Send + Sync + 'static,
    A: AllocatorClone + Send + Sync + 'static,
{
    type Error = MptpPluginError<A>;

    fn elapsed(&self) -> Duration {
        self.clock_.elapsed()
    }

    fn cookie_target_spec(
        &self,
        _request: &MptpRequestMeta<'_>,
    ) -> Result<Option<MptpCookieTargetSpec<'_>>, Self::Error> {
        if self.jar_().is_none() {
            return Result::Ok(Option::None);
        }
        let Some(host) = self.default_host_.as_deref() else {
            return Result::Ok(Option::None);
        };
        Result::Ok(Option::Some(MptpCookieTargetSpec::new(
            Option::Some(host),
            self.secure_,
        )))
    }

    fn attach_cookie_async<'f, H, Target>(
        &'f self,
        target: &'f Target,
        elapsed: Duration,
        headers: &'f mut H,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), Self::Error>> + 'f
    where
        H: TrHeadersMut + Send + ?Sized,
        Target: TrCookieRequest + Send + Sync + ?Sized,
    {
        AttachCookieAsync::new(self, target, elapsed, headers)
    }

    fn apply_set_cookie_async<'f, H, Target>(
        &'f self,
        target: &'f Target,
        elapsed: Duration,
        response_headers: &'f H,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), Self::Error>> + 'f
    where
        H: TrHeaders + Sync + ?Sized,
        Target: TrCookieRequest + Send + Sync + ?Sized,
    {
        ApplySetCookieAsync::new(self, target, elapsed, response_headers)
    }
}

#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(AttachCookie, pub(crate), new(pub(crate)))]
async fn attach_cookie_async_<'f, JarAlloc, A, H, Target, K>(
    plugin: &'f MptpCookiePlugin<JarAlloc, A>,
    target: &'f Target,
    elapsed: Duration,
    headers: &'f mut H,
    cancel: K,
) -> Result<(), MptpPluginError<A>>
where
    JarAlloc: AllocatorClone + Send + Sync + 'static,
    A: AllocatorClone + Send + Sync + 'static,
    H: TrHeadersMut + Send + ?Sized,
    Target: TrCookieRequest + Send + Sync + ?Sized,
    K: TrCancellationToken,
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
        Result::Err(error) if cancel.is_cancelled() => {
            let _ = error;
            Result::Err(MptpPluginError::Cancelled)
        }
        Result::Err(error) => Result::Err(plugin.cookie_error_(error)),
    }
}

#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(ApplySetCookie, pub(crate), new(pub(crate)))]
async fn apply_set_cookie_async_<'f, JarAlloc, A, H, Target, K>(
    plugin: &'f MptpCookiePlugin<JarAlloc, A>,
    target: &'f Target,
    elapsed: Duration,
    response_headers: &'f H,
    cancel: K,
) -> Result<(), MptpPluginError<A>>
where
    JarAlloc: AllocatorClone + Send + Sync + 'static,
    A: AllocatorClone + Send + Sync + 'static,
    H: TrHeaders + Sync + ?Sized,
    Target: TrCookieRequest + Send + Sync + ?Sized,
    K: TrCancellationToken,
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
        Result::Err(error) if cancel.is_cancelled() => {
            let _ = error;
            Result::Err(MptpPluginError::Cancelled)
        }
        Result::Err(error) => Result::Err(plugin.cookie_error_(error)),
    }
}

#[cfg(test)]
mod tests_ {
    use abs_art_mock_clock::{ManualClock, ManualClockApi};
    use abs_cancel::{NonCancellableToken, TrMayCancel};
    use abs_mptp::{
        cookies::Expiration,
        spec::{StdHeaderKey, access_method::AccessMethod},
    };
    use mptp_wire::{
        Headers,
        cookies::{
            CookieKey, CookieRequestTarget, CookieValue, InMemCookiesJar, SetCookieDirective,
            set_cookie_directive_to_header_val,
        },
    };

    use super::*;
    use crate::{
        clock_::{MptpElapsedClock, TrMptpElapsedClock},
        plugins::{MptpRequestMeta, TrMptpCookiesPlugin},
    };

    fn target_() -> CookieRequestTarget<Global> {
        CookieRequestTarget::from_parts(Option::Some("api.example.com"), "/api/me", true, Global)
            .expect("测试目标应合法")
    }

    fn plugin_() -> (MptpCookiePlugin<Global, Global>, ManualClock) {
        let jar = Shared::new(InMemCookiesJar::new(Global), CoreAlloc);
        let clock = ManualClock::new();
        let elapsed: Shared<dyn TrMptpElapsedClock, CoreAlloc> =
            Shared::new(MptpElapsedClock::new(clock.clone()), CoreAlloc);
        let plugin =
            MptpCookiePlugin::new(jar, elapsed, Global, Option::Some("api.example.com"), true);
        (plugin, clock)
    }

    async fn apply_sid_async_(
        plugin: &MptpCookiePlugin<Global, Global>,
        target: &CookieRequestTarget<Global>,
    ) {
        let directive = SetCookieDirective::new(
            CookieKey::from_text("sid", Global),
            CookieValue::from_num(42u16),
            Expiration::MaxAge(Duration::from_secs(10)),
            true,
        )
        .with_path("/", Global);
        let value =
            set_cookie_directive_to_header_val(&directive, Global).expect("Set-Cookie 应能编码");
        let mut response_headers = Headers::new_in(Global);
        response_headers.add(StdHeaderKey::Set_Cookie, value);
        plugin
            .apply_set_cookie_async(target, plugin.elapsed(), &response_headers)
            .may_cancel_with(NonCancellableToken::new())
            .await
            .expect("应用 Set-Cookie 应成功");
    }

    /// 测试默认 cookie 插件应用 Set-Cookie 后能在下次请求挂载 Cookie。
    /// Test that the default cookie plugin attaches Cookie after applying Set-Cookie.
    ///
    /// - 手段：通过共享 jar/时钟构造插件，先对目标应用一条 `Set-Cookie`，再调用 attach。
    /// - 判断：两步均成功，请求头表出现 `Cookie` 头。
    ///
    /// - Means: build the plugin over a shared jar/clock, apply one `Set-Cookie` for the
    ///   target, then call attach.
    /// - Verdict: both steps succeed and the request header map contains `Cookie`.
    #[tokio::test]
    async fn default_cookie_plugin_attaches_and_applies_() {
        let (plugin, _clock) = plugin_();
        let target = target_();
        apply_sid_async_(&plugin, &target).await;
        let mut request_headers = Headers::new_in(Global);
        plugin
            .attach_cookie_async(&target, plugin.elapsed(), &mut request_headers)
            .may_cancel_with(NonCancellableToken::new())
            .await
            .expect("挂载 Cookie 应成功");
        assert!(
            request_headers.try_get_val(StdHeaderKey::Cookie).is_some(),
            "应写入 Cookie 头"
        );
    }

    /// 测试默认 cookie 插件保留调用方已有的显式 Cookie 头。
    /// Test that the default cookie plugin preserves an explicit Cookie header.
    ///
    /// - 手段：先让 jar 有一条 cookie，再在请求头表写入显式 Cookie 后调用 attach。
    /// - 判断：显式 Cookie 文本保持不变。
    ///
    /// - Means: put one cookie in the jar, write an explicit Cookie header, then attach.
    /// - Verdict: the explicit Cookie text remains unchanged.
    #[tokio::test]
    async fn default_cookie_plugin_preserves_explicit_cookie_() {
        let (plugin, _clock) = plugin_();
        let target = target_();
        apply_sid_async_(&plugin, &target).await;
        let mut request_headers = Headers::new_in(Global);
        request_headers.set_text(StdHeaderKey::Cookie, "sid=explicit");
        plugin
            .attach_cookie_async(&target, plugin.elapsed(), &mut request_headers)
            .may_cancel_with(NonCancellableToken::new())
            .await
            .expect("已有显式 Cookie 时应成功");
        assert_eq!(
            request_headers
                .try_get_val(StdHeaderKey::Cookie)
                .and_then(mptp_wire::HeaderVal::as_text),
            Option::Some("sid=explicit")
        );
    }

    /// 测试弱 jar 失效后默认插件按无 cookie 子系统降级。
    /// Test that an expired weak jar degrades to no cookie subsystem.
    ///
    /// - 手段：创建弱 jar 句柄后丢弃强引用，再解析目标并尝试 attach。
    /// - 判断：目标解析返回 `None`，attach 成功但不写入 Cookie 头。
    ///
    /// - Means: create a weak jar handle, drop the strong one, then resolve a target and
    ///   try attaching.
    /// - Verdict: target resolution returns `None` and attach succeeds without writing a
    ///   Cookie header.
    #[tokio::test]
    async fn weak_cookie_plugin_degrades_() {
        let jar = Shared::new(InMemCookiesJar::new(Global), CoreAlloc);
        let weak = Shared::downgrade(&jar);
        drop(jar);
        let clock = ManualClock::new();
        let elapsed: Shared<dyn TrMptpElapsedClock, CoreAlloc> =
            Shared::new(MptpElapsedClock::new(clock), CoreAlloc);
        let plugin = MptpCookiePlugin::from_weak(
            weak,
            elapsed,
            Global,
            Option::Some("api.example.com"),
            true,
        );
        let meta = MptpRequestMeta::new(AccessMethod::View, "/api/me");
        assert!(
            plugin
                .cookie_target_spec(&meta)
                .expect("弱引用失效不应报错")
                .is_none()
        );
        let mut request_headers = Headers::new_in(Global);
        plugin
            .attach_cookie_async(&target_(), plugin.elapsed(), &mut request_headers)
            .may_cancel_with(NonCancellableToken::new())
            .await
            .expect("弱引用失效应 harmless");
        assert!(request_headers.is_empty());
    }

    /// 测试默认 cookie 插件的过期时间随共享 elapsed 时钟推进。
    /// Test that the default cookie plugin's expiry follows the shared elapsed clock.
    ///
    /// - 手段：写一条 Max-Age 为 10 秒的 cookie，在 0、9、11 秒分别 attach。
    /// - 判断：0 秒与 9 秒能挂载，11 秒后不再挂载。
    ///
    /// - Means: write a cookie with Max-Age 10s and attach at 0s, 9s, and 11s.
    /// - Verdict: attach succeeds at 0s and 9s, and no longer does at 11s.
    #[tokio::test]
    async fn default_cookie_plugin_expiry_uses_shared_clock_() {
        let (plugin, clock) = plugin_();
        let target = target_();
        apply_sid_async_(&plugin, &target).await;

        for advance in [
            Duration::ZERO,
            Duration::from_secs(9),
            Duration::from_secs(2),
        ] {
            if advance != Duration::ZERO {
                clock.advance_by(advance);
            }
            let mut request_headers = Headers::new_in(Global);
            plugin
                .attach_cookie_async(&target, plugin.elapsed(), &mut request_headers)
                .may_cancel_with(NonCancellableToken::new())
                .await
                .expect("attach 应成功");
            let expected = plugin.elapsed() < Duration::from_secs(10);
            assert_eq!(
                request_headers.try_get_val(StdHeaderKey::Cookie).is_some(),
                expected,
                "elapsed = {:?}",
                plugin.elapsed()
            );
        }
    }
}
