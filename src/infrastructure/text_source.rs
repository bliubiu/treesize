//! 文本读取：二进制嗅探、BOM 识别、编码解码与行尾统计
//!
//! 设计要点：
//! 1. 超过上限的文件不硬解码，返回 `truncated`，由应用层降级为"大小/哈希对比"；
//! 2. 二进制判定只嗅探头部，避免整文件扫描；
//! 3. 编码猜测只用于"UTF-8 校验失败"的场景，且结果会原样展示给用户，不当作结论。

use std::fs::File;
use std::io::{self, Read};
use std::ops::Deref;
use std::path::Path;

use chardetng::{EncodingDetector, Iso2022JpDetection, Utf8Detection};
use encoding_rs::{UTF_16BE, UTF_16LE, UTF_8};
use memmap2::Mmap;

use crate::domain::diff::{detect_line_ending, LineEnding, TextDocument, TextSource};
use crate::domain::error::{DomainError, Result};

/// 二进制嗅探字节数
const SNIFF_BYTES: usize = 8 * 1024;
/// 超过该大小改用 mmap，避免一次性拷贝
const MMAP_THRESHOLD: u64 = 4 * 1024 * 1024;
/// 默认最大可解码文本大小
pub const DEFAULT_MAX_TEXT_BYTES: u64 = 32 * 1024 * 1024;

/// 常见二进制扩展名（命中即按二进制处理，避免把压缩流当文本解码）
const BINARY_EXTS: &[&str] = &[
    "exe", "dll", "sys", "so", "dylib", "lib", "obj", "pdb", "bin", "dat", "db", "sqlite", "sqlite3", "mdb", "zip",
    "7z", "rar", "gz", "bz2", "xz", "zst", "tar", "jar", "war", "docx", "xlsx", "pptx", "pdf", "png", "jpg", "jpeg",
    "gif", "bmp", "webp", "ico", "mp3", "wav", "flac", "aac", "mp4", "mkv", "avi", "mov", "wmv", "ttf", "otf", "woff",
    "woff2",
];

/// 文件系统文本来源
pub struct FsTextSource {
    /// 可解码的最大字节数，超过则只返回元信息
    pub max_bytes: u64,
}

impl Default for FsTextSource {
    fn default() -> Self {
        Self {
            max_bytes: DEFAULT_MAX_TEXT_BYTES,
        }
    }
}

impl FsTextSource {
    pub fn new(max_bytes: u64) -> Self { Self { max_bytes } }
}

impl TextSource for FsTextSource {
    fn load(&self, path: &Path) -> Result<TextDocument> {
        let meta = std::fs::metadata(path).map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                DomainError::PathNotFound(path.display().to_string())
            } else {
                DomainError::PathInaccessible(format!("{}（{e}）", path.display()))
            }
        })?;
        if meta.is_dir() {
            return Err(DomainError::InvalidArgument(format!("不是文件：{}", path.display())));
        }

        let bytes_len = meta.len();
        if bytes_len == 0 {
            return Ok(TextDocument {
                text: String::new(),
                encoding: "UTF-8".into(),
                line_ending: LineEnding::None,
                bytes: 0,
                is_binary: false,
                truncated: false,
            });
        }
        if bytes_len > self.max_bytes {
            return Ok(TextDocument {
                text: String::new(),
                encoding: format!("未解码（{} 字节超过上限）", bytes_len),
                line_ending: LineEnding::None,
                bytes: bytes_len,
                is_binary: false,
                truncated: true,
            });
        }

        let bytes = Bytes::load(path, bytes_len)?;
        if looks_binary(path, bytes.deref()) {
            return Ok(TextDocument {
                text: String::new(),
                encoding: "二进制".into(),
                line_ending: LineEnding::None,
                bytes: bytes_len,
                is_binary: true,
                truncated: false,
            });
        }

        let (text, encoding) = decode(bytes.deref());
        let line_ending = detect_line_ending(&text);
        Ok(TextDocument {
            text,
            encoding,
            line_ending,
            bytes: bytes_len,
            is_binary: false,
            truncated: false,
        })
    }
}

/// 按大小选择读取方式：小文件直接读入，大文件 mmap
enum Bytes {
    Owned(Vec<u8>),
    Mapped(Mmap),
}

impl Bytes {
    fn load(path: &Path, len: u64) -> io::Result<Self> {
        if len >= MMAP_THRESHOLD {
            // SAFETY：映射只读；文件在映射期间由本结构持有，且调用方不做写入。
            // 其他进程截断文件属于外部变更，读取时可能得到部分内容，这里按只读快照处理。
            let file = File::open(path)?;
            let map = unsafe { Mmap::map(&file)? };
            return Ok(Self::Mapped(map));
        }
        let mut buf = Vec::with_capacity(len as usize);
        File::open(path)?.read_to_end(&mut buf)?;
        Ok(Self::Owned(buf))
    }
}

impl Deref for Bytes {
    type Target = [u8];

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Owned(buf) => buf,
            Self::Mapped(map) => map,
        }
    }
}

/// 二进制嗅探：头部含 NUL 或扩展名命中二进制名单
fn looks_binary(path: &Path, bytes: &[u8]) -> bool {
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        if BINARY_EXTS.iter().any(|x| x.eq_ignore_ascii_case(ext)) {
            return true;
        }
    }
    let head = &bytes[..bytes.len().min(SNIFF_BYTES)];
    head.contains(&0)
}

/// 解码：BOM 优先 → UTF-8 校验 → chardetng 猜测
fn decode(bytes: &[u8]) -> (String, String) {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        let (text, _) = UTF_8.decode_without_bom_handling(rest);
        return (text.into_owned(), "UTF-8 BOM".into());
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let (text, _) = UTF_16LE.decode_without_bom_handling(rest);
        return (text.into_owned(), "UTF-16LE".into());
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let (text, _) = UTF_16BE.decode_without_bom_handling(rest);
        return (text.into_owned(), "UTF-16BE".into());
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return (text.to_string(), "UTF-8".into());
    }

    // 非 UTF-8：交给检测器猜测（GB18030 会被识别为 GBK）
    let mut detector = EncodingDetector::new(Iso2022JpDetection::Deny);
    detector.feed(bytes, true);
    let encoding = detector.guess(None, Utf8Detection::Allow);
    let (text, _had_errors) = encoding.decode_without_bom_handling(bytes);
    (text.into_owned(), encoding.name().to_string())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn write(dir: &Path, name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path = dir.join(name);
        fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn loads_utf8_with_crlf() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), "a.txt", "第一行\r\n第二行\r\n".as_bytes());
        let doc = FsTextSource::default().load(&path).unwrap();
        assert!(!doc.is_binary);
        assert_eq!(doc.encoding, "UTF-8");
        assert_eq!(doc.line_ending, LineEnding::CrLf);
        assert_eq!(doc.bytes, "第一行\r\n第二行\r\n".len() as u64);
    }

    #[test]
    fn detects_utf8_bom_and_utf16() {
        let dir = tempfile::tempdir().unwrap();
        let mut bom = vec![0xEF, 0xBB, 0xBF];
        bom.extend_from_slice("带 BOM".as_bytes());
        let path = write(dir.path(), "bom.txt", &bom);
        assert_eq!(FsTextSource::default().load(&path).unwrap().encoding, "UTF-8 BOM");

        let text = "宽字符文本";
        let mut utf16 = vec![0xFF, 0xFE];
        for unit in text.encode_utf16() {
            utf16.extend_from_slice(&unit.to_le_bytes());
        }
        let path = write(dir.path(), "u16.txt", &utf16);
        let doc = FsTextSource::default().load(&path).unwrap();
        assert_eq!(doc.encoding, "UTF-16LE");
        assert_eq!(doc.text, text);
    }

    #[test]
    fn guesses_gbk_for_legacy_chinese() {
        let dir = tempfile::tempdir().unwrap();
        let content = "这是一个用于编码识别的中文测试文本，内容需要足够长才能提高识别准确率。";
        let (encoded, _, _) = encoding_rs::GBK.encode(content);
        let path = write(dir.path(), "gbk.txt", &encoded);
        let doc = FsTextSource::default().load(&path).unwrap();
        assert!(doc.text.contains("中文测试文本"), "解码结果：{}", doc.text);
        assert!(!doc.encoding.is_empty());
    }

    #[test]
    fn flags_binary_by_nul_and_extension() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), "blob.bin", b"abc\0def");
        let doc = FsTextSource::default().load(&path).unwrap();
        assert!(doc.is_binary);

        let path = write(dir.path(), "image.png", b"not really png but extension wins");
        assert!(FsTextSource::default().load(&path).unwrap().is_binary);
    }

    #[test]
    fn respects_max_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), "big.txt", &[b'a'; 64]);
        let doc = FsTextSource::new(16).load(&path).unwrap();
        assert!(doc.truncated);
        assert_eq!(doc.bytes, 64);
        assert!(doc.text.is_empty());
    }

    #[test]
    fn rejects_directory_and_missing_path() {
        let dir = tempfile::tempdir().unwrap();
        let err = FsTextSource::default().load(dir.path()).unwrap_err();
        assert!(err.to_string().contains("不是文件"));

        let err = FsTextSource::default()
            .load(&dir.path().join("missing.txt"))
            .unwrap_err();
        assert!(err.to_string().contains("路径不存在"));
    }
}
