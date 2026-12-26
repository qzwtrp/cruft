#![allow(dead_code)]

//! Helpers shared by the CLI integration tests.

use std::fs;
use std::path::{Path, PathBuf};

use assert_cmd::Command;

/// Returns a command that runs the `cruft` binary under test.
pub fn cruft() -> Command {
    Command::cargo_bin("cruft").expect("cruft binary is built for integration tests")
}

/// Creates `relative` under `root` (including parent directories) and writes `bytes` to it.
pub fn write_file(root: &Path, relative: &str, bytes: &[u8]) -> PathBuf {
    let path = root.join(relative);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(&path, bytes).unwrap();
    path
}

/// Returns `len` bytes filled with `fill`, except the last byte which is `last`.
pub fn bytes_with_tail(len: usize, fill: u8, last: u8) -> Vec<u8> {
    let mut bytes = vec![fill; len];
    *bytes.last_mut().unwrap() = last;
    bytes
}
