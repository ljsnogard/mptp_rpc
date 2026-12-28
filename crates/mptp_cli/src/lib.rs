//! `mptp_cli`：curl 风格的 MPTP 命令行工具。
//!
//! 本 crate 提供两类入口：
//!
//! - 一次性模式：`mptp_cli --target <URI> <METHOD> <LOCATION> [选项]`，发一次请求、读取
//!   回复并按 `text` / `json` / `raw` 输出后退出；
//! - 交互模式：`mptp_cli --tui`（目标可在界面内填写），打开 ratatui 界面组装请求，并在
//!   同一条 smux 连接上持续发送；修改连接目标会自动断开旧连接并重连。
//! - 说明模式：`--help` 输出 curl 风格的给人看的帮助，`--skill` 输出给 AI 阅读的
//!   Markdown 使用说明；两者都不需要目标地址或网络连接。
//!
//! 默认传输运行时是 compio；目标地址支持 TCP、UDS 与 SOCKS5。库 API 暴露目标解析、
//! 连接装配、请求发送与报告呈现，供测试与后续扩展复用。
//!
//! # `mptp_cli`: a curl-like command-line client for MPTP
//!
//! The crate provides a one-shot mode (send, read, render and exit) and a ratatui
//! persistent-connection mode. The default runtime is compio and targets may be TCP, UDS
//! or SOCKS5.

#![feature(impl_trait_in_assoc_type)]

mod auth_;
mod cookies_;
mod header_names;
mod help;
mod tui;

pub mod cli;
pub mod connection;
pub mod error;
pub mod output;
pub mod protocol;
pub mod target;

use std::{
    io::Write as _,
    time::{Duration, Instant},
};

use cli::{Cli, Method};
use connection::connect_target_with;
use error::CliError;
use output::OutputFormat;
use protocol::ExchangeReport;
use target::TargetSpec;

/// 运行一次命令行调用：按 `--tui` 选择交互模式，否则执行一次性请求并输出报告。
///
/// `--help` / `--skill` 元信息模式只打印对应文本后成功返回，不解析目标也不建立连接。
/// 一次性模式下回复状态码即使不是 2xx 也视为成功完成（退出码 0）；连接、握手、请求
/// 发送、回复读取或超时失败才返回错误。`--format json` 在请求失败且错误发生在连接之后
/// 时，会先把带 `error` 字段的报告写到 stdout，再返回错误供 main 打印到 stderr。
///
/// # Errors
///
/// 参数解析后的本地校验失败、目标连接失败、请求发送/回复读取失败、超时或终端初始
/// 化失败时返回 [`CliError`]。
///
/// Run one command-line invocation. In one-shot mode a non-2xx response still exits
/// successfully; transport, request, response and timeout failures return an error.
pub async fn run(args: Cli) -> Result<(), CliError> {
    if args.help {
        std::io::stdout().write_all(help::human_help().as_bytes())?;
        return Ok(());
    }
    if args.skill {
        std::io::stdout().write_all(help::ai_skill().as_bytes())?;
        return Ok(());
    }
    let timeout = args.timeout_ms.map(Duration::from_millis);
    let options = args.connection_options()?;
    if args.tui {
        let initial = build_tui_initial_(&args)?;
        return tui::run_tui_(initial, args.format, timeout, options).await;
    }

    let target = TargetSpec::parse(
        args.target
            .as_deref()
            .ok_or_else(|| CliError::Usage("缺少 --target <URI>".to_string()))?,
    )?;
    let request = args.build_request()?;
    let connection = connect_target_with(&target, &options).await?;
    let report_request = connection.effective_request(&request);
    let started = Instant::now();
    let result = connection.send_request(&request, timeout).await;
    let elapsed_ms = started.elapsed().as_millis() as u64;
    match result {
        Ok(response) => {
            let report = ExchangeReport {
                target: target.display(),
                elapsed_ms,
                request: report_request.to_report(),
                response: Some(response),
                error: None,
            };
            output::write_report(&report, args.format)?;
            Ok(())
        }
        Err(error) => {
            let report = ExchangeReport {
                target: target.display(),
                elapsed_ms,
                request: report_request.to_report(),
                response: None,
                error: Some(error.to_string()),
            };
            if args.format == OutputFormat::Json {
                output::write_report(&report, args.format)?;
            }
            Err(error)
        }
    }
}

/// 从命令行参数构造 TUI 表单初值。
///
/// 方法缺省为 `Call`，位置缺省为 `/`；请求头先做一次解析校验，再保留原始文本行供界面
/// 编辑。请求体必须是 UTF-8 文本。
fn build_tui_initial_(args: &Cli) -> Result<tui::TuiInitial, CliError> {
    let _ = args.parse_headers()?;
    let body_text = match args.read_body()? {
        Some(bytes) => String::from_utf8(bytes).map_err(|_| {
            CliError::Usage("--tui 的 --data / --data-file 需要是 UTF-8 文本".to_string())
        })?,
        None => String::new(),
    };
    Ok(tui::TuiInitial {
        target_text_: args.target.clone().unwrap_or_default(),
        method_: args.method.unwrap_or(Method::Call),
        location_: args.location.clone().unwrap_or_else(|| "/".to_string()),
        headers_text_: args.headers.join("\n"),
        body_text_: body_text,
        chunked_: args.chunked,
    })
}
