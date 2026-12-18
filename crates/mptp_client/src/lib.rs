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

mod capture_;
mod client_error_;
mod clock_;
mod pluggable_;
pub mod plugins;
pub mod policy;

pub use client_error_::MptpClientError;
pub use clock_::{MptpElapsedClock, TrMptpElapsedClock};
pub use mptp_request::TrMptpClientBumpExt;
pub use pluggable_::{PluggableMptpClient, PluggableRoundtrip};
pub use plugins::{
    MptpAttemptAction, MptpAttemptBudget, MptpAttemptObservation, MptpAuthAttemptPolicy,
    MptpCookiePlugin, MptpCookieTargetSpec, MptpOutcomeClass, MptpPluginError, MptpPlugins,
    MptpRequestMeta, MptpTokenCredentialsPlugin, NoAttemptPolicy, NoCookies, NoCredentials,
    TrMptpAttemptPolicyPlugin, TrMptpCookiesPlugin, TrMptpCredentialProvider,
    TrMptpCredentialsPlugin, TrMptpPluginsManager,
};

pub mod x_deps {
    pub use abs_art;
    pub use atomic_sync;
    pub use cantok_rs;
    pub use mptp_smux;
    pub use mptp_smux::x_deps::{
        abs_buff, abs_cancel, abs_mm, abs_mptp, abs_str, gen_mcf2, mm_ptr, mptp_wire,
    };
}
