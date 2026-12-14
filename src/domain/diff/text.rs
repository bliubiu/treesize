//! 文本内容对比的领域模型
//!
//! 本模块只描述"差异是什么样"，不依赖任何具体 diff 算法实现。
//! 算法适配器位于 `infrastructure/line_diff_engine.rs`，通过 [`LineDiffEngine`] 端口注入，
//! 便于单元测试使用桩实现，也避免领域层被第三方 crate 绑死。

use serde::{Deserialize, Serialize};

use super::ports::LineDiffEngine;

/// 差异行标记
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RowTag {
    /// 两侧相同
    Equal,
    /// 仅左侧存在（删除）
    Delete,
    /// 仅右侧存在（新增）
    Insert,
    /// 两侧都有但内容不同（修改）
    Replace,
}

/// 行内片段。`emphasis` 为真表示该片段是真正的变化点，用于行内高亮。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Span {
    pub text: String,
    pub emphasis: bool,
}

impl Span {
    pub fn new(text: impl Into<String>, emphasis: bool) -> Self {
        Self {
            text: text.into(),
            emphasis,
        }
    }
}

/// 一行差异。左右两栏共用同一个 `rows` 下标，因此滚动天然同步。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffRow {
    /// 左行号（1 起，缺省表示该侧无此行）
    pub left_no: Option<u32>,
    /// 右行号（1 起）
    pub right_no: Option<u32>,
    pub tag: RowTag,
    pub left: Vec<Span>,
    pub right: Vec<Span>,
}

impl DiffRow {
    /// 左侧纯文本
    pub fn left_text(&self) -> String { self.left.iter().map(|s| s.text.as_str()).collect() }

    /// 右侧纯文本
    pub fn right_text(&self) -> String { self.right.iter().map(|s| s.text.as_str()).collect() }
}

/// 连续差异区间（行下标，左闭右开），用于"上一个/下一个差异"导航。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HunkRange {
    pub start: usize,
    pub end: usize,
}

/// 差异统计
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffStats {
    pub equal: usize,
    pub delete: usize,
    pub insert: usize,
    pub replace: usize,
}

impl DiffStats {
    pub fn changed(&self) -> usize { self.delete + self.insert + self.replace }

    pub fn has_differences(&self) -> bool { self.changed() > 0 }
}

/// 特殊差异提示：内容只差行尾/空白/大小写时，必须显式告知用户，
/// 不能因为默认忽略而被悄悄抹平。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffFlags {
    pub only_eol_differs: bool,
    pub only_whitespace_differs: bool,
    pub only_case_differs: bool,
}

impl DiffFlags {
    pub fn any(&self) -> bool { self.only_eol_differs || self.only_whitespace_differs || self.only_case_differs }
}

/// 行尾风格
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LineEnding {
    Lf,
    CrLf,
    Cr,
    Mixed,
    None,
}

impl LineEnding {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Lf => "LF",
            Self::CrLf => "CRLF",
            Self::Cr => "CR",
            Self::Mixed => "混合行尾",
            Self::None => "空文件",
        }
    }
}

/// 单侧文本元信息
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextMeta {
    /// 编码显示名（UTF-8 / UTF-16LE / GBK 等）
    pub encoding: String,
    pub line_ending: LineEnding,
    /// 文件字节数
    pub bytes: u64,
    /// 行数
    pub lines: usize,
}

/// 文本对比选项
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[derive(Default)]
pub struct DiffOptions {
    /// 忽略空白差异（折叠连续空白并去除首尾）
    pub ignore_whitespace: bool,
    /// 忽略大小写
    pub ignore_case: bool,
}


/// 完整的文本差异模型
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TextDiffModel {
    pub left_label: String,
    pub right_label: String,
    pub left_meta: TextMeta,
    pub right_meta: TextMeta,
    pub rows: Vec<DiffRow>,
    pub hunks: Vec<HunkRange>,
    pub stats: DiffStats,
    pub flags: DiffFlags,
}

impl TextDiffModel {
    pub fn has_differences(&self) -> bool { self.stats.has_differences() || self.flags.only_eol_differs }

    /// 是否逐字节完全相同（含行尾）
    pub fn is_identical(&self) -> bool {
        !self.has_differences() && !self.flags.any() && self.left_meta.bytes == self.right_meta.bytes
    }

    pub fn plain_left(&self) -> Vec<String> { self.rows.iter().map(|r| r.left_text()).collect() }

    pub fn plain_right(&self) -> Vec<String> { self.rows.iter().map(|r| r.right_text()).collect() }
}

/// 构造模型所需输入
pub struct ModelInput<'a> {
    pub left_label: &'a str,
    pub right_label: &'a str,
    pub left_lines: &'a [String],
    pub right_lines: &'a [String],
    pub ops: &'a [LineOp],
    pub left_meta: TextMeta,
    pub right_meta: TextMeta,
}

/// 与算法无关的行差异操作
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineOp {
    Equal {
        old_index: usize,
        new_index: usize,
        len: usize,
    },
    Delete {
        old_index: usize,
        old_len: usize,
    },
    Insert {
        new_index: usize,
        new_len: usize,
    },
    Replace {
        old_index: usize,
        old_len: usize,
        new_index: usize,
        new_len: usize,
    },
}

/// 单行超过该字节数时跳过行内细化，避免词级 diff 拖慢 UI
const INLINE_LIMIT_BYTES: usize = 200_000;

/// 按行切分，保留空行但去掉行尾符
///
/// - `"a\n"` → `["a"]`
/// - `"a\n\n"` → `["a", ""]`
/// - 空文本 → `[]`
pub fn split_lines(text: &str) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut lines: Vec<String> = text
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line).to_string())
        .collect();
    if text.ends_with('\n') {
        lines.pop();
    }
    lines
}

/// 探测主导行尾风格
pub fn detect_line_ending(text: &str) -> LineEnding {
    let bytes = text.as_bytes();
    let mut crlf = 0usize;
    let mut lf = 0usize;
    let mut cr = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'\r' => {
                if bytes.get(i + 1) == Some(&b'\n') {
                    crlf += 1;
                    i += 2;
                    continue;
                }
                cr += 1;
            },
            b'\n' => lf += 1,
            _ => {},
        }
        i += 1;
    }
    match (crlf, lf, cr) {
        (0, 0, 0) => LineEnding::None,
        (_, 0, 0) => LineEnding::CrLf,
        (0, _, 0) => LineEnding::Lf,
        (0, 0, _) => LineEnding::Cr,
        _ => LineEnding::Mixed,
    }
}

/// 归一化行尾（CRLF / CR → LF），仅用于"是否只差行尾"的判定
fn normalize_eol(text: &str) -> String { text.replace("\r\n", "\n").replace('\r', "\n") }

/// 折叠空白
fn collapse_whitespace(text: &str) -> String { text.split_whitespace().collect::<Vec<_>>().join(" ") }

/// 生成参与比较的键：按选项折叠空白与大小写
pub fn prepare_keys(lines: &[String], options: &DiffOptions) -> Vec<String> {
    lines
        .iter()
        .map(|line| {
            let mut key = line.clone();
            if options.ignore_whitespace {
                key = collapse_whitespace(&key);
            }
            if options.ignore_case {
                key = key.to_lowercase();
            }
            key
        })
        .collect()
}

/// 判定"只差行尾 / 只差空白 / 只差大小写"
pub fn detect_flags(left_raw: &str, right_raw: &str) -> DiffFlags {
    if left_raw == right_raw {
        return DiffFlags::default();
    }
    let left = normalize_eol(left_raw);
    let right = normalize_eol(right_raw);
    if left == right {
        return DiffFlags {
            only_eol_differs: true,
            ..Default::default()
        };
    }
    if collapse_whitespace(&left) == collapse_whitespace(&right) {
        return DiffFlags {
            only_whitespace_differs: true,
            ..Default::default()
        };
    }
    if left.to_lowercase() == right.to_lowercase() {
        return DiffFlags {
            only_case_differs: true,
            ..Default::default()
        };
    }
    DiffFlags::default()
}

/// 由行操作构造完整模型。左右两侧共用行下标，滚动同步无需额外联动。
pub fn build_model(input: ModelInput<'_>, engine: &dyn LineDiffEngine) -> TextDiffModel {
    let mut rows: Vec<DiffRow> = Vec::new();

    for op in input.ops {
        match *op {
            LineOp::Equal {
                old_index,
                new_index,
                len,
            } => {
                for k in 0..len {
                    rows.push(DiffRow {
                        left_no: Some((old_index + k + 1) as u32),
                        right_no: Some((new_index + k + 1) as u32),
                        tag: RowTag::Equal,
                        left: single_span(input.left_lines.get(old_index + k)),
                        right: single_span(input.right_lines.get(new_index + k)),
                    });
                }
            },
            LineOp::Delete { old_index, old_len } => {
                for k in 0..old_len {
                    rows.push(DiffRow {
                        left_no: Some((old_index + k + 1) as u32),
                        right_no: None,
                        tag: RowTag::Delete,
                        left: single_span(input.left_lines.get(old_index + k)),
                        right: Vec::new(),
                    });
                }
            },
            LineOp::Insert { new_index, new_len } => {
                for k in 0..new_len {
                    rows.push(DiffRow {
                        left_no: None,
                        right_no: Some((new_index + k + 1) as u32),
                        tag: RowTag::Insert,
                        left: Vec::new(),
                        right: single_span(input.right_lines.get(new_index + k)),
                    });
                }
            },
            LineOp::Replace {
                old_index,
                old_len,
                new_index,
                new_len,
            } => {
                let paired = old_len.min(new_len);
                for k in 0..paired {
                    let (left_spans, right_spans) = inline_spans(
                        input.left_lines.get(old_index + k),
                        input.right_lines.get(new_index + k),
                        engine,
                    );
                    rows.push(DiffRow {
                        left_no: Some((old_index + k + 1) as u32),
                        right_no: Some((new_index + k + 1) as u32),
                        tag: RowTag::Replace,
                        left: left_spans,
                        right: right_spans,
                    });
                }
                for k in paired..old_len {
                    rows.push(DiffRow {
                        left_no: Some((old_index + k + 1) as u32),
                        right_no: None,
                        tag: RowTag::Delete,
                        left: single_span(input.left_lines.get(old_index + k)),
                        right: Vec::new(),
                    });
                }
                for k in paired..new_len {
                    rows.push(DiffRow {
                        left_no: None,
                        right_no: Some((new_index + k + 1) as u32),
                        tag: RowTag::Insert,
                        left: Vec::new(),
                        right: single_span(input.right_lines.get(new_index + k)),
                    });
                }
            },
        }
    }

    let stats = stats_of(&rows);
    let hunks = hunks_of(&rows);

    TextDiffModel {
        left_label: input.left_label.to_string(),
        right_label: input.right_label.to_string(),
        left_meta: input.left_meta,
        right_meta: input.right_meta,
        rows,
        hunks,
        stats,
        flags: DiffFlags::default(),
    }
}

fn single_span(line: Option<&String>) -> Vec<Span> {
    match line {
        Some(text) if !text.is_empty() => vec![Span::new(text.clone(), false)],
        Some(_) => Vec::new(),
        None => Vec::new(),
    }
}

fn inline_spans(old: Option<&String>, new: Option<&String>, engine: &dyn LineDiffEngine) -> (Vec<Span>, Vec<Span>) {
    let (old, new) = match (old, new) {
        (Some(o), Some(n)) => (o, n),
        _ => return (Vec::new(), Vec::new()),
    };
    if old == new || old.len() > INLINE_LIMIT_BYTES || new.len() > INLINE_LIMIT_BYTES {
        return (single_span(Some(old)), single_span(Some(new)));
    }
    engine.inline_spans(old, new)
}

fn stats_of(rows: &[DiffRow]) -> DiffStats {
    let mut stats = DiffStats::default();
    for row in rows {
        match row.tag {
            RowTag::Equal => stats.equal += 1,
            RowTag::Delete => stats.delete += 1,
            RowTag::Insert => stats.insert += 1,
            RowTag::Replace => stats.replace += 1,
        }
    }
    stats
}

fn hunks_of(rows: &[DiffRow]) -> Vec<HunkRange> {
    let mut hunks: Vec<HunkRange> = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        if row.tag == RowTag::Equal {
            continue;
        }
        match hunks.last_mut() {
            // 仅相邻行才合并，跨过相同行就开新差异段
            Some(last) if last.end == i => last.end = i + 1,
            _ => hunks.push(HunkRange { start: i, end: i + 1 }),
        }
    }
    hunks
}

/// 展开上下文并合并重叠的区间，用于导出 unified diff
fn unified_groups(rows_len: usize, hunks: &[HunkRange], context: usize) -> Vec<(usize, usize)> {
    let mut groups: Vec<(usize, usize)> = Vec::new();
    for hunk in hunks {
        let start = hunk.start.saturating_sub(context);
        let end = (hunk.end + context).min(rows_len);
        match groups.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => groups.push((start, end)),
        }
    }
    groups
}

/// 导出 unified diff（`git diff` 风格，行号从 1 起）
pub fn to_unified(model: &TextDiffModel, context: usize) -> String {
    if model.hunks.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    for (start, end) in unified_groups(model.rows.len(), &model.hunks, context) {
        let old_start = model.rows[..start]
            .iter()
            .rev()
            .find_map(|r| r.left_no)
            .map(|n| n as usize + 1)
            .unwrap_or(1);
        let new_start = model.rows[..start]
            .iter()
            .rev()
            .find_map(|r| r.right_no)
            .map(|n| n as usize + 1)
            .unwrap_or(1);
        let old_count = model.rows[start..end].iter().filter(|r| r.left_no.is_some()).count();
        let new_count = model.rows[start..end].iter().filter(|r| r.right_no.is_some()).count();

        out.push_str(&format!("@@ -{old_start},{old_count} +{new_start},{new_count} @@\n"));
        for row in &model.rows[start..end] {
            match row.tag {
                RowTag::Equal => {
                    out.push(' ');
                    out.push_str(&row.left_text());
                    out.push('\n');
                },
                RowTag::Delete => {
                    out.push('-');
                    out.push_str(&row.left_text());
                    out.push('\n');
                },
                RowTag::Insert => {
                    out.push('+');
                    out.push_str(&row.right_text());
                    out.push('\n');
                },
                RowTag::Replace => {
                    out.push('-');
                    out.push_str(&row.left_text());
                    out.push('\n');
                    out.push('+');
                    out.push_str(&row.right_text());
                    out.push('\n');
                },
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::diff::ports::DiffAlgorithm;

    /// 桩引擎：按预置操作返回，不参与真实比较
    struct StubEngine {
        ops: Vec<LineOp>,
    }

    impl LineDiffEngine for StubEngine {
        fn diff_keys(&self, _left: &[String], _right: &[String], _algorithm: DiffAlgorithm) -> Vec<LineOp> {
            self.ops.clone()
        }

        fn inline_spans(&self, old: &str, new: &str) -> (Vec<Span>, Vec<Span>) {
            let prefix = old.chars().zip(new.chars()).take_while(|(a, b)| a == b).count();
            let old_head: String = old.chars().take(prefix).collect();
            let new_head: String = new.chars().take(prefix).collect();
            let old_tail: String = old.chars().skip(prefix).collect();
            let new_tail: String = new.chars().skip(prefix).collect();
            (
                vec![Span::new(old_head, false), Span::new(old_tail, true)],
                vec![Span::new(new_head, false), Span::new(new_tail, true)],
            )
        }
    }

    fn meta(lines: usize) -> TextMeta {
        TextMeta {
            encoding: "UTF-8".into(),
            line_ending: LineEnding::Lf,
            bytes: 0,
            lines,
        }
    }

    #[test]
    fn split_lines_keeps_blank_lines() {
        assert_eq!(split_lines("a\nb\n"), vec!["a", "b"]);
        assert_eq!(split_lines("a\n\n"), vec!["a", ""]);
        assert_eq!(split_lines(""), Vec::<String>::new());
        assert_eq!(split_lines("a\r\nb"), vec!["a", "b"]);
    }

    #[test]
    fn detect_eol_styles() {
        assert_eq!(detect_line_ending("a\nb\n"), LineEnding::Lf);
        assert_eq!(detect_line_ending("a\r\nb\r\n"), LineEnding::CrLf);
        assert_eq!(detect_line_ending("a\rb"), LineEnding::Cr);
        assert_eq!(detect_line_ending("a\r\nb\n"), LineEnding::Mixed);
        assert_eq!(detect_line_ending(""), LineEnding::None);
    }

    #[test]
    fn flags_only_eol() {
        let flags = detect_flags("a\nb\n", "a\r\nb\r\n");
        assert!(flags.only_eol_differs);
        assert!(!flags.only_whitespace_differs);
    }

    #[test]
    fn flags_only_whitespace_and_case() {
        assert!(detect_flags("a  b", "a b").only_whitespace_differs);
        assert!(detect_flags("SELECT", "select").only_case_differs);
        assert!(!detect_flags("a", "b").any());
    }

    #[test]
    fn build_model_rows_and_stats() {
        let left = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        let right = vec!["a".to_string(), "B".to_string(), "c".to_string()];
        let ops = vec![
            LineOp::Equal {
                old_index: 0,
                new_index: 0,
                len: 1,
            },
            LineOp::Replace {
                old_index: 1,
                old_len: 1,
                new_index: 1,
                new_len: 1,
            },
            LineOp::Equal {
                old_index: 2,
                new_index: 2,
                len: 1,
            },
        ];
        let engine = StubEngine { ops: ops.clone() };
        let model = build_model(
            ModelInput {
                left_label: "左",
                right_label: "右",
                left_lines: &left,
                right_lines: &right,
                ops: &ops,
                left_meta: meta(3),
                right_meta: meta(3),
            },
            &engine,
        );
        assert_eq!(model.rows.len(), 3);
        assert_eq!(model.stats.equal, 2);
        assert_eq!(model.stats.replace, 1);
        assert!(model.has_differences());
        assert_eq!(model.hunks.len(), 1);
        assert_eq!(model.rows[1].left_no, Some(2));
        // 行内高亮：b → B 无公共前缀，整段强调
        assert_eq!(model.rows[1].left[1].text, "b");
        assert!(model.rows[1].left[1].emphasis);
    }

    #[test]
    fn build_model_uneven_replace() {
        let left = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        let right = vec!["x".to_string()];
        let ops = vec![LineOp::Replace {
            old_index: 0,
            old_len: 3,
            new_index: 0,
            new_len: 1,
        }];
        let engine = StubEngine { ops: ops.clone() };
        let model = build_model(
            ModelInput {
                left_label: "",
                right_label: "",
                left_lines: &left,
                right_lines: &right,
                ops: &ops,
                left_meta: meta(3),
                right_meta: meta(1),
            },
            &engine,
        );
        // 1 行成对 + 2 行纯删除
        assert_eq!(model.rows.len(), 3);
        assert_eq!(model.rows[1].tag, RowTag::Delete);
        assert_eq!(model.rows[1].left_no, Some(2));
        assert_eq!(model.rows[1].right_no, None);
    }

    #[test]
    fn hunks_do_not_merge_across_equal_rows() {
        let left = vec!["a".into(), "b".into(), "c".into(), "d".into()];
        let right = vec!["A".into(), "b".into(), "C".into(), "d".into()];
        let ops = vec![
            LineOp::Replace {
                old_index: 0,
                old_len: 1,
                new_index: 0,
                new_len: 1,
            },
            LineOp::Equal {
                old_index: 1,
                new_index: 1,
                len: 1,
            },
            LineOp::Replace {
                old_index: 2,
                old_len: 1,
                new_index: 2,
                new_len: 1,
            },
            LineOp::Equal {
                old_index: 3,
                new_index: 3,
                len: 1,
            },
        ];
        let engine = StubEngine { ops: ops.clone() };
        let model = build_model(
            ModelInput {
                left_label: "",
                right_label: "",
                left_lines: &left,
                right_lines: &right,
                ops: &ops,
                left_meta: meta(4),
                right_meta: meta(4),
            },
            &engine,
        );
        assert_eq!(model.hunks.len(), 2);
        assert_eq!(model.hunks[0], HunkRange { start: 0, end: 1 });
        assert_eq!(model.hunks[1], HunkRange { start: 2, end: 3 });
    }

    #[test]
    fn unified_diff_headers() {
        let left = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        let right = vec!["a".to_string(), "B".to_string(), "c".to_string()];
        let ops = vec![
            LineOp::Equal {
                old_index: 0,
                new_index: 0,
                len: 1,
            },
            LineOp::Replace {
                old_index: 1,
                old_len: 1,
                new_index: 1,
                new_len: 1,
            },
            LineOp::Equal {
                old_index: 2,
                new_index: 2,
                len: 1,
            },
        ];
        let engine = StubEngine { ops: ops.clone() };
        let model = build_model(
            ModelInput {
                left_label: "",
                right_label: "",
                left_lines: &left,
                right_lines: &right,
                ops: &ops,
                left_meta: meta(3),
                right_meta: meta(3),
            },
            &engine,
        );
        let text = to_unified(&model, 3);
        assert!(text.starts_with("@@ -1,3 +1,3 @@"), "{text}");
        assert!(text.contains("-b\n"), "{text}");
        assert!(text.contains("+B\n"), "{text}");
    }

    #[test]
    fn prepare_keys_respects_options() {
        let lines = vec![" A  b ".to_string()];
        let keys = prepare_keys(
            &lines,
            &DiffOptions {
                ignore_whitespace: true,
                ..Default::default()
            },
        );
        assert_eq!(keys[0], "A b");
        let keys = prepare_keys(
            &lines,
            &DiffOptions {
                ignore_whitespace: true,
                ignore_case: true,
            },
        );
        assert_eq!(keys[0], "a b");
    }
}
