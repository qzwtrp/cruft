//! `cruft top`: aggregate file sizes up to the scan root and report the
//! heaviest directories and files.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::scan::{EntryKind, WalkEntry};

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
}
