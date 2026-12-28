//! 插件管理器：把多个子系统组合成客户端唯一的插件系统泛型参数。
//!
//! 每个槽位在类型上恒存在；未挂载的子系统由默认 no-op 实现兜底。槽位视图可以是借用、
//! 拥有句柄或远程代理，不要求与管理器同寿命或同进程。新增子系统只需增加一个 GAT 槽位
//! 与 getter，客户端泛型参数个数不变。
//!
//! # `manager_`: the plugin manager and its subsystem slots
//!
//! Every slot always exists at the type level. Missing subsystems are represented by
//! harmless no-op defaults. A slot view may be a borrow, an owned handle, or a remote proxy
//! and need not share the manager's lifetime or process. Adding a subsystem adds one GAT
//! slot and getter without changing the client's generic parameter count.

use crate::middleware::{
    MptpMiddlewareChain, NoClientMiddleware, TrMptpClientMiddleware,
};

use super::{
    auth_challenge_::{AuthChallengePolicy, TrMptpAuthChallengePolicy},
    cookies_::{NoCookies, TrMptpCookiesPlugin},
    credentials_::{NoCredentials, TrMptpCredentialsPlugin},
    error_policy_::{NoErrorPolicy, TrMptpErrorPolicy},
    initialiser_::{NoRequestInitialiser, RequestInitialiserChain, TrMptpRequestInitialiser},
    redirect_::{RedirectPolicy, TrMptpRedirectPolicy},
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
/// let _ = plugins.auth_challenge_policy();
/// let _ = plugins.redirect_policy();
/// let _ = plugins.request_initialiser();
/// let _ = plugins.middleware();
/// let _ = plugins.error_policy();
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

    /// 认证挑战策略视图。
    ///
    /// The auth-challenge policy view.
    type AuthChallengePolicy<'a>: TrMptpAuthChallengePolicy + 'a
    where
        Self: 'a;

    /// 重定向策略视图。
    ///
    /// The redirect policy view.
    type RedirectPolicy<'a>: TrMptpRedirectPolicy + 'a
    where
        Self: 'a;

    /// 请求初始化器视图。
    ///
    /// The request-initialiser view.
    type RequestInitialiser<'a>: TrMptpRequestInitialiser + 'a
    where
        Self: 'a;

    /// 通用中间件链视图。
    ///
    /// The generic client middleware view.
    type Middleware<'a>: TrMptpClientMiddleware + 'a
    where
        Self: 'a;

    /// 通用错误策略视图（预留）。
    ///
    /// The generic error-policy view (reserved).
    type ErrorPolicy<'a>: TrMptpErrorPolicy + 'a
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

    /// 取认证挑战策略视图。
    ///
    /// Get the auth-challenge policy view.
    fn auth_challenge_policy(&self) -> Self::AuthChallengePolicy<'_>;

    /// 取重定向策略视图。
    ///
    /// Get the redirect policy view.
    fn redirect_policy(&self) -> Self::RedirectPolicy<'_>;

    /// 取请求初始化器视图。
    ///
    /// Get the request-initialiser view.
    fn request_initialiser(&self) -> Self::RequestInitialiser<'_>;

    /// 取通用中间件链视图。
    ///
    /// Get the generic middleware-chain view.
    fn middleware(&self) -> Self::Middleware<'_>;

    /// 取通用错误策略视图。
    ///
    /// Get the generic error-policy view.
    fn error_policy(&self) -> Self::ErrorPolicy<'_>;
}

/// 默认插件管理器：按值持有各子系统，所有槽位都有默认 no-op 实现。
///
/// 需要共享句柄、弱引用或远程代理时，可实现 [`TrMptpPluginsManager`] 并让 getter 返回
/// 对应视图。
///
/// The default plugin manager, holding subsystem values. Every slot has a no-op default.
/// Use a custom [`TrMptpPluginsManager`] to return shared/weak handles or remote proxies.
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
    AuthPolicy = AuthChallengePolicy,
    Redirect = RedirectPolicy,
    Initialiser = NoRequestInitialiser,
    Middleware = NoClientMiddleware,
    ErrorPolicy = NoErrorPolicy,
> where
    Cookies: TrMptpCookiesPlugin,
    Credentials: TrMptpCredentialsPlugin,
    AuthPolicy: TrMptpAuthChallengePolicy,
    Redirect: TrMptpRedirectPolicy,
    Initialiser: TrMptpRequestInitialiser,
    Middleware: TrMptpClientMiddleware,
    ErrorPolicy: TrMptpErrorPolicy,
{
    /// cookie 子系统。
    cookies_: Cookies,

    /// credential 子系统。
    credentials_: Credentials,

    /// 认证挑战策略。
    auth_policy_: AuthPolicy,

    /// 重定向策略。
    redirect_policy_: Redirect,

    /// 请求初始化器。
    initialiser_: Initialiser,

    /// 通用中间件链。
    middleware_: Middleware,

    /// 通用错误策略（预留）。
    error_policy_: ErrorPolicy,
}

impl MptpPlugins {
    /// 构造所有槽位均为 no-op 的默认管理器。
    ///
    /// Construct a default manager with no-op implementations in every slot.
    pub const fn empty() -> Self {
        MptpPlugins {
            cookies_: NoCookies,
            credentials_: NoCredentials,
            auth_policy_: AuthChallengePolicy::none(),
            redirect_policy_: RedirectPolicy::none(),
            initialiser_: NoRequestInitialiser,
            middleware_: NoClientMiddleware,
            error_policy_: NoErrorPolicy,
        }
    }
}

impl Default for MptpPlugins {
    fn default() -> Self {
        Self::empty()
    }
}

impl<Cookies, Credentials, AuthPolicy, Redirect, Initialiser, Middleware, ErrorPolicy>
    MptpPlugins<Cookies, Credentials, AuthPolicy, Redirect, Initialiser, Middleware, ErrorPolicy>
where
    Cookies: TrMptpCookiesPlugin,
    Credentials: TrMptpCredentialsPlugin,
    AuthPolicy: TrMptpAuthChallengePolicy,
    Redirect: TrMptpRedirectPolicy,
    Initialiser: TrMptpRequestInitialiser,
    Middleware: TrMptpClientMiddleware,
    ErrorPolicy: TrMptpErrorPolicy,
{
    /// 用具体子系统构造管理器。
    ///
    /// Construct the manager from concrete subsystem values.
    #[allow(clippy::too_many_arguments)]
    pub const fn new(
        cookies: Cookies,
        credentials: Credentials,
        auth_policy: AuthPolicy,
        redirect_policy: Redirect,
        initialiser: Initialiser,
        middleware: Middleware,
        error_policy: ErrorPolicy,
    ) -> Self {
        MptpPlugins {
            cookies_: cookies,
            credentials_: credentials,
            auth_policy_: auth_policy,
            redirect_policy_: redirect_policy,
            initialiser_: initialiser,
            middleware_: middleware,
            error_policy_: error_policy,
        }
    }

    /// 替换 cookie 子系统。
    ///
    /// Replace the cookie subsystem.
    pub fn with_cookies<Cookies2>(
        self,
        cookies: Cookies2,
    ) -> MptpPlugins<
        Cookies2,
        Credentials,
        AuthPolicy,
        Redirect,
        Initialiser,
        Middleware,
        ErrorPolicy,
    >
    where
        Cookies2: TrMptpCookiesPlugin,
    {
        let MptpPlugins {
            credentials_: credentials,
            auth_policy_,
            redirect_policy_,
            initialiser_,
            middleware_,
            error_policy_,
            ..
        } = self;
        MptpPlugins {
            cookies_: cookies,
            credentials_: credentials,
            auth_policy_,
            redirect_policy_,
            initialiser_,
            middleware_,
            error_policy_,
        }
    }

    /// 替换 credential 子系统。
    ///
    /// Replace the credential subsystem.
    pub fn with_credentials<Credentials2>(
        self,
        credentials: Credentials2,
    ) -> MptpPlugins<
        Cookies,
        Credentials2,
        AuthPolicy,
        Redirect,
        Initialiser,
        Middleware,
        ErrorPolicy,
    >
    where
        Credentials2: TrMptpCredentialsPlugin,
    {
        let MptpPlugins {
            cookies_: cookies,
            auth_policy_,
            redirect_policy_,
            initialiser_,
            middleware_,
            error_policy_,
            ..
        } = self;
        MptpPlugins {
            cookies_: cookies,
            credentials_: credentials,
            auth_policy_,
            redirect_policy_,
            initialiser_,
            middleware_,
            error_policy_,
        }
    }

    /// 替换认证挑战策略。
    ///
    /// Replace the auth-challenge policy.
    pub fn with_auth_challenge_policy<AuthPolicy2>(
        self,
        policy: AuthPolicy2,
    ) -> MptpPlugins<
        Cookies,
        Credentials,
        AuthPolicy2,
        Redirect,
        Initialiser,
        Middleware,
        ErrorPolicy,
    >
    where
        AuthPolicy2: TrMptpAuthChallengePolicy,
    {
        let MptpPlugins {
            cookies_: cookies,
            credentials_: credentials,
            redirect_policy_,
            initialiser_,
            middleware_,
            error_policy_,
            ..
        } = self;
        MptpPlugins {
            cookies_: cookies,
            credentials_: credentials,
            auth_policy_: policy,
            redirect_policy_,
            initialiser_,
            middleware_,
            error_policy_,
        }
    }

    /// 替换重定向策略。
    ///
    /// Replace the redirect policy.
    pub fn with_redirect_policy<Redirect2>(
        self,
        policy: Redirect2,
    ) -> MptpPlugins<
        Cookies,
        Credentials,
        AuthPolicy,
        Redirect2,
        Initialiser,
        Middleware,
        ErrorPolicy,
    >
    where
        Redirect2: TrMptpRedirectPolicy,
    {
        let MptpPlugins {
            cookies_: cookies,
            credentials_: credentials,
            auth_policy_,
            initialiser_,
            middleware_,
            error_policy_,
            ..
        } = self;
        MptpPlugins {
            cookies_: cookies,
            credentials_: credentials,
            auth_policy_,
            redirect_policy_: policy,
            initialiser_,
            middleware_,
            error_policy_,
        }
    }

    /// 追加一个请求初始化器（按注册顺序运行）。
    ///
    /// Append a request initialiser (runs in registration order).
    pub fn with_request_initialiser<Initialiser2>(
        self,
        initialiser: Initialiser2,
    ) -> MptpPlugins<
        Cookies,
        Credentials,
        AuthPolicy,
        Redirect,
        RequestInitialiserChain<Initialiser, Initialiser2>,
        Middleware,
        ErrorPolicy,
    >
    where
        Initialiser2: TrMptpRequestInitialiser,
    {
        let MptpPlugins {
            cookies_: cookies,
            credentials_: credentials,
            auth_policy_,
            redirect_policy_,
            initialiser_: previous_,
            middleware_,
            error_policy_,
        } = self;
        MptpPlugins {
            cookies_: cookies,
            credentials_: credentials,
            auth_policy_,
            redirect_policy_,
            initialiser_: RequestInitialiserChain::new(previous_, initialiser),
            middleware_,
            error_policy_,
        }
    }

    /// 追加一个通用中间件（按注册顺序进入、逆序退出）。
    ///
    /// Append a generic middleware (enters in registration order and exits in reverse).
    pub fn with_middleware<Middleware2>(
        self,
        middleware: Middleware2,
    ) -> MptpPlugins<
        Cookies,
        Credentials,
        AuthPolicy,
        Redirect,
        Initialiser,
        MptpMiddlewareChain<Middleware, Middleware2>,
        ErrorPolicy,
    >
    where
        Middleware2: TrMptpClientMiddleware,
    {
        let MptpPlugins {
            cookies_: cookies,
            credentials_: credentials,
            auth_policy_,
            redirect_policy_,
            initialiser_,
            middleware_: previous_,
            error_policy_,
        } = self;
        MptpPlugins {
            cookies_: cookies,
            credentials_: credentials,
            auth_policy_,
            redirect_policy_,
            initialiser_,
            middleware_: MptpMiddlewareChain::new(previous_, middleware),
            error_policy_,
        }
    }

    /// 替换通用错误策略（预留扩展点）。
    ///
    /// Replace the generic error policy (reserved extension point).
    pub fn with_error_policy<ErrorPolicy2>(
        self,
        error_policy: ErrorPolicy2,
    ) -> MptpPlugins<
        Cookies,
        Credentials,
        AuthPolicy,
        Redirect,
        Initialiser,
        Middleware,
        ErrorPolicy2,
    >
    where
        ErrorPolicy2: TrMptpErrorPolicy,
    {
        let MptpPlugins {
            cookies_: cookies,
            credentials_: credentials,
            auth_policy_,
            redirect_policy_,
            initialiser_,
            middleware_,
            ..
        } = self;
        MptpPlugins {
            cookies_: cookies,
            credentials_: credentials,
            auth_policy_,
            redirect_policy_,
            initialiser_,
            middleware_,
            error_policy_: error_policy,
        }
    }
}

impl<Cookies, Credentials, AuthPolicy, Redirect, Initialiser, Middleware, ErrorPolicy>
    TrMptpPluginsManager
    for MptpPlugins<Cookies, Credentials, AuthPolicy, Redirect, Initialiser, Middleware, ErrorPolicy>
where
    Cookies: TrMptpCookiesPlugin,
    Credentials: TrMptpCredentialsPlugin,
    AuthPolicy: TrMptpAuthChallengePolicy,
    Redirect: TrMptpRedirectPolicy,
    Initialiser: TrMptpRequestInitialiser,
    Middleware: TrMptpClientMiddleware,
    ErrorPolicy: TrMptpErrorPolicy,
{
    type Cookies<'a>
        = &'a Cookies
    where
        Self: 'a;

    type Credentials<'a>
        = &'a Credentials
    where
        Self: 'a;

    type AuthChallengePolicy<'a>
        = &'a AuthPolicy
    where
        Self: 'a;

    type RedirectPolicy<'a>
        = &'a Redirect
    where
        Self: 'a;

    type RequestInitialiser<'a>
        = &'a Initialiser
    where
        Self: 'a;

    type Middleware<'a>
        = &'a Middleware
    where
        Self: 'a;

    type ErrorPolicy<'a>
        = &'a ErrorPolicy
    where
        Self: 'a;

    fn cookies(&self) -> Self::Cookies<'_> {
        &self.cookies_
    }

    fn credentials(&self) -> Self::Credentials<'_> {
        &self.credentials_
    }

    fn auth_challenge_policy(&self) -> Self::AuthChallengePolicy<'_> {
        &self.auth_policy_
    }

    fn redirect_policy(&self) -> Self::RedirectPolicy<'_> {
        &self.redirect_policy_
    }

    fn request_initialiser(&self) -> Self::RequestInitialiser<'_> {
        &self.initialiser_
    }

    fn middleware(&self) -> Self::Middleware<'_> {
        &self.middleware_
    }

    fn error_policy(&self) -> Self::ErrorPolicy<'_> {
        &self.error_policy_
    }
}

#[cfg(test)]
mod tests_ {
    use abs_mptp::spec::{Status, access_method::AccessMethod};

    use super::*;
    use crate::{
        plugins::{
            AuthChallengeAction, ErrorAction, MptpRequestMeta, RedirectAction, RedirectContext,
            TrMptpAuthChallengePolicy, TrMptpCookiesPlugin, TrMptpErrorPolicy,
            TrMptpRedirectPolicy,
        },
        x_deps::{abs_mptp, mptp_wire},
    };

    /// 测试默认管理器返回的槽位均为无害 no-op。
    /// Test that the default manager's slots are all harmless no-ops.
    ///
    /// - 手段：取默认管理器的 cookie/credential/策略/初始化器/中间件视图并检查其行为。
    /// - 判断：cookie 无目标、credential epoch 为零、认证与重定向策略返回 Return、中间件条目为零。
    ///
    /// - Means: obtain the default manager's cookie/credential/policy/initialiser/middleware
    ///   views and inspect their behaviour.
    /// - Verdict: cookie has no target, credential epoch is zero, auth/redirect policies
    ///   return Return, and the middleware entry count is zero.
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
        let challenge = mptp_wire::auth::AuthChallenge::new(
            abs_mptp::auth::AuthChallengeError::MissingToken,
            std::alloc::Global,
        );
        let auth_context = crate::plugins::AuthChallengeContext::new_(
            Status::Unauthorized,
            &challenge,
            1u32,
            0u32,
        );
        assert_eq!(
            plugins
                .auth_challenge_policy()
                .on_auth_challenge(&auth_context),
            AuthChallengeAction::Return
        );
        let empty: [&str; 0] = [];
        let redirect_context = RedirectContext::new_(
            Status::Found,
            "/next",
            Option::Some("/next"),
            &empty,
            1u32,
        );
        assert_eq!(
            plugins.redirect_policy().on_redirect(&redirect_context),
            RedirectAction::Return
        );
        assert_eq!(
            <NoClientMiddleware as TrMptpClientMiddleware>::ENTRY_COUNT,
            0usize
        );
        let _ = plugins.request_initialiser();
        let _ = plugins.middleware();
        let error: crate::MptpClientError<alloc::alloc::Global> =
            crate::MptpClientError::Cancelled;
        let extensions = crate::middleware::MptpRequestExtensions::new_in(alloc::alloc::Global);
        let error_context = crate::middleware::MptpErrorContext::new_(
            &error,
            &extensions,
            0u32,
            0u32,
            0usize,
        );
        assert_eq!(
            plugins.error_policy().on_error(&error_context),
            ErrorAction::Return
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
            type AuthChallengePolicy<'a> = AuthChallengePolicy;
            type RedirectPolicy<'a> = RedirectPolicy;
            type RequestInitialiser<'a> = NoRequestInitialiser;
            type Middleware<'a> = NoClientMiddleware;
            type ErrorPolicy<'a> = NoErrorPolicy;

            fn cookies(&self) -> Self::Cookies<'_> {
                NoCookies
            }

            fn credentials(&self) -> Self::Credentials<'_> {
                NoCredentials
            }

            fn auth_challenge_policy(&self) -> Self::AuthChallengePolicy<'_> {
                AuthChallengePolicy::none()
            }

            fn redirect_policy(&self) -> Self::RedirectPolicy<'_> {
                RedirectPolicy::none()
            }

            fn request_initialiser(&self) -> Self::RequestInitialiser<'_> {
                NoRequestInitialiser
            }

            fn middleware(&self) -> Self::Middleware<'_> {
                NoClientMiddleware
            }

            fn error_policy(&self) -> Self::ErrorPolicy<'_> {
                NoErrorPolicy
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
