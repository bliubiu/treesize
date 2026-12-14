//! 同步服务：对比 → 生成计划 → 按计划执行，并汇总报告。
//!
//! 领域层负责"做什么"，本层负责"先算账再动手"：预检目标卷可用空间、
//! 把安全阀错误翻译成 `DomainError::SyncBlocked`，执行时逐条回调供 CLI 写审计日志、
//! GUI 刷新进度。

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use super::dir_diff_service::{default_walk_options, DirDiffRequest, DirDiffService};
use crate::domain::diff::{CompareOptions, WalkOptions};
use crate::domain::sync::{
    build_plan, ExecuteOptions, GuardError, OnError, OpResult, PlannedOp, SyncMode, SyncPlan, SyncReport, SyncSink,
};
use crate::domain::{DomainError, Result};
use crate::infrastructure::volume_usage::free_bytes_at;

/// 生成计划所需的输入
#[derive(Debug, Clone)]
pub struct SyncPlanRequest {
    pub source: PathBuf,
    pub target: PathBuf,
    pub mode: SyncMode,
    pub policy: crate::domain::sync::SafetyPolicy,
    pub walk: WalkOptions,
    pub options: CompareOptions,
}

impl SyncPlanRequest {
    pub fn new(source: impl Into<PathBuf>, target: impl Into<PathBuf>, mode: SyncMode) -> Self {
        Self {
            source: source.into(),
            target: target.into(),
            mode,
            policy: crate::domain::sync::SafetyPolicy::default(),
            walk: default_walk_options(),
            options: CompareOptions::default(),
        }
    }
}

/// 同步服务
pub struct SyncService {
    dir_diff: DirDiffService,
}

impl SyncService {
    pub fn new(dir_diff: DirDiffService) -> Self { Self { dir_diff } }

    /// 对比并生成计划（不写盘）
    pub fn plan(&self, request: &SyncPlanRequest) -> Result<SyncPlan> {
        let diff = if request.target.exists() {
            self.dir_diff.compare(&DirDiffRequest {
                left_root: request.source.clone(),
                right_root: request.target.clone(),
                walk: request.walk.clone(),
                options: request.options,
            })?
        } else {
            tracing::info!(target: "treesize::sync", "目标目录尚不存在，按空目录生成计划：{}", request.target.display());
            self.dir_diff.compare_with_missing_right(&DirDiffRequest {
                left_root: request.source.clone(),
                right_root: request.target.clone(),
                walk: request.walk.clone(),
                options: request.options,
            })?
        };
        let available = free_bytes_at(&request.target);
        build_plan(
            &request.source,
            &request.target,
            &diff,
            request.mode,
            request.policy,
            available,
        )
        .map_err(guard_to_error)
    }

    /// 按计划执行；`audit` 每条动作回调一次（用于 JSONL 审计与进度）
    pub fn execute(
        &self,
        plan: &SyncPlan,
        sink: &dyn SyncSink,
        options: ExecuteOptions,
        cancel: &AtomicBool,
        mut audit: Option<&mut dyn FnMut(&OpResult)>,
    ) -> SyncReport {
        let started = Instant::now();
        let mut report = SyncReport::default();

        for op in &plan.ops {
            if cancel.load(Ordering::Relaxed) {
                report.stopped_early = true;
                tracing::warn!(target: "treesize::sync", "同步被用户取消，剩余动作未执行");
                break;
            }
            let result = run_op(sink, op, options.verify);
            let entry = OpResult {
                rel: op.rel.clone(),
                action: op.action.label(),
                ok: result.is_ok(),
                bytes: result
                    .as_ref()
                    .map(|(bytes, _)| *bytes)
                    .unwrap_or_else(|_| op.source_size),
                error: result.as_ref().err().map(|e| e.to_string()),
                elapsed_ms: result.as_ref().map(|(_, ms)| *ms).unwrap_or(0),
            };
            match &result {
                Ok(_) => match op.action {
                    crate::domain::sync::SyncAction::CopyFile { .. } => {
                        report.copied_files += 1;
                        report.copied_bytes = report.copied_bytes.saturating_add(entry.bytes);
                    },
                    crate::domain::sync::SyncAction::DeleteFile
                    | crate::domain::sync::SyncAction::DeleteDir
                    | crate::domain::sync::SyncAction::ReplaceTarget { .. } => {
                        report.deleted_items += 1;
                        report.deleted_bytes = report.deleted_bytes.saturating_add(entry.bytes);
                    },
                    crate::domain::sync::SyncAction::TouchFile => report.touched_files += 1,
                    crate::domain::sync::SyncAction::CreateDir => {},
                },
                Err(err) => {
                    report.failed += 1;
                    tracing::error!(
                        target: "treesize::sync",
                        "动作失败 rel={} action={} err={}",
                        op.rel.display(),
                        entry.action,
                        err
                    );
                },
            }
            if let Some(callback) = audit.as_mut() {
                callback(&entry);
            }
            report.results.push(entry);

            if result.is_err() && options.on_error == OnError::Stop {
                report.stopped_early = true;
                break;
            }
        }

        report.elapsed_ms = started.elapsed().as_millis() as u64;
        report
    }
}

fn run_op(sink: &dyn SyncSink, op: &PlannedOp, verify: bool) -> Result<(u64, u64)> {
    let started = Instant::now();
    let bytes = match op.action {
        crate::domain::sync::SyncAction::ReplaceTarget { target_is_dir } => {
            sink.replace_target(&op.rel, target_is_dir)?
        },
        crate::domain::sync::SyncAction::CreateDir => {
            sink.ensure_dir(&op.rel)?;
            0
        },
        crate::domain::sync::SyncAction::CopyFile { .. } => sink.copy_file(&op.rel, None, verify)?,
        crate::domain::sync::SyncAction::TouchFile => {
            sink.touch_file(&op.rel, None)?;
            0
        },
        crate::domain::sync::SyncAction::DeleteFile => sink.delete_file(&op.rel)?,
        crate::domain::sync::SyncAction::DeleteDir => sink.delete_dir(&op.rel)?,
    };
    Ok((bytes, started.elapsed().as_millis() as u64))
}

fn guard_to_error(err: GuardError) -> DomainError { DomainError::SyncBlocked(err.to_string()) }

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::sync::Mutex;

    use super::*;
    use crate::domain::sync::SyncAction;
    use crate::infrastructure::fs_entry_source::FsEntrySource;
    use crate::infrastructure::hashing::Blake3Hasher;

    fn dir_diff() -> DirDiffService {
        DirDiffService::new(std::sync::Arc::new(FsEntrySource), std::sync::Arc::new(Blake3Hasher))
    }

    fn base(tag: &str) -> PathBuf {
        let base = std::env::temp_dir().join(format!("treesize-syncsvc-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        base
    }

    struct RecordingSink {
        calls: Mutex<Vec<String>>,
    }

    impl RecordingSink {
        fn new() -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
            }
        }
    }

    impl SyncSink for RecordingSink {
        fn ensure_dir(&self, rel: &Path) -> Result<()> {
            self.calls.lock().unwrap().push(format!("mkdir:{}", rel.display()));
            Ok(())
        }

        fn copy_file(&self, rel: &Path, _mtime: Option<std::time::SystemTime>, _verify: bool) -> Result<u64> {
            self.calls.lock().unwrap().push(format!("copy:{}", rel.display()));
            Ok(7)
        }

        fn touch_file(&self, rel: &Path, _mtime: Option<std::time::SystemTime>) -> Result<()> {
            self.calls.lock().unwrap().push(format!("touch:{}", rel.display()));
            Ok(())
        }

        fn delete_file(&self, rel: &Path) -> Result<u64> {
            self.calls.lock().unwrap().push(format!("rm:{}", rel.display()));
            Ok(3)
        }

        fn delete_dir(&self, rel: &Path) -> Result<u64> {
            self.calls.lock().unwrap().push(format!("rmdir:{}", rel.display()));
            Ok(0)
        }

        fn replace_target(&self, rel: &Path, _dir: bool) -> Result<u64> {
            self.calls.lock().unwrap().push(format!("replace:{}", rel.display()));
            Ok(0)
        }
    }

    #[test]
    fn plan_from_real_diff_and_execute_counts() {
        let base = base("plan");
        let src = base.join("src");
        let dst = base.join("dst");
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::create_dir_all(&dst).unwrap();
        fs::write(src.join("a.txt"), b"aaaa").unwrap();
        fs::write(src.join("sub").join("b.txt"), b"bb").unwrap();
        fs::write(dst.join("gone.txt"), b"cccc").unwrap();

        let service = SyncService::new(dir_diff());
        let request = SyncPlanRequest::new(&src, &dst, SyncMode::Mirror);
        let plan = service.plan(&request).unwrap();
        assert_eq!(plan.summary.copy_files, 2);
        assert_eq!(plan.summary.create_dirs, 1);
        assert_eq!(plan.summary.delete_files, 1);

        let sink = RecordingSink::new();
        let cancel = AtomicBool::new(false);
        let report = service.execute(&plan, &sink, ExecuteOptions::default(), &cancel, None);
        assert!(report.success());
        assert_eq!(report.copied_files, 2);
        assert_eq!(report.copied_bytes, 14); // 假 sink 每次返回 7 字节 × 2
        assert_eq!(report.deleted_items, 1);
        let calls = sink.calls.lock().unwrap().clone();
        let mkdir = calls.iter().position(|c| c == "mkdir:sub").unwrap();
        let copy = calls.iter().position(|c| c.starts_with("copy:")).unwrap();
        let rm = calls.iter().position(|c| c.starts_with("rm:")).unwrap();
        assert!(mkdir < copy && copy < rm, "顺序应为建目录→复制→删除：{calls:?}");
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn guard_error_maps_to_sync_blocked() {
        let base = base("guard");
        let src = base.join("src");
        let dst = base.join("dst");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dst).unwrap();
        fs::write(dst.join("keep.txt"), b"x").unwrap();

        let service = SyncService::new(dir_diff());
        let request = SyncPlanRequest::new(&src, &dst, SyncMode::Mirror);
        let err = service.plan(&request).unwrap_err();
        assert!(matches!(err, DomainError::SyncBlocked(_)), "{err}");
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn stop_on_first_error() {
        struct FailingSink;
        impl SyncSink for FailingSink {
            fn ensure_dir(&self, _rel: &Path) -> Result<()> { Ok(()) }
            fn copy_file(&self, rel: &Path, _m: Option<std::time::SystemTime>, _v: bool) -> Result<u64> {
                Err(DomainError::SyncFailed(format!("故意失败 {}", rel.display())))
            }
            fn touch_file(&self, _rel: &Path, _m: Option<std::time::SystemTime>) -> Result<()> { Ok(()) }
            fn delete_file(&self, _rel: &Path) -> Result<u64> { Ok(0) }
            fn delete_dir(&self, _rel: &Path) -> Result<u64> { Ok(0) }
            fn replace_target(&self, _rel: &Path, _d: bool) -> Result<u64> { Ok(0) }
        }

        let plan = SyncPlan {
            source: PathBuf::from("s"),
            target: PathBuf::from("t"),
            mode: SyncMode::Update,
            ops: vec![
                crate::domain::sync::PlannedOp {
                    rel: PathBuf::from("a.txt"),
                    action: SyncAction::CopyFile { overwrite: false },
                    source_size: 1,
                    target_size: 0,
                    risk: crate::domain::sync::RiskLevel::Normal,
                    note: None,
                },
                crate::domain::sync::PlannedOp {
                    rel: PathBuf::from("b.txt"),
                    action: SyncAction::CopyFile { overwrite: false },
                    source_size: 1,
                    target_size: 0,
                    risk: crate::domain::sync::RiskLevel::Normal,
                    note: None,
                },
            ],
            conflicts: vec![],
            summary: Default::default(),
            source_entries: 2,
            target_entries: 0,
        };
        let service = SyncService::new(dir_diff());
        let cancel = AtomicBool::new(false);
        let report = service.execute(
            &plan,
            &FailingSink,
            ExecuteOptions {
                on_error: OnError::Stop,
                verify: false,
            },
            &cancel,
            None,
        );
        assert_eq!(report.results.len(), 1);
        assert!(report.stopped_early);
        assert!(!report.success());
    }

    #[test]
    fn cancel_prevents_remaining_ops() {
        let base = base("cancel");
        let src = base.join("src");
        let dst = base.join("dst");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dst).unwrap();
        fs::write(src.join("a.txt"), b"a").unwrap();
        let service = SyncService::new(dir_diff());
        let plan = service
            .plan(&SyncPlanRequest::new(&src, &dst, SyncMode::Update))
            .unwrap();
        let sink = RecordingSink::new();
        let cancel = AtomicBool::new(true);
        let report = service.execute(&plan, &sink, ExecuteOptions::default(), &cancel, None);
        assert!(report.stopped_early);
        assert_eq!(report.results.len(), 0);
        assert!(sink.calls.lock().unwrap().is_empty());
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn audit_callback_sees_each_op() {
        let base = base("audit");
        let src = base.join("src");
        let dst = base.join("dst");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dst).unwrap();
        fs::write(src.join("a.txt"), b"a").unwrap();
        let service = SyncService::new(dir_diff());
        let plan = service
            .plan(&SyncPlanRequest::new(&src, &dst, SyncMode::Update))
            .unwrap();
        let sink = RecordingSink::new();
        let cancel = AtomicBool::new(false);
        let mut seen = 0usize;
        let mut cb = |_r: &OpResult| seen += 1;
        let report = service.execute(&plan, &sink, ExecuteOptions::default(), &cancel, Some(&mut cb));
        assert_eq!(seen, report.results.len());
        fs::remove_dir_all(&base).unwrap();
    }
}
