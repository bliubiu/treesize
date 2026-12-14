//! 目录差异对比服务
//!
//! 编排两次目录枚举 → 配对 → 逐条目比较 → 差异计数回填。
//! 配对键统一分隔符并按需折叠大小写，因此 Windows 与 Linux 的路径写法可以互相比对。
//! 哈希口径下逐文件哈希是重活，用 rayon 并行执行，但结果顺序保持稳定。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use rayon::prelude::*;

use crate::domain::diff::{
    compare_records, pairing_key, CompareMode, CompareOptions, DirDiffResult, DirDiffSummary, DirEntryDiff, EntryMeta,
    EntryRecord, EntrySource, EntryState, FileHasher, WalkOptions,
};
use crate::domain::error::Result;

/// 默认排除目录：版本库与系统回收目录，避免整片误报
pub const DEFAULT_EXCLUDE_DIRS: &[&str] = &[".git", "$RECYCLE.BIN", "System Volume Information"];

/// 目录对比请求
#[derive(Debug, Clone)]
pub struct DirDiffRequest {
    pub left_root: PathBuf,
    pub right_root: PathBuf,
    pub walk: WalkOptions,
    pub options: CompareOptions,
}

impl DirDiffRequest {
    /// 使用默认排除项与默认比较口径（mtime，容差 2 秒）
    pub fn new(left_root: impl Into<PathBuf>, right_root: impl Into<PathBuf>) -> Self {
        Self {
            left_root: left_root.into(),
            right_root: right_root.into(),
            walk: default_walk_options(),
            options: CompareOptions::default(),
        }
    }

    /// 在默认排除项基础上追加用户排除规则
    pub fn with_extra_excludes(mut self, dirs: &[String], exts: &[String]) -> Self {
        self.walk.exclude_dirs.extend(dirs.iter().cloned());
        self.walk.exclude_exts.extend(exts.iter().cloned());
        self
    }
}

/// 默认遍历选项（含默认排除目录）
pub fn default_walk_options() -> WalkOptions {
    WalkOptions {
        depth: None,
        exclude_dirs: DEFAULT_EXCLUDE_DIRS.iter().map(|s| s.to_string()).collect(),
        ..Default::default()
    }
}

/// 目录差异对比服务
pub struct DirDiffService {
    entries: Arc<dyn EntrySource>,
    hasher: Arc<dyn FileHasher>,
}

impl DirDiffService {
    pub fn new(entries: Arc<dyn EntrySource>, hasher: Arc<dyn FileHasher>) -> Self { Self { entries, hasher } }

    /// 对比两个目录
    pub fn compare(&self, request: &DirDiffRequest) -> Result<DirDiffResult> {
        let left = self.entries.list(&request.left_root, &request.walk)?;
        let right = self.entries.list(&request.right_root, &request.walk)?;
        tracing::info!(
            target: "treesize::diff",
            "目录枚举完成：左 {} 条、右 {} 条",
            left.len(),
            right.len()
        );
        self.compare_records(request, left, right)
    }

    /// 目标尚不存在时对比：把右侧当作空目录（用于"首次同步到新目录"）
    pub fn compare_with_missing_right(&self, request: &DirDiffRequest) -> Result<DirDiffResult> {
        let left = self.entries.list(&request.left_root, &request.walk)?;
        self.compare_records(request, left, Vec::new())
    }

    /// 对已枚举的条目流做对比（便于测试与"重新比较"复用枚举结果）
    pub fn compare_records(
        &self,
        request: &DirDiffRequest,
        left: Vec<EntryRecord>,
        right: Vec<EntryRecord>,
    ) -> Result<DirDiffResult> {
        let case_insensitive = request.options.case_insensitive;
        let mut right_map: HashMap<String, EntryRecord> = HashMap::with_capacity(right.len());
        for record in right {
            right_map.insert(pairing_key(&record.rel, case_insensitive), record);
        }

        // 左侧重条目先占位，右侧同键条目从 map 中取走，剩下的就是"仅右侧"
        let mut pairs: Vec<(String, Option<EntryRecord>, Option<EntryRecord>)> =
            Vec::with_capacity(left.len() + right_map.len());
        for record in left {
            let key = pairing_key(&record.rel, case_insensitive);
            let right = right_map.remove(&key);
            pairs.push((key, Some(record), right));
        }
        for (key, record) in right_map {
            pairs.push((key, None, Some(record)));
        }
        // 稳定排序：输出与遍历顺序无关，便于逐次对比和导出
        pairs.sort_by(|a, b| a.0.cmp(&b.0));

        let options = request.options;
        let hasher = self.hasher.as_ref();
        let entries: Vec<DirEntryDiff> = pairs
            .par_iter()
            .map(|(_, left, right)| match (left, right) {
                (Some(l), Some(r)) => paired_entry(l, r, &options, hasher),
                (Some(l), None) => single_entry(l, true),
                (None, Some(r)) => single_entry(r, false),
                (None, None) => unreachable!("配对列表不会出现两侧皆空的项"),
            })
            .collect();

        let mut result = DirDiffResult {
            left_root: request.left_root.display().to_string(),
            right_root: request.right_root.display().to_string(),
            mode: options.mode.label().to_string(),
            entries,
            summary: DirDiffSummary::default(),
        };
        result.recount();
        result.annotate_dirs();
        tracing::info!(
            target: "treesize::diff",
            "目录对比完成：相同 {}、内容不同 {}、仅左 {}、仅右 {}、冲突 {}、不可读 {}",
            result.summary.same,
            result.summary.content_diff,
            result.summary.left_only,
            result.summary.right_only,
            result.summary.conflict,
            result.summary.unreadable
        );
        Ok(result)
    }

    /// 比较口径为 hash 时，逐个文件确认内容（GUI 单文件复核用）
    pub fn compare_one_file(&self, left: &EntryRecord, right: &EntryRecord, options: &CompareOptions) -> EntryState {
        compare_records(left, right, options, self.hasher.as_ref()).0
    }
}

fn paired_entry(
    left: &EntryRecord,
    right: &EntryRecord,
    options: &CompareOptions,
    hasher: &dyn FileHasher,
) -> DirEntryDiff {
    let (state, note) = compare_records(left, right, options, hasher);
    let note = note.or_else(|| left.note.clone()).or_else(|| right.note.clone());
    DirEntryDiff {
        rel: left.rel.clone(),
        state,
        left: Some(EntryMeta::from_record(left)),
        right: Some(EntryMeta::from_record(right)),
        note,
        has_diff_below: false,
        diff_count_below: 0,
    }
}

fn single_entry(record: &EntryRecord, on_left: bool) -> DirEntryDiff {
    // 枚举阶段就失败的条目不能简单归为"仅一侧存在"，否则会被误当成同步候选
    let state = if record.note.is_some() {
        EntryState::Unreadable
    } else if on_left {
        EntryState::LeftOnly
    } else {
        EntryState::RightOnly
    };
    let meta = EntryMeta::from_record(record);
    let (left, right) = if on_left {
        (Some(meta), None)
    } else {
        (None, Some(meta))
    };
    DirEntryDiff {
        rel: record.rel.clone(),
        state,
        left,
        right,
        note: record.note.clone(),
        has_diff_below: false,
        diff_count_below: 0,
    }
}

/// 仅按大小比较的便捷构造（跳过时间与哈希）
pub fn size_mode_options() -> CompareOptions {
    CompareOptions {
        mode: CompareMode::Size,
        ..CompareOptions::default()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::Path;
    use std::time::{Duration, UNIX_EPOCH};

    use super::*;
    use crate::domain::diff::EntryKind;
    use crate::domain::error::DomainError;

    struct FakeEntrySource {
        map: HashMap<PathBuf, Vec<EntryRecord>>,
    }

    impl EntrySource for FakeEntrySource {
        fn list(&self, root: &Path, _options: &WalkOptions) -> Result<Vec<EntryRecord>> {
            self.map
                .get(root)
                .cloned()
                .ok_or_else(|| DomainError::PathNotFound(root.display().to_string()))
        }
    }

    struct FixedHasher;

    impl FileHasher for FixedHasher {
        fn hash_file(&self, path: &Path) -> Result<String> { Ok(path.display().to_string()) }
    }

    fn rec(rel: &str, kind: EntryKind, size: u64, mtime_ms: u64, note: Option<&str>) -> EntryRecord {
        EntryRecord {
            rel: PathBuf::from(rel),
            abs: PathBuf::from(rel),
            kind,
            logical_size: size,
            mtime: Some(UNIX_EPOCH + Duration::from_millis(mtime_ms)),
            note: note.map(|s| s.to_string()),
        }
    }

    fn service(left: Vec<EntryRecord>, right: Vec<EntryRecord>) -> DirDiffService {
        let mut map = HashMap::new();
        map.insert(PathBuf::from("L"), left);
        map.insert(PathBuf::from("R"), right);
        DirDiffService::new(Arc::new(FakeEntrySource { map }), Arc::new(FixedHasher))
    }

    #[test]
    fn detects_every_state() {
        let left = vec![
            rec("a.txt", EntryKind::File, 10, 1_000, None),
            rec("sub", EntryKind::Dir, 0, 1_000, None),
            rec("sub/b.txt", EntryKind::File, 5, 1_000, None),
            rec("gone.txt", EntryKind::File, 3, 1_000, None),
        ];
        let right = vec![
            rec("a.txt", EntryKind::File, 12, 1_000, None),
            rec("sub", EntryKind::Dir, 0, 1_000, None),
            rec("sub/b.txt", EntryKind::File, 7, 1_000, None),
            rec("new.txt", EntryKind::File, 1, 1_000, None),
        ];
        let svc = service(left, right);
        let result = svc.compare(&DirDiffRequest::new("L", "R")).unwrap();

        let find = |rel: &str| result.entries.iter().find(|e| e.rel == *rel).unwrap();
        assert_eq!(find("a.txt").state, EntryState::ContentDifferent);
        assert_eq!(find("sub/b.txt").state, EntryState::ContentDifferent);
        assert_eq!(find("gone.txt").state, EntryState::LeftOnly);
        assert_eq!(find("new.txt").state, EntryState::RightOnly);
        assert_eq!(find("sub").state, EntryState::Same);
        assert!(find("sub").has_diff_below, "子目录差异应向上传播");
        assert_eq!(find("sub").diff_count_below, 1);
        assert_eq!(result.summary.content_diff, 2);
        assert_eq!(result.summary.left_only, 1);
        assert_eq!(result.summary.right_only, 1);
        assert!(result.has_differences());
    }

    #[test]
    fn type_conflict_between_file_and_dir() {
        let left = vec![rec("node", EntryKind::File, 10, 1_000, None)];
        let right = vec![rec("node", EntryKind::Dir, 0, 1_000, None)];
        let svc = service(left, right);
        let result = svc.compare(&DirDiffRequest::new("L", "R")).unwrap();
        assert_eq!(result.entries[0].state, EntryState::TypeConflict);
        assert_eq!(result.summary.conflict, 1);
    }

    #[test]
    fn case_insensitive_pairing_can_be_turned_off() {
        let left = vec![rec("A.TXT", EntryKind::File, 10, 1_000, None)];
        let right = vec![rec("a.txt", EntryKind::File, 10, 1_000, None)];
        let svc = service(left, right);
        let result = svc.compare(&DirDiffRequest::new("L", "R")).unwrap();
        // Windows 默认不区分大小写 → 配对成功且相同
        assert_eq!(result.entries.len(), 1);
        assert_eq!(result.entries[0].state, EntryState::Same);

        let mut request = DirDiffRequest::new("L", "R");
        request.options.case_insensitive = false;
        let result = svc.compare(&request).unwrap();
        assert_eq!(result.entries.len(), 2);
        assert_eq!(result.summary.left_only, 1);
        assert_eq!(result.summary.right_only, 1);
    }

    #[test]
    fn unreadable_dir_is_not_sync_candidate() {
        let left = vec![rec("locked", EntryKind::Dir, 0, 1_000, Some("无法读取目录：拒绝访问"))];
        let right: Vec<EntryRecord> = vec![];
        let svc = service(left, right);
        let result = svc.compare(&DirDiffRequest::new("L", "R")).unwrap();
        assert_eq!(result.entries[0].state, EntryState::Unreadable);
        assert_eq!(result.summary.unreadable, 1);
        assert_eq!(result.summary.left_only, 0);
    }

    #[test]
    fn meta_only_difference_is_marked() {
        let left = vec![rec("same.txt", EntryKind::File, 10, 1_000, None)];
        let right = vec![rec("same.txt", EntryKind::File, 10, 9_000, None)];
        let svc = service(left, right);
        let result = svc.compare(&DirDiffRequest::new("L", "R")).unwrap();
        assert_eq!(result.entries[0].state, EntryState::MetaDifferent);
        assert!(result.entries[0].note.as_deref().unwrap().contains("修改时间"));
    }
}
