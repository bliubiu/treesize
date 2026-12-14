//! `treesize sync`：按计划把源目录更新/镜像到目标目录。
//!
//! 默认 **dry-run**：只打计划、不碰磁盘；加 `--execute` 才真正写盘。
//! 退出码：0 全部成功（或 dry-run 正常），1 有动作失败，2 计划被安全阀拦下/参数错误。

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

use clap::{Args, ValueEnum};

use crate::application::dir_diff_service::DirDiffService;
use crate::application::sync_service::{SyncPlanRequest, SyncService};
use crate::domain::sync::{
    ConflictPolicy, DeleteMode, ExecuteOptions, OnError, OpResult, SafetyPolicy, SyncMode, SyncPlan, SyncReport,
};
use crate::infrastructure::fs_entry_source::FsEntrySource;
use crate::infrastructure::hashing::Blake3Hasher;
use crate::infrastructure::sync_executor::FsSyncSink;

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
pub enum SyncModeArg {
    /// 只补新增与变更，从不删除
    Update,
    /// 使目标与源完全一致，含删除
    Mirror,
}

impl From<SyncModeArg> for SyncMode {
    fn from(value: SyncModeArg) -> Self {
        match value {
            SyncModeArg::Update => SyncMode::Update,
            SyncModeArg::Mirror => SyncMode::Mirror,
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
pub enum DeleteModeArg {
    /// 删除项移入回收站（默认，可还原）
    Trash,
    /// 永久删除（不可恢复）
    Permanent,
}

impl From<DeleteModeArg> for DeleteMode {
    fn from(value: DeleteModeArg) -> Self {
        match value {
            DeleteModeArg::Trash => DeleteMode::Trash,
            DeleteModeArg::Permanent => DeleteMode::Permanent,
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
pub enum ConflictArg {
    /// 目标端更新时跳过（默认）
    Skip,
    /// 目标端更新时仍以源覆盖
    NewerWins,
}

impl From<ConflictArg> for ConflictPolicy {
    fn from(value: ConflictArg) -> Self {
        match value {
            ConflictArg::Skip => ConflictPolicy::Skip,
            ConflictArg::NewerWins => ConflictPolicy::NewerWins,
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
pub enum OnErrorArg {
    /// 单条失败继续，其余照做
    Continue,
    /// 首条失败即停
    Stop,
}

impl From<OnErrorArg> for OnError {
    fn from(value: OnErrorArg) -> Self {
        match value {
            OnErrorArg::Continue => OnError::Continue,
            OnErrorArg::Stop => OnError::Stop,
        }
    }
}

#[derive(Args, Debug)]
pub struct SyncArgs {
    /// 源目录
    pub source: PathBuf,

    /// 目标目录（不存在时自动创建）
    pub target: PathBuf,

    /// update / mirror
    #[arg(long, value_enum, default_value_t = SyncModeArg::Update)]
    pub mode: SyncModeArg,

    /// 删除方式：trash（回收站）/ permanent（永久）
    #[arg(long = "delete-mode", value_enum, default_value_t = DeleteModeArg::Trash)]
    pub delete_mode: DeleteModeArg,

    /// 冲突裁决：skip（跳过目标更新项）/ newer-wins（以源覆盖）
    #[arg(long, value_enum, default_value_t = ConflictArg::Skip)]
    pub conflict: ConflictArg,

    /// 真正写盘（缺省只输出计划）
    #[arg(long)]
    pub execute: bool,

    /// 放行超过安全阈值的删除
    #[arg(long)]
    pub force: bool,

    /// 源为空时仍继续
    #[arg(long = "allow-empty-source")]
    pub allow_empty_source: bool,

    /// 允许类型冲突先删后建
    #[arg(long = "allow-type-replace")]
    pub allow_type_replace: bool,

    /// 复制后按 BLAKE3 复核写入结果（更慢，但能发现写入损坏）
    #[arg(long)]
    pub verify: bool,

    /// 失败处理：continue / stop
    #[arg(long = "on-error", value_enum, default_value_t = OnErrorArg::Continue)]
    pub on_error: OnErrorArg,

    /// 输出 JSON 报告到文件
    #[arg(long)]
    pub report: Option<PathBuf>,

    /// 追加 JSONL 审计日志（每行一条动作，不含文件内容）
    #[arg(long)]
    pub audit: Option<PathBuf>,

    /// 额外排除的目录名
    #[arg(long = "exclude-dir")]
    pub exclude_dirs: Vec<String>,

    /// 额外排除的扩展名（如 .tmp）
    #[arg(long = "exclude-ext")]
    pub exclude_exts: Vec<String>,
}

pub fn run(args: &SyncArgs) -> ExitCode {
    let mut request = SyncPlanRequest::new(&args.source, &args.target, args.mode.into());
    request.policy = SafetyPolicy {
        allow_empty_source: args.allow_empty_source,
        force: args.force,
        allow_type_replace: args.allow_type_replace,
        conflict: args.conflict.into(),
    };
    request.walk = crate::application::dir_diff_service::default_walk_options();
    request.walk.exclude_dirs.extend(args.exclude_dirs.iter().cloned());
    request.walk.exclude_exts.extend(args.exclude_exts.iter().cloned());

    let service = SyncService::new(DirDiffService::new(
        std::sync::Arc::new(FsEntrySource),
        std::sync::Arc::new(Blake3Hasher),
    ));

    let plan = match service.plan(&request) {
        Ok(plan) => plan,
        Err(error) => {
            eprintln!("错误：{error}");
            return ExitCode::from(2);
        },
    };

    print_plan(&plan);

    if plan.is_empty() && plan.conflicts.is_empty() {
        println!("目标已与源一致，无需动作。");
        return ExitCode::SUCCESS;
    }

    if !args.execute {
        println!("（dry-run：未写入任何文件；确认无误后加 --execute）");
        return ExitCode::SUCCESS;
    }

    let sink = FsSyncSink::new(&args.source, &args.target, args.delete_mode.into());
    if let Err(error) = crate::domain::sync::SyncSink::ensure_dir(&sink, std::path::Path::new("")) {
        eprintln!("错误：创建目标目录失败：{error}");
        return ExitCode::from(2);
    }

    let mut audit_writer = match open_audit(args.audit.as_deref()) {
        Ok(writer) => writer,
        Err(error) => {
            eprintln!("错误：无法写审计日志：{error}");
            return ExitCode::from(2);
        },
    };

    let cancel = AtomicBool::new(false);
    let options = ExecuteOptions {
        on_error: args.on_error.into(),
        verify: args.verify,
    };
    let mut callback = |result: &OpResult| {
        if let Some(writer) = audit_writer.as_mut() {
            let _ = write_audit_line(writer, result);
            let _ = writer.flush();
        }
        if result.ok {
            println!("  ✓ {} {}", result.action, result.rel.display());
        } else {
            println!(
                "  ✗ {} {}：{}",
                result.action,
                result.rel.display(),
                result.error.as_deref().unwrap_or("未知错误")
            );
        }
    };

    println!("开始执行……");
    let report = service.execute(&plan, &sink, options, &cancel, Some(&mut callback));
    print_report(&report);

    if let Some(path) = args.report.as_deref() {
        if let Err(error) = write_report(path, &plan, &report) {
            eprintln!("错误：写报告失败：{error}");
            return ExitCode::from(2);
        }
        println!("报告已写入 {}", path.display());
    }

    if report.success() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

fn print_plan(plan: &SyncPlan) {
    let summary = plan.summary;
    println!(
        "计划：{} → {}（{}）",
        plan.source.display(),
        plan.target.display(),
        plan.mode.label()
    );
    println!(
        "  建目录 {}、复制 {}（{}）、改时间 {}、删文件 {}、删目录 {}、类型替换 {}、冲突 {}、保留目标 {}",
        summary.create_dirs,
        summary.copy_files,
        human(summary.copy_bytes),
        summary.touch_files,
        summary.delete_files,
        summary.delete_dirs,
        summary.replace_types,
        summary.conflicts,
        summary.untouched_target
    );
    if summary.deletes_require_force {
        println!("  ⚠ 删除数量超过安全阈值，需 --force 才会执行");
    }

    for op in &plan.ops {
        let note = op.note.as_deref().map(|n| format!("  // {n}")).unwrap_or_default();
        println!(
            "  [{:>2}] {:<10} {}{}",
            op.action.phase(),
            op.action.label(),
            op.rel.display(),
            note
        );
    }

    for conflict in &plan.conflicts {
        println!("  冲突 {}：{}", conflict.rel.display(), conflict.detail);
    }
}

fn print_report(report: &SyncReport) {
    println!(
        "完成：复制 {} 个（{}）、删除 {} 项（{}）、改时间 {} 个、失败 {} 个，用时 {} ms",
        report.copied_files,
        human(report.copied_bytes),
        report.deleted_items,
        human(report.deleted_bytes),
        report.touched_files,
        report.failed,
        report.elapsed_ms
    );
    if report.stopped_early {
        println!("⚠ 执行提前结束（失败即停或取消），请查看上面的失败项");
    }
}

fn open_audit(path: Option<&std::path::Path>) -> std::io::Result<Option<BufWriter<File>>> {
    let Some(path) = path else { return Ok(None) };
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    Ok(Some(BufWriter::new(File::create(path)?)))
}

fn write_audit_line(writer: &mut BufWriter<File>, result: &OpResult) -> std::io::Result<()> {
    let line = serde_json::json!({
        "ts": stamp(SystemTime::now()),
        "rel": result.rel.to_string_lossy(),
        "action": result.action,
        "ok": result.ok,
        "bytes": result.bytes,
        "elapsed_ms": result.elapsed_ms,
        "error": result.error,
    });
    writeln!(writer, "{line}")
}

fn write_report(path: &std::path::Path, plan: &SyncPlan, report: &SyncReport) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
    }
    let payload = serde_json::json!({
        "generated_at": stamp(SystemTime::now()),
        "source": plan.source.to_string_lossy(),
        "target": plan.target.to_string_lossy(),
        "mode": plan.mode.label(),
        "summary": plan.summary,
        "success": report.success(),
        "report": report,
        "conflicts": plan.conflicts,
    });
    let text = serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?;
    std::fs::write(path, text).map_err(|e| e.to_string())
}

fn stamp(_time: SystemTime) -> String { chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f").to_string() }

fn human(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}
