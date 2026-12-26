//! Resilient filesystem traversal shared by `top` and `dupes`.
//!
//! The walker is built on `jwalk` for parallel directory reads. It never
//! follows symbolic links and never aborts on per-entry trouble: anything that
//! cannot be counted is returned as a [`SkippedEntry`] with a reason.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use jwalk::WalkDir;
use serde::Serialize;

use crate::error::Error;
use crate::path_serde;

/// A filesystem entry that was deliberately not counted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SkippedEntry {
    /// Path of the entry, or of the directory that could not be read.
    #[serde(serialize_with = "path_serde::serialize")]
    pub path: PathBuf,
    /// Human-readable reason, e.g. `symlink (not followed)`.
    pub reason: String,
}

/// What kind of regular entry the walker found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EntryKind {
    /// A directory.
    Dir,
    /// A regular file.
    File,
}

/// A regular file or directory found while walking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalkEntry {
    /// Path as reached from the normalized scan root.
    pub path: PathBuf,
    /// Size in bytes for files, `0` for directories.
    pub size: u64,
    /// Depth relative to the scan root; the root itself is `0`.
    pub depth: usize,
    /// Whether this is a file or a directory.
    pub kind: EntryKind,
}

/// Result of a walk: every regular entry plus everything skipped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalkOutput {
    /// Normalized scan root.
    pub root: PathBuf,
    /// Regular directories and files, in traversal order.
    pub entries: Vec<WalkEntry>,
    /// Entries that could not be counted, sorted by path then reason.
    pub skipped: Vec<SkippedEntry>,
}

/// Options controlling traversal.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WalkOptions {
    /// Include hidden entries (names starting with a dot).
    pub include_hidden: bool,
    /// Maximum depth to descend; `None` walks the whole tree. The root is at
    /// depth `0` and its direct children at depth `1`.
    pub max_depth: Option<usize>,
}

/// Collapses redundant separators, `.` segments and trailing slashes in a scan root.
///
/// Entry paths are built by joining from this normalized root, so ancestor
/// lookups always compare identical path spellings. An empty path becomes `.`.
pub fn normalize_root(root: &Path) -> PathBuf {
    let normalized: PathBuf = root.components().collect();
    if normalized.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        normalized
    }
}

/// Checks that `root` exists and is a directory.
///
/// Symbolic links are followed here: scanning a symlinked directory passed on
/// the command line works, while symlinks found during the scan are skipped.
pub fn validate_root(root: &Path) -> Result<(), Error> {
    let metadata = fs::metadata(root).map_err(|source| Error::Root {
        path: root.to_path_buf(),
        source,
    })?;
    if metadata.is_dir() {
        Ok(())
    } else {
        Err(Error::NotADirectory {
            path: root.to_path_buf(),
        })
    }
}

/// Walks `root` and returns every regular entry plus everything skipped.
///
/// `root` is normalized first and must be an existing directory. Hidden
/// entries are pruned unless `options.include_hidden` is set. Symbolic links
/// are recorded as skipped and never followed, except the root itself when it
/// is a link to a directory. Directories that cannot be read and entries that
/// vanish mid-walk also end up in [`WalkOutput::skipped`] instead of aborting
/// the scan.
pub fn walk(root: &Path, options: WalkOptions) -> WalkOutput {
    let root = normalize_root(root);
    let mut entries = Vec::new();
    let mut skipped = Vec::new();

    let mut walker = WalkDir::new(&root)
        .skip_hidden(!options.include_hidden)
        .follow_links(false);
    if let Some(max_depth) = options.max_depth {
        walker = walker.max_depth(max_depth);
    }

    for result in walker {
        match result {
            Ok(entry) => {
                let path = entry.path();
                let depth = entry.depth();
                let file_type = entry.file_type();

                // jwalk stores a failure to read a directory's children on
                // the directory entry itself instead of yielding an error.
                if let Some(error) = entry
                    .read_children
                    .as_ref()
                    .and_then(|children| children.error())
                {
                    skipped.push(SkippedEntry {
                        path: path.clone(),
                        reason: describe_io(error.io_error()),
                    });
                }

                if depth == 0 {
                    // validate_root already confirmed the root is a directory,
                    // even when it is reached through a symbolic link.
                    entries.push(WalkEntry {
                        path,
                        size: 0,
                        depth,
                        kind: EntryKind::Dir,
                    });
                } else if file_type.is_symlink() {
                    skipped.push(SkippedEntry {
                        path,
                        reason: "symlink (not followed)".to_owned(),
                    });
                } else if file_type.is_dir() {
                    entries.push(WalkEntry {
                        path,
                        size: 0,
                        depth,
                        kind: EntryKind::Dir,
                    });
                } else if file_type.is_file() {
                    match entry.metadata() {
                        Ok(metadata) => entries.push(WalkEntry {
                            path,
                            size: metadata.len(),
                            depth,
                            kind: EntryKind::File,
                        }),
                        Err(error) => skipped.push(SkippedEntry {
                            path,
                            reason: describe_io(error.io_error()),
                        }),
                    }
                } else {
                    skipped.push(SkippedEntry {
                        path,
                        reason: "special file (not a regular file or directory)".to_owned(),
                    });
                }
            }
            Err(error) => {
                let path = error
                    .path()
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| root.clone());
                let reason = match error.io_error() {
                    Some(io_error) => describe_io(Some(io_error)),
                    None => error.to_string(),
                };
                skipped.push(SkippedEntry { path, reason });
            }
        }
    }

    skipped.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.reason.cmp(&b.reason)));

    WalkOutput {
        root,
        entries,
        skipped,
    }
}

/// Formats a jwalk I/O error consistently for the `skipped` list.
fn describe_io(error: Option<&io::Error>) -> String {
    match error {
        Some(error) => format!("io error: {error}"),
        None => "io error".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File};
    use std::io::Write;

    use tempfile::tempdir;

    use super::*;

    fn write_file(path: &Path, bytes: &[u8]) {
        let mut file = File::create(path).unwrap();
        file.write_all(bytes).unwrap();
    }

    fn entry<'a>(output: &'a WalkOutput, path: &Path) -> &'a WalkEntry {
        output
            .entries
            .iter()
            .find(|entry| entry.path == path)
            .unwrap_or_else(|| panic!("missing entry {}", path.display()))
    }

    #[test]
    fn normalizes_redundant_separators_and_trailing_slashes() {
        assert_eq!(normalize_root(Path::new("")), PathBuf::from("."));
        assert_eq!(normalize_root(Path::new(".")), PathBuf::from("."));
        assert_eq!(normalize_root(Path::new("./")), PathBuf::from("."));
        assert_eq!(normalize_root(Path::new("foo/")), PathBuf::from("foo"));
        assert_eq!(
            normalize_root(Path::new("foo//bar/./baz/")),
            PathBuf::from("foo").join("bar").join("baz")
        );
        assert_eq!(normalize_root(Path::new("..")), PathBuf::from(".."));
    }

    #[cfg(unix)]
    #[test]
    fn keeps_filesystem_root_intact() {
        assert_eq!(normalize_root(Path::new("/")), PathBuf::from("/"));
        assert_eq!(normalize_root(Path::new("///")), PathBuf::from("/"));
    }

    #[cfg(windows)]
    #[test]
    fn keeps_drive_root_intact() {
        assert_eq!(normalize_root(Path::new(r"C:\")), PathBuf::from(r"C:\"));
        assert_eq!(
            normalize_root(Path::new(r"C:\Users\")),
            PathBuf::from(r"C:\Users")
        );
    }

    #[test]
    fn validates_that_the_root_is_an_existing_directory() {
        let dir = tempdir().unwrap();
        assert!(validate_root(dir.path()).is_ok());

        let file = dir.path().join("note.txt");
        write_file(&file, b"hi");
        match validate_root(&file) {
            Err(Error::NotADirectory { path }) => assert_eq!(path, file),
            other => panic!("expected NotADirectory, got {other:?}"),
        }

        let missing = dir.path().join("missing");
        match validate_root(&missing) {
            Err(Error::Root { path, source }) => {
                assert_eq!(path, missing);
                assert_eq!(source.kind(), io::ErrorKind::NotFound);
            }
            other => panic!("expected Root error, got {other:?}"),
        }
    }

    #[test]
    fn walk_collects_directories_and_file_sizes_with_depths() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        fs::create_dir(root.join("sub")).unwrap();
        fs::create_dir(root.join("empty")).unwrap();
        write_file(&root.join("a.txt"), b"12345");
        write_file(&root.join("sub").join("b.txt"), b"1234567");

        let output = walk(root, WalkOptions::default());

        assert_eq!(output.root, root);
        assert!(output.skipped.is_empty());

        let root_entry = entry(&output, root);
        assert_eq!(root_entry.kind, EntryKind::Dir);
        assert_eq!(root_entry.depth, 0);

        let sub = entry(&output, &root.join("sub"));
        assert_eq!((sub.kind, sub.depth, sub.size), (EntryKind::Dir, 1, 0));

        let empty = entry(&output, &root.join("empty"));
        assert_eq!((empty.kind, empty.depth), (EntryKind::Dir, 1));

        let a = entry(&output, &root.join("a.txt"));
        assert_eq!((a.kind, a.depth, a.size), (EntryKind::File, 1, 5));

        let b = entry(&output, &root.join("sub").join("b.txt"));
        assert_eq!((b.kind, b.depth, b.size), (EntryKind::File, 2, 7));
    }

    #[test]
    fn walk_skips_hidden_entries_unless_requested() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        fs::create_dir(root.join(".git")).unwrap();
        write_file(&root.join(".env"), b"secret");
        write_file(&root.join(".git").join("config"), b"config");
        write_file(&root.join("visible.txt"), b"hello");

        let default_walk = walk(root, WalkOptions::default());
        let paths: Vec<_> = default_walk
            .entries
            .iter()
            .map(|e| e.path.clone())
            .collect();
        assert_eq!(paths, vec![root.to_path_buf(), root.join("visible.txt")]);
        assert!(default_walk.skipped.is_empty());

        let with_hidden = walk(
            root,
            WalkOptions {
                include_hidden: true,
                ..WalkOptions::default()
            },
        );
        let mut paths: Vec<_> = with_hidden.entries.iter().map(|e| e.path.clone()).collect();
        paths.sort();
        assert_eq!(
            paths,
            vec![
                root.to_path_buf(),
                root.join(".env"),
                root.join(".git"),
                root.join(".git").join("config"),
                root.join("visible.txt"),
            ]
        );
    }

    #[test]
    fn walk_respects_the_maximum_depth() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("sub").join("deep")).unwrap();
        write_file(&root.join("top.txt"), b"top");
        write_file(&root.join("sub").join("mid.txt"), b"mid");
        write_file(&root.join("sub").join("deep").join("low.txt"), b"low");

        let paths_at = |max_depth: usize| -> Vec<PathBuf> {
            let mut paths: Vec<PathBuf> = walk(
                root,
                WalkOptions {
                    max_depth: Some(max_depth),
                    ..WalkOptions::default()
                },
            )
            .entries
            .into_iter()
            .map(|entry| entry.path)
            .collect();
            paths.sort();
            paths
        };

        assert_eq!(paths_at(0), vec![root.to_path_buf()]);
        assert_eq!(
            paths_at(1),
            vec![root.to_path_buf(), root.join("sub"), root.join("top.txt")]
        );
        assert_eq!(
            paths_at(2),
            vec![
                root.to_path_buf(),
                root.join("sub"),
                root.join("sub").join("deep"),
                root.join("sub").join("mid.txt"),
                root.join("top.txt"),
            ]
        );
        assert_eq!(
            paths_at(3),
            vec![
                root.to_path_buf(),
                root.join("sub"),
                root.join("sub").join("deep"),
                root.join("sub").join("deep").join("low.txt"),
                root.join("sub").join("mid.txt"),
                root.join("top.txt"),
            ]
        );
    }

    #[test]
    fn walk_normalizes_the_root_before_building_paths() {
        let dir = tempdir().unwrap();
        write_file(&dir.path().join("a.txt"), b"abc");
        let spelling = format!("{}{}", dir.path().display(), std::path::MAIN_SEPARATOR);

        let output = walk(Path::new(&spelling), WalkOptions::default());

        assert_eq!(output.root, dir.path());
        assert_eq!(output.entries[0].path, dir.path());
        assert!(
            output
                .entries
                .iter()
                .any(|e| e.path == dir.path().join("a.txt"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn walk_skips_symlinks_without_following_them() {
        use std::os::unix::fs::symlink;

        let dir = tempdir().unwrap();
        let root = dir.path();
        fs::create_dir(root.join("real")).unwrap();
        write_file(&root.join("real").join("inside.txt"), b"inside");
        write_file(&root.join("target.txt"), b"target");
        symlink(root.join("real"), root.join("linked_dir")).unwrap();
        symlink(root.join("target.txt"), root.join("linked_file")).unwrap();
        symlink(root.join("does_not_exist"), root.join("broken")).unwrap();

        let output = walk(root, WalkOptions::default());

        let paths: Vec<_> = output.entries.iter().map(|e| e.path.clone()).collect();
        assert!(!paths.contains(&root.join("linked_dir")));
        assert!(!paths.contains(&root.join("linked_dir").join("inside.txt")));
        assert!(!paths.contains(&root.join("linked_file")));
        assert!(!paths.contains(&root.join("broken")));
        assert!(paths.contains(&root.join("real").join("inside.txt")));

        let skipped: Vec<_> = output
            .skipped
            .iter()
            .map(|s| (s.path.clone(), s.reason.as_str()))
            .collect();
        assert_eq!(
            skipped,
            vec![
                (root.join("broken"), "symlink (not followed)"),
                (root.join("linked_dir"), "symlink (not followed)"),
                (root.join("linked_file"), "symlink (not followed)"),
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn walk_follows_a_symlinked_root() {
        use std::os::unix::fs::symlink;

        let dir = tempdir().unwrap();
        let real = dir.path().join("real");
        fs::create_dir(&real).unwrap();
        write_file(&real.join("inside.txt"), b"inside");
        let link = dir.path().join("link");
        symlink(&real, &link).unwrap();

        let output = walk(&link, WalkOptions::default());

        assert_eq!(output.root, link);
        assert!(output.skipped.is_empty());
        assert_eq!(output.entries[0].kind, EntryKind::Dir);
        assert!(
            output
                .entries
                .iter()
                .any(|e| e.path == link.join("inside.txt"))
        );
    }
}
