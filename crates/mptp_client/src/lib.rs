//! `mptp_client`：带插件系统与客户端中间件链的高层 MPTP 客户端。
//!
//! 低层 [`mptp_smux::client::MptpClient`] 保持传输/会话职责，不处理 cookie、凭据、重试
//! 或重定向；本 crate 通过 [`TrMptpPluginsManager`] 把 cookie、credential、认证挑战策略、
//! 重定向策略、请求初始化器与通用中间件组合成客户端唯一的插件系统泛型参数
//! [`PluggableMptpClient`]。
//!
//! # 插件系统
//!
//! - 所有子系统槽位在类型上恒存在；每个槽位都有无害的默认实现（如 [`NoCookies`] /
//!   [`NoCredentials`] / [`AuthChallengePolicy::none`]），未启用某子系统时客户端行为仍然
//!   安全。
//! - 子系统视图可以是借用、共享句柄或远程代理；不要求与 manager 同寿命或同进程。
//! - 共享生命周期使用 `mm_ptr::Shared`/`Weak`，不使用 `alloc::sync::Arc`。
//! - 通用中间件与策略只返回动作或观察上下文；请求准备、重试、重定向与循环/预算/取消
//!   门控由客户端引擎统一执行。
//!
//! # `mptp_client`: the pluggable high-level MPTP client
//!
//! The low-level `MptpClient` stays transport-only. This crate composes cookie, credential,
//! auth-challenge policy, redirect policy, request initialiser and generic middleware
//! behind one plugin-manager generic parameter. Every slot is always present at the type
//! level and has a harmless default implementation.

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
pub mod cookies;
pub mod middleware;
mod pluggable_;
pub mod plugins;
mod util_;

pub use client_error_::MptpClientError;
pub use clock_::{MptpElapsedClock, TrMptpElapsedClock};
pub use mptp_msging::TrMptpClientBumpExt;
pub use middleware::{
    MptpErrorContext, MptpMiddlewareAction, MptpMiddlewareChain, MptpRequestContext,
    MptpRequestExtensions, MptpResponseContext, NoClientMiddleware, TrMptpClientMiddleware,
};
pub use pluggable_::{PluggableMptpClient, PluggableRoundtrip};
pub use plugins::{
    AuthChallengeAction, AuthChallengeContext, AuthChallengePolicy, CustomRedirectPolicy,
    DEFAULT_REDIRECT_LIMIT, ErrorAction, HeaderRule, HeaderRules, MptpCookiePlugin,
    MptpCookieTargetSpec,
    MptpLoginRequest, MptpLoginRequestProvider, MptpPluginError, MptpPlugins, MptpRequestMeta,
    MptpTokenCredentialsPlugin, NoCookies, NoCredentials, NoRequestInitialiser, RedirectAction,
    NoErrorPolicy, RedirectContext, RedirectPolicy, RequestInitialiserChain,
    TrMptpAuthChallengePolicy, TrMptpCookiesPlugin, TrMptpCredentialProvider,
    TrMptpCredentialsPlugin, TrMptpErrorPolicy, TrMptpLoginExecutor, TrMptpPluginsManager,
    TrMptpRedirectPolicy, TrMptpRequestInitialiser,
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
