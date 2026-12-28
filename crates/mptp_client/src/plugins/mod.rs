//! 客户端插件子系统的协议契约与内置策略。
//!
//! 这里描述 cookie、credential、认证挑战策略、重定向策略、请求初始化器与通用中间件的
//! 协议层需求；具体实现可以是内联、共享、弱引用或远程代理，不要求与 manager 同寿命。
//! 管理器与默认组合在 `manager_` 中提供。
//!
//! # `plugins`: protocol contracts and built-in policies for client plugins
//!
//! These modules describe the protocol-level needs of cookie, credential, auth-challenge
//! policy, redirect policy, request-initialiser and generic middleware plugins. Implementations
//! may be inline, shared, weak, or remote proxies and are not required to share the
//! manager's lifetime.

mod auth_challenge_;
mod cookies_;
mod credentials_;
mod error_;
mod error_policy_;
mod initialiser_;
mod login_request_;
mod manager_;
mod redirect_;
mod request_meta_;

pub use auth_challenge_::{
    AuthChallengeAction, AuthChallengeContext, AuthChallengePolicy,
    TrMptpAuthChallengePolicy,
};
pub use cookies_::{MptpCookiePlugin, MptpCookieTargetSpec, NoCookies, TrMptpCookiesPlugin};
pub use credentials_::{
    MptpTokenCredentialsPlugin, NoCredentials, TrMptpCredentialProvider,
    TrMptpCredentialsPlugin,
};
pub use error_::MptpPluginError;
pub use error_policy_::{ErrorAction, NoErrorPolicy, TrMptpErrorPolicy};
pub use initialiser_::{
    HeaderRule, HeaderRules, NoRequestInitialiser, RequestInitialiserChain,
    TrMptpRequestInitialiser,
};
pub use login_request_::{
    MptpLoginRequest, MptpLoginRequestProvider, TrMptpLoginExecutor,
};
pub use manager_::{MptpPlugins, TrMptpPluginsManager};
pub use redirect_::{
    CustomRedirectPolicy, DEFAULT_REDIRECT_LIMIT, RedirectAction, RedirectContext,
    RedirectPolicy, TrMptpRedirectPolicy,
};
pub use request_meta_::MptpRequestMeta;
