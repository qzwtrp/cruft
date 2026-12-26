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
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use rayon::prelude::*;

use crate::scan::{EntryKind, SkippedEntry, WalkEntry};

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

/// Why a candidate file was dropped in the middle of the funnel.
#[derive(Debug)]
enum CandidateError {
    /// The file could not be opened or read.
    Io(io::Error),
    /// The file no longer matches the size recorded during the walk.
    Changed {
        /// Size in bytes recorded by the walk.
        expected_size: u64,
    },
}

impl CandidateError {
    /// Converts the failure into a skipped entry with a human-readable reason.
    fn into_skipped(self, path: PathBuf) -> SkippedEntry {
        let reason = match self {
            CandidateError::Io(error) => format!("io error: {error}"),
            CandidateError::Changed { expected_size } => {
                format!("file changed during scan (size was {expected_size} bytes)")
            }
        };
        SkippedEntry { path, reason }
    }
}

impl From<io::Error> for CandidateError {
    fn from(error: io::Error) -> Self {
        CandidateError::Io(error)
    }
}

/// Hashes the first [`PREFIX_BYTES`] bytes of `path`, or the whole file when it is no larger.
///
/// A file that does not yield `min(expected_size, PREFIX_BYTES)` bytes has
/// shrunk since the walk and is reported as changed. Files that fit inside the
/// prefix also read one byte past it, so growth is caught immediately; larger
/// files are checked for growth by the full-hash stage instead.
fn hash_prefix(path: &Path, expected_size: u64) -> Result<blake3::Hash, CandidateError> {
    let wanted = expected_size.min(PREFIX_BYTES);
    let limit = if expected_size <= PREFIX_BYTES {
        wanted + 1
    } else {
        wanted
    };
    let file = File::open(path)?;
    let mut bytes = Vec::with_capacity(wanted as usize + 1);
    file.take(limit).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != wanted {
        return Err(CandidateError::Changed { expected_size });
    }
    Ok(blake3::hash(&bytes))
}

/// Candidates that share a size and a prefix hash.
#[derive(Debug)]
struct PrefixGroup {
    /// Size of every file in the group, in bytes.
    size: u64,
    /// BLAKE3 hash of the first `min(size, PREFIX_BYTES)` bytes.
    hash: blake3::Hash,
    /// The whole file fits in the prefix, so `hash` is already the full-file hash.
    already_full: bool,
    /// Member paths, sorted.
    files: Vec<PathBuf>,
}

/// Second stage: hashes the leading bytes of every candidate in parallel.
///
/// Keeps only `(size, prefix hash)` buckets with at least two surviving files.
/// Candidates that cannot be read or changed are appended to `skipped`.
fn filter_by_prefix(
    size_groups: BTreeMap<u64, Vec<PathBuf>>,
    skipped: &mut Vec<SkippedEntry>,
) -> Vec<PrefixGroup> {
    let candidates: Vec<(u64, PathBuf)> = size_groups
        .into_iter()
        .flat_map(|(size, paths)| paths.into_iter().map(move |path| (size, path)))
        .collect();

    let hashed: Vec<(u64, PathBuf, Result<blake3::Hash, CandidateError>)> = candidates
        .into_par_iter()
        .map(|(size, path)| {
            let result = hash_prefix(&path, size);
            (size, path, result)
        })
        .collect();

    // Keys use raw hash bytes because `blake3::Hash` is not `Ord`.
    let mut groups: BTreeMap<(u64, [u8; 32]), Vec<PathBuf>> = BTreeMap::new();
    for (size, path, result) in hashed {
        match result {
            Ok(hash) => groups
                .entry((size, *hash.as_bytes()))
                .or_default()
                .push(path),
            Err(error) => skipped.push(error.into_skipped(path)),
        }
    }

    groups
        .into_iter()
        .filter(|(_, files)| files.len() > 1)
        .map(|((size, hash), files)| PrefixGroup {
            size,
            hash: blake3::Hash::from_bytes(hash),
            already_full: size <= PREFIX_BYTES,
            files,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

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

    fn write_file(root: &Path, relative: &str, bytes: &[u8]) -> PathBuf {
        let path = root.join(relative);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&path, bytes).unwrap();
        path
    }

    /// Returns `len` bytes where only the final byte is `last`.
    fn bytes_with_tail(len: usize, fill: u8, last: u8) -> Vec<u8> {
        let mut bytes = vec![fill; len];
        *bytes.last_mut().unwrap() = last;
        bytes
    }

    #[test]
    fn hash_prefix_matches_files_with_identical_leading_bytes() {
        let dir = tempdir().unwrap();
        let a = write_file(dir.path(), "a.bin", &bytes_with_tail(5000, 0xAB, 0));
        let b = write_file(dir.path(), "b.bin", &bytes_with_tail(5000, 0xAB, 1));
        let c = write_file(dir.path(), "c.bin", &bytes_with_tail(5000, 0xCD, 0));

        let hash_a = hash_prefix(&a, 5000).unwrap();
        let hash_b = hash_prefix(&b, 5000).unwrap();
        let hash_c = hash_prefix(&c, 5000).unwrap();

        assert_eq!(hash_a, hash_b);
        assert_ne!(hash_a, hash_c);
        // Only the first PREFIX_BYTES (4096) bytes are hashed.
        assert_eq!(hash_a, blake3::hash(&vec![0xAB; 4096]));
    }

    #[test]
    fn hash_prefix_hashes_small_files_completely() {
        let dir = tempdir().unwrap();
        let a = write_file(dir.path(), "a.bin", &bytes_with_tail(100, 0x11, 0));
        let b = write_file(dir.path(), "b.bin", &bytes_with_tail(100, 0x11, 1));

        assert_ne!(
            hash_prefix(&a, 100).unwrap(),
            hash_prefix(&b, 100).unwrap()
        );
    }

    #[test]
    fn hash_prefix_hashes_exactly_the_prefix_of_large_files() {
        let dir = tempdir().unwrap();
        let a = write_file(dir.path(), "a.bin", &bytes_with_tail(4096, 0x22, 0));
        // 4097 bytes: the first 4096 are identical to `a`, only the extra byte differs.
        let mut longer = bytes_with_tail(4096, 0x22, 0);
        longer.push(0x99);
        let b = write_file(dir.path(), "b.bin", &longer);

        assert_eq!(
            hash_prefix(&a, 4096).unwrap(),
            hash_prefix(&b, 4097).unwrap()
        );
    }

    #[test]
    fn hash_prefix_flags_files_that_changed_size() {
        let dir = tempdir().unwrap();
        let path = write_file(dir.path(), "ten.bin", &[7u8; 10]);

        assert!(hash_prefix(&path, 10).is_ok());

        for wrong_size in [9, 11, 5000] {
            match hash_prefix(&path, wrong_size) {
                Err(CandidateError::Changed { expected_size }) => {
                    assert_eq!(expected_size, wrong_size);
                }
                other => panic!("expected Changed for size {wrong_size}, got {other:?}"),
            }
        }
    }

    #[test]
    fn filter_by_prefix_keeps_matching_prefixes_and_marks_small_groups_complete() {
        let dir = tempdir().unwrap();
        let big_a = write_file(dir.path(), "big_a.bin", &bytes_with_tail(5000, 0xAB, 0));
        let big_b = write_file(dir.path(), "big_b.bin", &bytes_with_tail(5000, 0xAB, 1));
        let big_c = write_file(dir.path(), "big_c.bin", &bytes_with_tail(5000, 0xCD, 0));
        let small_a = write_file(dir.path(), "small_a.bin", &[1u8; 100]);
        let small_b = write_file(dir.path(), "small_b.bin", &[1u8; 100]);

        let mut size_groups = BTreeMap::new();
        size_groups.insert(5000, vec![big_a.clone(), big_b.clone(), big_c]);
        size_groups.insert(100, vec![small_a.clone(), small_b.clone()]);

        let mut skipped = Vec::new();
        let groups = filter_by_prefix(size_groups, &mut skipped);

        assert!(skipped.is_empty());
        assert_eq!(groups.len(), 2);

        let big = groups.iter().find(|g| g.size == 5000).unwrap();
        assert_eq!(big.files, vec![big_a.clone(), big_b.clone()]);
        assert!(!big.already_full);
        assert_eq!(big.hash, hash_prefix(&big_a, 5000).unwrap());

        let small = groups.iter().find(|g| g.size == 100).unwrap();
        assert_eq!(small.files, vec![small_a, small_b]);
        assert!(small.already_full);
        assert_eq!(small.hash, blake3::hash(&[1u8; 100]));
    }

    #[test]
    fn filter_by_prefix_records_unreadable_candidates_and_drops_singletons() {
        let dir = tempdir().unwrap();
        let survivor = write_file(dir.path(), "survivor.bin", &[3u8; 10]);
        let missing = dir.path().join("vanished.bin");

        let mut size_groups = BTreeMap::new();
        size_groups.insert(10, vec![missing.clone(), survivor]);

        let mut skipped = Vec::new();
        let groups = filter_by_prefix(size_groups, &mut skipped);

        assert!(groups.is_empty());
        assert_eq!(skipped.len(), 1);
        assert_eq!(skipped[0].path, missing);
        assert!(
            skipped[0].reason.starts_with("io error:"),
            "unexpected reason: {}",
            skipped[0].reason
        );
    }
}
