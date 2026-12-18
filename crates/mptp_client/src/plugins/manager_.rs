//! 插件管理器：把多个子系统组合成客户端唯一的插件系统泛型参数。
//!
//! 每个槽位在类型上恒存在；未挂载的子系统由默认 no-op 实现兜底。槽位视图可以是借用、
//! 拥有句柄或远程代理，不要求与管理器同寿命或同进程。
//!
//! # `manager_`: the plugin manager and its subsystem slots
//!
//! Every slot always exists at the type level. Missing subsystems are represented by
//! harmless no-op defaults. A slot view may be a borrow, an owned handle, or a remote proxy
//! and need not share the manager's lifetime or process.

use super::{
    attempt_::{NoAttemptPolicy, TrMptpAttemptPolicyPlugin},
    cookies_::{NoCookies, TrMptpCookiesPlugin},
    credentials_::{NoCredentials, TrMptpCredentialsPlugin},
};

/// 插件管理器：把多个子系统组合为一个带约束的管理器类型。
///
/// 新增子系统只需增加一个 GAT 槽位与 getter，`PluggableMptpClient` 的泛型参数个数
/// 不变。
///
/// A plugin manager combining multiple subsystems behind one constrained manager type.
/// Adding a subsystem adds one GAT slot and getter without changing the client's generic
/// parameter count.
///
/// # Examples
///
/// ```
/// use mptp_client::plugins::{MptpPlugins, TrMptpPluginsManager};
///
/// let plugins = MptpPlugins::empty();
/// let _ = plugins.cookies();
/// let _ = plugins.credentials();
/// let _ = plugins.attempt_policy();
/// ```
pub trait TrMptpPluginsManager {
    /// cookie 子系统视图。
    ///
    /// The cookie subsystem view.
    type Cookies<'a>: TrMptpCookiesPlugin + 'a
    where
        Self: 'a;

    /// credential 子系统视图。
    ///
    /// The credential subsystem view.
    type Credentials<'a>: TrMptpCredentialsPlugin + 'a
    where
        Self: 'a;

    /// 尝试策略子系统视图。
    ///
    /// The attempt-policy subsystem view.
    type AttemptPolicy<'a>: TrMptpAttemptPolicyPlugin + 'a
    where
        Self: 'a;

    /// 取 cookie 子系统视图。
    ///
    /// Get the cookie subsystem view.
    fn cookies(&self) -> Self::Cookies<'_>;

    /// 取 credential 子系统视图。
    ///
    /// Get the credential subsystem view.
    fn credentials(&self) -> Self::Credentials<'_>;

    /// 取尝试策略子系统视图。
    ///
    /// Get the attempt-policy subsystem view.
    fn attempt_policy(&self) -> Self::AttemptPolicy<'_>;
}

/// 默认插件管理器：按值持有三个具体子系统类型。
///
/// 三个槽位都有默认 no-op 类型；需要共享句柄、弱引用或远程代理时，可实现
/// [`TrMptpPluginsManager`] 并让 getter 返回对应视图。
///
/// The default plugin manager, holding three concrete subsystem values. All slots have
/// no-op defaults; use a custom [`TrMptpPluginsManager`] to return shared/weak handles or
/// remote proxies.
///
/// # Examples
///
/// ```
/// use abs_mptp::spec::access_method::AccessMethod;
/// use mptp_client::{
///     plugins::{MptpPlugins, MptpRequestMeta, TrMptpCookiesPlugin, TrMptpPluginsManager},
///     x_deps::*,
/// };
///
/// let plugins = MptpPlugins::empty();
/// let meta = MptpRequestMeta::new(AccessMethod::View, "/");
/// assert!(plugins
///     .cookies()
///     .cookie_target_spec(&meta)
///     .expect("默认 cookie 不发生错误")
///     .is_none());
/// ```
pub struct MptpPlugins<
    Cookies = NoCookies,
    Credentials = NoCredentials,
    AttemptPolicy = NoAttemptPolicy,
> where
    Cookies: TrMptpCookiesPlugin,
    Credentials: TrMptpCredentialsPlugin,
    AttemptPolicy: TrMptpAttemptPolicyPlugin,
{
    /// cookie 子系统。
    cookies_: Cookies,

    /// credential 子系统。
    credentials_: Credentials,

    /// 尝试策略子系统。
    attempt_policy_: AttemptPolicy,
}

impl MptpPlugins<NoCookies, NoCredentials, NoAttemptPolicy> {
    /// 构造所有槽位均为 no-op 的默认管理器。
    ///
    /// Construct a default manager with no-op implementations in every slot.
    pub const fn empty() -> Self {
        MptpPlugins {
            cookies_: NoCookies,
            credentials_: NoCredentials,
            attempt_policy_: NoAttemptPolicy,
        }
    }
}

impl Default for MptpPlugins<NoCookies, NoCredentials, NoAttemptPolicy> {
    fn default() -> Self {
        Self::empty()
    }
}

impl<Cookies, Credentials, AttemptPolicy> MptpPlugins<Cookies, Credentials, AttemptPolicy>
where
    Cookies: TrMptpCookiesPlugin,
    Credentials: TrMptpCredentialsPlugin,
    AttemptPolicy: TrMptpAttemptPolicyPlugin,
{
    /// 用具体子系统构造管理器。
    ///
    /// Construct the manager from concrete subsystem values.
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

#[cfg(test)]
mod tests_ {
    use abs_mptp::spec::access_method::AccessMethod;

    use super::*;
    use crate::{
        plugins::{
            MptpAttemptAction, MptpAttemptBudget, MptpOutcomeClass, MptpRequestMeta,
            TrMptpCookiesPlugin,
        },
        x_deps::abs_mptp,
    };

    /// 测试默认管理器返回的槽位均为无害 no-op。
    /// Test that the default manager's slots are all harmless no-ops.
    ///
    /// - 手段：取默认管理器的 cookie/credential/attempt-policy 视图并调用对应钩子。
    /// - 判断：cookie 无目标、credential epoch 为零、attempt policy 始终返回当前结果。
    ///
    /// - Means: obtain the default manager's cookie/credential/attempt-policy views and
    ///   call the corresponding hooks.
    /// - Verdict: cookie has no target, credential epoch is zero, and the attempt policy
    ///   always returns the current outcome.
    #[test]
    fn empty_manager_slots_are_harmless_() {
        let plugins = MptpPlugins::empty();
        let meta = MptpRequestMeta::new(AccessMethod::View, "/");
        assert!(
            plugins
                .cookies()
                .cookie_target_spec(&meta)
                .expect("NoCookies 永不失败")
                .is_none()
        );
        assert_eq!(plugins.credentials().epoch(), 0u64);
        let budget = MptpAttemptBudget::new_(2u32, 1u32, true, false);
        assert_eq!(
            plugins
                .attempt_policy()
                .decide(&MptpOutcomeClass::Other, &budget),
            MptpAttemptAction::Return
        );
    }

    /// 测试管理器槽位视图不要求借用管理器。
    /// Test that slot views need not borrow the manager.
    ///
    /// - 手段：定义 getter 返回拥有视图的自定义管理器，取出视图后在管理器离开作用域时
    ///   使用该视图。
    /// - 判断：拥有视图仍可调用 cookie 目标解析。
    ///
    /// - Means: define a custom manager whose getter returns owned views, take a view, and
    ///   use it after the manager goes out of scope.
    /// - Verdict: the owned view still resolves a cookie target.
    #[test]
    fn manager_views_can_be_owned_() {
        struct OwnedManager;

        impl TrMptpPluginsManager for OwnedManager {
            type Cookies<'a> = NoCookies;
            type Credentials<'a> = NoCredentials;
            type AttemptPolicy<'a> = NoAttemptPolicy;

            fn cookies(&self) -> Self::Cookies<'_> {
                NoCookies
            }

            fn credentials(&self) -> Self::Credentials<'_> {
                NoCredentials
            }

            fn attempt_policy(&self) -> Self::AttemptPolicy<'_> {
                NoAttemptPolicy
            }
        }

        let view = {
            let manager = OwnedManager;
            manager.cookies()
        };
        let meta = MptpRequestMeta::new(AccessMethod::View, "/");
        assert!(
            view.cookie_target_spec(&meta)
                .expect("NoCookies 永不失败")
                .is_none()
        );
    }
}
