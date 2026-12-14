//! 同步（Update / Mirror）的领域模型与计划生成
//!
//! 计划阶段是纯函数：输入对比结果与安全策略，输出可枚举、可复核的动作清单，**不碰磁盘**。
//! 执行阶段只按计划逐条落地，不重新判定差异——否则会出现"看了计划、执行时又变"。
//!
//! 不做 Two-way：需要持久化上次同步状态，属于另一个产品；理由见 `docs/08`。

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::diff::{DirDiffResult, DirEntryDiff, EntryKind, EntryState};
use super::error::Result;

/// 同步模式
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SyncMode {
    /// 只补新增与变更，**从不删除**
    Update,
    /// 使目标与源一致，含删除
    Mirror,
}

impl SyncMode {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Update => "update",
            Self::Mirror => "mirror",
        }
    }

    pub fn is_mirror(&self) -> bool { *self == Self::Mirror }
}

/// 删除策略
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeleteMode {
    /// 进回收站（默认，可还原；网络盘可能不支持）
    Trash,
    /// 永久删除（必须显式开启）
    Permanent,
}

impl DeleteMode {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Trash => "trash",
            Self::Permanent => "permanent",
        }
    }
}

/// 冲突裁决
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConflictPolicy {
    /// 默认：跳过并计为冲突
    Skip,
    /// 目标端更新时仍以源覆盖
    NewerWins,
}

impl ConflictPolicy {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Skip => "skip",
            Self::NewerWins => "newer-wins",
        }
    }
}

/// 安全策略（对应 `docs/08` 7.4 安全阀）
#[derive(Debug, Clone, Copy)]
pub struct SafetyPolicy {
    /// 源为空时是否放行（默认拒绝，防止盘未挂载清空目标）
    pub allow_empty_source: bool,
    /// 删除比例超过阈值时是否放行
    pub force: bool,
    /// 类型冲突（一侧文件一侧目录）是否允许先删后建
    pub allow_type_replace: bool,
    pub conflict: ConflictPolicy,
}

impl Default for SafetyPolicy {
    fn default() -> Self {
        Self {
            allow_empty_source: false,
            force: false,
            allow_type_replace: false,
            conflict: ConflictPolicy::Skip,
        }
    }
}

/// 单个计划动作
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SyncAction {
    /// 类型冲突时先删除目标（目录递归），再由后续动作建成源的类型
    ReplaceTarget { target_is_dir: bool },
    /// 自顶向下建目录
    CreateDir,
    /// 复制文件；`overwrite` 表示目标已存在（覆盖前先进回收站/备份）
    CopyFile { overwrite: bool },
    /// 仅回设修改时间（内容已确认一致）
    TouchFile,
    /// 删除目标多余文件
    DeleteFile,
    /// 删除目标多余目录（子项已先删）
    DeleteDir,
}

impl SyncAction {
    pub fn label(&self) -> String {
        match self {
            Self::ReplaceTarget { target_is_dir: true } => "删除目录后建文件".into(),
            Self::ReplaceTarget { target_is_dir: false } => "删除文件后建目录".into(),
            Self::CreateDir => "建目录".into(),
            Self::CopyFile { overwrite: false } => "复制".into(),
            Self::CopyFile { overwrite: true } => "覆盖".into(),
            Self::TouchFile => "更新时间".into(),
            Self::DeleteFile => "删除文件".into(),
            Self::DeleteDir => "删除目录".into(),
        }
    }

    /// 执行阶段（越小越先执行）
    pub fn phase(&self) -> u8 {
        match self {
            Self::ReplaceTarget { .. } => 0,
            Self::CreateDir => 1,
            Self::CopyFile { .. } | Self::TouchFile => 2,
            Self::DeleteFile => 3,
            Self::DeleteDir => 4,
        }
    }

    pub fn is_delete(&self) -> bool { matches!(self, Self::DeleteFile | Self::DeleteDir | Self::ReplaceTarget { .. }) }
}

/// 风险级别（供界面高亮）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RiskLevel {
    Normal,
    /// 会覆盖或删除目标内容
    Destructive,
    /// 超过安全阈值，必须 --force
    RequiresForce,
}

impl RiskLevel {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Normal => "普通",
            Self::Destructive => "破坏性",
            Self::RequiresForce => "需 --force",
        }
    }
}

/// 一条计划动作
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlannedOp {
    pub rel: PathBuf,
    pub action: SyncAction,
    /// 源侧大小（复制/覆盖时为待写字节）
    pub source_size: u64,
    /// 目标侧大小（删除/覆盖时为将失效字节）
    pub target_size: u64,
    pub risk: RiskLevel,
    pub note: Option<String>,
}

/// 计划中保留但未处理的冲突项
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConflictItem {
    pub rel: PathBuf,
    pub state: EntryState,
    pub detail: String,
}

/// 计划汇总
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct PlanSummary {
    pub create_dirs: usize,
    pub copy_files: usize,
    pub copy_bytes: u64,
    pub touch_files: usize,
    pub delete_files: usize,
    pub delete_dirs: usize,
    pub delete_bytes: u64,
    pub replace_types: usize,
    pub conflicts: usize,
    /// Update 模式下保留的"仅目标"条目
    pub untouched_target: usize,
    /// 删除数量是否超过安全阈值（计划里会标注需 --force）
    pub deletes_require_force: bool,
}

impl PlanSummary {
    pub fn total_ops(&self) -> usize {
        self.create_dirs
            + self.copy_files
            + self.touch_files
            + self.delete_files
            + self.delete_dirs
            + self.replace_types
    }

    pub fn delete_count(&self) -> usize { self.delete_files + self.delete_dirs + self.replace_types }
}

/// 同步计划
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncPlan {
    pub source: PathBuf,
    pub target: PathBuf,
    pub mode: SyncMode,
    pub ops: Vec<PlannedOp>,
    pub conflicts: Vec<ConflictItem>,
    pub summary: PlanSummary,
    /// 源侧条目数（含文件与目录），用于"源为空"溯源
    pub source_entries: usize,
    pub target_entries: usize,
}

impl SyncPlan {
    pub fn is_empty(&self) -> bool { self.ops.is_empty() }

    /// 按勾选结果裁剪计划（GUI 逐条取消勾选）
    pub fn select(&self, keep: &[bool]) -> Self {
        let ops: Vec<PlannedOp> = self
            .ops
            .iter()
            .enumerate()
            .filter(|(index, _)| keep.get(*index).copied().unwrap_or(true))
            .map(|(_, op)| op.clone())
            .collect();
        let mut next = self.clone();
        next.ops = ops;
        let untouched = next.summary.untouched_target;
        next.summary = summarize(&next.ops, &next.conflicts, untouched);
        next
    }
}

/// 安全阀错误：命中即拒绝生成计划
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum GuardError {
    #[error("源目录为空（0 个条目），可能是盘未挂载或路径写错；确认无误后加 --allow-empty-source")]
    EmptySource,

    #[error("源与目标路径相互包含，拒绝同步：{0}")]
    NestedRoots(String),

    #[error("待复制 {need} 字节，超过目标可用空间 {available} 字节")]
    InsufficientSpace { need: u64, available: u64 },

    #[error("需删除 {deletes} 项，超过安全阈值 {threshold}（目标共 {target_entries} 条）；确认后加 --force")]
    DeleteRatio {
        deletes: usize,
        threshold: usize,
        target_entries: usize,
    },

    #[error("存在 {count} 处类型冲突（一侧文件、一侧目录），镜像默认拒绝；确认后加 --allow-type-replace")]
    TypeConflict { count: usize },
}

/// 生成同步计划（纯函数，零写入）
pub fn build_plan(
    source: &Path,
    target: &Path,
    diff: &DirDiffResult,
    mode: SyncMode,
    policy: SafetyPolicy,
    available_space: Option<u64>,
) -> std::result::Result<SyncPlan, GuardError> {
    check_roots(source, target)?;

    let source_entries = diff.entries.iter().filter(|e| e.left.is_some()).count();
    let target_entries = diff.entries.iter().filter(|e| e.right.is_some()).count();

    if source_entries == 0 && target_entries > 0 && !policy.allow_empty_source {
        return Err(GuardError::EmptySource);
    }

    let mut ops: Vec<PlannedOp> = Vec::new();
    let mut conflicts: Vec<ConflictItem> = Vec::new();
    let mut untouched_target = 0usize;
    let mut type_conflicts = 0usize;

    for entry in &diff.entries {
        match entry.state {
            EntryState::Same | EntryState::Skipped => {},
            EntryState::LeftOnly => plan_left_only(entry, &mut ops, &mut conflicts),
            EntryState::RightOnly => {
                if mode.is_mirror() {
                    plan_right_only_delete(entry, &mut ops);
                } else {
                    untouched_target += 1;
                }
            },
            EntryState::ContentDifferent => plan_content_diff(entry, mode, policy, &mut ops, &mut conflicts),
            EntryState::MetaDifferent => plan_meta_diff(entry, &mut ops),
            EntryState::TypeConflict => {
                if mode.is_mirror() && policy.allow_type_replace {
                    plan_type_replace(entry, &mut ops);
                } else {
                    type_conflicts += 1;
                    conflicts.push(conflict_of(entry, "类型冲突：一侧文件、一侧目录"));
                }
            },
            EntryState::Unreadable => conflicts.push(conflict_of(entry, "条目无法读取，已跳过")),
        }
    }

    if type_conflicts > 0 {
        return Err(GuardError::TypeConflict { count: type_conflicts });
    }

    sort_ops(&mut ops);

    let sum = summarize(&ops, &conflicts, untouched_target);
    if sum.copy_bytes > 0 {
        if let Some(available) = available_space {
            if sum.copy_bytes > available {
                return Err(GuardError::InsufficientSpace {
                    need: sum.copy_bytes,
                    available,
                });
            }
        }
    }

    let threshold = delete_threshold(target_entries);
    let deletes = sum.delete_count();
    if deletes > threshold && !policy.force {
        return Err(GuardError::DeleteRatio {
            deletes,
            threshold,
            target_entries,
        });
    }
    let mut summary = sum;
    summary.deletes_require_force = deletes > threshold;

    Ok(SyncPlan {
        source: source.to_path_buf(),
        target: target.to_path_buf(),
        mode,
        ops,
        conflicts,
        summary,
        source_entries,
        target_entries,
    })
}

/// 删除比例阈值：max(20, 目标条目数的 5%)
pub fn delete_threshold(target_entries: usize) -> usize { (target_entries * 5 / 100).max(20) }

fn check_roots(source: &Path, target: &Path) -> std::result::Result<(), GuardError> {
    if source == target {
        return Err(GuardError::NestedRoots("源与目标为同一路径".into()));
    }
    if target.starts_with(source) {
        return Err(GuardError::NestedRoots(format!(
            "目标 {} 位于源 {} 之下",
            target.display(),
            source.display()
        )));
    }
    if source.starts_with(target) {
        return Err(GuardError::NestedRoots(format!(
            "源 {} 位于目标 {} 之下",
            source.display(),
            target.display()
        )));
    }
    Ok(())
}

fn plan_left_only(entry: &DirEntryDiff, ops: &mut Vec<PlannedOp>, conflicts: &mut Vec<ConflictItem>) {
    let Some(left) = &entry.left else { return };
    match left.kind {
        EntryKind::Dir => ops.push(op(entry, SyncAction::CreateDir, 0, 0, RiskLevel::Normal)),
        EntryKind::File => ops.push(op(
            entry,
            SyncAction::CopyFile { overwrite: false },
            left.size,
            0,
            RiskLevel::Normal,
        )),
        EntryKind::Link => conflicts.push(conflict_of(entry, "符号链接暂不支持同步")),
    }
}

fn plan_right_only_delete(entry: &DirEntryDiff, ops: &mut Vec<PlannedOp>) {
    let Some(right) = &entry.right else { return };
    match right.kind {
        EntryKind::Dir => ops.push(op(entry, SyncAction::DeleteDir, 0, right.size, RiskLevel::Destructive)),
        EntryKind::File => ops.push(op(entry, SyncAction::DeleteFile, 0, right.size, RiskLevel::Destructive)),
        EntryKind::Link => {
            // 链接不跟随，镜像也不删除链接本身，避免误删指向目标的联接点
        },
    }
}

fn plan_content_diff(
    entry: &DirEntryDiff,
    mode: SyncMode,
    policy: SafetyPolicy,
    ops: &mut Vec<PlannedOp>,
    conflicts: &mut Vec<ConflictItem>,
) {
    let (Some(left), Some(right)) = (&entry.left, &entry.right) else {
        return;
    };
    if left.kind != EntryKind::File || right.kind != EntryKind::File {
        return;
    }

    let right_newer = matches!((left.mtime_ms, right.mtime_ms), (Some(l), Some(r)) if r > l);
    let mtime_unknown = left.mtime_ms.is_none() || right.mtime_ms.is_none();

    if mode == SyncMode::Update && (right_newer || mtime_unknown) && policy.conflict == ConflictPolicy::Skip {
        let detail = if right_newer {
            "目标端更新，Update 不覆盖（可用 --conflict=newer-wins）"
        } else {
            "修改时间不可判定，已跳过"
        };
        conflicts.push(conflict_of(entry, detail));
        return;
    }

    let risk = if mode.is_mirror() && right_newer {
        RiskLevel::Destructive
    } else {
        RiskLevel::Normal
    };
    let note = if mode.is_mirror() && right_newer {
        Some("目标端更新，镜像以源覆盖".to_string())
    } else if mtime_unknown {
        Some("修改时间不可判定，按源覆盖".to_string())
    } else {
        None
    };
    ops.push(PlannedOp {
        rel: entry.rel.clone(),
        action: SyncAction::CopyFile { overwrite: true },
        source_size: left.size,
        target_size: right.size,
        risk,
        note,
    });
}

fn plan_meta_diff(entry: &DirEntryDiff, ops: &mut Vec<PlannedOp>) {
    let (Some(left), Some(right)) = (&entry.left, &entry.right) else {
        return;
    };
    if left.kind != EntryKind::File || right.kind != EntryKind::File {
        return;
    }
    // 大小相同、时间不同：mtime 口径下内容未校验，按源覆盖最稳妥
    ops.push(PlannedOp {
        rel: entry.rel.clone(),
        action: SyncAction::CopyFile { overwrite: true },
        source_size: left.size,
        target_size: right.size,
        risk: RiskLevel::Normal,
        note: Some("大小相同、时间不同，按源覆盖".into()),
    });
}

fn plan_type_replace(entry: &DirEntryDiff, ops: &mut Vec<PlannedOp>) {
    let (Some(left), Some(right)) = (&entry.left, &entry.right) else {
        return;
    };
    ops.push(PlannedOp {
        rel: entry.rel.clone(),
        action: SyncAction::ReplaceTarget {
            target_is_dir: right.kind == EntryKind::Dir,
        },
        source_size: left.size,
        target_size: right.size,
        risk: RiskLevel::RequiresForce,
        note: Some("类型冲突，先删除目标再按源类型重建".into()),
    });
    match left.kind {
        EntryKind::Dir => ops.push(op(entry, SyncAction::CreateDir, 0, 0, RiskLevel::Normal)),
        EntryKind::File => ops.push(op(
            entry,
            SyncAction::CopyFile { overwrite: true },
            left.size,
            0,
            RiskLevel::Normal,
        )),
        EntryKind::Link => {},
    }
}

fn op(entry: &DirEntryDiff, action: SyncAction, source_size: u64, target_size: u64, risk: RiskLevel) -> PlannedOp {
    PlannedOp {
        rel: entry.rel.clone(),
        action,
        source_size,
        target_size,
        risk,
        note: None,
    }
}

fn conflict_of(entry: &DirEntryDiff, detail: impl Into<String>) -> ConflictItem {
    ConflictItem {
        rel: entry.rel.clone(),
        state: entry.state,
        detail: detail.into(),
    }
}

fn summarize(ops: &[PlannedOp], conflicts: &[ConflictItem], untouched_target: usize) -> PlanSummary {
    let mut summary = PlanSummary {
        untouched_target,
        conflicts: conflicts.len(),
        ..Default::default()
    };
    for op in ops {
        match op.action {
            SyncAction::ReplaceTarget { .. } => {
                summary.replace_types += 1;
                summary.delete_bytes = summary.delete_bytes.saturating_add(op.target_size);
            },
            SyncAction::CreateDir => summary.create_dirs += 1,
            SyncAction::CopyFile { .. } => {
                summary.copy_files += 1;
                summary.copy_bytes = summary.copy_bytes.saturating_add(op.source_size);
            },
            SyncAction::TouchFile => summary.touch_files += 1,
            SyncAction::DeleteFile => {
                summary.delete_files += 1;
                summary.delete_bytes = summary.delete_bytes.saturating_add(op.target_size);
            },
            SyncAction::DeleteDir => summary.delete_dirs += 1,
        }
    }
    summary
}

/// 执行顺序：类型替换 → 建目录（浅到深）→ 复制/改时间 → 删文件 → 删目录（深到浅）
fn sort_ops(ops: &mut [PlannedOp]) {
    ops.sort_by(|a, b| {
        let phase_a = a.action.phase();
        let phase_b = b.action.phase();
        phase_a.cmp(&phase_b).then_with(|| {
            let depth_a = a.rel.components().count();
            let depth_b = b.rel.components().count();
            match phase_a {
                1 => depth_a.cmp(&depth_b).then_with(|| a.rel.cmp(&b.rel)),
                4 => depth_b.cmp(&depth_a).then_with(|| a.rel.cmp(&b.rel)),
                _ => a.rel.cmp(&b.rel),
            }
        })
    });
}

/// 执行侧选项
#[derive(Debug, Clone, Copy)]
pub struct ExecuteOptions {
    pub on_error: OnError,
    /// 复制完成后是否用哈希复核（慢，但可发现传输损坏）
    pub verify: bool,
}

impl Default for ExecuteOptions {
    fn default() -> Self {
        Self {
            on_error: OnError::Continue,
            verify: false,
        }
    }
}

/// 单条失败后的行为
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OnError {
    /// 继续执行其余动作，最终汇总非零
    Continue,
    /// 首条失败即停
    Stop,
}

impl OnError {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Continue => "continue",
            Self::Stop => "stop",
        }
    }
}

/// 单条执行结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpResult {
    pub rel: PathBuf,
    pub action: String,
    pub ok: bool,
    pub bytes: u64,
    pub error: Option<String>,
    pub elapsed_ms: u64,
}

/// 执行汇总
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SyncReport {
    pub results: Vec<OpResult>,
    pub copied_files: usize,
    pub deleted_items: usize,
    pub touched_files: usize,
    pub failed: usize,
    pub copied_bytes: u64,
    pub deleted_bytes: u64,
    pub elapsed_ms: u64,
    /// 因 --on-error=stop 提前结束
    pub stopped_early: bool,
}

impl SyncReport {
    pub fn success(&self) -> bool { self.failed == 0 && !self.stopped_early }

    pub fn executed(&self) -> usize { self.results.len() }
}

/// 同步执行端口
///
/// 实现方持有源/目标根目录与删除策略；领域层只描述"做什么"。
pub trait SyncSink: Send + Sync {
    fn ensure_dir(&self, rel: &Path) -> Result<()>;

    fn copy_file(&self, rel: &Path, mtime: Option<SystemTime>, verify: bool) -> Result<u64>;

    fn touch_file(&self, rel: &Path, mtime: Option<SystemTime>) -> Result<()>;

    fn delete_file(&self, rel: &Path) -> Result<u64>;

    fn delete_dir(&self, rel: &Path) -> Result<u64>;

    /// 先删除目标（`target_is_dir` 决定递归方式），后续动作再建成源类型
    fn replace_target(&self, rel: &Path, target_is_dir: bool) -> Result<u64>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::diff::{DirDiffSummary, DirEntryDiff, EntryMeta};

    fn meta(kind: EntryKind, size: u64, mtime: Option<i64>) -> EntryMeta {
        EntryMeta {
            kind,
            size,
            mtime_ms: mtime,
        }
    }

    fn entry(rel: &str, state: EntryState, left: Option<EntryMeta>, right: Option<EntryMeta>) -> DirEntryDiff {
        DirEntryDiff {
            rel: PathBuf::from(rel),
            state,
            left,
            right,
            note: None,
            has_diff_below: false,
            diff_count_below: 0,
        }
    }

    fn diff(entries: Vec<DirEntryDiff>) -> DirDiffResult {
        let mut result = DirDiffResult {
            left_root: "L".into(),
            right_root: "R".into(),
            mode: "mtime".into(),
            entries,
            summary: DirDiffSummary::default(),
        };
        result.recount();
        result
    }

    fn plan(
        entries: Vec<DirEntryDiff>,
        mode: SyncMode,
        policy: SafetyPolicy,
    ) -> std::result::Result<SyncPlan, GuardError> {
        build_plan(
            Path::new("D:/src"),
            Path::new("E:/bak"),
            &diff(entries),
            mode,
            policy,
            None,
        )
    }

    fn file(state: EntryState, left_size: u64, left_mtime: i64, right_size: u64, right_mtime: i64) -> DirEntryDiff {
        entry(
            "f.txt",
            state,
            Some(meta(EntryKind::File, left_size, Some(left_mtime))),
            Some(meta(EntryKind::File, right_size, Some(right_mtime))),
        )
    }

    #[test]
    fn update_copies_new_and_changed_but_never_deletes() {
        let entries = vec![
            entry("dir", EntryState::LeftOnly, Some(meta(EntryKind::Dir, 0, None)), None),
            entry(
                "dir/new.txt",
                EntryState::LeftOnly,
                Some(meta(EntryKind::File, 10, Some(1))),
                None,
            ),
            entry(
                "changed.txt",
                EntryState::ContentDifferent,
                Some(meta(EntryKind::File, 3, Some(1))),
                Some(meta(EntryKind::File, 9, Some(0))),
            ),
            entry(
                "gone.txt",
                EntryState::RightOnly,
                None,
                Some(meta(EntryKind::File, 4, Some(1))),
            ),
        ];
        let plan = plan(entries, SyncMode::Update, SafetyPolicy::default()).unwrap();
        assert_eq!(plan.summary.copy_files, 2);
        assert_eq!(plan.summary.create_dirs, 1);
        assert_eq!(plan.summary.delete_files, 0);
        assert_eq!(plan.summary.untouched_target, 1);
        assert_eq!(plan.summary.conflicts, 0);
        assert_eq!(plan.summary.copy_bytes, 13);
        // 建目录必须排在复制之前
        assert_eq!(plan.ops[0].action, SyncAction::CreateDir);
    }

    #[test]
    fn update_conflicts_when_target_newer_unless_newer_wins() {
        let mut entries = vec![file(EntryState::ContentDifferent, 3, 1, 9, 100)];
        let skip_plan = plan(entries.clone(), SyncMode::Update, SafetyPolicy::default()).unwrap();
        assert_eq!(skip_plan.summary.copy_files, 0);
        assert_eq!(skip_plan.summary.conflicts, 1);
        assert!(skip_plan.conflicts[0].detail.contains("目标端更新"));

        let policy = SafetyPolicy {
            conflict: ConflictPolicy::NewerWins,
            ..Default::default()
        };
        let plan = plan(std::mem::take(&mut entries), SyncMode::Update, policy).unwrap();
        assert_eq!(plan.summary.copy_files, 1);
        assert_eq!(plan.summary.conflicts, 0);
    }

    #[test]
    fn mirror_deletes_target_only_entries() {
        let entries = vec![
            file(EntryState::ContentDifferent, 3, 1, 9, 100),
            entry(
                "gone.txt",
                EntryState::RightOnly,
                None,
                Some(meta(EntryKind::File, 4, Some(1))),
            ),
            entry(
                "gone_dir",
                EntryState::RightOnly,
                None,
                Some(meta(EntryKind::Dir, 0, None)),
            ),
        ];
        let plan = plan(entries, SyncMode::Mirror, SafetyPolicy::default()).unwrap();
        assert_eq!(plan.summary.copy_files, 1);
        assert_eq!(plan.summary.delete_files, 1);
        assert_eq!(plan.summary.delete_dirs, 1);
        assert_eq!(plan.summary.untouched_target, 0);
        assert_eq!(plan.summary.conflicts, 0);
        let delete = plan.ops.iter().find(|op| op.action == SyncAction::DeleteFile).unwrap();
        assert_eq!(delete.risk, RiskLevel::Destructive);
        // 覆盖目标端更新的文件属于破坏性动作
        let copy = plan
            .ops
            .iter()
            .find(|op| matches!(op.action, SyncAction::CopyFile { .. }))
            .unwrap();
        assert_eq!(copy.risk, RiskLevel::Destructive);
        assert!(copy.note.as_deref().unwrap().contains("镜像以源覆盖"));
    }

    #[test]
    fn type_conflict_blocks_mirror_until_allowed() {
        let entries = vec![entry(
            "node",
            EntryState::TypeConflict,
            Some(meta(EntryKind::Dir, 0, None)),
            Some(meta(EntryKind::File, 5, Some(1))),
        )];
        let err = plan(entries.clone(), SyncMode::Mirror, SafetyPolicy::default()).unwrap_err();
        assert_eq!(err, GuardError::TypeConflict { count: 1 });

        let policy = SafetyPolicy {
            allow_type_replace: true,
            ..Default::default()
        };
        let plan = plan(entries, SyncMode::Mirror, policy).unwrap();
        assert_eq!(plan.summary.replace_types, 1);
        assert_eq!(plan.ops[0].action, SyncAction::ReplaceTarget { target_is_dir: false });
        assert_eq!(plan.ops[1].action, SyncAction::CreateDir);
    }

    #[test]
    fn empty_source_is_blocked_by_default() {
        let entries = vec![entry(
            "gone.txt",
            EntryState::RightOnly,
            None,
            Some(meta(EntryKind::File, 4, Some(1))),
        )];
        let err = plan(entries.clone(), SyncMode::Mirror, SafetyPolicy::default()).unwrap_err();
        assert_eq!(err, GuardError::EmptySource);

        let policy = SafetyPolicy {
            allow_empty_source: true,
            ..Default::default()
        };
        let plan = plan(entries, SyncMode::Update, policy).unwrap();
        assert_eq!(plan.summary.untouched_target, 1);
    }

    #[test]
    fn nested_roots_are_rejected() {
        let result = build_plan(
            Path::new("D:/src"),
            Path::new("D:/src/sub"),
            &diff(vec![]),
            SyncMode::Update,
            SafetyPolicy::default(),
            None,
        );
        assert!(matches!(result, Err(GuardError::NestedRoots(_))));
        let result = build_plan(
            Path::new("D:/src/sub"),
            Path::new("D:/src"),
            &diff(vec![]),
            SyncMode::Update,
            SafetyPolicy::default(),
            None,
        );
        assert!(matches!(result, Err(GuardError::NestedRoots(_))));
    }

    #[test]
    fn delete_ratio_requires_force() {
        let mut entries: Vec<_> = (0..30)
            .map(|i| {
                entry(
                    &format!("gone{i}.txt"),
                    EntryState::RightOnly,
                    None,
                    Some(meta(EntryKind::File, 1, Some(1))),
                )
            })
            .collect();
        // 源端保留一个文件，避免先触发"源为空"保护
        entries.push(entry(
            "keep.txt",
            EntryState::LeftOnly,
            Some(meta(EntryKind::File, 1, Some(1))),
            None,
        ));
        let err = plan(entries.clone(), SyncMode::Mirror, SafetyPolicy::default()).unwrap_err();
        assert!(matches!(err, GuardError::DeleteRatio { deletes: 30, .. }));

        let policy = SafetyPolicy {
            force: true,
            ..Default::default()
        };
        let plan = plan(entries, SyncMode::Mirror, policy).unwrap();
        assert_eq!(plan.summary.delete_files, 30);
        assert!(plan.summary.deletes_require_force);
    }

    #[test]
    fn insufficient_space_is_rejected() {
        let entries = vec![entry(
            "big.bin",
            EntryState::LeftOnly,
            Some(meta(EntryKind::File, 100, Some(1))),
            None,
        )];
        let result = build_plan(
            Path::new("D:/src"),
            Path::new("E:/bak"),
            &diff(entries),
            SyncMode::Update,
            SafetyPolicy::default(),
            Some(50),
        );
        assert_eq!(
            result.unwrap_err(),
            GuardError::InsufficientSpace {
                need: 100,
                available: 50
            }
        );
    }

    #[test]
    fn creation_and_deletion_are_ordered_by_depth() {
        let entries = vec![
            entry("a", EntryState::LeftOnly, Some(meta(EntryKind::Dir, 0, None)), None),
            entry("a/b", EntryState::LeftOnly, Some(meta(EntryKind::Dir, 0, None)), None),
            entry("a/b/c", EntryState::LeftOnly, Some(meta(EntryKind::Dir, 0, None)), None),
            entry("x", EntryState::RightOnly, None, Some(meta(EntryKind::Dir, 0, None))),
            entry("x/y", EntryState::RightOnly, None, Some(meta(EntryKind::Dir, 0, None))),
            entry(
                "x/y/z",
                EntryState::RightOnly,
                None,
                Some(meta(EntryKind::Dir, 0, None)),
            ),
        ];
        let plan = plan(
            entries,
            SyncMode::Mirror,
            SafetyPolicy {
                force: true,
                ..Default::default()
            },
        )
        .unwrap();
        let creates: Vec<_> = plan
            .ops
            .iter()
            .filter(|op| op.action == SyncAction::CreateDir)
            .map(|op| op.rel.to_string_lossy().to_string())
            .collect();
        assert_eq!(creates, vec!["a", "a/b", "a/b/c"]);
        let deletes: Vec<_> = plan
            .ops
            .iter()
            .filter(|op| op.action == SyncAction::DeleteDir)
            .map(|op| op.rel.to_string_lossy().to_string())
            .collect();
        assert_eq!(deletes, vec!["x/y/z", "x/y", "x"]);
    }

    #[test]
    fn meta_difference_copies_to_ensure_content() {
        let entries = vec![file(EntryState::MetaDifferent, 5, 1, 5, 9)];
        let plan = plan(entries, SyncMode::Update, SafetyPolicy::default()).unwrap();
        assert_eq!(plan.summary.copy_files, 1);
        assert_eq!(plan.summary.copy_bytes, 5);
        assert!(plan.ops[0].note.as_deref().unwrap().contains("时间不同"));
    }

    #[test]
    fn select_filters_ops_and_recounts() {
        let entries = vec![
            entry(
                "a.txt",
                EntryState::LeftOnly,
                Some(meta(EntryKind::File, 1, Some(1))),
                None,
            ),
            entry(
                "b.txt",
                EntryState::LeftOnly,
                Some(meta(EntryKind::File, 2, Some(1))),
                None,
            ),
            entry(
                "c.txt",
                EntryState::LeftOnly,
                Some(meta(EntryKind::File, 3, Some(1))),
                None,
            ),
        ];
        let plan = plan(entries, SyncMode::Update, SafetyPolicy::default()).unwrap();
        assert_eq!(plan.summary.copy_files, 3);
        let selected = plan.select(&[true, false, true]);
        assert_eq!(selected.summary.copy_files, 2);
        assert_eq!(selected.summary.copy_bytes, 4);
    }
}
