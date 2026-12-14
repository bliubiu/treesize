//! CLI 命令行界面
//!
//! 使用 clap 解析参数，编排扫描与报表生成。

pub mod args;
pub mod commands;
pub mod output;

use std::path::{Path, PathBuf};
use std::sync::Arc;

pub use args::{CliArgs, CliMode, OutputFormat};

use crate::application::{ScanService, TrendService};
use crate::domain::error::Result;
use crate::domain::scan_engine::{ScanEngineType, ScanProgress};
#[cfg(not(target_os = "windows"))]
use crate::infrastructure::FsScanEngine;
use crate::infrastructure::{detect_best_engine, HistoryStorage};
#[cfg(target_os = "windows")]
use crate::infrastructure::{FsScanEngine, MftScanEngine, UsnScanEngine};

/// CLI 入口
pub fn run(args: &CliArgs) -> Result<()> {
    let path = args.path.clone().unwrap_or_else(|| PathBuf::from("."));
    let options = args.to_scan_options();

    // ── 历史模式：仅查看历史，不扫描 ──
    if args.history && !args.history_save {
        return display_history(args, &path);
    }

    // ── 自动选择引擎 ──
    let engine_type = if args.engine == ScanEngineType::Auto {
        let detected = detect_best_engine(&path);
        tracing::info!(target: "treesize", "引擎自动选择结果：{}", detected);
        detected
    } else {
        args.engine
    };

    // ── 执行扫描 ──
    let engine: Arc<dyn crate::domain::scan_engine::ScanEngine> = create_engine(engine_type);
    let service = ScanService::new(engine);

    // 进度回调：每 1000 个文件输出一次
    let progress = |p: &ScanProgress| {
        if p.files_scanned % 1000 == 0 && p.files_scanned > 0 {
            eprintln!(
                "[扫描中] 文件 {} | 目录 {} | 已扫描 {} | 当前：{}",
                p.files_scanned,
                p.dirs_scanned,
                crate::domain::value_objects::ByteSize(p.bytes_scanned),
                p.current_path
            );
        }
    };

    eprintln!("开始扫描：{}", path.display());
    let (root, stats) = service.scan(path.clone(), &options, Some(&progress), None)?;

    // 输出统计摘要
    eprintln!();
    eprintln!("========== 扫描结果 ==========");
    eprintln!("总文件数：{}", stats.total_files);
    eprintln!("总目录数：{}", stats.total_dirs);
    eprintln!("总大小：{}", stats.total_size);
    eprintln!("扫描错误：{} 个", stats.error_count);
    eprintln!("耗时：{} ms", stats.elapsed_ms);
    eprintln!("==============================");
    eprintln!();

    // 卷级对账：非卷根扫描时 reconcile 返回 None，保持原输出不变
    if let Some(r) = crate::infrastructure::reconcile(&path, stats.total_size.bytes(), options.apparent_size) {
        emit_volume_reconciliation(&r);
    }

    // 根据输出格式生成报表
    output::emit_reports(args, &root, &stats)?;

    // ── 保存到历史数据库 ──
    if args.history_save {
        save_to_history(args, &path, &root, stats.elapsed_ms)?;
    }

    // ── 显示历史趋势 ──
    if args.history {
        display_history(args, &path)?;
    }

    Ok(())
}

/// 输出卷级对账（仅卷根扫描时调用）
fn emit_volume_reconciliation(r: &crate::infrastructure::VolumeReconciliation) {
    use crate::domain::value_objects::ByteSize;

    eprintln!("========== 卷级对账 ==========");
    eprintln!("卷：{}", r.volume_root);
    eprintln!(
        "总容量 {} | 已用 {} | 空闲 {}",
        ByteSize(r.total_bytes),
        ByteSize(r.used_bytes),
        ByteSize(r.free_bytes),
    );
    eprintln!("本次计入 {}（口径：{}）", ByteSize(r.accounted_bytes), r.basis_label());
    eprintln!(
        "{}差额 {}（覆盖率 {:.1}%）",
        r.gap_label(),
        ByteSize(r.gap_abs()),
        r.coverage_percent(),
    );
    if r.total_unreadable > 0 {
        eprintln!("不可读目录：{} 个", r.total_unreadable);
        const MAX_SHOW: usize = 20;
        for e in r.unreadable.iter().take(MAX_SHOW) {
            eprintln!("  - {}（{}）", e.path, e.reason);
        }
        let shown = r.unreadable.len().min(MAX_SHOW);
        if r.total_unreadable > shown {
            eprintln!("  ... 另有 {} 个（完整清单见 GUI 概览页）", r.total_unreadable - shown);
        }
    }
    eprintln!("说明：差额不等于扫描出错；卷已用空间还含元数据、卷影副本、权限拒绝或独占打开的系统文件，硬链接重复计数会使计入偏大。");
    eprintln!("==============================");
    eprintln!();
}

/// 保存扫描结果到历史数据库
fn save_to_history(args: &CliArgs, path: &Path, root: &crate::domain::FileNode, elapsed_ms: u64) -> Result<()> {
    let storage = open_history(args)?;
    let (snapshot, categories, dirs) = TrendService::build_snapshot(path, root, elapsed_ms);
    let scan_id = storage
        .save_snapshot(&snapshot, &categories, &dirs)
        .map_err(|e| crate::domain::DomainError::ScanFailed(format!("保存历史失败：{e}")))?;
    eprintln!("历史已保存（ID: {scan_id}）");
    Ok(())
}

/// 显示扫描历史趋势
fn display_history(args: &CliArgs, path: &Path) -> Result<()> {
    let storage = open_history(args)?;
    let path_str = path.to_string_lossy().to_string();

    let snapshots = storage
        .list_snapshots(&path_str)
        .map_err(|e| crate::domain::DomainError::ScanFailed(format!("读取历史失败：{e}")))?;

    if snapshots.is_empty() {
        eprintln!("暂无 [{}] 的扫描历史", path_str);
        return Ok(());
    }

    eprintln!("\n========== 扫描历史趋势 ==========");
    eprintln!("路径：{}", path_str);
    eprintln!("扫描次数：{}", snapshots.len());
    eprintln!();

    if snapshots.len() >= 2 {
        let first = snapshots.first().unwrap();
        let last = snapshots.last().unwrap();
        let growth = last.total_size.saturating_sub(first.total_size);
        let pct = if first.total_size > 0 {
            (growth as f64 / first.total_size as f64) * 100.0
        } else {
            0.0
        };
        eprintln!(
            "总增长：{}（{:.1}%）",
            crate::domain::value_objects::ByteSize(growth),
            pct,
        );
        eprintln!("首次扫描：{}", first.scanned_at.format("%Y-%m-%d %H:%M"));
        eprintln!("最近扫描：{}", last.scanned_at.format("%Y-%m-%d %H:%M"));
        eprintln!();
    }

    eprintln!(
        "{:<4} {:<20} {:>12} {:>10} {:>10}",
        "序号", "扫描时间", "总大小", "文件数", "耗时(ms)"
    );
    eprintln!("{}", "-".repeat(60));
    for (i, s) in snapshots.iter().enumerate() {
        eprintln!(
            "{:<4} {:<20} {:>12} {:>10} {:>10}",
            i + 1,
            s.scanned_at.format("%Y-%m-%d %H:%M"),
            crate::domain::value_objects::ByteSize(s.total_size),
            s.total_files,
            s.elapsed_ms,
        );
    }
    eprintln!();

    Ok(())
}

/// 根据引擎类型创建扫描引擎
#[cfg(not(target_os = "windows"))]
fn create_engine(engine_type: ScanEngineType) -> Arc<dyn crate::domain::scan_engine::ScanEngine> {
    // 非 Windows 平台只支持 Fs 引擎
    Arc::new(FsScanEngine::new())
}

/// 根据引擎类型创建扫描引擎
#[cfg(target_os = "windows")]
fn create_engine(engine_type: ScanEngineType) -> Arc<dyn crate::domain::scan_engine::ScanEngine> {
    // Auto 类型已在 run() 中预先解析，此处不会出现
    match engine_type {
        ScanEngineType::Auto | ScanEngineType::Fs => {
            tracing::info!("使用 FsScanEngine（文件系统遍历）");
            Arc::new(FsScanEngine::new())
        },
        ScanEngineType::Mft => {
            tracing::info!("使用 MFT 直接读取引擎");
            Arc::new(MftScanEngine::new())
        },
        ScanEngineType::Usn => {
            tracing::info!("使用 USN Journal 增量引擎");
            Arc::new(UsnScanEngine::new())
        },
    }
}

/// 打开历史数据库
fn open_history(args: &CliArgs) -> Result<HistoryStorage> {
    if let Some(db_path) = &args.history_path {
        HistoryStorage::open(db_path)
            .map_err(|e| crate::domain::DomainError::ScanFailed(format!("打开历史数据库失败：{e}")))
    } else {
        HistoryStorage::open_default()
            .map_err(|e| crate::domain::DomainError::ScanFailed(format!("打开历史数据库失败：{e}")))
    }
}
