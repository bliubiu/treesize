//! 同步执行器：把领域层的 `SyncSink` 端口落到真实文件系统。
//!
//! 写盘约定（见 `docs/08` 7.4）：
//! - 复制先写同目录临时文件，落盘并可选哈希复核后再 rename，避免半截文件；
//! - 覆盖前先把目标移入回收站（默认）或永久删除，**回收站不可用时报错停止**，
//!   绝不静默降级为永久删除；
//! - 保留源文件修改时间；不保留 ACL、创建时间、硬链接与稀疏属性（文档已声明边界）；
//! - Windows 长路径统一加 `\\?\` 前缀，避免 260 字符限制。

// nightly 起 `set_file_mtime` 被标记为过时（建议改用 std::fs::set_times），
// 但项目 MSRV 是 1.80，这里保留 filetime 实现并统一放行该告警。
#![allow(deprecated)]

use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use filetime::{set_file_mtime, FileTime};

use crate::domain::sync::{DeleteMode, SyncSink};
use crate::domain::{DomainError, Result};

const COPY_BUF: usize = 256 * 1024;

/// 文件系统同步执行器
pub struct FsSyncSink {
    source_root: PathBuf,
    target_root: PathBuf,
    delete_mode: DeleteMode,
}

impl FsSyncSink {
    pub fn new(source_root: impl Into<PathBuf>, target_root: impl Into<PathBuf>, delete_mode: DeleteMode) -> Self {
        Self {
            source_root: source_root.into(),
            target_root: target_root.into(),
            delete_mode,
        }
    }

    /// 目标真实路径（未加长路径前缀）
    fn target_at(&self, rel: &Path) -> PathBuf { self.target_root.join(rel) }

    fn copy_to_temp(&self, src: &Path, temp: &Path) -> Result<u64> {
        let mut reader = BufReader::with_capacity(COPY_BUF, File::open(src).map_err(|e| io_err("打开源文件", src, e))?);
        let file = File::create(temp).map_err(|e| io_err("创建临时文件", temp, e))?;
        let mut writer = BufWriter::with_capacity(COPY_BUF, &file);
        let bytes = std::io::copy(&mut reader, &mut writer).map_err(|e| io_err("复制数据", src, e))?;
        writer.flush().map_err(|e| io_err("刷新临时文件", temp, e))?;
        drop(writer);
        // 确保数据真正落盘，后续 rename 才具备崩溃安全性
        file.sync_all().map_err(|e| io_err("落盘临时文件", temp, e))?;
        Ok(bytes)
    }

    fn remove_existing(&self, path: &Path, is_dir: bool) -> Result<()> {
        match self.delete_mode {
            DeleteMode::Trash => {
                let name = path.display().to_string();
                trash::delete(path).map_err(|e| {
                    DomainError::SyncFailed(format!(
                        "移入回收站失败（{name}）：{e}；回收站不可用时不自动降级为永久删除，请改用 --delete-mode=permanent"
                    ))
                })
            },
            DeleteMode::Permanent => {
                if is_dir {
                    remove_dir_all(path)
                } else {
                    remove_file(path)
                }
            },
        }
    }
}

impl SyncSink for FsSyncSink {
    fn ensure_dir(&self, rel: &Path) -> Result<()> {
        let path = fs_path(&self.target_at(rel));
        fs::create_dir_all(&path).map_err(|e| io_err("创建目录", &path, e))
    }

    fn copy_file(&self, rel: &Path, mtime: Option<SystemTime>, verify: bool) -> Result<u64> {
        let src = fs_path(&self.source_root.join(rel));
        let dst = self.target_at(rel);
        let dst_fs = fs_path(&dst);
        if let Some(parent) = dst_fs.parent() {
            fs::create_dir_all(parent).map_err(|e| io_err("创建目录", parent, e))?;
        }
        let temp = temp_path(&dst_fs);
        let bytes = self.copy_to_temp(&src, &temp)?;

        if verify {
            let source_hash =
                crate::infrastructure::hashing::hash_file(&src).map_err(|e| io_err("读取源文件哈希", &src, e))?;
            let temp_hash =
                crate::infrastructure::hashing::hash_file(&temp).map_err(|e| io_err("读取临时文件哈希", &temp, e))?;
            if source_hash != temp_hash {
                let _ = fs::remove_file(&temp);
                return Err(DomainError::SyncFailed(format!(
                    "写入校验失败：{} 复制后哈希不一致（源 {} / 临时 {}）",
                    rel.display(),
                    source_hash,
                    temp_hash
                )));
            }
        }

        let stamp = mtime.or_else(|| fs::metadata(&src).ok().and_then(|m| m.modified().ok()));
        if let Some(stamp) = stamp {
            set_file_mtime(&temp, FileTime::from_system_time(stamp)).map_err(|e| io_err("回设修改时间", &temp, e))?;
        }

        if dst_fs.exists() {
            let is_dir = dst_fs.is_dir();
            if let Err(err) = self.remove_existing(&dst, is_dir) {
                let _ = fs::remove_file(&temp);
                return Err(err);
            }
        }
        fs::rename(&temp, &dst_fs).map_err(|e| {
            let _ = fs::remove_file(&temp);
            io_err("替换目标文件", &dst_fs, e)
        })?;
        Ok(bytes)
    }

    fn touch_file(&self, rel: &Path, mtime: Option<SystemTime>) -> Result<()> {
        let Some(stamp) = mtime else { return Ok(()) };
        let path = fs_path(&self.target_at(rel));
        set_file_mtime(&path, FileTime::from_system_time(stamp)).map_err(|e| io_err("回设修改时间", &path, e))
    }

    fn delete_file(&self, rel: &Path) -> Result<u64> {
        let path = self.target_at(rel);
        let bytes = fs::symlink_metadata(fs_path(&path)).map(|m| m.len()).unwrap_or(0);
        self.remove_existing(&path, false)?;
        Ok(bytes)
    }

    fn delete_dir(&self, rel: &Path) -> Result<u64> {
        let path = self.target_at(rel);
        self.remove_existing(&path, true)?;
        Ok(0)
    }

    fn replace_target(&self, rel: &Path, target_is_dir: bool) -> Result<u64> {
        let path = self.target_at(rel);
        let bytes = if target_is_dir {
            0
        } else {
            fs::symlink_metadata(fs_path(&path)).map(|m| m.len()).unwrap_or(0)
        };
        self.remove_existing(&path, target_is_dir)?;
        Ok(bytes)
    }
}

/// 同目录临时文件名：`name.treesize-sync-<pid>-<counter>.tmp`
fn temp_path(dst: &Path) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let name = dst
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let pid = std::process::id();
    let temp_name = format!("{name}.treesize-sync-{pid}-{seq}.tmp");
    match dst.parent() {
        Some(parent) => parent.join(temp_name),
        None => PathBuf::from(temp_name),
    }
}

/// Windows 长路径前缀（幂等）
pub fn fs_path(path: &Path) -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        let raw = path.to_string_lossy();
        if path.is_absolute() && !raw.starts_with(r"\\?\") && !raw.starts_with(r"\\.\") {
            return PathBuf::from(format!(r"\\?\{}", raw));
        }
    }
    path.to_path_buf()
}

fn clear_readonly(path: &Path) {
    if let Ok(meta) = fs::symlink_metadata(fs_path(path)) {
        if meta.permissions().readonly() {
            let mut permissions = meta.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            permissions.set_readonly(false);
            let _ = fs::set_permissions(fs_path(path), permissions);
        }
    }
}

fn remove_file(path: &Path) -> Result<()> {
    clear_readonly(path);
    fs::remove_file(fs_path(path)).map_err(|e| io_err("删除文件", path, e))
}

fn remove_dir_all(path: &Path) -> Result<()> {
    // 只读文件会让 Windows 的 remove_dir_all 半途失败，先尽力清掉只读属性
    if let Ok(entries) = fs::read_dir(fs_path(path)) {
        for entry in entries.flatten() {
            clear_readonly(&entry.path());
        }
    }
    clear_readonly(path);
    fs::remove_dir_all(fs_path(path)).map_err(|e| io_err("删除目录", path, e))
}

fn io_err(action: &str, path: &Path, err: std::io::Error) -> DomainError {
    DomainError::SyncFailed(format!("{action}失败（{}）：{err}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::sync::SyncSink;

    fn temp_root(tag: &str) -> PathBuf {
        let base = std::env::temp_dir().join(format!("treesize-sync-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        base
    }

    #[test]
    fn copy_preserves_content_and_mtime() {
        let base = temp_root("copy");
        let src = base.join("src");
        let dst = base.join("dst");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dst).unwrap();
        fs::write(src.join("a.txt"), b"hello").unwrap();

        let sink = FsSyncSink::new(&src, &dst, DeleteMode::Permanent);
        let bytes = sink.copy_file(Path::new("a.txt"), None, true).unwrap();
        assert_eq!(bytes, 5);
        assert_eq!(fs::read(dst.join("a.txt")).unwrap(), b"hello");

        // 覆盖：内容与 mtime 都以源为准
        fs::write(src.join("a.txt"), b"hello2").unwrap();
        sink.copy_file(Path::new("a.txt"), None, false).unwrap();
        assert_eq!(fs::read(dst.join("a.txt")).unwrap(), b"hello2");
        let sm = fs::metadata(src.join("a.txt")).unwrap().modified().unwrap();
        let dm = fs::metadata(dst.join("a.txt")).unwrap().modified().unwrap();
        assert_eq!(sm, dm);
        // 临时文件不留残渣
        let leftovers: Vec<_> = fs::read_dir(&dst)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".treesize-sync-"))
            .collect();
        assert!(leftovers.is_empty());
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn delete_files_and_dirs() {
        let base = temp_root("delete");
        let src = base.join("src");
        let dst = base.join("dst");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(dst.join("sub")).unwrap();
        fs::write(dst.join("gone.txt"), b"1234").unwrap();
        fs::write(dst.join("sub").join("deep.txt"), b"x").unwrap();

        let sink = FsSyncSink::new(&src, &dst, DeleteMode::Permanent);
        assert_eq!(sink.delete_file(Path::new("gone.txt")).unwrap(), 4);
        assert!(!dst.join("gone.txt").exists());
        sink.delete_dir(Path::new("sub")).unwrap();
        assert!(!dst.join("sub").exists());
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn replace_target_file_then_create_dir() {
        let base = temp_root("replace");
        let src = base.join("src");
        let dst = base.join("dst");
        fs::create_dir_all(src.join("node")).unwrap();
        fs::create_dir_all(&dst).unwrap();
        fs::write(dst.join("node"), b"file").unwrap();

        let sink = FsSyncSink::new(&src, &dst, DeleteMode::Permanent);
        assert_eq!(sink.replace_target(Path::new("node"), false).unwrap(), 4);
        sink.ensure_dir(Path::new("node")).unwrap();
        assert!(dst.join("node").is_dir());
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn long_path_gets_extended_prefix() {
        let p = fs_path(Path::new(r"D:\data\a.txt"));
        assert!(p.to_string_lossy().starts_with(r"\\?\"));
        // 幂等
        assert_eq!(fs_path(&p), p);
        // 相对路径不加前缀
        assert_eq!(fs_path(Path::new("rel/a.txt")), PathBuf::from("rel/a.txt"));
    }
}
