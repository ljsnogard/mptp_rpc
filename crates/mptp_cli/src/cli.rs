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
use mptp_client::{
    HeaderRule,
    x_deps::mptp_wire::{HeaderKey, HeaderVal},
};
use mptp_smux::x_deps::abs_mptp::spec::{
    StdHeaderKey, StdHeaderVal, access_method::AccessMethod,
};

use crate::{
    connection::{ClientOptions, LoginOptions},
    error::CliError,
    output::OutputFormat,
    protocol::{HeaderKeySpec, HeaderValueSpec, RequestHeader, RequestSpec},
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

    /// 启动时加载的 cookie 文件（格式由 `--cookie-jar` 写出）。
    #[arg(short = 'b', long = "cookie", value_name = "PATH")]
    pub cookie: Option<PathBuf>,

    /// 请求结束后保存 cookie 的文件，供后续调用按 host / path 自动复用。
    #[arg(short = 'c', long = "cookie-jar", value_name = "PATH")]
    pub cookie_jar: Option<PathBuf>,

    /// 不把连接视作 Secure；此时 `Secure` cookie 不会被存储或发送。
    #[arg(long = "insecure-cookies")]
    pub insecure_cookies: bool,

    /// 自动登录的登录资源位置；未提供时使用 401 挑战里的 login_location。
    #[arg(long = "login", value_name = "LOCATION")]
    pub login: Option<String>,

    /// 自动登录请求的方法（缺省 post）。
    #[arg(long = "login-method", value_name = "METHOD", value_enum)]
    pub login_method: Option<Method>,

    /// 自动登录请求体文本（UTF-8）。
    #[arg(
        long = "login-data",
        value_name = "TEXT",
        conflicts_with = "login_data_file"
    )]
    pub login_data: Option<String>,

    /// 从文件读取自动登录请求体（- 表示标准输入）。
    #[arg(long = "login-data-file", value_name = "PATH")]
    pub login_data_file: Option<PathBuf>,

    /// 固定附带 `Authorization: <TOKEN>` 请求头（显式 -H 同名头优先）。
    #[arg(long = "auth-token", value_name = "TOKEN")]
    pub auth_token: Option<String>,

    /// 按 host / path 自动附加请求头；可重复。
    /// CONDITION 为 `*`、`host:<host>`、`path:<prefix>`（或直接 `/prefix`）。
    #[arg(long = "header-when", num_args = 2, value_names = ["CONDITION", "KEY: VALUE"])]
    pub header_when: Vec<String>,

    /// 显式跟随 301/302/303 重定向（最多 10 跳）；默认不跟随。
    ///
    /// Follow 301/302/303 redirects explicitly (at most 10 hops); no-follow by default.
    #[arg(long = "follow-redirects")]
    pub follow_redirects: bool,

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

    /// 读取 `--login-data` / `--login-data-file` 指定的登录请求体。
    ///
    /// Read the auto-login request body from `--login-data` / `--login-data-file`.
    fn read_login_body_(&self) -> Result<Option<Vec<u8>>, CliError> {
        let bytes = if let Some(path) = &self.login_data_file {
            if path.as_os_str() == "-" {
                let mut bytes = Vec::new();
                std::io::stdin().read_to_end(&mut bytes)?;
                bytes
            } else {
                fs::read(path)?
            }
        } else if let Some(text) = &self.login_data {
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

    /// 构造连接级客户端选项（Cookie 文件、AuthChallenge 自动登录与自动头规则）。
    ///
    /// # Errors
    ///
    /// 登录请求体读取失败、`--header-when` 条件或请求头格式非法、`--auth-token` 含
    /// 换行等情况下返回 [`CliError::Usage`] 或 I/O 错误。
    ///
    /// Build connection-level client options from the command line.
    pub fn connection_options(&self) -> Result<ClientOptions, CliError> {
        let login_body = self.read_login_body_()?;
        let login_enabled =
            self.login.is_some() || self.login_method.is_some() || login_body.is_some();
        let login = login_enabled.then(|| LoginOptions {
            location: self.login.clone(),
            method: self.login_method.unwrap_or(Method::Post),
            body: login_body,
        });
        let mut header_rules = Vec::new();
        if let Some(token) = &self.auth_token {
            if token.contains('\n') || token.contains('\r') {
                return Err(CliError::Usage("--auth-token 不能包含换行符".to_string()));
            }
            let header = RequestHeader::parse(&format!("Authorization: {token}"))?;
            header_rules.push(header_rule_from_(None, None, header)?);
        }
        let (pairs, rest) = self.header_when.as_chunks::<2usize>();
        if !rest.is_empty() {
            return Err(CliError::Usage(
                "--header-when 需要 CONDITION 与 KEY: VALUE 两个参数".to_string(),
            ));
        }
        for pair in pairs {
            let (host, path_prefix) = parse_header_condition_(&pair[0])?;
            let header = RequestHeader::parse(&pair[1])?;
            header_rules.push(header_rule_from_(host, path_prefix, header)?);
        }
        Ok(ClientOptions {
            cookie: self.cookie.clone(),
            cookie_jar: self.cookie_jar.clone(),
            cookie_secure: !self.insecure_cookies,
            login,
            header_rules,
            follow_redirects: self.follow_redirects,
        })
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

/// 把 CLI 的条件与请求头映射为 `mptp_client::HeaderRule`。
///
/// Map CLI condition and request header into a `mptp_client::HeaderRule`.
fn header_rule_from_(
    host: Option<String>,
    path_prefix: Option<String>,
    header: RequestHeader,
) -> Result<HeaderRule, CliError> {
    let rule = match host {
        Some(host) => HeaderRule::host(&host),
        None => HeaderRule::new(),
    };
    let rule = match path_prefix {
        Some(prefix) => rule.path_prefix(&prefix),
        None => rule,
    };
    let alloc = std::alloc::Global;
    let rule = match (header.key, header.value) {
        (HeaderKeySpec::Text(key), HeaderValueSpec::Text(value)) => rule.header(&key, &value),
        (HeaderKeySpec::Num(key), HeaderValueSpec::Text(value)) => {
            // 数字键必须是 `abs_mptp` 唯一白名单里登记过的编码。
            let key = StdHeaderKey::try_from(key)
                .map_err(|_| CliError::Usage(format!("未登记的数字头键：{key:#06x}")))?;
            rule.header_entry(HeaderKey::from(key), HeaderVal::from_text(&value, alloc))
        }
        (HeaderKeySpec::Text(key), HeaderValueSpec::Num(value)) => {
            // 数字头值同样走 `abs_mptp` 的唯一白名单。
            let value = StdHeaderVal::try_from(value)
                .map_err(|_| CliError::Usage(format!("未登记的数字头值：{value:#06x}")))?;
            rule.header_entry(
                HeaderKey::from_text(&key, alloc),
                HeaderVal::from_std_header_val(value),
            )
        }
        (HeaderKeySpec::Num(key), HeaderValueSpec::Num(value)) => {
            let key = StdHeaderKey::try_from(key)
                .map_err(|_| CliError::Usage(format!("未登记的数字头键：{key:#06x}")))?;
            let value = StdHeaderVal::try_from(value)
                .map_err(|_| CliError::Usage(format!("未登记的数字头值：{value:#06x}")))?;
            rule.header_entry(
                HeaderKey::from(key),
                HeaderVal::from_std_header_val(value),
            )
        }
    };
    Result::Ok(rule)
}

/// 解析 `--header-when` 的 CONDITION：`*`、`host:<host>`、`path:<prefix>` 或 `/prefix`。
fn parse_header_condition_(condition: &str) -> Result<(Option<String>, Option<String>), CliError> {
    if condition == "*" {
        return Ok((None, None));
    }
    if let Some(host) = condition.strip_prefix("host:") {
        if host.is_empty() {
            return Err(CliError::Usage(
                "--header-when 的 host 不能为空".to_string(),
            ));
        }
        return Ok((Some(host.to_ascii_lowercase()), None));
    }
    if let Some(prefix) = condition.strip_prefix("path:") {
        if prefix.is_empty() {
            return Err(CliError::Usage(
                "--header-when 的 path 不能为空".to_string(),
            ));
        }
        return Ok((None, Some(prefix.to_string())));
    }
    if condition.starts_with('/') {
        return Ok((None, Some(condition.to_string())));
    }
    Err(CliError::Usage(format!(
        "无法识别 --header-when 条件：{condition}（应为 *、host:<host> 或 path:<prefix>）"
    )))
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

    /// 测试 Cookie、自动登录与自动头规则参数的解析与选项构造。
    /// Test parsing and option construction for cookie, auto-login and header rules.
    ///
    /// - 手段：用 `Cli::try_parse_from` 解析 cookie 文件、cookie jar、insecure、登录位置/
    ///   方法/请求体、`--auth-token` 与两条 `--header-when` 规则，并调用
    ///   `connection_options`。
    /// - 判断：路径、secure 标志、登录配置与请求体正确；自动头规则包含 Authorization
    ///   与两条 host/path 规则，host 规则被规范化为小写，path 规则保留前缀。
    ///
    /// - Means: parse cookie files, login flags, `--auth-token` and two `--header-when`
    ///   rules, then build `connection_options`.
    /// - Verdict: paths, secure flag, login options and body match; the header rules
    ///   include Authorization plus host/path rules with a lower-cased host.
    #[test]
    fn cookie_auth_and_header_rule_options_() {
        let cli = Cli::try_parse_from([
            "mptp_cli",
            "--target",
            "tcp://127.0.0.1:9",
            "--cookie",
            "load.txt",
            "--cookie-jar",
            "save.txt",
            "--insecure-cookies",
            "--login",
            "/auth/login",
            "--login-method",
            "call",
            "--login-data",
            "{\"user\":\"alice\"}",
            "--auth-token",
            "token-1",
            "--header-when",
            "path:/api",
            "x-path: 1",
            "--header-when",
            "host:Example.COM",
            "x-host: 2",
            "--follow-redirects",
            "call",
            "/items",
        ])
        .expect("参数应能解析");
        let options = cli.connection_options().expect("选项构造应成功");
        assert_eq!(
            options.cookie.as_deref(),
            Some(std::path::Path::new("load.txt"))
        );
        assert_eq!(
            options.cookie_jar.as_deref(),
            Some(std::path::Path::new("save.txt"))
        );
        assert!(!options.cookie_secure);
        let login = options.login.expect("应启用自动登录");
        assert_eq!(login.location.as_deref(), Some("/auth/login"));
        assert_eq!(login.method, Method::Call);
        assert_eq!(
            login.body.as_deref(),
            Some(br#"{"user":"alice"}"#.as_slice())
        );
        assert_eq!(options.header_rules.len(), 3usize);
        assert_eq!(options.header_rules[0usize].host_condition(), None);
        assert_eq!(options.header_rules[0usize].path_prefix_condition(), None);
        let (key, _) = options.header_rules[0usize]
            .header_entries()
            .next()
            .expect("应有 Authorization 头");
        assert_eq!(
            key.as_u16_or_str(),
            &mptp_smux::U16OrStr::U16(StdHeaderKey::Authorization)
        );
        assert_eq!(
            options.header_rules[1usize].path_prefix_condition(),
            Some("/api")
        );
        assert_eq!(
            options.header_rules[2usize].host_condition(),
            Some("example.com")
        );
        assert!(options.follow_redirects);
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
