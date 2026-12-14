//! `treesize sync` 的端到端测试
//!
//! 覆盖：默认 dry-run 不写盘、mirror 真实写盘（含删除）、安全阀退出码、
//! 报告与审计文件格式。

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

fn setup(dir: &Path) -> (PathBuf, PathBuf) {
    let src = dir.join("src");
    let dst = dir.join("dst");
    fs::create_dir_all(src.join("sub")).unwrap();
    fs::create_dir_all(&dst).unwrap();
    fs::write(src.join("a.txt"), b"hello").unwrap();
    fs::write(src.join("sub").join("b.txt"), b"world").unwrap();
    fs::write(dst.join("gone.txt"), b"stale").unwrap();
    (src, dst)
}

#[test]
fn dry_run_writes_nothing() {
    let Some(bin) = treesize_bin() else {
        eprintln!("跳过集成测试：可执行文件不存在");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let (src, dst) = setup(dir.path());
    let output = run(
        &bin,
        &["sync", src.to_str().unwrap(), dst.to_str().unwrap(), "--mode", "mirror"],
    );
    assert_eq!(output.status.code(), Some(0));
    let stdout = stdout_of(&output);
    assert!(stdout.contains("dry-run"), "应提示 dry-run：{stdout}");
    assert!(!dst.join("a.txt").exists(), "dry-run 不得复制文件");
    assert!(dst.join("gone.txt").exists(), "dry-run 不得删除文件");
}

#[test]
fn mirror_execute_applies_and_reports() {
    let Some(bin) = treesize_bin() else {
        eprintln!("跳过集成测试：可执行文件不存在");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let (src, dst) = setup(dir.path());
    let report = dir.path().join("report.json");
    let audit = dir.path().join("audit.jsonl");
    let output = run(
        &bin,
        &[
            "sync",
            src.to_str().unwrap(),
            dst.to_str().unwrap(),
            "--mode",
            "mirror",
            "--execute",
            "--delete-mode",
            "permanent",
            "--report",
            report.to_str().unwrap(),
            "--audit",
            audit.to_str().unwrap(),
        ],
    );
    assert_eq!(output.status.code(), Some(0), "{}", stdout_of(&output));
    assert_eq!(fs::read(dst.join("a.txt")).unwrap(), b"hello");
    assert_eq!(fs::read(dst.join("sub").join("b.txt")).unwrap(), b"world");
    assert!(!dst.join("gone.txt").exists(), "mirror 应删除目标多余文件");

    let text = fs::read_to_string(&report).unwrap();
    assert!(text.contains("\"success\": true"), "{text}");
    assert!(text.contains("\"copied_files\": 2"), "{text}");
    let lines = fs::read_to_string(&audit).unwrap();
    assert_eq!(lines.lines().count(), 4, "建目录 1 + 复制 2 + 删除 1：{lines}");
}

#[test]
fn update_mode_keeps_target_extras() {
    let Some(bin) = treesize_bin() else {
        eprintln!("跳过集成测试：可执行文件不存在");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let (src, dst) = setup(dir.path());
    let output = run(
        &bin,
        &[
            "sync",
            src.to_str().unwrap(),
            dst.to_str().unwrap(),
            "--mode",
            "update",
            "--execute",
            "--delete-mode",
            "permanent",
        ],
    );
    assert_eq!(output.status.code(), Some(0), "{}", stdout_of(&output));
    assert!(dst.join("gone.txt").exists(), "update 不得删除目标多余文件");
    assert!(dst.join("a.txt").exists());
}

#[test]
fn empty_source_is_blocked_with_exit_two() {
    let Some(bin) = treesize_bin() else {
        eprintln!("跳过集成测试：可执行文件不存在");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("empty");
    let dst = dir.path().join("dst");
    fs::create_dir_all(&src).unwrap();
    fs::create_dir_all(&dst).unwrap();
    fs::write(dst.join("keep.txt"), b"keep").unwrap();
    let output = run(
        &bin,
        &[
            "sync",
            src.to_str().unwrap(),
            dst.to_str().unwrap(),
            "--mode",
            "mirror",
            "--execute",
        ],
    );
    assert_eq!(output.status.code(), Some(2), "源为空应被拦下");
    assert!(dst.join("keep.txt").exists());
}

#[test]
fn first_sync_creates_missing_target() {
    let Some(bin) = treesize_bin() else {
        eprintln!("跳过集成测试：可执行文件不存在");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    let dst = dir.path().join("brand-new");
    fs::create_dir_all(src.join("sub")).unwrap();
    fs::write(src.join("a.txt"), b"hello").unwrap();
    fs::write(src.join("sub").join("b.txt"), b"world").unwrap();

    let output = run(
        &bin,
        &[
            "sync",
            src.to_str().unwrap(),
            dst.to_str().unwrap(),
            "--execute",
            "--delete-mode",
            "permanent",
        ],
    );
    assert_eq!(output.status.code(), Some(0), "{}", stdout_of(&output));
    assert_eq!(fs::read(dst.join("a.txt")).unwrap(), b"hello");
    assert_eq!(fs::read(dst.join("sub").join("b.txt")).unwrap(), b"world");
}

#[test]
fn delete_ratio_needs_force() {
    let Some(bin) = treesize_bin() else {
        eprintln!("跳过集成测试：可执行文件不存在");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    let dst = dir.path().join("dst");
    fs::create_dir_all(&src).unwrap();
    fs::create_dir_all(&dst).unwrap();
    fs::write(src.join("keep.txt"), b"k").unwrap();
    for i in 0..25 {
        fs::write(dst.join(format!("gone{i}.txt")), b"x").unwrap();
    }
    let args = [
        "sync",
        src.to_str().unwrap(),
        dst.to_str().unwrap(),
        "--mode",
        "mirror",
        "--execute",
    ];
    let output = run(&bin, &args);
    assert_eq!(
        output.status.code(),
        Some(2),
        "删除超过阈值应被拦下：{}",
        stdout_of(&output)
    );
    assert_eq!(fs::read_dir(&dst).unwrap().count(), 25);

    let mut forced = args.to_vec();
    forced.extend(["--force", "--delete-mode", "permanent"]);
    let output = run(&bin, &forced);
    assert_eq!(
        output.status.code(),
        Some(0),
        "加 --force 应放行：{}",
        stdout_of(&output)
    );
    assert_eq!(fs::read_dir(&dst).unwrap().count(), 1, "应只剩源端文件");
}
