//! `similar` 适配器：把第三方 diff 算法收敛到领域端口
//!
//! 领域层只认 [`LineOp`] 与 [`Span`]，不关心 Myers/Patience/LCS 的差异。
//! 这样将来若因 MSRV 提升切换到 similar 3.x（Histogram），改动只落在本文件。

use similar::{capture_diff_slices, Algorithm, ChangeTag, DiffOp, TextDiff};

use crate::domain::diff::{DiffAlgorithm, LineDiffEngine, LineOp, Span};

/// 基于 similar 的行差异引擎
#[derive(Debug, Clone, Copy, Default)]
pub struct SimilarEngine;

impl LineDiffEngine for SimilarEngine {
    fn diff_keys(&self, left: &[String], right: &[String], algorithm: DiffAlgorithm) -> Vec<LineOp> {
        let alg = match algorithm {
            DiffAlgorithm::Myers => Algorithm::Myers,
            DiffAlgorithm::Patience => Algorithm::Patience,
            DiffAlgorithm::Lcs => Algorithm::Lcs,
        };
        capture_diff_slices(alg, left, right).into_iter().map(map_op).collect()
    }

    fn inline_spans(&self, old: &str, new: &str) -> (Vec<Span>, Vec<Span>) {
        if old == new {
            return (single(old), single(new));
        }

        // 单字/无空白行（代码标识符、中文短句）：字符级细化，才能精确定位改动
        let char_level = old.split_whitespace().count().max(1) == 1 && new.split_whitespace().count().max(1) == 1;
        let diff = if char_level {
            TextDiff::from_chars(old, new)
        } else {
            TextDiff::from_unicode_words(old, new)
        };

        let mut left: Vec<Span> = Vec::new();
        let mut right: Vec<Span> = Vec::new();
        for change in diff.iter_all_changes() {
            match change.tag() {
                ChangeTag::Equal => {
                    push_span(&mut left, change.value(), false);
                    push_span(&mut right, change.value(), false);
                },
                ChangeTag::Delete => push_span(&mut left, change.value(), true),
                ChangeTag::Insert => push_span(&mut right, change.value(), true),
            }
        }
        (left, right)
    }
}

fn map_op(op: DiffOp) -> LineOp {
    match op {
        DiffOp::Equal {
            old_index,
            new_index,
            len,
        } => LineOp::Equal {
            old_index,
            new_index,
            len,
        },
        DiffOp::Delete { old_index, old_len, .. } => LineOp::Delete { old_index, old_len },
        DiffOp::Insert { new_index, new_len, .. } => LineOp::Insert { new_index, new_len },
        DiffOp::Replace {
            old_index,
            old_len,
            new_index,
            new_len,
        } => LineOp::Replace {
            old_index,
            old_len,
            new_index,
            new_len,
        },
    }
}

fn single(text: &str) -> Vec<Span> {
    if text.is_empty() {
        Vec::new()
    } else {
        vec![Span::new(text, false)]
    }
}

/// 合并相邻同类片段，减少渲染时的 label 数量
fn push_span(spans: &mut Vec<Span>, text: &str, emphasis: bool) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = spans.last_mut() {
        if last.emphasis == emphasis {
            last.text.push_str(text);
            return;
        }
    }
    spans.push(Span::new(text, emphasis));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_line_ops() {
        let engine = SimilarEngine;
        let left = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        let right = vec!["a".to_string(), "B".to_string(), "c".to_string(), "d".to_string()];
        let ops = engine.diff_keys(&left, &right, DiffAlgorithm::Myers);
        assert!(matches!(ops[0], LineOp::Equal { .. }));
        assert!(ops.iter().any(|op| matches!(op, LineOp::Replace { .. })));
        assert!(ops.iter().any(|op| matches!(op, LineOp::Insert { .. })));
    }

    #[test]
    fn inline_highlights_only_changed_words() {
        let engine = SimilarEngine;
        let (left, right) = engine.inline_spans("hello world", "hello brave world");
        let left_text: String = left.iter().map(|s| s.text.as_str()).collect();
        let right_text: String = right.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(left_text, "hello world");
        assert_eq!(right_text, "hello brave world");
        assert!(left.iter().all(|s| !s.emphasis), "左侧是右側的子序列，不应强调");
        assert!(
            right.iter().any(|s| s.emphasis && !s.text.trim().is_empty()),
            "新增单词应强调"
        );
    }

    #[test]
    fn inline_highlights_character_tail() {
        let engine = SimilarEngine;
        let (left, right) = engine.inline_spans("abc", "abd");
        assert_eq!(left.last().unwrap().text, "c");
        assert!(left.last().unwrap().emphasis);
        assert_eq!(right.last().unwrap().text, "d");
        assert!(right.last().unwrap().emphasis);
    }

    #[test]
    fn identical_lines_have_no_emphasis() {
        let engine = SimilarEngine;
        let (left, right) = engine.inline_spans("同一行", "同一行");
        assert_eq!(left.len(), 1);
        assert!(!left[0].emphasis);
        assert!(!right[0].emphasis);
    }
}
