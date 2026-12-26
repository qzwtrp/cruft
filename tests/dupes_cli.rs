//! End-to-end tests for `cruft dupes`.

mod common;

use std::path::{Path, PathBuf};

use common::{bytes_with_tail, cruft, write_file};
use predicates::prelude::*;
use serde_json::Value;
use tempfile::tempdir;

const BIG: usize = 5000;
const SMALL: usize = 100;

/// Builds an archive of 6 files (10,100 bytes total):
///
/// - `docs/a.txt` and `backup/a-copy.txt`: identical 5000-byte files
/// - `docs/b.txt` and `backup/b-copy.txt`: identical 100-byte files
/// - `misc/same-size-different.bin` and `misc/partial.bin`: 5000 bytes each,
///   sharing their first 4096 bytes with the `a.txt` pair but differing in the
///   final byte, so only the full-hash stage can tell them apart
fn build_archive(root: &Path) -> (Vec<u8>, Vec<u8>) {
    let big_content = bytes_with_tail(BIG, 0xAB, 1);
    let small_content = vec![9u8; SMALL];

    write_file(root, "docs/a.txt", &big_content);
    write_file(root, "backup/a-copy.txt", &big_content);
    write_file(root, "docs/b.txt", &small_content);
    write_file(root, "backup/b-copy.txt", &small_content);
    write_file(
        root,
        "misc/same-size-different.bin",
        &bytes_with_tail(BIG, 0xAB, 2),
    );
    write_file(root, "misc/partial.bin", &bytes_with_tail(BIG, 0xAB, 4));

    (big_content, small_content)
}

fn dupes_json(root: &Path, extra_args: &[&str]) -> Value {
    let output = cruft()
        .arg("dupes")
        .arg(root)
        .arg("--json")
        .args(extra_args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "dupes failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stderr.is_empty(),
        "unexpected stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("stdout is valid JSON")
}

fn json_paths(group: &Value) -> Vec<PathBuf> {
    group["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| PathBuf::from(file.as_str().unwrap()))
        .collect()
}

#[test]
fn dupes_json_groups_files_by_content_and_reports_reclaimable_space() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let (big_content, small_content) = build_archive(root);

    let json = dupes_json(root, &[]);

    assert_eq!(json["root"], root.to_string_lossy().as_ref());
    assert_eq!(json["min_size"], 1);
    assert_eq!(json["files_scanned"], 6);
    assert_eq!(json["total_groups"], 2);
    assert_eq!(json["redundant_files"], 2);
    assert_eq!(json["total_reclaimable"], 5100);
    assert_eq!(json["skipped"], serde_json::json!([]));

    let groups = json["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 2);

    let big = &groups[0];
    assert_eq!(big["size"], 5000);
    assert_eq!(big["reclaimable"], 5000);
    assert_eq!(big["hash"], blake3::hash(&big_content).to_hex().as_str());
    assert_eq!(
        json_paths(big),
        vec![
            root.join("backup").join("a-copy.txt"),
            root.join("docs").join("a.txt"),
        ]
    );

    let small = &groups[1];
    assert_eq!(small["size"], 100);
    assert_eq!(small["reclaimable"], 100);
    assert_eq!(
        small["hash"],
        blake3::hash(&small_content).to_hex().as_str()
    );
    assert_eq!(
        json_paths(small),
        vec![
            root.join("backup").join("b-copy.txt"),
            root.join("docs").join("b.txt"),
        ]
    );
}

#[test]
fn dupes_table_lists_groups_with_column_headers() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    build_archive(root);

    let output = cruft().arg("dupes").arg(root).output().unwrap();

    assert!(output.status.success());
    assert!(output.stderr.is_empty());

    let stdout = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<&str> = stdout.lines().collect();
    let root_text = root.display().to_string();

    assert_eq!(
        lines[0],
        format!(
            "Scanning {root_text}: 2 duplicate groups, 2 redundant files, 4.98 KiB reclaimable"
        )
    );
    assert_eq!(lines[1], "");
    assert_eq!(lines[2], "GROUP  COPIES  SIZE EACH  RECLAIMABLE  FILES");
    assert_eq!(
        lines[3],
        format!(
            "1           2   4.88 KiB     4.88 KiB  {}",
            root.join("backup").join("a-copy.txt").display()
        )
    );
    assert_eq!(
        lines[4],
        format!("{:39}{}", "", root.join("docs").join("a.txt").display())
    );
    assert_eq!(
        lines[5],
        format!(
            "2           2      100 B        100 B  {}",
            root.join("backup").join("b-copy.txt").display()
        )
    );
    assert_eq!(
        lines[6],
        format!("{:39}{}", "", root.join("docs").join("b.txt").display())
    );
    assert_eq!(lines.len(), 7);
}

#[test]
fn dupes_without_duplicates_prints_a_clear_message() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    write_file(root, "a.txt", b"hello");
    write_file(root, "b.txt", b"world");

    let output = cruft().arg("dupes").arg(root).output().unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!(
            "Scanning {}: 0 duplicate groups, 0 redundant files, 0 B reclaimable\n\n\
             No duplicate files found.\n",
            root.display()
        )
    );

    let json = dupes_json(root, &[]);
    assert_eq!(json["files_scanned"], 2);
    assert_eq!(json["groups"], serde_json::json!([]));
    assert_eq!(json["total_reclaimable"], 0);
}

#[test]
fn dupes_min_size_filters_out_smaller_pairs() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    write_file(root, "small1.bin", &[1u8; SMALL]);
    write_file(root, "small2.bin", &[1u8; SMALL]);
    write_file(root, "large1.bin", &[2u8; BIG]);
    write_file(root, "large2.bin", &[2u8; BIG]);

    let default = dupes_json(root, &[]);
    assert_eq!(default["total_groups"], 2);
    assert_eq!(default["groups"].as_array().unwrap().len(), 2);
    assert_eq!(default["total_reclaimable"], 5100);

    let at_least_small = dupes_json(root, &["--min-size", "100"]);
    assert_eq!(at_least_small["min_size"], 100);
    assert_eq!(at_least_small["total_groups"], 2);
    assert_eq!(at_least_small["groups"].as_array().unwrap().len(), 2);

    let kib = dupes_json(root, &["--min-size", "1KiB"]);
    assert_eq!(kib["min_size"], 1024);
    assert_eq!(kib["files_scanned"], 4);
    assert_eq!(kib["total_groups"], 1);
    assert_eq!(kib["groups"].as_array().unwrap().len(), 1);
    assert_eq!(kib["groups"][0]["size"], 5000);
    assert_eq!(kib["total_reclaimable"], 5000);
    assert_eq!(kib["redundant_files"], 1);

    let too_big = dupes_json(root, &["-m", "5KiB"]);
    assert_eq!(too_big["total_groups"], 0);
    assert_eq!(too_big["groups"], serde_json::json!([]));
    assert_eq!(too_big["total_reclaimable"], 0);
}

#[test]
fn dupes_limit_trims_groups_but_keeps_scan_totals() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    write_file(root, "a1.bin", &[0x11u8; 3000]);
    write_file(root, "a2.bin", &[0x11u8; 3000]);
    write_file(root, "b1.bin", &[0x22u8; 2000]);
    write_file(root, "b2.bin", &[0x22u8; 2000]);
    write_file(root, "c1.bin", &[0x33u8; 1000]);
    write_file(root, "c2.bin", &[0x33u8; 1000]);
    write_file(root, "c3.bin", &[0x33u8; 1000]);

    let all = dupes_json(root, &[]);
    assert_eq!(all["total_groups"], 3);
    assert_eq!(all["groups"].as_array().unwrap().len(), 3);
    assert_eq!(all["redundant_files"], 4);
    assert_eq!(all["total_reclaimable"], 7000);

    let limited = dupes_json(root, &["--limit", "1"]);
    assert_eq!(limited["files_scanned"], 7);
    assert_eq!(limited["total_groups"], 3);
    assert_eq!(limited["total_reclaimable"], 7000);
    assert_eq!(limited["redundant_files"], 4);
    let groups = limited["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0]["size"], 3000);
    assert_eq!(groups[0]["reclaimable"], 3000);

    let unlimited = dupes_json(root, &["-n", "0"]);
    assert_eq!(unlimited["total_groups"], 3);
    assert_eq!(unlimited["groups"].as_array().unwrap().len(), 3);

    let output = cruft()
        .arg("dupes")
        .arg(root)
        .args(["--limit", "1"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(
        stdout.starts_with(&format!(
            "Scanning {}: 3 duplicate groups, 4 redundant files, 6.84 KiB reclaimable\n\n",
            root.display()
        )),
        "unexpected table: {stdout}"
    );
    assert!(stdout.contains("GROUP  COPIES  SIZE EACH  RECLAIMABLE  FILES\n"));
    assert!(stdout.ends_with("\n\nShowing 1 of 3 groups (use --limit 0 to show all).\n"));
}

#[test]
fn dupes_depth_limits_which_files_are_considered() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    write_file(root, "top-a.bin", &[1u8; 100]);
    write_file(root, "top-b.bin", &[1u8; 100]);
    write_file(root, "sub/mid-a.bin", &[2u8; 200]);
    write_file(root, "sub/mid-b.bin", &[2u8; 200]);
    write_file(root, "sub/deep/low-a.bin", &[3u8; 300]);
    write_file(root, "sub/deep/low-b.bin", &[3u8; 300]);

    let depth_zero = dupes_json(root, &["--depth", "0"]);
    assert_eq!(depth_zero["files_scanned"], 0);
    assert_eq!(depth_zero["total_groups"], 0);
    assert_eq!(depth_zero["groups"], serde_json::json!([]));

    let depth_one = dupes_json(root, &["--depth", "1"]);
    assert_eq!(depth_one["files_scanned"], 2);
    assert_eq!(depth_one["total_groups"], 1);
    assert_eq!(depth_one["groups"][0]["size"], 100);
    assert_eq!(depth_one["total_reclaimable"], 100);

    let depth_two = dupes_json(root, &["-d", "2"]);
    assert_eq!(depth_two["files_scanned"], 4);
    assert_eq!(depth_two["total_groups"], 2);
    assert_eq!(depth_two["groups"][0]["size"], 200);
    assert_eq!(depth_two["groups"][1]["size"], 100);
    assert_eq!(depth_two["total_reclaimable"], 300);

    let unlimited = dupes_json(root, &[]);
    assert_eq!(unlimited["files_scanned"], 6);
    assert_eq!(unlimited["total_groups"], 3);
    assert_eq!(unlimited["total_reclaimable"], 600);
    assert_eq!(unlimited["redundant_files"], 3);
}

#[test]
fn dupes_hidden_flag_includes_hidden_copies() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    write_file(root, "visible.bin", &[5u8; 300]);
    write_file(root, ".hidden-copy.bin", &[5u8; 300]);

    let default = dupes_json(root, &[]);
    assert_eq!(default["files_scanned"], 1);
    assert_eq!(default["groups"], serde_json::json!([]));

    let with_hidden = dupes_json(root, &["--hidden"]);
    assert_eq!(with_hidden["files_scanned"], 2);
    assert_eq!(with_hidden["groups"].as_array().unwrap().len(), 1);
    assert_eq!(with_hidden["total_reclaimable"], 300);
    assert_eq!(
        json_paths(&with_hidden["groups"][0]),
        vec![root.join(".hidden-copy.bin"), root.join("visible.bin"),]
    );
}

#[test]
fn dupes_rejects_invalid_min_size_with_clap_error() {
    let dir = tempdir().unwrap();

    cruft()
        .arg("dupes")
        .arg(dir.path())
        .args(["--min-size", "12XB"])
        .assert()
        .code(2)
        .stderr(
            predicates::str::contains("invalid size `12XB`")
                .and(predicates::str::contains("--min-size")),
        );
}

#[test]
fn dupes_reports_a_missing_root_with_exit_code_one() {
    let dir = tempdir().unwrap();
    let missing = dir.path().join("does-not-exist");

    cruft()
        .arg("dupes")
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
fn dupes_help_describes_the_funnel_flags() {
    cruft().args(["dupes", "--help"]).assert().success().stdout(
        predicates::str::contains("--depth")
            .and(predicates::str::contains("--limit"))
            .and(predicates::str::contains("--min-size"))
            .and(predicates::str::contains("--hidden"))
            .and(predicates::str::contains("--json")),
    );
}
