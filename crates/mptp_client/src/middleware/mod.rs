//! 客户端通用中间件链、按请求扩展与前置/后置上下文。
//!
//! 本模块只定义中间件协议与视图；执行顺序、短路、后置调度与错误观察由
//! [`PluggableMptpClient`](crate::PluggableMptpClient) 的请求引擎统一负责。中间件按一次
//! 逻辑操作执行一次，内部认证重试与重定向不重复触发。
//!
//! # `middleware`: generic client middleware, extensions and contexts
//!
//! This module defines the middleware contract and its views. The request engine owns
//! execution order, short circuits, post-phase dispatch and error observation; middleware
//! runs once per logical operation and is not re-triggered by internal retries/redirects.

mod context_;
mod extensions_;
mod trait_;

pub use context_::{MptpErrorContext, MptpRequestContext, MptpResponseContext};
pub use extensions_::MptpRequestExtensions;
pub use trait_::{
    MptpMiddlewareAction, MptpMiddlewareChain, NoClientMiddleware, TrMptpClientMiddleware,
};
