//! 对比功能所需的领域端口（trait）
//!
//! 应用层只依赖这些抽象；具体实现（编码解码、similar 适配、文件系统枚举）都在基础设施层。
//! 这样做的好处是：安全策略、比较阶梯等纯逻辑可以脱离真实磁盘做单元测试。

use std::path::Path;

use super::compare::{EntryRecord, WalkOptions};
use super::text::{LineEnding, LineOp, Span};
use crate::domain::error::Result;

/// 行差异算法
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffAlgorithm {
    Myers,
    Patience,
    Lcs,
}

impl DiffAlgorithm {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Myers => "myers",
            Self::Patience => "patience",
            Self::Lcs => "lcs",
        }
    }
}

/// 行级差异引擎
pub trait LineDiffEngine: Send + Sync {
    /// 对两段"已归一化"的行序列求差异操作
    fn diff_keys(&self, left: &[String], right: &[String], algorithm: DiffAlgorithm) -> Vec<LineOp>;

    /// 行内细化：返回左右两侧带强调标记的片段
    fn inline_spans(&self, old: &str, new: &str) -> (Vec<Span>, Vec<Span>);
}

/// 读取到的文本
#[derive(Debug, Clone)]
pub struct TextDocument {
    /// 原始文本（保留 CRLF / BOM 之外的原始内容）
    pub text: String,
    /// 编码显示名
    pub encoding: String,
    pub line_ending: LineEnding,
    pub bytes: u64,
    /// 是否判定为二进制
    pub is_binary: bool,
    /// 是否因超过大小上限而只保留了头部
    pub truncated: bool,
}

/// 文本来源
pub trait TextSource: Send + Sync {
    fn load(&self, path: &Path) -> Result<TextDocument>;
}

/// 文件哈希
pub trait FileHasher: Send + Sync {
    fn hash_file(&self, path: &Path) -> Result<String>;
}

/// 目录条目来源
pub trait EntrySource: Send + Sync {
    fn list(&self, root: &Path, options: &WalkOptions) -> Result<Vec<EntryRecord>>;
}
