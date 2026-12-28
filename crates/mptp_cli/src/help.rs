//! `mptp_cli` 的两种使用说明：`--help` 给人看，`--skill` 给 AI 看。
//!
//! `--help` 模仿 curl 的帮助布局：用法行、选项清单、方法和示例；`--skill` 是自包含的
//! Markdown 使用手册，供 AI 直接读取并据此组织命令与解析输出。
//!
//! # `help`: human help and AI skill text
//!
//! `--help` follows curl's option-list layout for humans. `--skill` emits a
//! self-contained Markdown guide aimed at AI callers.

/// 面向人类的帮助文本，布局参考 curl 的选项列表。
///
/// Human-oriented help text, using a curl-like option list.
pub(crate) fn human_help() -> &'static str {
    r#"Usage: mptp_cli [options] --target <URI> <method> <location>

A curl-like command-line client for MPTP.
Sends one MPTP request and prints the request/response exchange, or opens an
interactive ratatui TUI with a persistent connection.

In --tui mode, --target, method and location are optional. The target is an
editable field in the TUI; changing it drops the current connection and
reconnects automatically.

Options:
    --target <URI>              Target address (required for one-shot; optional for --tui):
                                  tcp://host:port
                                  uds:///path/to.sock
                                  socks5://[user:pass@]proxy_host:port/target_host:target_port
    -H, --header <KEY: VALUE>   Add a request header (repeatable)
                                  KEY: standard name, 0xA1, #161, or text
                                  VALUE: text, or num:<u16>
    -d, --data <TEXT>           Request body as UTF-8 text
        --data-file <PATH>      Read raw request body from a file ("-" for stdin)
        --chunked               Send the request body with chunked transfer
        --format <FORMAT>       Output format: text (default), json, raw
        --tui                   Open the ratatui TUI (target editable; changes reconnect)
        --timeout-ms <MS>       Per-request timeout in milliseconds
        --skill                 Print AI-oriented usage text and exit
    -h, --help                  Print this help and exit
    -V, --version               Print version and exit

Methods: head, view, post, drop, push, pull, call

Examples:
  mptp_cli --target tcp://127.0.0.1:9000 call /echo -d hello
  mptp_cli --target tcp://127.0.0.1:9000 --format json call /echo -d hello
  mptp_cli --target tcp://127.0.0.1:9000 --format raw call /echo -d hello
  mptp_cli --target uds:///tmp/mptp.sock -H 'x-trace: 1' view /
  mptp_cli --target socks5://user:pass@127.0.0.1:1080/example.com:9000 call /echo -d hi
  mptp_cli --target tcp://127.0.0.1:9000 --tui
"#
}

/// 面向 AI 的 Markdown 使用说明。
///
/// Self-contained Markdown usage guide for AI callers.
pub(crate) fn ai_skill() -> &'static str {
    r#"# mptp_cli 使用说明（给 AI）

`mptp_cli` 是 MPTP 的命令行客户端，定位类似 `curl`：向 MPTP 服务器发送一次
`method + location + headers + body` 请求，读取并展示双方往返数据；也可以打开
ratatui TUI 组装请求并保持连接持续交互。

## 基本命令

```text
mptp_cli --target <URI> [options] <method> <location>
```

- `<method>`：`head`、`view`、`post`、`drop`、`push`、`pull`、`call`（小写）。
- `<location>`：请求位置，例如 `/echo`。
- 自动化场景使用一次性模式，不要加 `--tui`。
- `--tui` 可省略 `--target`、`<method>`、`<location>`；进入界面后在“连接目标”框填写。

## 目标 URI

- `tcp://host:port`：直连 MPTP 服务器。
- `uds:///path/to.sock`：UNIX domain socket（`unix://` 同义）。
- `socks5://[user:pass@]proxy_host:port/target_host:target_port`：经 SOCKS5 代理连接。
- IPv6 字面量必须使用方括号，例如 `tcp://[::1]:9000`。

## 请求头

`-H, --header 'KEY: VALUE'` 可以重复：

- `KEY`：标准头名（如 `Body_Size`、`Accept`，大小写及 `-` / `_` 不敏感）、`0xA1`、`#161` 或任意文本键。
- `VALUE`：文本；或 `num:<u16>`（如 `num:12`、`num:0x20`）按数值发送。
- 带请求体时 `Body_Size` / `Body_Transfer` 自动写入；用户手写的同名头会被覆盖。

## 请求体

- `-d, --data <TEXT>`：UTF-8 文本请求体。
- `--data-file <PATH>`：原始字节请求体；`-` 表示标准输入。
- `--chunked`：以分块方式发送（需要非空请求体）。
- 空请求体等价于不发送请求体。

## 输出格式（`--format`）

- `text`（默认）：人可读摘要，展示请求与回复的头和体。
- `json`：denco 生成的紧凑单行 JSON，顶层字段：
  - `target`：目标 URI 展示文本（SOCKS5 凭据会隐藏）。
  - `elapsed_ms`：耗时（毫秒）。
  - `request`：`{method, location, headers, body, chunked}`。
  - `response`：`{status, status_text, headers, body}`；失败时为 `null`。
  - `error`：失败原因；成功时为 `null`。
  - `body`：`{len, encoding, data}`；`encoding` 为 `utf8` 或 `hex`，`hex` 时可还原原始字节。
  - `headers` 条目：`{key, value, key_kind, value_kind}`。
- `raw`：只把回复体原始字节写到 stdout，适合管道或写文件。

JSON 示例（实际输出为紧凑单行）：

```json
{"target":"tcp://127.0.0.1:9000","elapsed_ms":2,"request":{"method":"call","location":"/echo","headers":[{"key":"x-trace","value":"1","key_kind":"text","value_kind":"text"},{"key":"Body_Size","value":"5","key_kind":"num","value_kind":"num"}],"body":{"len":5,"encoding":"utf8","data":"hello"},"chunked":false},"response":{"status":200,"status_text":"OK","headers":[{"key":"Body_Size","value":"5","key_kind":"num","value_kind":"num"}],"body":{"len":5,"encoding":"utf8","data":"hello"}},"error":null}
```

## 常见调用

```bash
# 人类可读摘要
mptp_cli --target tcp://127.0.0.1:9000 call /echo -d hello

# 供程序解析的 JSON
mptp_cli --target tcp://127.0.0.1:9000 --format json call /echo -d hello

# 自定义头与二进制请求体
mptp_cli --target tcp://127.0.0.1:9000 -H 'x-trace: 1' --data-file payload.bin post /upload

# UDS
mptp_cli --target uds:///tmp/mptp.sock view /

# 不带目标进入 TUI（在界面里填写连接目标）
mptp_cli --tui

# SOCKS5（用户名/密码按需提供）
mptp_cli --target socks5://user:pass@127.0.0.1:1080/example.com:9000 call /echo -d hi

# 超时（毫秒）
mptp_cli --target tcp://127.0.0.1:9000 --timeout-ms 5000 call /echo -d hello
```

## 交互模式

`--tui` 打开 ratatui 界面。界面顶部有“连接目标”输入框：

- 进入 TUI 时可以不提供 `--target`，在框内填写 URI 即可。
- 目标文本一改动就立即断开当前连接；停止输入约 500ms 后自动重连。
- 在目标框内按 `Enter` 可立即发起（或重试）连接。
- 连接建立后，每次发送复用同一条连接；再次修改目标会断开旧连接并重连。

- `Tab` / `Shift+Tab`：切换字段。
- 目标框内 `Enter`：立即连接/重连。
- `Ctrl+S`：发送当前表单。
- `Ctrl+T`：切换分块。
- `PgUp` / `PgDn`：滚动回复面板。
- `Ctrl+Q` / `Ctrl+C` / `Esc`：退出并恢复终端。

TUI 需要交互式终端；自动化不要使用 `--tui`。TUI 请求体仅支持 UTF-8 文本。

## 行为与退出码

- 成功完成一次往返时退出码为 `0`，即使回复状态码不是 2xx。
- 目标连接、smux 握手、请求发送、回复读取或超时失败时退出码非 0；错误信息写到 stderr。
- 使用 `--format json` 且失败发生在连接之后时，stdout 仍会先输出带 `error` 字段的 JSON 报告，
  再以非零退出码结束。
- `mptp_cli --help` 打印给人阅读的帮助；`mptp_cli --skill` 打印本文本。

## 当前限制

- 雏形尚未支持 MPTP suffix 流、Cookie/认证插件自动处理、失败重连和 TUI 多请求并发。
"#
}

#[cfg(test)]
mod tests_ {
    use super::*;

    /// 测试人类帮助列出全部常用选项与示例。
    /// Test that human help lists every common option and examples.
    ///
    /// - 手段：检查 `--help` 文本中的用法行、全部选项名与示例路径。
    /// - 判断：必要的选项和示例都出现在文本中。
    ///
    /// - Means: inspect the `--help` text for the usage line, all option names and
    ///   examples.
    /// - Verdict: every required option and example is present.
    #[test]
    fn human_help_lists_options_() {
        let text = human_help();
        assert!(text.starts_with("Usage: mptp_cli [options]"));
        for flag in [
            "--target",
            "--header",
            "--data",
            "--data-file",
            "--chunked",
            "--format",
            "--tui",
            "--timeout-ms",
            "--skill",
            "--help",
            "--version",
        ] {
            assert!(text.contains(flag), "帮助缺少选项：{flag}");
        }
        assert!(text.contains("Methods: head, view, post, drop, push, pull, call"));
        assert!(text.contains("--format json"));
    }

    /// 测试 AI 说明覆盖目标、头、输出格式和自动化注意事项。
    /// Test that the AI guide covers targets, headers, output formats and automation
    /// notes.
    ///
    /// - 手段：检查 `--skill` 文本中的关键章节、字段与提示。
    /// - 判断：AI 所需的目标语法、JSON 字段和不使用 TUI 的提示都存在。
    ///
    /// - Means: inspect the `--skill` text for key sections, fields and warnings.
    /// - Verdict: target syntax, JSON fields and the no-TUI automation note are present.
    #[test]
    fn ai_skill_covers_essentials_() {
        let text = ai_skill();
        assert!(text.starts_with("# mptp_cli 使用说明"));
        for needle in [
            "socks5://",
            "uds:///path/to.sock",
            "num:<u16>",
            "\"elapsed_ms\"",
            "\"response\"",
            "\"encoding\"",
            "自动化不要使用 `--tui`",
            "--timeout-ms",
        ] {
            assert!(text.contains(needle), "AI 说明缺少：{needle}");
        }
    }
}
