//! 文件系统目录条目来源
//!
//! 复用 `dir_reader`：Windows 上走 `GetFileInformationByHandleEx`，一次调用同时拿到
//! 表观大小、分配大小与修改时间；不支持时自动回落标准库。
//! 对比口径固定取**表观大小**——跨卷时分配大小会因簇大小不同而整片误报。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use super::dir_reader::{self, EntryKind as RawKind};
use crate::domain::diff::{EntryKind, EntryRecord, EntrySource, WalkOptions};
use crate::domain::error::{DomainError, Result};

/// 文件系统条目来源
#[derive(Debug, Clone, Copy, Default)]
pub struct FsEntrySource;

impl EntrySource for FsEntrySource {
    fn list(&self, root: &Path, options: &WalkOptions) -> Result<Vec<EntryRecord>> {
        let meta = std::fs::metadata(root).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                DomainError::PathNotFound(root.display().to_string())
            } else {
                DomainError::PathInaccessible(format!("{}（{e}）", root.display()))
            }
        })?;
        if !meta.is_dir() {
            return Err(DomainError::NotADirectory(root.display().to_string()));
        }

        let mut entries: Vec<EntryRecord> = Vec::new();
        // 目录相对路径 → 条目下标，用于回填"目录读取失败"的说明
        let mut dir_index: HashMap<PathBuf, usize> = HashMap::new();
        let mut stack: Vec<(PathBuf, PathBuf, usize)> = vec![(root.to_path_buf(), PathBuf::new(), 0)];

        while let Some((abs, rel, depth)) = stack.pop() {
            let iterator = match dir_reader::read_dir(&abs) {
                Ok(iterator) => iterator,
                Err(error) => {
                    tracing::warn!(target: "treesize::diff", "读取目录失败：{}（{error}）", abs.display());
                    if let Some(index) = dir_index.get(&rel) {
                        entries[*index].note = Some(format!("无法读取目录：{error}"));
                    }
                    continue;
                },
            };

            for raw in iterator {
                let raw = match raw {
                    Ok(raw) => raw,
                    Err(error) => {
                        tracing::warn!(target: "treesize::diff", "枚举目录条目失败：{}（{error}）", abs.display());
                        continue;
                    },
                };

                let name = raw.name.to_string_lossy();
                let child_rel = rel.join(raw.name.as_ref());
                let child_abs = abs.join(raw.name.as_ref());
                let kind = match raw.kind {
                    RawKind::Directory => EntryKind::Dir,
                    RawKind::Link => EntryKind::Link,
                    RawKind::File => EntryKind::File,
                };

                if kind == EntryKind::Dir && excluded_dir(&name, options) {
                    continue;
                }
                if kind == EntryKind::File && excluded_ext(&child_rel, options) {
                    continue;
                }

                let child_depth = depth + 1;
                if let Some(limit) = options.depth {
                    if child_depth > limit {
                        continue;
                    }
                }

                let index = entries.len();
                entries.push(EntryRecord {
                    rel: child_rel.clone(),
                    abs: child_abs.clone(),
                    kind,
                    logical_size: raw.apparent_size,
                    mtime: raw.modified,
                    note: None,
                });

                if kind == EntryKind::Dir {
                    dir_index.insert(child_rel.clone(), index);
                    // 只在还可能存在更深条目时才继续下钻
                    let descend = match options.depth {
                        Some(limit) => child_depth < limit,
                        None => true,
                    };
                    if descend {
                        stack.push((child_abs, child_rel, child_depth));
                    }
                }
            }
        }

        entries.sort_by(|a, b| a.rel.cmp(&b.rel));
        Ok(entries)
    }
}

fn excluded_dir(name: &str, options: &WalkOptions) -> bool {
    options.exclude_dirs.iter().any(|item| item.eq_ignore_ascii_case(name))
}

fn excluded_ext(rel: &Path, options: &WalkOptions) -> bool {
    match rel.extension().and_then(|ext| ext.to_str()) {
        Some(ext) => options.exclude_exts.iter().any(|item| item.eq_ignore_ascii_case(ext)),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn build_tree(root: &Path) {
        fs::write(root.join("a.txt"), "a").unwrap();
        fs::create_dir_all(root.join("sub").join("deeper")).unwrap();
        fs::write(root.join("sub").join("b.txt"), "b").unwrap();
        fs::write(root.join("sub").join("deeper").join("c.txt"), "c").unwrap();
        fs::create_dir_all(root.join("skip")).unwrap();
        fs::write(root.join("skip").join("d.txt"), "d").unwrap();
        fs::write(root.join("x.log"), "log").unwrap();
    }

    #[test]
    fn lists_whole_tree() {
        let dir = tempfile::tempdir().unwrap();
        build_tree(dir.path());
        let entries = FsEntrySource.list(dir.path(), &WalkOptions::default()).unwrap();
        let names: Vec<String> = entries
            .iter()
            .map(|e| e.rel.to_string_lossy().replace('\\', "/"))
            .collect();
        assert_eq!(
            names,
            vec![
                "a.txt",
                "skip",
                "skip/d.txt",
                "sub",
                "sub/b.txt",
                "sub/deeper",
                "sub/deeper/c.txt",
                "x.log"
            ]
        );
    }

    #[test]
    fn respects_depth_and_excludes() {
        let dir = tempfile::tempdir().unwrap();
        build_tree(dir.path());
        let options = WalkOptions {
            depth: Some(2),
            exclude_dirs: vec!["skip".into()],
            exclude_exts: vec!["log".into()],
        };
        let entries = FsEntrySource.list(dir.path(), &options).unwrap();
        let names: Vec<String> = entries
            .iter()
            .map(|e| e.rel.to_string_lossy().replace('\\', "/"))
            .collect();
        assert_eq!(names, vec!["a.txt", "sub", "sub/b.txt", "sub/deeper"]);
    }

    #[test]
    fn uses_logical_size() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.txt"), "hello").unwrap();
        let entries = FsEntrySource.list(dir.path(), &WalkOptions::default()).unwrap();
        assert_eq!(entries[0].logical_size, 5);
    }

    #[test]
    fn rejects_non_directory_root() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        fs::write(&file, "a").unwrap();
        let error = FsEntrySource.list(&file, &WalkOptions::default()).unwrap_err();
        assert!(error.to_string().contains("不是目录"));
    }

    #[test]
    fn reports_missing_root() {
        let error = FsEntrySource
            .list(Path::new("不存在的根目录/xyz"), &WalkOptions::default())
            .unwrap_err();
        assert!(error.to_string().contains("路径不存在"));
    }
}
