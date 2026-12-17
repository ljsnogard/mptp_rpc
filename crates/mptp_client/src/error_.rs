//! `mptp_client` 的插件错误与客户端错误。
//!
//! # Errors
//!
//! Plugin hook errors are kept separate from transport errors so callers can tell whether a
//! request failed because the wire exchange failed or because a plugin subsystem reported a
//! failure.

use alloc::string::String;
use core::fmt;

/// 插件钩子返回的错误。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MptpPluginError {
    /// 调用方取消。
    Cancelled,

    /// 插件内部失败。
    Failed(String),
}

impl fmt::Display for MptpPluginError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MptpPluginError::Cancelled => f.write_str("插件操作被取消"),
            MptpPluginError::Failed(detail) => write!(f, "插件操作失败：{detail}"),
        }
    }
}

impl core::error::Error for MptpPluginError {}

/// 一次 MPTP 客户端操作失败的原因。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MptpClientError {
    /// 传输层失败。
    Transport(String),

    /// 调用被取消。
    Cancelled,

    /// 插件准备或观察失败。
    Plugin(MptpPluginError),
}

impl fmt::Display for MptpClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MptpClientError::Transport(detail) => write!(f, "MPTP 传输失败：{detail}"),
            MptpClientError::Cancelled => f.write_str("MPTP 操作被取消"),
            MptpClientError::Plugin(err) => write!(f, "{err}"),
        }
    }
}

impl core::error::Error for MptpClientError {}

impl From<MptpPluginError> for MptpClientError {
    fn from(value: MptpPluginError) -> Self {
        MptpClientError::Plugin(value)
    }
}
