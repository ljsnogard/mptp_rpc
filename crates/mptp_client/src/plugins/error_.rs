//! 默认插件可复用的错误类型。
//!
//! 错误文本由调用方的插件 allocator 持有；客户端在边界处只负责把错误对象本身装箱。
//!
//! # `error_`: error type reused by default plugins
//!
//! Error text is owned by the plugin allocator. The client boundary only boxes the error
//! object itself.

use alloc::alloc::Global;
use core::{
    alloc::{Allocator, AllocatorClone},
    fmt,
};

use abs_str::String;
use crate::x_deps::abs_str;

/// 默认 cookie/credential 插件使用的错误类型。
///
/// 文本由 `A` 分配，不由客户端重新分配。
///
/// Error type used by the default cookie and credential plugins. Text is allocated by
/// `A` and is not reallocated by the client.
///
/// # Examples
///
/// ```
/// use abs_str::String;
/// use mptp_client::{plugins::MptpPluginError, x_deps::*};
///
/// let error: MptpPluginError = MptpPluginError::Failed(
///     String::from_str_in("无效的 cookie", std::alloc::Global),
/// );
/// assert!(error.to_string().contains("无效的 cookie"));
/// ```
pub enum MptpPluginError<A: Allocator = Global> {
    /// 插件能力不可用（未配置、弱引用失效等）。
    Unavailable,

    /// 插件操作失败，带有插件 allocator 持有的文本。
    Failed(String<A>),

    /// 插件操作被取消。
    Cancelled,
}

impl<A: AllocatorClone> Clone for MptpPluginError<A> {
    fn clone(&self) -> Self {
        match self {
            MptpPluginError::Unavailable => MptpPluginError::Unavailable,
            MptpPluginError::Failed(detail) => MptpPluginError::Failed(detail.clone()),
            MptpPluginError::Cancelled => MptpPluginError::Cancelled,
        }
    }
}

impl<A: Allocator> fmt::Debug for MptpPluginError<A> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MptpPluginError::Unavailable => formatter.write_str("Unavailable"),
            MptpPluginError::Failed(detail) => formatter
                .debug_tuple("Failed")
                .field(&detail.as_str())
                .finish(),
            MptpPluginError::Cancelled => formatter.write_str("Cancelled"),
        }
    }
}

impl<A: Allocator> fmt::Display for MptpPluginError<A> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MptpPluginError::Unavailable => formatter.write_str("插件能力不可用"),
            MptpPluginError::Failed(detail) => {
                write!(formatter, "插件操作失败：{}", detail.as_str())
            }
            MptpPluginError::Cancelled => formatter.write_str("插件操作被取消"),
        }
    }
}

impl<A: Allocator> core::error::Error for MptpPluginError<A> {}
