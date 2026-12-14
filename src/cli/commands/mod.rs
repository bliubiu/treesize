//! 对比子命令的参数与分发
//!
//! `treesize diff` / `treesize diff-dir` 作为独立入口解析，避免把原有
//! "位置参数即扫描路径"的用法改坏（`treesize D:\data` 保持原语义）。

pub mod diff_dir;
pub mod diff_file;
pub mod sync;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

use crate::infrastructure::logging::{self, LogLevel};

/// 对比与同步子命令入口
#[derive(Parser, Debug)]
#[command(name = "treesize", version, about = "treesize 对比与同步工具", long_about = None)]
pub struct CompareCli {
    #[command(subcommand)]
    pub command: CompareSubcommand,

    /// 日志级别
    #[arg(long = "log-level", value_enum, default_value_t = LogLevel::Info, global = true)]
    pub log_level: LogLevel,

    /// 日志目录
    #[arg(long = "log-dir", default_value = "logs", global = true)]
    pub log_dir: PathBuf,
}

/// 对比子命令
#[derive(Subcommand, Debug)]
pub enum CompareSubcommand {
    /// 比较两个文件的内容并高亮差异行
    Diff(diff_file::FileDiffArgs),
    /// 比较两个文件夹的条目差异
    DiffDir(diff_dir::DirDiffArgs),
    /// 把源目录更新/镜像到目标目录（默认 dry-run）
    Sync(sync::SyncArgs),
}

/// 是否为对比/同步子命令（供 `main` 在 clap 主解析前分流）
pub fn is_compare_command(argv: &[String]) -> bool {
    matches!(argv.first().map(String::as_str), Some("diff") | Some("diff-dir") | Some("sync"))
}

/// 执行对比子命令
///
/// 退出码沿用 `diff` 的约定：0 无差异、1 存在差异、2 执行失败。
pub fn run(argv: &[String]) -> ExitCode {
    let cli = CompareCli::parse_from(std::iter::once("treesize".to_string()).chain(argv.iter().cloned()));

    let _log_guard = match logging::init(&cli.log_dir, cli.log_level) {
        Ok(guard) => guard,
        Err(error) => {
            eprintln!("初始化日志失败：{error}");
            return ExitCode::from(2);
        },
    };

    let result = match &cli.command {
        CompareSubcommand::Diff(args) => diff_file::run(args),
        CompareSubcommand::DiffDir(args) => diff_dir::run(args),
        CompareSubcommand::Sync(args) => return sync::run(args),
    };

    match result {
        Ok(false) => {
            tracing::info!(target: "treesize::diff", "对比完成：无差异");
            ExitCode::SUCCESS
        },
        Ok(true) => {
            tracing::info!(target: "treesize::diff", "对比完成：存在差异");
            ExitCode::from(1)
        },
        Err(error) => {
            tracing::error!(target: "treesize::diff", "对比失败：{error}");
            eprintln!("错误：{error}");
            ExitCode::from(2)
        },
    }
}
