//! `mptp_client`：带插件系统的高层 MPTP 客户端。
//!
//! 低层 [`mptp_smux::client::MptpClient`] 保持传输/会话职责，不处理 cookie、凭据或重试；
//! 本 crate 通过 [`TrMptpPluginsManager`] 把 cookie、credential、attempt policy 等子系统
//! 组合成客户端唯一的插件系统泛型参数 [`PluggableMptpClient`]。
//!
//! # 插件系统
//!
//! - 所有子系统槽位在类型上恒存在；每个槽位都有无害的默认实现（如 [`NoCookies`] /
//!   [`NoCredentials`]），未启用某子系统时客户端行为仍然安全。
//! - 子系统视图可以是借用、共享句柄或远程代理；不要求与 manager 同寿命或同进程。
//! - 共享生命周期使用 `mm_ptr::Shared`/`Weak`，不使用 `alloc::sync::Arc`。
//!
//! # `mptp_client`: the pluggable high-level MPTP client
//!
//! The low-level `MptpClient` stays transport-only. This crate composes cookie, credential
//! and attempt-policy subsystems behind one plugin-manager generic parameter. Every slot is
//! always present at the type level and has a harmless default implementation.

#![no_std]
#![feature(allocator_ext)]
#![feature(impl_trait_in_assoc_type)]
#![feature(unboxed_closures)]

extern crate alloc;

#[cfg(test)]
extern crate std;

mod client_;
mod capture_;
pub mod client_error_;
pub mod clock_;
pub mod cookies_;
pub mod credentials_;
pub mod error_;
pub mod manager_;
pub mod operation_;
pub mod pluggable_;
pub mod plugins;
pub mod policy_;
pub mod x_deps;

#[cfg(test)]
mod tests_;

pub use client_::PluggableMptpClient;
pub use clock_::{MptpElapsedClock, TrMptpElapsedClock};
pub use cookies_::{MptpCookiePlugin, NoCookies, TrMptpCookiesPlugin};
pub use credentials_::{
    MptpCredentialObservation, MptpTokenCredentialsPlugin, NoCredentials, TrMptpCredentialsPlugin,
};
pub use error_::{MptpClientError, MptpPluginError};
pub use manager_::{MptpPlugins, TrMptpPluginsManager};
pub use operation_::{MptpAttemptResult, MptpCallOutcome, MptpResponse, MptpUnaryRequest};
pub use policy_::{
    AttemptAction, AttemptBudget, AttemptController, AttemptFailureKind, AttemptObservation,
    AttemptPlan, AuthAttemptPolicyPlugin, AuthManager, AuthOutcomeClassifier, AuthRetryPolicy,
    CredentialError, CredentialRequest, NoCredentialManager, OperationCapabilities, OutcomeClass,
    TrAttemptPolicy, TrCredentialManager, TrCredentialProvider, TrMptpAttemptPolicyPlugin,
    TrOutcomeClassifier,
};
