//! `cruft top`: aggregate file sizes up to the scan root and report the
//! heaviest directories and files.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::error::Error;
use crate::path_serde;
use crate::scan::{self, EntryKind, SkippedEntry, WalkEntry, WalkOptions};

/// Adds every file's size to each ancestor directory, up to and including `root`.
///
/// Directories present in `entries` always get an entry in the map, even when
/// they are empty. `root` must be the normalized root that produced `entries`
/// (as returned in [`crate::scan::WalkOutput::root`]) so ancestor lookup by
/// path matches the walked paths.
pub fn accumulate_directories(root: &Path, entries: &[WalkEntry]) -> HashMap<PathBuf, u64> {
    let mut totals: HashMap<PathBuf, u64> = HashMap::new();
    totals.insert(root.to_path_buf(), 0);

    for entry in entries {
        match entry.kind {
            EntryKind::Dir => {
                totals.entry(entry.path.clone()).or_insert(0);
            }
            EntryKind::File => {
                let mut current = entry.path.parent();
                while let Some(dir) = current {
                    *totals.entry(dir.to_path_buf()).or_insert(0) += entry.size;
                    if dir == root {
                        break;
                    }
                    current = dir.parent();
                }
            }
        }
    }

    totals
}

/// One row of the `top` report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TopEntry {
    /// Path as walked from the normalized scan root.
    #[serde(serialize_with = "path_serde::serialize")]
    pub path: PathBuf,
    /// Accumulated size for directories, own size for files, in bytes.
    pub size: u64,
    /// Whether the row is a directory or a file.
    pub kind: EntryKind,
    /// Depth relative to the scan root; the root itself is `0`.
    pub depth: usize,
}

/// Result of a `top` scan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TopReport {
    /// Normalized scan root.
    #[serde(serialize_with = "path_serde::serialize")]
    pub root: PathBuf,
    /// Total size of all regular files under the root, in bytes.
    pub total_size: u64,
    /// Number of regular files counted.
    pub total_files: usize,
    /// Heaviest entries, sorted by size descending, after depth and row limits.
    pub entries: Vec<TopEntry>,
    /// Items that could not be counted.
    pub skipped: Vec<SkippedEntry>,
}

/// Options for a `top` scan and report.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TopOptions {
    /// Include hidden entries (names starting with a dot).
    pub include_hidden: bool,
    /// Maximum depth to show; `None` means unlimited.
    pub max_depth: Option<usize>,
    /// Maximum number of rows; `0` means unlimited.
    pub limit: usize,
}

/// Scans `root` and builds the `top` report.
///
/// Only an invalid root is an error; per-entry failures are reported in
/// [`TopReport::skipped`].
pub fn build_report(root: &Path, options: &TopOptions) -> Result<TopReport, Error> {
    scan::validate_root(root)?;
    let walk = scan::walk(
        root,
        WalkOptions {
            include_hidden: options.include_hidden,
        },
    );
    Ok(report_from_walk(walk, options))
}

/// Builds the report from a finished walk.
///
/// Depth and row limits only trim the displayed rows; `total_size` and
/// `total_files` always describe the whole scan.
fn report_from_walk(walk: scan::WalkOutput, options: &TopOptions) -> TopReport {
    let totals = accumulate_directories(&walk.root, &walk.entries);
    let total_size = totals.get(&walk.root).copied().unwrap_or(0);
    let total_files = walk
        .entries
        .iter()
        .filter(|entry| entry.kind == EntryKind::File)
        .count();

    let mut entries: Vec<TopEntry> = walk
        .entries
        .iter()
        .filter(|entry| options.max_depth.is_none_or(|max| entry.depth <= max))
        .map(|entry| TopEntry {
            path: entry.path.clone(),
            size: match entry.kind {
                EntryKind::Dir => totals.get(&entry.path).copied().unwrap_or(0),
                EntryKind::File => entry.size,
            },
            kind: entry.kind,
            depth: entry.depth,
        })
        .collect();

    // Heaviest first; on ties directories come before files, then by path.
    entries.sort_by(|a, b| {
        b.size
            .cmp(&a.size)
            .then_with(|| a.kind.cmp(&b.kind))
            .then_with(|| a.path.cmp(&b.path))
    });

    if options.limit > 0 {
        entries.truncate(options.limit);
    }

    TopReport {
        root: walk.root,
        total_size,
        total_files,
        entries,
        skipped: walk.skipped,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(path: &str, depth: usize) -> WalkEntry {
        WalkEntry {
            path: PathBuf::from(path),
            size: 0,
            depth,
            kind: EntryKind::Dir,
        }
    }

    fn file(path: &str, depth: usize, size: u64) -> WalkEntry {
        WalkEntry {
            path: PathBuf::from(path),
            size,
            depth,
            kind: EntryKind::File,
        }
    }

    #[test]
    fn adds_each_file_to_all_of_its_ancestors_up_to_the_root() {
        let root = Path::new("root");
        let entries = vec![
            dir("root", 0),
            dir("root/a", 1),
            dir("root/a/b", 2),
            dir("root/empty", 1),
            file("root/top.txt", 1, 10),
            file("root/a/mid.txt", 2, 20),
            file("root/a/b/deep.txt", 3, 30),
            file("root/a/b/also.txt", 3, 5),
        ];

        let totals = accumulate_directories(root, &entries);

        assert_eq!(totals[Path::new("root")], 65);
        assert_eq!(totals[Path::new("root/a")], 55);
        assert_eq!(totals[Path::new("root/a/b")], 35);
        assert_eq!(totals[Path::new("root/empty")], 0);
        assert_eq!(totals.len(), 4);
    }

    #[test]
    fn root_without_files_totals_zero() {
        let totals = accumulate_directories(Path::new("root"), &[dir("root", 0)]);
        assert_eq!(totals.len(), 1);
        assert_eq!(totals[Path::new("root")], 0);
    }

    #[test]
    fn empty_files_still_register_their_directories() {
        let entries = vec![dir("root", 0), file("root/zero.bin", 1, 0)];
        let totals = accumulate_directories(Path::new("root"), &entries);
        assert_eq!(totals[Path::new("root")], 0);
    }

    /// A small project tree: `target` holds most of the weight and a `src`
    /// directory ties with a single file of the same size.
    fn sample_walk() -> scan::WalkOutput {
        let entries = vec![
            dir("root", 0),
            dir("root/target", 1),
            dir("root/target/debug", 2),
            dir("root/src", 1),
            dir("root/empty", 1),
            file("root/readme.md", 1, 100),
            file("root/src/main.rs", 2, 300),
            file("root/target/debug/app", 3, 5000),
            file("root/target/debug/app.pdb", 3, 4000),
        ];
        scan::WalkOutput {
            root: PathBuf::from("root"),
            entries,
            skipped: vec![SkippedEntry {
                path: PathBuf::from("root/link"),
                reason: "symlink (not followed)".to_owned(),
            }],
        }
    }

    fn row(path: &str, size: u64, kind: EntryKind, depth: usize) -> TopEntry {
        TopEntry {
            path: PathBuf::from(path),
            size,
            kind,
            depth,
        }
    }

    #[test]
    fn builds_rows_sorted_by_accumulated_size() {
        let report = report_from_walk(sample_walk(), &TopOptions::default());

        assert_eq!(report.root, PathBuf::from("root"));
        assert_eq!(report.total_size, 9400);
        assert_eq!(report.total_files, 4);
        assert_eq!(report.skipped, sample_walk().skipped);
        assert_eq!(
            report.entries,
            vec![
                row("root", 9400, EntryKind::Dir, 0),
                row("root/target", 9000, EntryKind::Dir, 1),
                row("root/target/debug", 9000, EntryKind::Dir, 2),
                row("root/target/debug/app", 5000, EntryKind::File, 3),
                row("root/target/debug/app.pdb", 4000, EntryKind::File, 3),
                row("root/src", 300, EntryKind::Dir, 1),
                row("root/src/main.rs", 300, EntryKind::File, 2),
                row("root/readme.md", 100, EntryKind::File, 1),
                row("root/empty", 0, EntryKind::Dir, 1),
            ]
        );
    }

    #[test]
    fn depth_limit_trims_rows_but_keeps_scan_totals() {
        let options = TopOptions {
            max_depth: Some(1),
            ..TopOptions::default()
        };
        let report = report_from_walk(sample_walk(), &options);

        assert_eq!(report.total_size, 9400);
        assert_eq!(report.total_files, 4);
        assert_eq!(
            report.entries,
            vec![
                row("root", 9400, EntryKind::Dir, 0),
                row("root/target", 9000, EntryKind::Dir, 1),
                row("root/src", 300, EntryKind::Dir, 1),
                row("root/readme.md", 100, EntryKind::File, 1),
                row("root/empty", 0, EntryKind::Dir, 1),
            ]
        );
    }

    #[test]
    fn zero_depth_shows_only_the_root() {
        let options = TopOptions {
            max_depth: Some(0),
            limit: 20,
            ..TopOptions::default()
        };
        let report = report_from_walk(sample_walk(), &options);

        assert_eq!(report.entries, vec![row("root", 9400, EntryKind::Dir, 0)]);
        assert_eq!(report.total_size, 9400);
    }

    #[test]
    fn row_limit_keeps_the_heaviest_rows() {
        let options = TopOptions {
            limit: 3,
            ..TopOptions::default()
        };
        let report = report_from_walk(sample_walk(), &options);

        let paths: Vec<_> = report.entries.iter().map(|e| e.path.as_path()).collect();
        assert_eq!(
            paths,
            vec![
                Path::new("root"),
                Path::new("root/target"),
                Path::new("root/target/debug"),
            ]
        );
    }

    #[test]
    fn build_report_scans_a_real_directory() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::create_dir_all(root.join("target").join("debug")).unwrap();
        std::fs::write(root.join("target").join("debug").join("app"), vec![0u8; 4096]).unwrap();
        std::fs::write(root.join("main.rs"), vec![0u8; 512]).unwrap();

        let options = TopOptions {
            limit: 20,
            ..TopOptions::default()
        };
        let report = build_report(root, &options).unwrap();

        assert_eq!(report.root, root);
        assert_eq!(report.total_size, 4608);
        assert_eq!(report.total_files, 2);
        assert_eq!(report.entries[0].path, root);
        assert_eq!(report.entries[0].size, 4608);
        assert_eq!(report.entries[1].path, root.join("target"));
        assert_eq!(report.entries[1].size, 4096);

        let nested = TopOptions {
            limit: 20,
            max_depth: Some(1),
            ..TopOptions::default()
        };
        let report = build_report(root, &nested).unwrap();
        assert_eq!(report.entries.len(), 3);
        assert!(report.entries.iter().all(|entry| entry.depth <= 1));
    }

    #[test]
    fn build_report_rejects_a_missing_root() {
        let temp = tempfile::tempdir().unwrap();
        let missing = temp.path().join("nope");
        assert!(build_report(&missing, &TopOptions::default()).is_err());
    }
}
