//! 对比子命令的端到端测试
//!
//! 覆盖：内容对比的退出码/输出格式、二进制降级、目录六态与导出。

use std::fs;
use std::path::{Path, PathBuf};

fn treesize_bin() -> Option<PathBuf> {
    for profile in ["debug", "release"] {
        let mut p = std::env::current_dir().unwrap();
        p.push("target");
        p.push(profile);
        p.push(if cfg!(windows) { "treesize.exe" } else { "treesize" });
        if p.exists() {
            return Some(p);
        }
    }
    None
}

fn run(bin: &Path, args: &[&str]) -> std::process::Output {
    std::process::Command::new(bin).args(args).output().expect("执行失败")
}

fn stdout_of(output: &std::process::Output) -> String { String::from_utf8_lossy(&output.stdout).to_string() }

fn write(path: &Path, text: &str) { fs::write(path, text).unwrap(); }

#[test]
fn diff_exit_codes_and_unified_body() {
    let Some(bin) = treesize_bin() else {
        eprintln!("跳过集成测试：可执行文件不存在");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let left = dir.path().join("left.txt");
    let right = dir.path().join("right.txt");
    write(&left, "alpha\nbeta\ngamma\n");
    write(&right, "alpha\nBETA\ngamma\n");

    let output = run(&bin, &["diff", left.to_str().unwrap(), right.to_str().unwrap()]);
    assert_eq!(output.status.code(), Some(1), "存在差异应返回 1");
    let stdout = stdout_of(&output);
    assert!(stdout.contains("@@ -1,3 +1,3 @@"), "应有 hunk 头：{stdout}");
    assert!(stdout.contains("-beta"), "应有删除行：{stdout}");
    assert!(stdout.contains("+BETA"), "应有新增行：{stdout}");

    // 内容完全一致 → 0
    let same = dir.path().join("same.txt");
    write(&same, "alpha\nbeta\ngamma\n");
    let output = run(&bin, &["diff", left.to_str().unwrap(), same.to_str().unwrap()]);
    assert_eq!(output.status.code(), Some(0), "无差异应返回 0");
}

#[test]
fn diff_json_has_kind_and_rows() {
    let Some(bin) = treesize_bin() else {
        eprintln!("跳过集成测试：可执行文件不存在");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let left = dir.path().join("left.txt");
    let right = dir.path().join("right.txt");
    write(&left, "a\nb\n");
    write(&right, "a\nc\n");

    let output = run(
        &bin,
        &[
            "diff",
            left.to_str().unwrap(),
            right.to_str().unwrap(),
            "--format",
            "json",
        ],
    );
    assert_eq!(output.status.code(), Some(1));
    let json: serde_json::Value = serde_json::from_str(&stdout_of(&output)).expect("应是有效 JSON");
    assert_eq!(json["kind"], "text");
    assert_eq!(json["model"]["stats"]["replace"], 1);
}

#[test]
fn diff_binary_falls_back_without_garbled_text() {
    let Some(bin) = treesize_bin() else {
        eprintln!("跳过集成测试：可执行文件不存在");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let left = dir.path().join("a.bin");
    let right = dir.path().join("b.bin");
    fs::write(&left, [1u8, 2, 0, 4]).unwrap();
    fs::write(&right, [1u8, 2, 0, 5]).unwrap();

    let output = run(
        &bin,
        &[
            "diff",
            left.to_str().unwrap(),
            right.to_str().unwrap(),
            "--format",
            "json",
        ],
    );
    assert_eq!(output.status.code(), Some(1), "二进制内容不同应返回 1");
    let json: serde_json::Value = serde_json::from_str(&stdout_of(&output)).expect("应是有效 JSON");
    assert_eq!(json["kind"], "binary");
    assert_eq!(json["summary"]["identical"], false);
}

#[test]
fn diff_dir_reports_states() {
    let Some(bin) = treesize_bin() else {
        eprintln!("跳过集成测试：可执行文件不存在");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let left_root = dir.path().join("L");
    let right_root = dir.path().join("R");
    fs::create_dir_all(left_root.join("sub")).unwrap();
    fs::create_dir_all(right_root.join("sub")).unwrap();
    write(&left_root.join("changed.txt"), "v1");
    write(&right_root.join("changed.txt"), "v2-longer");
    write(&left_root.join("only_left.txt"), "left");
    write(&right_root.join("only_right.txt"), "right");
    write(&left_root.join("sub/x.txt"), "x");
    write(&right_root.join("sub/x.txt"), "x");

    let output = run(
        &bin,
        &["diff-dir", left_root.to_str().unwrap(), right_root.to_str().unwrap()],
    );
    assert_eq!(output.status.code(), Some(1), "存在差异应返回 1");
    let stdout = stdout_of(&output);
    assert!(stdout.contains("[内容不同] changed.txt"), "{stdout}");
    assert!(stdout.contains("[仅左] only_left.txt"), "{stdout}");
    assert!(stdout.contains("[仅右] only_right.txt"), "{stdout}");
    assert!(stdout.contains("[相同] sub/"), "{stdout}");

    // --only different 过滤掉相同条目
    let output = run(
        &bin,
        &[
            "diff-dir",
            left_root.to_str().unwrap(),
            right_root.to_str().unwrap(),
            "--only",
            "different",
        ],
    );
    let stdout = stdout_of(&output);
    assert!(!stdout.contains("[相同]"), "只显示差异时不应出现相同条目：{stdout}");
}

#[test]
fn diff_dir_hash_mode_and_csv() {
    let Some(bin) = treesize_bin() else {
        eprintln!("跳过集成测试：可执行文件不存在");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let left_root = dir.path().join("L");
    let right_root = dir.path().join("R");
    fs::create_dir_all(&left_root).unwrap();
    fs::create_dir_all(&right_root).unwrap();
    // 大小相同、写入时间几乎相同，只有内容不同 → 必须靠哈希捕获
    write(&left_root.join("same_size.txt"), "abcd");
    write(&right_root.join("same_size.txt"), "abce");

    let output = run(
        &bin,
        &[
            "diff-dir",
            left_root.to_str().unwrap(),
            right_root.to_str().unwrap(),
            "--compare",
            "hash",
            "--format",
            "csv",
        ],
    );
    assert_eq!(output.status.code(), Some(1));
    let stdout = stdout_of(&output);
    assert!(stdout.starts_with("相对路径,状态"), "应有 CSV 表头：{stdout}");
    assert!(
        stdout.contains("same_size.txt,内容不同"),
        "哈希口径应识别出内容不同：{stdout}"
    );
}

#[test]
fn diff_dir_identical_returns_zero() {
    let Some(bin) = treesize_bin() else {
        eprintln!("跳过集成测试：可执行文件不存在");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let left_root = dir.path().join("L");
    let right_root = dir.path().join("R");
    fs::create_dir_all(left_root.join("sub")).unwrap();
    fs::create_dir_all(right_root.join("sub")).unwrap();
    write(&left_root.join("a.txt"), "same");
    write(&right_root.join("a.txt"), "same");
    write(&left_root.join("sub/b.txt"), "same");
    write(&right_root.join("sub/b.txt"), "same");

    let output = run(
        &bin,
        &["diff-dir", left_root.to_str().unwrap(), right_root.to_str().unwrap()],
    );
    assert_eq!(output.status.code(), Some(0), "无差异应返回 0：{}", stdout_of(&output));
}
