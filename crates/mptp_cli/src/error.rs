//! `mptp_cli` 的统一错误类型。
//!
//! 面向命令行的错误只保留「用户能看懂、能据此行动」的上下文：参数错误、目标地址错误、
//! 运行时装配错误、传输握手错误与协议/回复读取错误。底层库的具体错误被收敛成可读文本。
//!
//! # `error`: the CLI error type
//!
//! Errors are grouped by the stage that failed so the command-line entry point can decide
//! whether to exit non-zero and whether to print a structured report.

use std::{io, time::Duration};

use thiserror::Error;

/// `mptp_cli` 的顶层错误。
///
/// # Examples
///
/// ```
/// use mptp_cli::error::CliError;
///
/// let err = CliError::Usage("缺少 method".to_string());
/// assert!(err.to_string().contains("缺少 method"));
/// ```
#[derive(Debug, Error)]
pub enum CliError {
    /// 命令行参数或请求表单内容不合法。
    #[error("参数错误：{0}")]
    Usage(String),

    /// 目标地址 URI 无法解析或包含非法字段。
    #[error("目标地址错误：{0}")]
    Target(String),

    /// 运行时后端不符合 `mptp_cli` 的 compio 要求，或当前不在运行时上下文内。
    #[error("运行时错误：{0}")]
    Runtime(String),

    /// 连接、握手或 smux 底层传输失败。
    #[error("传输错误：{0}")]
    Transport(String),

    /// 协议层（前缀、报文头、报文体）处理失败。
    #[error("协议错误：{0}")]
    Protocol(String),

    /// 请求在指定时间内没有完成。
    #[error("请求超时：{0}")]
    Timeout(String),

    /// 终端界面初始化或绘制失败。
    #[error("终端界面错误：{0}")]
    Tui(String),

    /// 标准 I/O 失败。
    #[error("I/O 错误：{0}")]
    Io(#[from] io::Error),

    /// denco/json_denco 编码或解码 JSON 失败。
    #[error("JSON 编码错误：{0}")]
    Json(String),
}

impl CliError {
    /// 把底层错误文本包装成传输错误。
    ///
    /// Wrap an arbitrary lower-layer error message as a transport error.
    pub fn transport(detail: impl ToString) -> Self {
        CliError::Transport(detail.to_string())
    }

    /// 把底层错误文本包装成协议错误。
    ///
    /// Wrap an arbitrary lower-layer error message as a protocol error.
    pub fn protocol(detail: impl ToString) -> Self {
        CliError::Protocol(detail.to_string())
    }

    /// 为请求超时构造带毫秒数的错误。
    ///
    /// Build a timeout error that reports the configured duration in milliseconds.
    pub fn timeout(duration: Duration) -> Self {
        CliError::Timeout(format!("超过 {} ms 未完成", duration.as_millis()))
    }
}
