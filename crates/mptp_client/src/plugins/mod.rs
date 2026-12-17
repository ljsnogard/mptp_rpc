//! 客户端插件子系统的协议契约。
//!
//! 这里只描述 cookie、credential 与尝试策略的协议层需求；具体实现可以是内联、共享、
//! 弱引用或远程代理，不要求与 manager 同寿命。管理器与默认组合在后续模块中提供。
//!
//! # `plugins`: protocol contracts for client plugins
//!
//! These modules describe the protocol-level needs of cookie, credential and attempt
//! policy plugins. Implementations may be inline, shared, weak, or remote proxies and are
//! not required to share the manager's lifetime.

mod attempt_;
mod cookies_;
mod credentials_;
mod error_;
mod manager_;
mod request_meta_;

pub use attempt_::{
    MptpAttemptAction, MptpAttemptBudget, MptpAttemptObservation, MptpAuthAttemptPolicy,
    MptpOutcomeClass, NoAttemptPolicy, TrMptpAttemptPolicyPlugin,
};
pub use cookies_::{MptpCookiePlugin, MptpCookieTargetSpec, NoCookies, TrMptpCookiesPlugin};
pub use credentials_::{
    MptpTokenCredentialsPlugin, NoCredentials, TrMptpCredentialProvider,
    TrMptpCredentialsPlugin,
};
pub use error_::MptpPluginError;
pub use manager_::{MptpPlugins, TrMptpPluginsManager};
pub use request_meta_::MptpRequestMeta;
