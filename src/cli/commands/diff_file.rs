//! `treesize diff`：两个文件的内容对比
//!
//! 差异本体走应用层 `ContentDiffService`，本文件只做参数映射、终端渲染与退出码。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use clap::{ArgAction, Args, ValueEnum};
use serde::Serialize;

use crate::application::{BinarySummary, ContentDiffOutcome, ContentDiffRequest, ContentDiffService};
use crate::domain::diff::{to_unified, DiffAlgorithm, DiffOptions, RowTag, TextDiffModel};
use crate::domain::error::{DomainError, Result};
use crate::infrastructure::{Blake3Hasher, FsTextSource, SimilarEngine};

/// 文本对比输出格式
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum DiffFormat {
    /// 统一差异格式（`diff -u` 风格，可直接贴进变更单）
    Unified,
    /// 左右并排
    SideBySide,
    /// JSON（含逐行状态，供 CI 断言）
    Json,
    /// CSV（逐行核对）
    Csv,
}

/// 行差异算法
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum AlgorithmArg {
    /// Myers（默认，通用）
    Myers,
    /// Patience（对代码/表格更稳定）
    Patience,
    /// LCS（最长公共子序列）
    Lcs,
}

impl From<AlgorithmArg> for DiffAlgorithm {
    fn from(value: AlgorithmArg) -> Self {
        match value {
            AlgorithmArg::Myers => Self::Myers,
            AlgorithmArg::Patience => Self::Patience,
            AlgorithmArg::Lcs => Self::Lcs,
        }
    }
}

/// `diff` 子命令参数
#[derive(Args, Debug)]
pub struct FileDiffArgs {
    /// 左侧文件
    #[arg(value_name = "LEFT")]
    pub left: PathBuf,

    /// 右侧文件
    #[arg(value_name = "RIGHT")]
    pub right: PathBuf,

    /// 输出格式
    #[arg(long = "format", value_enum, default_value_t = DiffFormat::Unified)]
    pub format: DiffFormat,

    /// unified/CSV 的上下文中行数（0 = 只输出差异行）
    #[arg(long = "context", default_value_t = 3)]
    pub context: usize,

    /// 行差异算法
    #[arg(long = "algorithm", value_enum, default_value_t = AlgorithmArg::Myers)]
    pub algorithm: AlgorithmArg,

    /// 忽略行尾差异（CRLF 与 LF 视为相同，仅作提示）
    #[arg(long = "ignore-eol", action = ArgAction::SetTrue)]
    pub ignore_eol: bool,

    /// 忽略空白差异
    #[arg(long = "ignore-whitespace", action = ArgAction::SetTrue)]
    pub ignore_whitespace: bool,

    /// 忽略大小写
    #[arg(long = "ignore-case", action = ArgAction::SetTrue)]
    pub ignore_case: bool,

    /// 输出文件（不指定则写到 stdout）
    #[arg(long = "out-file", value_name = "FILE")]
    pub out_file: Option<PathBuf>,
}

/// 执行文件对比；返回"是否存在差异"
pub fn run(args: &FileDiffArgs) -> Result<bool> {
    let service = ContentDiffService::new(
        Arc::new(FsTextSource::default()),
        Arc::new(SimilarEngine),
        Arc::new(Blake3Hasher),
    );
    let request = ContentDiffRequest {
        left: args.left.clone(),
        right: args.right.clone(),
        options: DiffOptions {
            ignore_whitespace: args.ignore_whitespace,
            ignore_case: args.ignore_case,
        },
        algorithm: args.algorithm.into(),
    };

    let outcome = service.compare(&request)?;
    emit_header(args, &outcome);

    let (body, mut has_diff) = match &outcome {
        ContentDiffOutcome::Text(model) => (render_text(args, model)?, model.has_differences()),
        ContentDiffOutcome::Binary(summary) => (render_binary(args, summary)?, !summary.identical),
    };

    // 忽略行尾时，"只差行尾"不再算差异，否则脚本会因换行符风格误报失败
    if args.ignore_eol {
        if let ContentDiffOutcome::Text(model) = &outcome {
            if model.stats.changed() == 0 && model.flags.only_eol_differs {
                has_diff = false;
            }
        }
    }

    write_out(&body, args.out_file.as_deref())?;
    Ok(has_diff)
}

/// 比较口径回显（写 stderr，保持 stdout 的 diff 可被管道消费）
fn emit_header(args: &FileDiffArgs, outcome: &ContentDiffOutcome) {
    eprintln!("对比：{} ↔ {}", args.left.display(), args.right.display());
    match outcome {
        ContentDiffOutcome::Text(model) => {
            eprintln!(
                "编码：{} / {} ↔ {} / {}",
                model.left_meta.encoding,
                model.left_meta.line_ending.label(),
                model.right_meta.encoding,
                model.right_meta.line_ending.label()
            );
            eprintln!(
                "口径：算法 {}；忽略空白 {}；忽略大小写 {}；忽略行尾 {}",
                args.algorithm.label(),
                yes_no(args.ignore_whitespace),
                yes_no(args.ignore_case),
                yes_no(args.ignore_eol)
            );
            eprintln!(
                "统计：相同 {}；删除 {}；新增 {}；修改 {}",
                model.stats.equal, model.stats.delete, model.stats.insert, model.stats.replace
            );
            if model.flags.only_eol_differs {
                eprintln!(
                    "提示：两侧仅行尾不同（{}）",
                    if args.ignore_eol {
                        "已忽略"
                    } else {
                        "未忽略，按差异处理"
                    }
                );
            }
            if model.flags.only_whitespace_differs {
                eprintln!("提示：两侧仅空白不同");
            }
            if model.flags.only_case_differs {
                eprintln!("提示：两侧仅大小写不同");
            }
        },
        ContentDiffOutcome::Binary(summary) => {
            eprintln!(
                "降级：{}（左 {} ↔ 右 {}）",
                summary.reason,
                crate::domain::value_objects::ByteSize(summary.left_bytes),
                crate::domain::value_objects::ByteSize(summary.right_bytes)
            );
        },
    }
    eprintln!();
}

fn yes_no(flag: bool) -> &'static str {
    if flag {
        "是"
    } else {
        "否"
    }
}

fn render_text(args: &FileDiffArgs, model: &TextDiffModel) -> Result<String> {
    match args.format {
        DiffFormat::Unified => {
            let mut out = String::new();
            out.push_str(&format!("--- {}\n", model.left_label));
            out.push_str(&format!("+++ {}\n", model.right_label));
            out.push_str(&to_unified(model, args.context));
            Ok(out)
        },
        DiffFormat::SideBySide => Ok(render_side_by_side(model)),
        DiffFormat::Json => serde_json::to_string_pretty(&TextJson { kind: "text", model })
            .map(|mut text| {
                text.push('\n');
                text
            })
            .map_err(|e| DomainError::DiffFailed(format!("序列化 JSON 失败：{e}"))),
        DiffFormat::Csv => render_csv(model),
    }
}

fn render_binary(args: &FileDiffArgs, summary: &BinarySummary) -> Result<String> {
    match args.format {
        DiffFormat::Json => serde_json::to_string_pretty(&BinaryJson {
            kind: "binary",
            summary,
        })
        .map(|mut text| {
            text.push('\n');
            text
        })
        .map_err(|e| DomainError::DiffFailed(format!("序列化 JSON 失败：{e}"))),
        DiffFormat::Csv => Ok(format!("状态,说明\n降级,{}\n", summary.reason.replace(',', "，"))),
        _ => Ok(format!(
            "（无法逐行对比：{}）\n左：{} 字节\n右：{} 字节\n结论：{}\n",
            summary.reason,
            summary.left_bytes,
            summary.right_bytes,
            if summary.identical {
                "内容一致"
            } else {
                "内容不同"
            }
        )),
    }
}

#[derive(Serialize)]
struct TextJson<'a> {
    kind: &'static str,
    model: &'a TextDiffModel,
}

#[derive(Serialize)]
struct BinaryJson<'a> {
    kind: &'static str,
    summary: &'a BinarySummary,
}

fn render_side_by_side(model: &TextDiffModel) -> String {
    const W: usize = 60;
    let mut out = String::new();
    out.push_str(&format!(
        "{:<6} {:<W$} | {:<W$} {:>6}\n",
        "左行",
        "左侧内容",
        "右侧内容",
        "右行",
        W = W
    ));
    out.push_str(&format!("{}\n", "-".repeat(W * 2 + 20)));
    for row in &model.rows {
        let marker = match row.tag {
            RowTag::Equal => ' ',
            RowTag::Delete => '-',
            RowTag::Insert => '+',
            RowTag::Replace => '~',
        };
        out.push_str(&format!(
            "{:<6} {:<W$} | {:<W$} {:>6} {}\n",
            row.left_no.map(|n| n.to_string()).unwrap_or_default(),
            fit(&row.left_text(), W),
            fit(&row.right_text(), W),
            row.right_no.map(|n| n.to_string()).unwrap_or_default(),
            marker,
            W = W
        ));
    }
    out
}

fn render_csv(model: &TextDiffModel) -> Result<String> {
    let mut writer = csv::Writer::from_writer(Vec::new());
    writer
        .write_record(["左行号", "右行号", "状态", "左侧内容", "右侧内容"])
        .map_err(csv_error)?;
    for row in &model.rows {
        writer
            .write_record([
                row.left_no.map(|n| n.to_string()).unwrap_or_default(),
                row.right_no.map(|n| n.to_string()).unwrap_or_default(),
                row.tag_label().to_string(),
                row.left_text(),
                row.right_text(),
            ])
            .map_err(csv_error)?;
    }
    let bytes = writer
        .into_inner()
        .map_err(|e| DomainError::DiffFailed(format!("写出 CSV 失败：{e}")))?;
    String::from_utf8(bytes).map_err(|e| DomainError::DiffFailed(format!("CSV 编码失败：{e}")))
}

fn csv_error(error: csv::Error) -> DomainError { DomainError::DiffFailed(format!("写出 CSV 失败：{error}")) }

/// 按字符数截断，保证中文与宽字符不会把表格撑破
fn fit(text: &str, width: usize) -> String {
    let expanded = text.replace('\t', "    ");
    let count = expanded.chars().count();
    if count <= width {
        return expanded;
    }
    let mut out: String = expanded.chars().take(width.saturating_sub(1)).collect();
    out.push('…');
    out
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

/// 行状态的中文标签（CSV/unified 之外的展示用）
trait RowTagLabel {
    fn tag_label(&self) -> &'static str;
}

impl RowTagLabel for crate::domain::diff::DiffRow {
    fn tag_label(&self) -> &'static str {
        match self.tag {
            RowTag::Equal => "相同",
            RowTag::Delete => "删除",
            RowTag::Insert => "新增",
            RowTag::Replace => "修改",
        }
    }
}

impl AlgorithmArg {
    fn label(&self) -> &'static str {
        match self {
            Self::Myers => "myers",
            Self::Patience => "patience",
            Self::Lcs => "lcs",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_truncates_by_characters() {
        assert_eq!(fit("abc", 5), "abc");
        assert_eq!(fit("中文测试", 3), "中文…");
        assert_eq!(fit("a\tb", 10), "a    b");
    }
}
