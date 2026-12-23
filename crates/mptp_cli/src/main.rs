//! `mptp_cli` 可执行入口。
//!
//! 使用 compio 的 `#[compio::main]` 创建本地运行时；参数解析交给 clap，具体模式分发在
//! 库的 [`mptp_cli::run`]。

use clap::Parser;
use mptp_cli::cli::Cli;

/// 命令行主函数：解析参数、运行并设置退出码。
#[compio::main]
async fn main() {
    let args = Cli::parse();
    if let Err(error) = mptp_cli::run(args).await {
        eprintln!("错误：{error}");
        std::process::exit(1);
    }
}
