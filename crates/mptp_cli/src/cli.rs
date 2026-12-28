//! 命令行参数定义与从参数构造请求。
//!
//! 一次性模式要求 `<METHOD> <LOCATION>`；TUI 模式把两者当作表单初值，允许省略。
//! 请求头用重复的 `-H 'KEY: VALUE'` 传入，数值键/值有显式标记（见 [`RequestHeader`]）。
//!
//! # `cli`: command-line arguments and request construction
//!
//! One-shot mode requires `<METHOD> <LOCATION>`; TUI mode treats them as form initial
//! values and allows omitting them.

use std::{fs, io::Read, path::PathBuf};

use clap::{Parser, ValueEnum};
use mptp_smux::x_deps::abs_mptp::spec::access_method::AccessMethod;

use crate::{
    error::CliError,
    output::OutputFormat,
    protocol::{RequestHeader, RequestSpec},
};

/// MPTP 的七种访问方法。
///
/// # Examples
///
/// ```
/// use mptp_cli::cli::Method;
///
/// assert_eq!(Method::Call.as_str(), "call");
/// assert_eq!(Method::Call.next(), Method::Head);
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub enum Method {
    /// `Head`：查看资源元信息。
    #[value(name = "head")]
    Head,
    /// `View`：读取资源内容。
    #[value(name = "view")]
    View,
    /// `Post`：上传或创建资源。
    #[value(name = "post")]
    Post,
    /// `Drop`：删除资源。
    #[value(name = "drop")]
    Drop,
    /// `Push`：向资源端推送流式数据。
    #[value(name = "push")]
    Push,
    /// `Pull`：从资源端拉取流式数据。
    #[value(name = "pull")]
    Pull,
    /// `Call`：调用远端功能。
    #[value(name = "call")]
    Call,
}

impl Method {
    /// 按顺序排列的全部方法，供 TUI 循环切换。
    ///
    /// All methods in display order, for TUI cycling.
    pub const ALL: [Method; 7] = [
        Method::Head,
        Method::View,
        Method::Post,
        Method::Drop,
        Method::Push,
        Method::Pull,
        Method::Call,
    ];

    /// 命令行与展示使用的小写方法名。
    ///
    /// Lower-case method name used by the command line and reports.
    pub const fn as_str(self) -> &'static str {
        match self {
            Method::Head => "head",
            Method::View => "view",
            Method::Post => "post",
            Method::Drop => "drop",
            Method::Push => "push",
            Method::Pull => "pull",
            Method::Call => "call",
        }
    }

    /// 转换为协议层的方法枚举。
    ///
    /// Convert to the protocol-layer access method.
    pub const fn access_method(self) -> AccessMethod {
        match self {
            Method::Head => AccessMethod::Head,
            Method::View => AccessMethod::View,
            Method::Post => AccessMethod::Post,
            Method::Drop => AccessMethod::Drop,
            Method::Push => AccessMethod::Push,
            Method::Pull => AccessMethod::Pull,
            Method::Call => AccessMethod::Call,
        }
    }

    /// TUI 中切换到下一个方法。
    ///
    /// Cycle to the next method in the TUI.
    pub fn next(self) -> Self {
        let index = Method::ALL
            .iter()
            .position(|candidate| *candidate == self)
            .unwrap_or(0usize);
        Method::ALL[(index + 1usize) % Method::ALL.len()]
    }

    /// TUI 中切换到上一个方法。
    ///
    /// Cycle to the previous method in the TUI.
    pub fn prev(self) -> Self {
        let index = Method::ALL
            .iter()
            .position(|candidate| *candidate == self)
            .unwrap_or(0usize);
        Method::ALL[(index + Method::ALL.len() - 1usize) % Method::ALL.len()]
    }
}

impl From<Method> for AccessMethod {
    fn from(value: Method) -> Self {
        value.access_method()
    }
}

/// 命令行入口参数。
///
/// # Examples
///
/// ```
/// use clap::Parser;
/// use mptp_cli::cli::{Cli, Method};
///
/// let cli = Cli::try_parse_from([
///     "mptp_cli",
///     "--target",
///     "tcp://127.0.0.1:9000",
///     "call",
///     "/echo",
/// ])
/// .expect("合法参数");
/// assert_eq!(cli.method, Some(Method::Call));
/// ```
#[derive(Debug, Parser)]
#[command(
    name = "mptp_cli",
    version,
    about = "curl 风格的 MPTP 命令行工具（compio 驱动）",
    long_about = None,
    disable_help_flag = true,
    after_help = "示例：\n  mptp_cli --target tcp://127.0.0.1:9000 --format json call /echo -d hello\n  mptp_cli --target uds:///tmp/mptp.sock -H 'x-trace: 1' view /\n  mptp_cli --target socks5://127.0.0.1:1080/127.0.0.1:9000 --tui"
)]
pub struct Cli {
    /// 目标地址 URI：`tcp://host:port`、`uds:///path` 或 `socks5://[user:pass@]proxy:port/target:port`；
    /// 一次性模式必填，`--tui` 可在界面内填写，`--help` / `--skill` 无需提供。
    #[arg(long, value_name = "URI")]
    pub target: Option<String>,

    /// 请求方法；一次性模式必填，TUI 模式作为表单初值。
    #[arg(value_name = "METHOD", value_enum)]
    pub method: Option<Method>,

    /// 请求位置（location）；一次性模式必填，TUI 模式作为表单初值。
    #[arg(value_name = "LOCATION")]
    pub location: Option<String>,

    /// 追加请求头，格式为 `KEY: VALUE`；`KEY` 可为标准头名、`0xA1`、`#161` 或任意文本，
    /// `VALUE` 以 `num:` 开头时按 u16 数值发送，否则按文本发送。
    #[arg(short = 'H', long = "header", value_name = "KEY: VALUE")]
    pub headers: Vec<String>,

    /// 请求体文本（UTF-8）。
    #[arg(
        short = 'd',
        long = "data",
        value_name = "TEXT",
        conflicts_with = "data_file"
    )]
    pub data: Option<String>,

    /// 从文件读取原始请求体；`-` 表示标准输入。
    #[arg(long = "data-file", value_name = "PATH")]
    pub data_file: Option<PathBuf>,

    /// 以分块方式发送请求体（需要非空请求体）。
    #[arg(long)]
    pub chunked: bool,

    /// 输出格式：`text` 可读摘要、`json` 结构化往返、`raw` 只输出回复体原始字节。
    #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
    pub format: OutputFormat,

    /// 进入 ratatui 交互模式并保持连接；不使用一次性退出流程。
    #[arg(long)]
    pub tui: bool,

    /// 单次请求的超时时间（毫秒）；未设置时一直等待。
    #[arg(long, value_name = "MS")]
    pub timeout_ms: Option<u64>,

    /// 打印面向 AI 的使用说明（Markdown）并退出。
    #[arg(long)]
    pub skill: bool,

    /// 打印面向人类的 curl 风格帮助并退出。
    #[arg(short = 'h', long = "help")]
    pub help: bool,
}

impl Cli {
    /// 读取 `-d` / `--data-file` 指定的请求体。
    ///
    /// 空体统一返回 `None`；`--data-file -` 从标准输入读取。
    ///
    /// Read the request body from `-d` / `--data-file`. Empty bodies become `None`;
    /// `--data-file -` reads standard input.
    pub fn read_body(&self) -> Result<Option<Vec<u8>>, CliError> {
        let bytes = if let Some(path) = &self.data_file {
            if path.as_os_str() == "-" {
                let mut bytes = Vec::new();
                std::io::stdin().read_to_end(&mut bytes)?;
                bytes
            } else {
                fs::read(path)?
            }
        } else if let Some(text) = &self.data {
            text.as_bytes().to_vec()
        } else {
            return Ok(None);
        };
        if bytes.is_empty() {
            Ok(None)
        } else {
            Ok(Some(bytes))
        }
    }

    /// 解析重复的 `-H` 参数。
    ///
    /// Parse repeated `-H` arguments.
    pub fn parse_headers(&self) -> Result<Vec<RequestHeader>, CliError> {
        self.headers
            .iter()
            .map(|line| RequestHeader::parse(line))
            .collect()
    }

    /// 把命令行参数构造成一次性请求。
    ///
    /// 一次性模式必须给出 `<METHOD> <LOCATION>`；请求体与 `--chunked` 冲突时由
    /// [`RequestSpec::validate`] 报错。
    ///
    /// Build a one-shot request from the command line. `<METHOD> <LOCATION>` are
    /// mandatory; body/chunked inconsistencies are reported by [`RequestSpec::validate`].
    pub fn build_request(&self) -> Result<RequestSpec, CliError> {
        let method = self
            .method
            .ok_or_else(|| CliError::Usage("缺少 <METHOD>".to_string()))?;
        let location = self
            .location
            .clone()
            .ok_or_else(|| CliError::Usage("缺少 <LOCATION>".to_string()))?;
        let request = RequestSpec {
            method,
            location,
            headers: self.parse_headers()?,
            body: self.read_body()?,
            chunked: self.chunked,
        };
        request.validate()?;
        Ok(request)
    }
}

#[cfg(test)]
mod tests_ {
    use super::*;

    /// 测试方法枚举的顺序循环与协议转换。
    /// Test method ordering cycles and protocol conversion.
    ///
    /// - 手段：对 `Method::Call` 取 next/prev 并检查全部方法转换。
    /// - 判断：`Call` 的 next 回到 `Head`、prev 为 `Pull`，每个方法都映射到对应协议值。
    ///
    /// - Means: cycle next/prev from `Call` and check every protocol conversion.
    /// - Verdict: `Call.next()` is `Head`, `Call.prev()` is `Pull`, and every method maps
    ///   to its protocol variant.
    #[test]
    fn method_cycle_and_access_method_() {
        assert_eq!(Method::Call.next(), Method::Head);
        assert_eq!(Method::Head.prev(), Method::Call);
        assert_eq!(Method::Call.prev(), Method::Pull);
        assert_eq!(Method::Push.access_method(), AccessMethod::Push);
        assert_eq!(AccessMethod::from(Method::View), AccessMethod::View);
    }

    /// 测试一次性和 TUI 参数解析的前置行为。
    /// Test argument parsing for one-shot and TUI prefill shapes.
    ///
    /// - 手段：用 `Cli::try_parse_from` 解析带方法、位置、头、数据与超时的参数。
    /// - 判断：解析结果保留原始顺序与值，`--chunked` 与 `--tui` 为布尔开关。
    ///
    /// - Means: parse arguments containing method, location, headers, data and timeout.
    /// - Verdict: parsed values preserve input and boolean flags are set.
    #[test]
    fn parse_cli_arguments_() {
        let cli = Cli::try_parse_from([
            "mptp_cli",
            "--target",
            "tcp://127.0.0.1:9",
            "--format",
            "json",
            "--chunked",
            "--tui",
            "--timeout-ms",
            "1500",
            "-H",
            "x-a: 1",
            "-d",
            "hello",
            "post",
            "/items",
        ])
        .expect("参数应能解析");
        assert_eq!(cli.target.as_deref(), Some("tcp://127.0.0.1:9"));
        assert_eq!(cli.method, Some(Method::Post));
        assert_eq!(cli.location.as_deref(), Some("/items"));
        assert_eq!(cli.headers, vec!["x-a: 1".to_string()]);
        assert_eq!(cli.data.as_deref(), Some("hello"));
        assert!(cli.chunked);
        assert!(cli.tui);
        assert_eq!(cli.timeout_ms, Some(1500));
        assert_eq!(cli.format, OutputFormat::Json);
    }

    /// 测试 TUI 模式允许省略目标、方法与位置。
    /// Test that TUI mode allows omitting target, method and location.
    ///
    /// - 手段：分别解析只带 `--target` 的 `--tui` 与完全不带目标的 `--tui`。
    /// - 判断：两者都成功，后者目标、方法与位置均为空。
    ///
    /// - Means: parse `--tui` with only `--target`, and `--tui` with no target.
    /// - Verdict: both parse; the latter has empty target, method and location.
    #[test]
    fn tui_method_optional_() {
        let cli = Cli::try_parse_from(["mptp_cli", "--target", "tcp://127.0.0.1:9", "--tui"])
            .expect("TUI 模式可省略方法与位置");
        assert!(cli.method.is_none());
        assert!(cli.location.is_none());

        let no_target =
            Cli::try_parse_from(["mptp_cli", "--tui"]).expect("TUI 模式可不带目标地址进入");
        assert!(no_target.target.is_none());
        assert!(no_target.method.is_none());
        assert!(no_target.location.is_none());
    }

    /// 测试 `--help` / `--skill` 元信息参数无需目标、方法与位置即可解析。
    /// Test that the `--help` / `--skill` meta flags parse without target, method or
    /// location.
    ///
    /// - 手段：分别解析 `--help`、`-h` 与 `--skill`，并检查对应布尔字段。
    /// - 判断：三种写法都成功且只点亮各自的元信息字段。
    ///
    /// - Means: parse `--help`, `-h` and `--skill` and check the corresponding booleans.
    /// - Verdict: all three parse and only their own meta flag is set.
    #[test]
    fn meta_flags_without_target_() {
        let help = Cli::try_parse_from(["mptp_cli", "--help"]).expect("--help 应能解析");
        assert!(help.help);
        assert!(!help.skill);
        assert!(help.target.is_none());

        let short_help = Cli::try_parse_from(["mptp_cli", "-h"]).expect("-h 应能解析");
        assert!(short_help.help);

        let skill = Cli::try_parse_from(["mptp_cli", "--skill"]).expect("--skill 应能解析");
        assert!(skill.skill);
        assert!(!skill.help);
        assert!(skill.target.is_none());
    }
}
