//! 文本内容对比服务
//!
//! 编排一次"两个文件的内容对比"：读取 → 二进制/超限降级 → 行差异 → 行内高亮。
//! 纯算法与模型构造留在领域层，本层只负责端口注入、降级策略与结果装配。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::domain::diff::{
    build_model, detect_flags, prepare_keys, split_lines, DiffAlgorithm, DiffOptions, FileHasher, LineDiffEngine,
    ModelInput, TextDiffModel, TextDocument, TextMeta, TextSource,
};
use crate::domain::error::{DomainError, Result};

/// 内容对比请求
#[derive(Debug, Clone)]
pub struct ContentDiffRequest {
    pub left: PathBuf,
    pub right: PathBuf,
    /// 忽略空白 / 忽略大小写
    pub options: DiffOptions,
    pub algorithm: DiffAlgorithm,
}

impl ContentDiffRequest {
    /// 使用默认选项（不忽略任何差异，Myers 算法）
    pub fn new(left: impl Into<PathBuf>, right: impl Into<PathBuf>) -> Self {
        Self {
            left: left.into(),
            right: right.into(),
            options: DiffOptions::default(),
            algorithm: DiffAlgorithm::Myers,
        }
    }
}

/// 二进制或超限文件的降级结果
///
/// 这类文件不能逐行展示，只能给出"字节是否一致"的结论，
/// 避免用乱码文本误导用户以为看到了完整差异。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BinarySummary {
    pub left_bytes: u64,
    pub right_bytes: u64,
    /// 大小相同且哈希一致时才为真
    pub identical: bool,
    /// 降级原因（二进制 / 超过解码上限）
    pub reason: String,
}

/// 内容对比结果
#[derive(Debug, Clone)]
pub enum ContentDiffOutcome {
    /// 文本对比成功
    Text(Box<TextDiffModel>),
    /// 无法按文本比较，降级为字节级结论
    Binary(BinarySummary),
}

impl ContentDiffOutcome {
    pub fn has_differences(&self) -> bool {
        match self {
            Self::Text(model) => model.has_differences(),
            Self::Binary(summary) => !summary.identical,
        }
    }
}

/// 文本内容对比服务
pub struct ContentDiffService {
    text: Arc<dyn TextSource>,
    engine: Arc<dyn LineDiffEngine>,
    hasher: Arc<dyn FileHasher>,
}

impl ContentDiffService {
    pub fn new(text: Arc<dyn TextSource>, engine: Arc<dyn LineDiffEngine>, hasher: Arc<dyn FileHasher>) -> Self {
        Self { text, engine, hasher }
    }

    /// 对比两个文件
    pub fn compare(&self, request: &ContentDiffRequest) -> Result<ContentDiffOutcome> {
        let left = self.text.load(&request.left)?;
        let right = self.text.load(&request.right)?;
        self.compare_documents(request, &left, &right)
    }

    /// 对比两个文件的便捷入口
    pub fn compare_paths(&self, left: &Path, right: &Path) -> Result<ContentDiffOutcome> {
        self.compare(&ContentDiffRequest::new(left, right))
    }

    /// 对已加载的文本做对比
    ///
    /// 拆出来是为了：GUI 可复用同一份读取结果、单元测试可绕过真实磁盘。
    pub fn compare_documents(
        &self,
        request: &ContentDiffRequest,
        left: &TextDocument,
        right: &TextDocument,
    ) -> Result<ContentDiffOutcome> {
        if left.is_binary || right.is_binary || left.truncated || right.truncated {
            let summary = self.binary_summary(&request.left, &request.right, left, right)?;
            return Ok(ContentDiffOutcome::Binary(summary));
        }
        let model = self.diff_text(request, left, right);
        Ok(ContentDiffOutcome::Text(Box::new(model)))
    }

    /// 纯文本差异模型（两侧已解码）
    pub fn diff_text(&self, request: &ContentDiffRequest, left: &TextDocument, right: &TextDocument) -> TextDiffModel {
        let left_lines = split_lines(&left.text);
        let right_lines = split_lines(&right.text);
        // 参与比较的键按选项归一化；行内容本身保持原样，便于展示真实差异
        let left_keys = prepare_keys(&left_lines, &request.options);
        let right_keys = prepare_keys(&right_lines, &request.options);
        let ops = self.engine.diff_keys(&left_keys, &right_keys, request.algorithm);

        let mut model = build_model(
            ModelInput {
                left_label: &label_of(&request.left),
                right_label: &label_of(&request.right),
                left_lines: &left_lines,
                right_lines: &right_lines,
                ops: &ops,
                left_meta: meta_of(left, left_lines.len()),
                right_meta: meta_of(right, right_lines.len()),
            },
            self.engine.as_ref(),
        );
        // 只差行尾/空白/大小写时，必须显式提示，不能因为忽略选项而静默
        model.flags = detect_flags(&left.text, &right.text);
        model
    }

    fn binary_summary(
        &self,
        left_path: &Path,
        right_path: &Path,
        left: &TextDocument,
        right: &TextDocument,
    ) -> Result<BinarySummary> {
        let mut reasons: Vec<&str> = Vec::new();
        if left.is_binary {
            reasons.push("左侧为二进制");
        }
        if right.is_binary {
            reasons.push("右侧为二进制");
        }
        if left.truncated {
            reasons.push("左侧超过解码上限");
        }
        if right.truncated {
            reasons.push("右侧超过解码上限");
        }

        if left.bytes != right.bytes {
            return Ok(BinarySummary {
                left_bytes: left.bytes,
                right_bytes: right.bytes,
                identical: false,
                reason: format!(
                    "{}；大小不同（{} vs {} 字节），按字节判定为差异",
                    reasons.join("、"),
                    left.bytes,
                    right.bytes
                ),
            });
        }

        let left_hash = self.hasher.hash_file(left_path);
        let right_hash = self.hasher.hash_file(right_path);
        match (left_hash, right_hash) {
            (Ok(l), Ok(r)) => Ok(BinarySummary {
                left_bytes: left.bytes,
                right_bytes: right.bytes,
                identical: l == r,
                reason: format!(
                    "{}；大小相同，已按 BLAKE3 校验内容（{}）",
                    reasons.join("、"),
                    if l == r { "一致" } else { "不一致" }
                ),
            }),
            (Err(e), _) | (_, Err(e)) => Err(DomainError::DiffFailed(format!("二进制文件哈希失败：{e}"))),
        }
    }
}

fn meta_of(document: &TextDocument, lines: usize) -> TextMeta {
    TextMeta {
        encoding: document.encoding.clone(),
        line_ending: document.line_ending,
        bytes: document.bytes,
        lines,
    }
}

fn label_of(path: &Path) -> String { path.display().to_string() }

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::domain::diff::{LineEnding, RowTag};
    use crate::infrastructure::SimilarEngine;

    /// 内存文本来源
    struct FakeTextSource {
        map: HashMap<PathBuf, TextDocument>,
    }

    impl TextSource for FakeTextSource {
        fn load(&self, path: &Path) -> Result<TextDocument> {
            self.map
                .get(path)
                .cloned()
                .ok_or_else(|| DomainError::PathNotFound(path.display().to_string()))
        }
    }

    /// 固定哈希
    struct FixedHasher(&'static str);

    impl FileHasher for FixedHasher {
        fn hash_file(&self, _path: &Path) -> Result<String> { Ok(self.0.to_string()) }
    }

    fn doc(text: &str, encoding: &str, is_binary: bool, truncated: bool) -> TextDocument {
        TextDocument {
            text: text.to_string(),
            encoding: encoding.to_string(),
            line_ending: LineEnding::Lf,
            bytes: text.len() as u64,
            is_binary,
            truncated,
        }
    }

    fn service(left: TextDocument, right: TextDocument) -> ContentDiffService {
        let mut map = HashMap::new();
        map.insert(PathBuf::from("L"), left);
        map.insert(PathBuf::from("R"), right);
        ContentDiffService::new(
            Arc::new(FakeTextSource { map }),
            Arc::new(SimilarEngine),
            Arc::new(FixedHasher("fixed")),
        )
    }

    #[test]
    fn compares_text_and_marks_replace_rows() {
        let svc = service(
            doc("a\nb\nc", "UTF-8", false, false),
            doc("a\nB\nc", "UTF-8", false, false),
        );
        let outcome = svc.compare(&ContentDiffRequest::new("L", "R")).unwrap();
        let model = match outcome {
            ContentDiffOutcome::Text(model) => model,
            _ => panic!("应走文本对比"),
        };
        assert_eq!(model.rows.len(), 3);
        assert_eq!(model.rows[1].tag, RowTag::Replace);
        assert_eq!(model.stats.equal, 2);
        assert_eq!(model.stats.replace, 1);
        assert!(model.has_differences());
    }

    #[test]
    fn flags_only_eol_even_when_rows_equal() {
        let svc = service(
            doc("a\nb\n", "UTF-8", false, false),
            doc("a\r\nb\r\n", "UTF-8", false, false),
        );
        let outcome = svc.compare(&ContentDiffRequest::new("L", "R")).unwrap();
        let model = match outcome {
            ContentDiffOutcome::Text(model) => model,
            _ => panic!("应走文本对比"),
        };
        assert_eq!(model.stats.changed(), 0);
        assert!(model.flags.only_eol_differs);
        // 不能因为行内容相同就报告"完全一致"
        assert!(model.has_differences());
    }

    #[test]
    fn ignore_case_keeps_case_flag() {
        let svc = service(
            doc("SELECT", "UTF-8", false, false),
            doc("select", "UTF-8", false, false),
        );
        let request = ContentDiffRequest {
            options: DiffOptions {
                ignore_case: true,
                ignore_whitespace: false,
            },
            ..ContentDiffRequest::new("L", "R")
        };
        let outcome = svc.compare(&request).unwrap();
        let model = match outcome {
            ContentDiffOutcome::Text(model) => model,
            _ => panic!("应走文本对比"),
        };
        assert_eq!(model.stats.changed(), 0, "忽略大小写后行应视为相同");
        assert!(model.flags.only_case_differs, "仍需提示只差大小写");
    }

    #[test]
    fn binary_with_different_size_is_difference() {
        // 手工改字节数，模拟大小不同
        let mut map = HashMap::new();
        map.insert(
            PathBuf::from("L"),
            TextDocument {
                bytes: 10,
                ..doc("", "二进制", true, false)
            },
        );
        map.insert(
            PathBuf::from("R"),
            TextDocument {
                bytes: 12,
                ..doc("", "二进制", true, false)
            },
        );
        let svc2 = ContentDiffService::new(
            Arc::new(FakeTextSource { map }),
            Arc::new(SimilarEngine),
            Arc::new(FixedHasher("fixed")),
        );
        let outcome = svc2.compare(&ContentDiffRequest::new("L", "R")).unwrap();
        match outcome {
            ContentDiffOutcome::Binary(summary) => {
                assert!(!summary.identical);
                assert!(summary.reason.contains("二进制"));
                assert!(summary.reason.contains("大小不同"));
            },
            _ => panic!("二进制文件应降级"),
        }
        // 相同大小 + 相同哈希 → 一致
    }

    #[test]
    fn binary_same_size_uses_hash() {
        let left = TextDocument {
            bytes: 10,
            ..doc("", "二进制", true, false)
        };
        let right = TextDocument {
            bytes: 10,
            ..doc("", "二进制", true, false)
        };
        let svc = service(left, right);
        let outcome = svc.compare(&ContentDiffRequest::new("L", "R")).unwrap();
        match outcome {
            ContentDiffOutcome::Binary(summary) => {
                assert!(summary.identical);
                assert!(summary.reason.contains("BLAKE3"));
            },
            _ => panic!("二进制文件应降级"),
        }
    }

    #[test]
    fn truncated_falls_back_to_binary() {
        let svc = service(doc("", "未解码", false, true), doc("", "未解码", false, true));
        let outcome = svc.compare(&ContentDiffRequest::new("L", "R")).unwrap();
        match outcome {
            ContentDiffOutcome::Binary(summary) => assert!(summary.reason.contains("超过解码上限")),
            _ => panic!("超限文件应降级"),
        }
    }
}
