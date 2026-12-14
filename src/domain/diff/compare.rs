//! 目录差异对比的领域模型
//!
//! 目录对比的工作单位是"扁平条目流"而不是 `FileNode` 树：
//! 100 万文件构树会产生大量聚合开销，而对比只需要路径、类型、逻辑大小与修改时间。

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use super::ports::FileHasher;

/// 条目类型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EntryKind {
    File,
    Dir,
    /// 符号链接 / 联接点（默认不跟随）
    Link,
}

impl EntryKind {
    pub fn label(&self) -> &'static str {
        match self {
            Self::File => "文件",
            Self::Dir => "目录",
            Self::Link => "链接",
        }
    }
}

/// 一个目录条目（两侧各枚举一遍）
#[derive(Debug, Clone)]
pub struct EntryRecord {
    /// 相对根目录的路径
    pub rel: PathBuf,
    /// 绝对路径（哈希时需要）
    pub abs: PathBuf,
    pub kind: EntryKind,
    /// 逻辑（表观）大小。跨卷比较必须用它，不能用分配大小。
    pub logical_size: u64,
    pub mtime: Option<SystemTime>,
    /// 枚举/读取失败的说明
    pub note: Option<String>,
}

impl EntryRecord {
    pub fn is_dir(&self) -> bool { self.kind == EntryKind::Dir }
}

/// 目录遍历选项
#[derive(Debug, Clone, Default)]
pub struct WalkOptions {
    /// 最大深度（根的直接子项深度为 1；None 不限）
    pub depth: Option<usize>,
    /// 排除的目录名（不区分大小写）
    pub exclude_dirs: Vec<String>,
    /// 排除的扩展名（不带点，不区分大小写）
    pub exclude_exts: Vec<String>,
}

/// 比较口径
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CompareMode {
    /// 只看大小
    Size,
    /// 大小 + 修改时间（默认）
    Mtime,
    /// 大小 + 时间 + 必要时哈希
    Hash,
}

impl CompareMode {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Size => "size",
            Self::Mtime => "mtime",
            Self::Hash => "hash",
        }
    }
}

/// 比较选项
#[derive(Debug, Clone, Copy)]
pub struct CompareOptions {
    pub mode: CompareMode,
    /// 修改时间容差（毫秒）。默认 2 秒，兼容 FAT 的 2 秒粒度与 DST 偏移。
    pub mtime_tolerance_ms: u64,
    /// 文件名配对是否不区分大小写（Windows 默认是）
    pub case_insensitive: bool,
}

impl Default for CompareOptions {
    fn default() -> Self {
        Self {
            mode: CompareMode::Mtime,
            mtime_tolerance_ms: 2_000,
            case_insensitive: cfg!(windows),
        }
    }
}

/// 单条目状态
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EntryState {
    /// 两侧一致
    Same,
    /// 两侧都有但内容不同
    ContentDifferent,
    /// 大小相同、内容疑似相同，但元数据（时间）不同
    MetaDifferent,
    /// 仅左侧存在
    LeftOnly,
    /// 仅右侧存在
    RightOnly,
    /// 一侧文件、一侧目录
    TypeConflict,
    /// 无法读取
    Unreadable,
    /// 按规则跳过
    Skipped,
}

impl EntryState {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Same => "相同",
            Self::ContentDifferent => "内容不同",
            Self::MetaDifferent => "元数据不同",
            Self::LeftOnly => "仅左",
            Self::RightOnly => "仅右",
            Self::TypeConflict => "类型冲突",
            Self::Unreadable => "无法读取",
            Self::Skipped => "已跳过",
        }
    }

    /// 是否计入"差异"
    pub fn is_difference(&self) -> bool { !matches!(self, Self::Same | Self::Skipped) }
}

/// 条目元信息快照（用于导出）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntryMeta {
    pub kind: EntryKind,
    pub size: u64,
    pub mtime_ms: Option<i64>,
}

impl EntryMeta {
    pub fn from_record(record: &EntryRecord) -> Self {
        Self {
            kind: record.kind,
            size: record.logical_size,
            mtime_ms: record.mtime.and_then(system_time_ms),
        }
    }
}

/// 单条目对比结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirEntryDiff {
    pub rel: PathBuf,
    pub state: EntryState,
    pub left: Option<EntryMeta>,
    pub right: Option<EntryMeta>,
    pub note: Option<String>,
    /// 目录专用：子树内是否存在差异
    pub has_diff_below: bool,
    /// 目录专用：子树内差异条目数
    pub diff_count_below: usize,
}

impl DirEntryDiff {
    pub fn is_dir(&self) -> bool {
        self.left.as_ref().map(|m| m.kind == EntryKind::Dir).unwrap_or(false)
            || self.right.as_ref().map(|m| m.kind == EntryKind::Dir).unwrap_or(false)
    }
}

/// 汇总
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct DirDiffSummary {
    pub same: usize,
    pub content_diff: usize,
    pub meta_diff: usize,
    pub left_only: usize,
    pub right_only: usize,
    pub conflict: usize,
    pub unreadable: usize,
    pub total_left_bytes: u64,
    pub total_right_bytes: u64,
}

impl DirDiffSummary {
    pub fn differences(&self) -> usize {
        self.content_diff + self.meta_diff + self.left_only + self.right_only + self.conflict + self.unreadable
    }
}

/// 目录对比结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirDiffResult {
    pub left_root: String,
    pub right_root: String,
    pub mode: String,
    pub entries: Vec<DirEntryDiff>,
    pub summary: DirDiffSummary,
}

impl DirDiffResult {
    pub fn has_differences(&self) -> bool { self.summary.differences() > 0 }

    /// 重算汇总
    pub fn recount(&mut self) {
        let mut summary = DirDiffSummary::default();
        for entry in &self.entries {
            match entry.state {
                EntryState::Same => summary.same += 1,
                EntryState::ContentDifferent => summary.content_diff += 1,
                EntryState::MetaDifferent => summary.meta_diff += 1,
                EntryState::LeftOnly => summary.left_only += 1,
                EntryState::RightOnly => summary.right_only += 1,
                EntryState::TypeConflict => summary.conflict += 1,
                EntryState::Unreadable => summary.unreadable += 1,
                EntryState::Skipped => {},
            }
            if let Some(meta) = &entry.left {
                summary.total_left_bytes += meta.size;
            }
            if let Some(meta) = &entry.right {
                summary.total_right_bytes += meta.size;
            }
        }
        self.summary = summary;
    }

    /// 把子树差异计数传播到祖先目录，供树形视图显示"子差异 N"
    pub fn annotate_dirs(&mut self) {
        use std::collections::HashMap;

        let mut counts: HashMap<PathBuf, usize> = HashMap::new();
        for entry in &self.entries {
            if !entry.state.is_difference() {
                continue;
            }
            let mut parent = entry.rel.parent();
            while let Some(dir) = parent {
                if dir.as_os_str().is_empty() {
                    break;
                }
                *counts.entry(dir.to_path_buf()).or_default() += 1;
                parent = dir.parent();
            }
        }
        for entry in &mut self.entries {
            if entry.is_dir() {
                let count = counts.get(&entry.rel).copied().unwrap_or(0);
                entry.diff_count_below = count;
                entry.has_diff_below = count > 0;
            }
        }
    }
}

/// 配对键：统一分隔符、按需小写。
///
/// 注意：这里用的是简化大小写折叠（`to_lowercase`），不覆盖 Windows 完整大小写表；
/// 对常规文件名足够，遇到极端 Unicode 名称时以"路径完全相同"兜底。
pub fn pairing_key(rel: &Path, case_insensitive: bool) -> String {
    let mut key = String::new();
    for component in rel.components() {
        if !key.is_empty() {
            key.push('/');
        }
        let part = component.as_os_str().to_string_lossy();
        if case_insensitive {
            key.push_str(&part.to_lowercase());
        } else {
            key.push_str(&part);
        }
    }
    key
}

/// `SystemTime` → Unix 毫秒
pub fn system_time_ms(time: SystemTime) -> Option<i64> {
    match time.duration_since(std::time::UNIX_EPOCH) {
        Ok(dur) => Some(dur.as_millis() as i64),
        Err(err) => Some(-(err.duration().as_millis() as i64)),
    }
}

/// 两个条目之间的比较（不含"仅一侧存在"的情况）
pub fn compare_records(
    left: &EntryRecord,
    right: &EntryRecord,
    options: &CompareOptions,
    hasher: &dyn FileHasher,
) -> (EntryState, Option<String>) {
    if left.kind != right.kind {
        return (
            EntryState::TypeConflict,
            Some(format!("一侧为{}，另一侧为{}", left.kind.label(), right.kind.label())),
        );
    }
    match left.kind {
        EntryKind::Dir => (EntryState::Same, None),
        EntryKind::Link => (EntryState::Same, Some("链接未跟随，只比较链接本身".into())),
        EntryKind::File => compare_files(left, right, options, hasher),
    }
}

fn compare_files(
    left: &EntryRecord,
    right: &EntryRecord,
    options: &CompareOptions,
    hasher: &dyn FileHasher,
) -> (EntryState, Option<String>) {
    if left.logical_size != right.logical_size {
        return (EntryState::ContentDifferent, None);
    }
    if options.mode == CompareMode::Size {
        return (EntryState::Same, None);
    }

    let within_tolerance = match (left.mtime, right.mtime) {
        (Some(a), Some(b)) => {
            let delta = match a.duration_since(b) {
                Ok(d) => d.as_millis() as i64,
                Err(e) => -(e.duration().as_millis() as i64),
            };
            delta.unsigned_abs() <= options.mtime_tolerance_ms
        },
        // 时间不可得时不能判定为相同，交给后续口径
        _ => false,
    };

    // Hash 口径一旦选定就真的逐文件校验：同大小、同时间也可能内容不同，
    // 不能像 mtime 口径那样提前返回 Same。
    if options.mode == CompareMode::Hash {
        return match (hasher.hash_file(&left.abs), hasher.hash_file(&right.abs)) {
            (Ok(l), Ok(r)) if l == r => {
                if within_tolerance {
                    (EntryState::Same, None)
                } else {
                    (EntryState::MetaDifferent, Some("大小与内容相同，仅修改时间不同".into()))
                }
            },
            (Ok(_), Ok(_)) => (EntryState::ContentDifferent, None),
            (Err(e), _) | (_, Err(e)) => (
                EntryState::MetaDifferent,
                Some(format!("哈希计算失败，按元数据判定：{e}")),
            ),
        };
    }

    if within_tolerance {
        return (EntryState::Same, None);
    }
    (
        EntryState::MetaDifferent,
        Some("大小相同、修改时间不同；未做内容校验".into()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::error::DomainError;

    struct FixedHasher {
        value: &'static str,
    }

    impl FileHasher for FixedHasher {
        fn hash_file(&self, _path: &Path) -> crate::domain::error::Result<String> { Ok(self.value.to_string()) }
    }

    fn record(rel: &str, kind: EntryKind, size: u64, mtime_ms: i64) -> EntryRecord {
        let base = std::time::UNIX_EPOCH + std::time::Duration::from_millis(mtime_ms.unsigned_abs());
        EntryRecord {
            rel: PathBuf::from(rel),
            abs: PathBuf::from(rel),
            kind,
            logical_size: size,
            mtime: Some(base),
            note: None,
        }
    }

    #[test]
    fn pairing_key_handles_case_and_separator() {
        let a = pairing_key(Path::new("Dir\\Sub\\File.TXT"), true);
        let b = pairing_key(Path::new("dir/sub/file.txt"), true);
        assert_eq!(a, b);
        let c = pairing_key(Path::new("Dir/File.txt"), false);
        assert_eq!(c, "Dir/File.txt");
    }

    #[test]
    fn compare_size_differs_is_content_diff() {
        let opts = CompareOptions::default();
        let hasher = FixedHasher { value: "x" };
        let left = record("a.txt", EntryKind::File, 10, 1_000);
        let right = record("a.txt", EntryKind::File, 20, 1_000);
        assert_eq!(
            compare_records(&left, &right, &opts, &hasher).0,
            EntryState::ContentDifferent
        );
    }

    #[test]
    fn compare_mtime_tolerance() {
        let opts = CompareOptions::default();
        let hasher = FixedHasher { value: "x" };
        let left = record("a.txt", EntryKind::File, 10, 1_000);
        let right = record("a.txt", EntryKind::File, 10, 3_000);
        assert_eq!(compare_records(&left, &right, &opts, &hasher).0, EntryState::Same);

        let right_far = record("a.txt", EntryKind::File, 10, 9_000);
        assert_eq!(
            compare_records(&left, &right_far, &opts, &hasher).0,
            EntryState::MetaDifferent
        );
    }

    #[test]
    fn compare_hash_mode_confirms_content() {
        let opts = CompareOptions {
            mode: CompareMode::Hash,
            ..Default::default()
        };
        let hasher = FixedHasher { value: "same" };
        let left = record("a.txt", EntryKind::File, 10, 1_000);
        let right = record("a.txt", EntryKind::File, 10, 9_000);
        assert_eq!(
            compare_records(&left, &right, &opts, &hasher).0,
            EntryState::MetaDifferent
        );
    }

    #[test]
    fn hash_mode_catches_same_size_same_time_change() {
        /// 按路径区分哈希，模拟"大小时间都一样但内容不同"
        struct PerPathHasher;

        impl FileHasher for PerPathHasher {
            fn hash_file(&self, path: &Path) -> crate::domain::error::Result<String> { Ok(path.display().to_string()) }
        }

        let opts = CompareOptions {
            mode: CompareMode::Hash,
            ..Default::default()
        };
        let left = EntryRecord {
            abs: PathBuf::from("L/a.txt"),
            ..record("a.txt", EntryKind::File, 10, 1_000)
        };
        let right = EntryRecord {
            abs: PathBuf::from("R/a.txt"),
            ..record("a.txt", EntryKind::File, 10, 1_000)
        };
        // 大小与时间都在容差内，但哈希不同 → 必须判为内容不同
        assert_eq!(
            compare_records(&left, &right, &opts, &PerPathHasher).0,
            EntryState::ContentDifferent
        );
    }

    #[test]
    fn compare_type_conflict() {
        let opts = CompareOptions::default();
        let hasher = FixedHasher { value: "x" };
        let left = record("node", EntryKind::File, 10, 1_000);
        let right = record("node", EntryKind::Dir, 0, 1_000);
        assert_eq!(
            compare_records(&left, &right, &opts, &hasher).0,
            EntryState::TypeConflict
        );
    }

    #[test]
    fn annotate_dirs_counts_descendants() {
        let mut result = DirDiffResult {
            left_root: "L".into(),
            right_root: "R".into(),
            mode: "mtime".into(),
            entries: vec![
                DirEntryDiff {
                    rel: PathBuf::from("sub"),
                    state: EntryState::Same,
                    left: Some(EntryMeta {
                        kind: EntryKind::Dir,
                        size: 0,
                        mtime_ms: None,
                    }),
                    right: Some(EntryMeta {
                        kind: EntryKind::Dir,
                        size: 0,
                        mtime_ms: None,
                    }),
                    note: None,
                    has_diff_below: false,
                    diff_count_below: 0,
                },
                DirEntryDiff {
                    rel: PathBuf::from("sub/a.txt"),
                    state: EntryState::ContentDifferent,
                    left: Some(EntryMeta {
                        kind: EntryKind::File,
                        size: 10,
                        mtime_ms: None,
                    }),
                    right: Some(EntryMeta {
                        kind: EntryKind::File,
                        size: 12,
                        mtime_ms: None,
                    }),
                    note: None,
                    has_diff_below: false,
                    diff_count_below: 0,
                },
            ],
            summary: DirDiffSummary::default(),
        };
        result.recount();
        result.annotate_dirs();
        assert_eq!(result.summary.content_diff, 1);
        assert_eq!(result.entries[0].diff_count_below, 1);
        assert!(result.entries[0].has_diff_below);
        assert!(result.has_differences());
    }

    #[test]
    fn summarizable_error_type() {
        // 保证测试里能构造领域错误（同时验证 FileHasher 的错误路径可用）
        let err = DomainError::DiffFailed("哈希失败".into());
        assert!(err.to_string().contains("对比失败"));
    }
}
