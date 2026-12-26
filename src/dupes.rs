//! `cruft dupes`: three-stage duplicate detection funnel.
//!
//! Reading every byte of every file is the expensive part of finding
//! duplicates, so the pipeline narrows the candidate set before touching file
//! contents in full:
//!
//! 1. **Size** - regular files below the minimum size are dropped and the rest
//!    are grouped by exact byte length; a unique length cannot be a duplicate.
//! 2. **Prefix** - files in size groups with at least two members get BLAKE3
//!    over their first [`PREFIX_BYTES`] bytes. Files that small are hashed in
//!    full already and skip the third stage.
//! 3. **Full hash** - remaining candidates are hashed in full with BLAKE3 in
//!    parallel (rayon), and matching `(size, hash)` pairs become duplicate
//!    groups with their reclaimable space.

use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::scan::{EntryKind, WalkEntry};

/// Number of leading bytes compared in the second stage (4 KiB).
///
/// Files no larger than this are fully hashed by the second stage, so they
/// never need to be read again.
pub const PREFIX_BYTES: u64 = 4096;

/// Groups regular files by exact size, keeping only sizes shared by at least two files.
///
/// Files smaller than `min_size` are ignored. Within each group paths are
/// sorted so later stages see a deterministic order.
pub fn group_by_size(entries: &[WalkEntry], min_size: u64) -> BTreeMap<u64, Vec<PathBuf>> {
    let mut groups: BTreeMap<u64, Vec<PathBuf>> = BTreeMap::new();
    for entry in entries {
        if entry.kind == EntryKind::File && entry.size >= min_size {
            groups.entry(entry.size).or_default().push(entry.path.clone());
        }
    }
    groups.retain(|_, paths| paths.len() > 1);
    for paths in groups.values_mut() {
        paths.sort();
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir_entry(path: &str) -> WalkEntry {
        WalkEntry {
            path: PathBuf::from(path),
            size: 0,
            depth: 1,
            kind: EntryKind::Dir,
        }
    }

    fn file_entry(path: &str, size: u64) -> WalkEntry {
        WalkEntry {
            path: PathBuf::from(path),
            size,
            depth: 1,
            kind: EntryKind::File,
        }
    }

    #[test]
    fn groups_files_by_exact_size_and_drops_unique_sizes() {
        let entries = vec![
            dir_entry("root/a"),
            file_entry("root/b.bin", 10),
            file_entry("root/a.bin", 10),
            file_entry("root/unique.bin", 11),
            file_entry("root/c.bin", 10),
        ];

        let groups = group_by_size(&entries, 1);

        assert_eq!(groups.len(), 1);
        assert_eq!(
            groups[&10],
            vec![
                PathBuf::from("root/a.bin"),
                PathBuf::from("root/b.bin"),
                PathBuf::from("root/c.bin"),
            ]
        );
    }

    #[test]
    fn ignores_files_below_the_minimum_size() {
        let entries = vec![
            file_entry("root/small1", 99),
            file_entry("root/small2", 99),
            file_entry("root/zero1", 0),
            file_entry("root/zero2", 0),
            file_entry("root/keep1", 100),
            file_entry("root/keep2", 100),
        ];

        let groups = group_by_size(&entries, 100);

        let sizes: Vec<u64> = groups.keys().copied().collect();
        assert_eq!(sizes, vec![100]);
    }

    #[test]
    fn keeps_empty_files_when_minimum_size_is_zero() {
        let entries = vec![file_entry("root/zero1", 0), file_entry("root/zero2", 0)];

        let groups = group_by_size(&entries, 0);

        assert_eq!(groups[&0].len(), 2);
    }

    #[test]
    fn ignores_directories_and_missing_duplicates() {
        let entries = vec![
            dir_entry("root/one"),
            dir_entry("root/two"),
            file_entry("root/lonely.bin", 7),
        ];

        let groups = group_by_size(&entries, 0);

        assert!(groups.is_empty());
        assert!(!groups.contains_key(&0));
    }
}
