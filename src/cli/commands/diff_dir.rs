//! `treesize diff-dir`：两个文件夹的条目差异对比（只读）
//!
//! 本命令只报告差异，不写盘。同步（Update/Mirror）属于后续阶段，需另行确认安全阀。

use std::fs;
use std::path::Path;
use std::sync::Arc;

use chrono::{Local, TimeZone};
use clap::{ArgAction, Args, ValueEnum};
use serde::Serialize;

use crate::application::{DirDiffRequest, DirDiffService, DEFAULT_EXCLUDE_DIRS};
use crate::domain::diff::{
    CompareMode, CompareOptions, DirDiffResult, DirEntryDiff, EntryKind, EntryMeta, WalkOptions,
};
use crate::domain::error::{DomainError, Result};
use crate::domain::value_objects::ByteSize;
use crate::infrastructure::{Blake3Hasher, FsEntrySource};

/// 目录比较口径
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CompareModeArg {
    /// 只比较大小（最快，可能漏掉同大小改动）
    Size,
    /// 大小 + 修改时间（默认）
    Mtime,
    /// 大小 + 时间 + 必要哈希（最准，最慢）
    Hash,
}

impl From<CompareModeArg> for CompareMode {
    fn from(value: CompareModeArg) -> Self {
        match value {
            CompareModeArg::Size => Self::Size,
            CompareModeArg::Mtime => Self::Mtime,
            CompareModeArg::Hash => Self::Hash,
        }
    }
}

/// 结果过滤
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum OnlyArg {
    /// 全部条目
    All,
    /// 只显示有差异的条目
    Different,
}

/// 输出格式
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum DirFormat {
    /// 树形文本（默认）
    Tree,
    /// JSON（完整结果，供二次核对）
    Json,
    /// CSV（逐条目）
    Csv,
}

/// `diff-dir` 子命令参数
#[derive(Args, Debug)]
pub struct DirDiffArgs {
    /// 左侧目录（基线）
    #[arg(value_name = "LEFT")]
    pub left: std::path::PathBuf,

    /// 右侧目录（目标）
    #[arg(value_name = "RIGHT")]
    pub right: std::path::PathBuf,

    /// 比较口径
    #[arg(long = "compare", value_enum, default_value_t = CompareModeArg::Mtime)]
    pub compare: CompareModeArg,

    /// 最大深度（0 = 不限；根的直接子项深度为 1）
    #[arg(long = "depth", default_value_t = 0)]
    pub depth: usize,

    /// 修改时间容差（毫秒）
    #[arg(long = "tolerance-ms", default_value_t = 2000)]
    pub tolerance_ms: u64,

    /// 文件名区分大小写（默认 Windows 不区分）
    #[arg(long = "case-sensitive", action = ArgAction::SetTrue)]
    pub case_sensitive: bool,

    /// 只显示有差异的条目
    #[arg(long = "only", value_enum, default_value_t = OnlyArg::All)]
    pub only: OnlyArg,

    /// 追加排除的目录名（可多次指定）
    #[arg(long = "exclude-dir", value_name = "NAME")]
    pub exclude_dirs: Vec<String>,

    /// 排除扩展名（不带点，可多次指定）
    #[arg(long = "exclude-ext", value_name = "EXT")]
    pub exclude_exts: Vec<String>,

    /// 不使用默认排除（.git、$RECYCLE.BIN、System Volume Information）
    #[arg(long = "no-default-excludes", action = ArgAction::SetTrue)]
    pub no_default_excludes: bool,

    /// 输出格式
    #[arg(long = "format", value_enum, default_value_t = DirFormat::Tree)]
    pub format: DirFormat,

    /// 输出文件（不指定则写到 stdout）
    #[arg(long = "out-file", value_name = "FILE")]
    pub out_file: Option<std::path::PathBuf>,
}

/// 执行目录对比；返回"是否存在差异"
pub fn run(args: &DirDiffArgs) -> Result<bool> {
    let service = DirDiffService::new(Arc::new(FsEntrySource), Arc::new(Blake3Hasher));

    let mut exclude_dirs = if args.no_default_excludes {
        Vec::new()
    } else {
        DEFAULT_EXCLUDE_DIRS.iter().map(|s| s.to_string()).collect()
    };
    exclude_dirs.extend(args.exclude_dirs.iter().cloned());

    let request = DirDiffRequest {
        left_root: args.left.clone(),
        right_root: args.right.clone(),
        walk: WalkOptions {
            depth: if args.depth == 0 { None } else { Some(args.depth) },
            exclude_dirs,
            exclude_exts: args.exclude_exts.clone(),
        },
        options: CompareOptions {
            mode: args.compare.into(),
            mtime_tolerance_ms: args.tolerance_ms,
            case_insensitive: !args.case_sensitive,
        },
    };

    let result = service.compare(&request)?;
    emit_header(args, &request, &result);

    let body = match args.format {
        DirFormat::Tree => render_tree(&result, args.only),
        DirFormat::Json => serde_json::to_string_pretty(&DirJson {
            kind: "dir",
            result: &result,
        })
        .map(|mut text| {
            text.push('\n');
            text
        })
        .map_err(|e| DomainError::DiffFailed(format!("序列化 JSON 失败：{e}")))?,
        DirFormat::Csv => render_csv(&result, args.only)?,
    };

    write_out(&body, args.out_file.as_deref())?;
    Ok(result.has_differences())
}

fn emit_header(args: &DirDiffArgs, request: &DirDiffRequest, result: &DirDiffResult) {
    eprintln!("对比：{} ↔ {}", result.left_root, result.right_root);
    eprintln!(
        "口径：{}（容差 {} ms）；配对大小写敏感：{}；深度：{}",
        result.mode,
        request.options.mtime_tolerance_ms,
        if request.options.case_insensitive { "否" } else { "是" },
        args.depth
    );
    if !request.walk.exclude_dirs.is_empty() {
        eprintln!("排除目录：{}", request.walk.exclude_dirs.join("、"));
    }
    if !request.walk.exclude_exts.is_empty() {
        eprintln!("排除扩展名：{}", request.walk.exclude_exts.join("、"));
    }
    eprintln!(
        "汇总：条目 {}；相同 {}；内容不同 {}；元数据不同 {}；仅左 {}；仅右 {}；冲突 {}；不可读 {}",
        result.entries.len(),
        result.summary.same,
        result.summary.content_diff,
        result.summary.meta_diff,
        result.summary.left_only,
        result.summary.right_only,
        result.summary.conflict,
        result.summary.unreadable
    );
    eprintln!(
        "总量：左 {}；右 {}",
        ByteSize(result.summary.total_left_bytes),
        ByteSize(result.summary.total_right_bytes)
    );
    eprintln!();
}

fn render_tree(result: &DirDiffResult, only: OnlyArg) -> String {
    let mut out = String::new();
    for entry in &result.entries {
        if only == OnlyArg::Different && !entry.state.is_difference() {
            continue;
        }
        let depth = entry.rel.components().count().saturating_sub(1);
        let indent = "  ".repeat(depth);
        out.push_str(&format!(
            "{indent}[{}] {}{}",
            entry.state.label(),
            display_rel(entry),
            size_part(entry)
        ));
        if entry.is_dir() && entry.has_diff_below {
            out.push_str(&format!("（子差异 {}）", entry.diff_count_below));
        }
        if let Some(note) = &entry.note {
            out.push_str(&format!("  — {note}"));
        }
        out.push('\n');
    }
    if out.is_empty() {
        out.push_str("（无差异）\n");
    }
    out
}

fn display_rel(entry: &DirEntryDiff) -> String {
    let text = entry.rel.display().to_string();
    if entry.is_dir() {
        format!("{text}/")
    } else {
        text
    }
}

fn size_part(entry: &DirEntryDiff) -> String {
    match (&entry.left, &entry.right) {
        (Some(left), Some(right)) if left.kind == EntryKind::Dir => String::new(),
        (Some(left), Some(right)) if left.size == right.size => format!("  ({})", ByteSize(left.size)),
        (Some(left), Some(right)) => format!("  ({} → {})", ByteSize(left.size), ByteSize(right.size)),
        (Some(one), None) | (None, Some(one)) if one.kind == EntryKind::Dir => String::new(),
        (Some(one), None) | (None, Some(one)) => format!("  ({})", ByteSize(one.size)),
        (None, None) => String::new(),
    }
}

fn render_csv(result: &DirDiffResult, only: OnlyArg) -> Result<String> {
    let mut writer = csv::Writer::from_writer(Vec::new());
    writer
        .write_record([
            "相对路径",
            "状态",
            "左类型",
            "左大小",
            "左修改时间",
            "右类型",
            "右大小",
            "右修改时间",
            "说明",
        ])
        .map_err(csv_error)?;
    for entry in &result.entries {
        if only == OnlyArg::Different && !entry.state.is_difference() {
            continue;
        }
        let blank = EntryMeta {
            kind: crate::domain::diff::EntryKind::File,
            size: 0,
            mtime_ms: None,
        };
        let left = entry.left.as_ref().unwrap_or(&blank);
        let right = entry.right.as_ref().unwrap_or(&blank);
        writer
            .write_record([
                entry.rel.display().to_string(),
                entry.state.label().to_string(),
                if entry.left.is_some() {
                    left.kind.label().to_string()
                } else {
                    String::new()
                },
                if entry.left.is_some() {
                    left.size.to_string()
                } else {
                    String::new()
                },
                if entry.left.is_some() {
                    fmt_ms(left.mtime_ms)
                } else {
                    String::new()
                },
                if entry.right.is_some() {
                    right.kind.label().to_string()
                } else {
                    String::new()
                },
                if entry.right.is_some() {
                    right.size.to_string()
                } else {
                    String::new()
                },
                if entry.right.is_some() {
                    fmt_ms(right.mtime_ms)
                } else {
                    String::new()
                },
                entry.note.clone().unwrap_or_default(),
            ])
            .map_err(csv_error)?;
    }
    let bytes = writer
        .into_inner()
        .map_err(|e| DomainError::DiffFailed(format!("写出 CSV 失败：{e}")))?;
    String::from_utf8(bytes).map_err(|e| DomainError::DiffFailed(format!("CSV 编码失败：{e}")))
}

fn csv_error(error: csv::Error) -> DomainError { DomainError::DiffFailed(format!("写出 CSV 失败：{error}")) }

fn fmt_ms(ms: Option<i64>) -> String {
    match ms.and_then(|value| Local.timestamp_millis_opt(value).single()) {
        Some(time) => time.format("%Y-%m-%d %H:%M:%S").to_string(),
        None => String::new(),
    }
}

fn write_out(body: &str, path: Option<&Path>) -> Result<()> {
    match path {
        Some(path) => {
            fs::write(path, body).map_err(|e| DomainError::DiffFailed(format!("写入 {} 失败：{e}", path.display())))
        },
        None => {
            print!("{body}");
            Ok(())
        },
    }
}

#[derive(Serialize)]
struct DirJson<'a> {
    kind: &'static str,
    result: &'a DirDiffResult,
}
