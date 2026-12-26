//! End-to-end tests for `cruft top`.

mod common;

use std::fs;
use std::path::{Path, PathBuf};

use common::{cruft, write_file};
use predicates::prelude::*;
use serde_json::Value;
use tempfile::tempdir;

/// Builds a small project tree of 6,756 bytes in 4 regular files (plus hidden entries):
///
/// ```text
/// target/debug/app      4096
/// target/debug/app.pdb  2048
/// src/main.rs            512
/// README.md              100
/// empty/                   0
/// .hidden/secret.bin    1000   (hidden directory)
/// .dotfile                10   (hidden file)
/// ```
fn build_project(root: &Path) {
    write_file(root, "target/debug/app", &vec![1u8; 4096]);
    write_file(root, "target/debug/app.pdb", &vec![2u8; 2048]);
    write_file(root, "src/main.rs", &vec![3u8; 512]);
    write_file(root, "README.md", &[4u8; 100]);
    fs::create_dir_all(root.join("empty")).unwrap();
    write_file(root, ".hidden/secret.bin", &vec![5u8; 1000]);
    write_file(root, ".dotfile", &[6u8; 10]);
}

/// Joins slash-separated relative segments with the platform separator.
fn rel(path: &str) -> PathBuf {
    path.split('/')
        .filter(|segment| !segment.is_empty())
        .fold(PathBuf::new(), |acc, segment| acc.join(segment))
}

fn top_json(root: &Path, extra_args: &[&str]) -> Value {
    let output = cruft()
        .arg("top")
        .arg(root)
        .arg("--json")
        .args(extra_args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "top failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stderr.is_empty(),
        "unexpected stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("stdout is valid JSON")
}

/// Converts JSON entries into `(size, kind, depth, path relative to root)` tuples.
fn summarize(entries: &[Value], root: &Path) -> Vec<(u64, String, u64, PathBuf)> {
    entries
        .iter()
        .map(|entry| {
            let path = PathBuf::from(entry["path"].as_str().unwrap());
            let relative = path
                .strip_prefix(root)
                .unwrap_or_else(|_| panic!("{} is outside {}", path.display(), root.display()))
                .to_path_buf();
            (
                entry["size"].as_u64().unwrap(),
                entry["kind"].as_str().unwrap().to_owned(),
                entry["depth"].as_u64().unwrap(),
                relative,
            )
        })
        .collect()
}

#[test]
fn top_json_reports_accumulated_directory_sizes() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    build_project(root);

    let json = top_json(root, &["--limit", "0"]);

    assert_eq!(json["root"], root.to_string_lossy().as_ref());
    assert_eq!(json["total_size"], 6756);
    assert_eq!(json["total_files"], 4);
    assert_eq!(json["skipped"], serde_json::json!([]));

    let entries = json["entries"].as_array().unwrap();
    let actual = summarize(entries, root);
    let expected = vec![
        (6756, "dir".to_owned(), 0, rel("")),
        (6144, "dir".to_owned(), 1, rel("target")),
        (6144, "dir".to_owned(), 2, rel("target/debug")),
        (4096, "file".to_owned(), 3, rel("target/debug/app")),
        (2048, "file".to_owned(), 3, rel("target/debug/app.pdb")),
        (512, "dir".to_owned(), 1, rel("src")),
        (512, "file".to_owned(), 2, rel("src/main.rs")),
        (100, "file".to_owned(), 1, rel("README.md")),
        (0, "dir".to_owned(), 1, rel("empty")),
    ];
    assert_eq!(actual, expected);
}

#[test]
fn top_table_prints_human_readable_sizes_and_aligned_columns() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    build_project(root);

    let output = cruft()
        .arg("top")
        .arg(root)
        .arg("--depth")
        .arg("1")
        .output()
        .unwrap();

    assert!(output.status.success());
    assert!(output.stderr.is_empty());

    let stdout = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<&str> = stdout.lines().collect();
    let root_text = root.display().to_string();

    assert_eq!(
        lines[0],
        format!("Scanning {root_text}: 6.60 KiB in 4 files")
    );
    assert_eq!(lines[1], "");
    assert_eq!(lines[2], "    SIZE  KIND  PATH");
    assert_eq!(lines[3], format!("6.60 KiB  dir   {root_text}"));
    assert_eq!(
        lines[4],
        format!("6.00 KiB  dir   {}", root.join("target").display())
    );
    assert_eq!(
        lines[5],
        format!("   512 B  dir   {}", root.join("src").display())
    );
    assert_eq!(
        lines[6],
        format!("   100 B  file  {}", root.join("README.md").display())
    );
    assert_eq!(
        lines[7],
        format!("     0 B  dir   {}", root.join("empty").display())
    );
    assert_eq!(lines.len(), 8);
}

#[test]
fn top_depth_and_limit_trim_rows_but_keep_scan_totals() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    build_project(root);

    let json = top_json(root, &["--depth", "1", "--limit", "2"]);

    assert_eq!(json["total_size"], 6756);
    assert_eq!(json["total_files"], 4);
    let entries = json["entries"].as_array().unwrap();
    assert_eq!(
        summarize(entries, root),
        vec![
            (6756, "dir".to_owned(), 0, rel("")),
            (6144, "dir".to_owned(), 1, rel("target")),
        ]
    );
}

#[test]
fn top_depth_zero_shows_only_the_root() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    build_project(root);

    let json = top_json(root, &["-d", "0"]);

    let entries = json["entries"].as_array().unwrap();
    assert_eq!(
        summarize(entries, root),
        vec![(6756, "dir".to_owned(), 0, rel(""))]
    );
}

#[test]
fn top_skips_hidden_entries_unless_hidden_flag_is_set() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    write_file(root, "visible.txt", &[1u8; 5]);
    write_file(root, ".dotfile", &[2u8; 7]);
    write_file(root, ".secret/inner.bin", &[3u8; 11]);

    let default = top_json(root, &[]);
    assert_eq!(default["total_size"], 5);
    assert_eq!(default["total_files"], 1);
    let paths: Vec<PathBuf> = default["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| PathBuf::from(entry["path"].as_str().unwrap()))
        .collect();
    assert_eq!(paths, vec![root.to_path_buf(), root.join("visible.txt")]);

    let with_hidden = top_json(root, &["--hidden"]);
    assert_eq!(with_hidden["total_size"], 23);
    assert_eq!(with_hidden["total_files"], 3);
    let mut paths: Vec<PathBuf> = with_hidden["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| PathBuf::from(entry["path"].as_str().unwrap()))
        .collect();
    paths.sort();
    let mut expected = vec![
        root.to_path_buf(),
        root.join("visible.txt"),
        root.join(".dotfile"),
        root.join(".secret"),
        root.join(".secret").join("inner.bin"),
    ];
    expected.sort();
    assert_eq!(paths, expected);
    let secret = with_hidden["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["path"] == root.join(".secret").to_string_lossy().as_ref())
        .unwrap();
    assert_eq!(secret["size"], 11);
    assert_eq!(secret["kind"], "dir");
}

#[test]
fn top_reports_a_missing_root_with_exit_code_one() {
    let dir = tempdir().unwrap();
    let missing = dir.path().join("does-not-exist");

    cruft()
        .arg("top")
        .arg(&missing)
        .assert()
        .code(1)
        .stdout("")
        .stderr(
            predicates::str::contains("error: cannot access").and(predicates::str::contains(
                missing.to_string_lossy().as_ref(),
            )),
        );
}

#[test]
fn top_reports_a_file_root_as_not_a_directory() {
    let dir = tempdir().unwrap();
    let file = write_file(dir.path(), "note.txt", b"hi");

    cruft()
        .arg("top")
        .arg(&file)
        .assert()
        .code(1)
        .stdout("")
        .stderr(predicates::str::contains("is not a directory"));
}

#[test]
fn top_help_and_version_describe_the_command() {
    cruft().args(["top", "--help"]).assert().success().stdout(
        predicates::str::contains("--depth")
            .and(predicates::str::contains("--limit"))
            .and(predicates::str::contains("--hidden"))
            .and(predicates::str::contains("--json")),
    );

    cruft()
        .arg("--version")
        .assert()
        .success()
        .stdout(predicates::str::starts_with("cruft 0.1.0"));
}

#[cfg(any(unix, windows))]
#[test]
fn top_records_symlinks_as_skipped_and_mentions_them_on_stderr() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let real = write_file(root, "real.txt", &[7u8; 100]);
    let link = root.join("link.txt");
    let dir_link = root.join("loop");

    if !make_file_symlink(&real, &link) || !make_dir_symlink(root, &dir_link) {
        // Creating symlinks on Windows needs Developer Mode or elevation.
        return;
    }

    let json = top_json(root, &[]);
    assert_eq!(json["total_size"], 100);
    assert_eq!(json["total_files"], 1);

    let skipped = json["skipped"].as_array().unwrap();
    let mut skipped_paths: Vec<(PathBuf, String)> = skipped
        .iter()
        .map(|entry| {
            (
                PathBuf::from(entry["path"].as_str().unwrap()),
                entry["reason"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    skipped_paths.sort();
    let mut expected = vec![
        (dir_link, "symlink (not followed)".to_owned()),
        (link, "symlink (not followed)".to_owned()),
    ];
    expected.sort();
    assert_eq!(skipped_paths, expected);

    let output = cruft().arg("top").arg(root).output().unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("SIZE  KIND  PATH"));
    assert!(!stdout.contains("symlink"));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(
        stderr.trim(),
        "note: skipped 2 entries (run with --json to list them)"
    );
}

#[cfg(unix)]
fn make_file_symlink(target: &Path, link: &Path) -> bool {
    std::os::unix::fs::symlink(target, link).is_ok()
}

#[cfg(unix)]
fn make_dir_symlink(target: &Path, link: &Path) -> bool {
    std::os::unix::fs::symlink(target, link).is_ok()
}

#[cfg(windows)]
fn make_file_symlink(target: &Path, link: &Path) -> bool {
    std::os::windows::fs::symlink_file(target, link).is_ok()
}

#[cfg(windows)]
fn make_dir_symlink(target: &Path, link: &Path) -> bool {
    std::os::windows::fs::symlink_dir(target, link).is_ok()
}
