//! 通过真实二进制验证 `--help` / `--skill` 元信息入口。
//!
//! 两个入口都不应要求 `--target` 或任何请求参数，也不应发起网络连接；它们分别输出
//! 面向人类的 curl 风格帮助与面向 AI 的 Markdown 说明，并以退出码 0 结束。
//!
//! # `cli_meta`: binary-level checks for `--help` / `--skill`
//!
//! Neither meta entry may require `--target` or any request argument, and neither may
//! start a network connection. Each prints its text and exits with status 0.

use std::process::Command;

/// 运行编译出的 `mptp_cli` 并返回 UTF-8 标准输出。
///
/// Run the compiled `mptp_cli` and return its UTF-8 standard output.
fn run_cli_(args: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_mptp_cli"))
        .args(args)
        .output()
        .expect("应能启动 mptp_cli 二进制");
    assert!(
        output.status.success(),
        "mptp_cli {args:?} 应以 0 退出，stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("输出应为合法 UTF-8")
}

/// 测试 `--help` 输出 curl 风格的选项列表且无需目标地址。
/// Test that `--help` prints a curl-like option list without requiring a target.
///
/// - 手段：不带 `--target` 运行 `mptp_cli --help` 与 `mptp_cli -h`。
/// - 判断：两者退出码为 0，输出含用法行、主要选项、方法列表和示例。
///
/// - Means: run `mptp_cli --help` and `mptp_cli -h` without a target.
/// - Verdict: both exit 0 and output the usage line, key options, methods and examples.
#[test]
fn help_flag_prints_human_help_() {
    for args in [vec!["--help"], vec!["-h"]] {
        let text = run_cli_(&args);
        assert!(text.starts_with("Usage: mptp_cli [options]"));
        for needle in [
            "--target <URI>",
            "--header <KEY: VALUE>",
            "--format <FORMAT>",
            "--tui",
            "--skill",
            "Methods: head, view, post, drop, push, pull, call",
            "Examples:",
        ] {
            assert!(text.contains(needle), "帮助缺少：{needle}");
        }
    }
}

/// 测试 `--skill` 输出给 AI 的 Markdown 使用说明且无需目标地址。
/// Test that `--skill` prints the AI-oriented Markdown guide without a target.
///
/// - 手段：不带 `--target` 运行 `mptp_cli --skill`。
/// - 判断：退出码为 0，输出以 Markdown 标题开头并覆盖目标、头、输出格式与退出码。
///
/// - Means: run `mptp_cli --skill` without a target.
/// - Verdict: it exits 0 and the Markdown covers targets, headers, output formats and
///   exit status.
#[test]
fn skill_flag_prints_ai_guide_() {
    let text = run_cli_(&["--skill"]);
    assert!(text.starts_with("# mptp_cli 使用说明（给 AI）"));
    for needle in [
        "## 目标 URI",
        "## 请求头",
        "## 输出格式",
        "## 行为与退出码",
        "socks5://",
        "num:<u16>",
        "自动化不要使用 `--tui`",
    ] {
        assert!(text.contains(needle), "AI 说明缺少：{needle}");
    }
}

/// 测试缺少目标地址时仍返回非零退出码且不误入说明模式。
/// Test that a missing target still exits non-zero instead of entering a meta mode.
///
/// - 手段：不带任何参数运行 `mptp_cli`。
/// - 判断：退出码非 0，stderr 包含缺少 `--target` 的提示。
///
/// - Means: run `mptp_cli` without arguments.
/// - Verdict: the exit status is non-zero and stderr mentions the missing `--target`.
#[test]
fn missing_target_is_an_error_() {
    let output = Command::new(env!("CARGO_BIN_EXE_mptp_cli"))
        .output()
        .expect("应能启动 mptp_cli 二进制");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("缺少 --target"), "stderr: {stderr}");
}
