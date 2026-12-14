//! 文件哈希（BLAKE3）
//!
//! 重复文件扫描与目录对比共用同一套实现，避免出现两份哈希代码。

use std::io::Read;
use std::path::Path;

use crate::domain::diff::FileHasher;
use crate::domain::error::{DomainError, Result};

/// 分块读取大小：256 KB，兼顾吞吐与内存
const CHUNK_SIZE: usize = 256 * 1024;

/// 计算文件完整 BLAKE3 哈希（十六进制字符串）
pub fn hash_file(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; CHUNK_SIZE];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().to_hex().to_string())
}

/// 计算文件头部哈希（读取前 `head_size` 字节）
pub fn hash_head(path: &Path, head_size: u64) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; head_size as usize];
    let n = file.read(&mut buf)?;
    if n > 0 {
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().to_hex().to_string())
}

/// 面向对比领域的哈希实现
pub struct Blake3Hasher;

impl FileHasher for Blake3Hasher {
    fn hash_file(&self, path: &Path) -> Result<String> {
        hash_file(path).map_err(|e| DomainError::DiffFailed(format!("读取文件失败（{}）：{e}", path.display())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_are_stable_and_distinguish_content() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.txt");
        let b = dir.path().join("b.txt");
        std::fs::write(&a, b"hello treesize").unwrap();
        std::fs::write(&b, b"hello treesize!").unwrap();

        let ha1 = hash_file(&a).unwrap();
        let ha2 = hash_file(&a).unwrap();
        let hb = hash_file(&b).unwrap();
        assert_eq!(ha1, ha2);
        assert_ne!(ha1, hb);
        assert_eq!(ha1.len(), 64);
    }

    #[test]
    fn head_hash_only_reads_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.bin");
        std::fs::write(&a, vec![7u8; 1024]).unwrap();
        assert_eq!(hash_head(&a, 64).unwrap(), hash_head(&a, 64).unwrap());
        assert_ne!(hash_head(&a, 64).unwrap(), hash_head(&a, 128).unwrap());
    }
}
