//! 文件与目录对比的领域模块
//!
//! - [`text`]：文本差异模型（行/行内片段、统计、unified diff 导出）
//! - [`compare`]：目录条目、配对键、比较口径与状态传播
//! - [`ports`]：领域端口（文本读取、行 diff 引擎、哈希、目录枚举）

pub mod compare;
pub mod ports;
pub mod text;

pub use compare::{
    compare_records, pairing_key, system_time_ms, CompareMode, CompareOptions, DirDiffResult, DirDiffSummary,
    DirEntryDiff, EntryKind, EntryMeta, EntryRecord, EntryState, WalkOptions,
};
pub use ports::{DiffAlgorithm, EntrySource, FileHasher, LineDiffEngine, TextDocument, TextSource};
pub use text::{
    build_model, detect_flags, detect_line_ending, prepare_keys, split_lines, to_unified, DiffFlags, DiffOptions,
    DiffRow, DiffStats, HunkRange, LineEnding, LineOp, ModelInput, RowTag, Span, TextDiffModel, TextMeta,
};
