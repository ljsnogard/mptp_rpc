//! 插件管理器：把多个子系统组合为客户端唯一的插件系统泛型参数。
//!
//! 类型系统上每个槽位恒存在；没有挂载的子系统由默认实现（如 `NoCookies`/
//! `NoCredentials`）兜底。槽位视图可以是借用、共享句柄或远程代理，不要求与 manager
//! 同寿命或同进程。
//!
//! # `manager_`: the plugin manager and its subsystem slots
//!
//! Every slot always exists at the type level. Missing subsystems are represented by the
//! harmless default implementations, and slot views may be borrows, shared handles or remote
//! proxies — they are not required to live in the manager or in the same process.

use crate::{
    cookies_::{NoCookies, TrMptpCookiesPlugin},
    credentials_::{NoCredentials, TrMptpCredentialsPlugin},
    policy_::{AuthAttemptPolicyPlugin, TrMptpAttemptPolicyPlugin},
};

/// 插件管理器：把多个子系统组合为一个带约束的类型参数。
///
/// # Examples
///
/// ```
/// use mptp_client::manager_::{MptpPlugins, TrMptpPluginsManager};
///
/// let plugins = MptpPlugins::empty();
/// let _ = plugins.cookies();
/// let _ = plugins.credentials();
/// let _ = plugins.attempt_policy();
/// ```
pub trait TrMptpPluginsManager {
    /// cookie 子系统视图。
    type Cookies<'a>: TrMptpCookiesPlugin + 'a
    where
        Self: 'a;

    /// credential 子系统视图。
    type Credentials<'a>: TrMptpCredentialsPlugin + 'a
    where
        Self: 'a;

    /// 尝试策略子系统视图。
    type AttemptPolicy<'a>: TrMptpAttemptPolicyPlugin + 'a
    where
        Self: 'a;

    /// 取 cookie 子系统视图。
    fn cookies(&self) -> Self::Cookies<'_>;

    /// 取 credential 子系统视图。
    fn credentials(&self) -> Self::Credentials<'_>;

    /// 取尝试策略子系统视图。
    fn attempt_policy(&self) -> Self::AttemptPolicy<'_>;
}

/// 默认插件管理器：按值持有三个子系统的具体类型。
///
/// 三个槽位都带默认类型，不启用的子系统自动落到无害的 no-op 实现。需要跨进程/独立
/// 生命周期时，自行实现 [`TrMptpPluginsManager`] 并返回句柄或代理即可。
///
/// # Examples
///
/// ```
/// use mptp_client::cookies_::TrMptpCookiesPlugin;
/// use mptp_client::manager_::{MptpPlugins, TrMptpPluginsManager};
///
/// let plugins = MptpPlugins::empty();
/// assert!(plugins.cookies().cookie_target("/api").is_none());
/// ```
pub struct MptpPlugins<
    Cookies = NoCookies,
    Credentials = NoCredentials,
    AttemptPolicy = AuthAttemptPolicyPlugin,
> {
    /// cookie 子系统。
    cookies_: Cookies,

    /// credential 子系统。
    credentials_: Credentials,

    /// 尝试策略子系统。
    attempt_policy_: AttemptPolicy,
}

impl MptpPlugins<NoCookies, NoCredentials, AuthAttemptPolicyPlugin> {
    /// 构造一个所有子系统都为默认 no-op 的实现的管理器。
    pub const fn empty() -> Self {
        MptpPlugins {
            cookies_: NoCookies,
            credentials_: NoCredentials,
            attempt_policy_: AuthAttemptPolicyPlugin,
        }
    }
}

impl Default for MptpPlugins<NoCookies, NoCredentials, AuthAttemptPolicyPlugin> {
    fn default() -> Self {
        Self::empty()
    }
}

impl<Cookies, Credentials, AttemptPolicy> MptpPlugins<Cookies, Credentials, AttemptPolicy> {
    /// 用具体子系统构造管理器。
    pub const fn new(
        cookies: Cookies,
        credentials: Credentials,
        attempt_policy: AttemptPolicy,
    ) -> Self {
        MptpPlugins {
            cookies_: cookies,
            credentials_: credentials,
            attempt_policy_: attempt_policy,
        }
    }

    /// 借出 cookie 子系统。
    pub const fn cookies_ref(&self) -> &Cookies {
        &self.cookies_
    }

    /// 借出 credential 子系统。
    pub const fn credentials_ref(&self) -> &Credentials {
        &self.credentials_
    }

    /// 借出尝试策略子系统。
    pub const fn attempt_policy_ref(&self) -> &AttemptPolicy {
        &self.attempt_policy_
    }
}

impl<Cookies, Credentials, AttemptPolicy> TrMptpPluginsManager
    for MptpPlugins<Cookies, Credentials, AttemptPolicy>
where
    Cookies: TrMptpCookiesPlugin,
    Credentials: TrMptpCredentialsPlugin,
    AttemptPolicy: TrMptpAttemptPolicyPlugin,
{
    type Cookies<'a>
        = &'a Cookies
    where
        Self: 'a;

    type Credentials<'a>
        = &'a Credentials
    where
        Self: 'a;

    type AttemptPolicy<'a>
        = &'a AttemptPolicy
    where
        Self: 'a;

    fn cookies(&self) -> Self::Cookies<'_> {
        &self.cookies_
    }

    fn credentials(&self) -> Self::Credentials<'_> {
        &self.credentials_
    }

    fn attempt_policy(&self) -> Self::AttemptPolicy<'_> {
        &self.attempt_policy_
    }
}
