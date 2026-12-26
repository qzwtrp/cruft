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
use std::io::{self, BufReader, Read};
use std::path::{Path, PathBuf};

use rayon::prelude::*;
use serde::Serialize;

use crate::error::Error;
use crate::path_serde;
use crate::scan::{self, EntryKind, SkippedEntry, WalkEntry, WalkOptions};
use crate::units::{count_label, format_bytes};

/// Number of leading bytes compared in the second stage (4 KiB).
///
/// Files no larger than this are fully hashed by the second stage, so they
/// never need to be read again.
pub const PREFIX_BYTES: u64 = 4096;

/// Size of the read buffer used for full-file hashing.
const READ_BUFFER_BYTES: usize = 64 * 1024;

/// Groups regular files by exact size, keeping only sizes shared by at least two files.
///
/// Files smaller than `min_size` are ignored. Within each group paths are
/// sorted so later stages see a deterministic order.
pub fn group_by_size(entries: &[WalkEntry], min_size: u64) -> BTreeMap<u64, Vec<PathBuf>> {
    let mut groups: BTreeMap<u64, Vec<PathBuf>> = BTreeMap::new();
    for entry in entries {
        if entry.kind == EntryKind::File && entry.size >= min_size {
            groups
                .entry(entry.size)
                .or_default()
                .push(entry.path.clone());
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

/// Hashes the entire contents of `path` and verifies it still has `expected_size` bytes.
///
/// Hashing stops as soon as the file turns out to be longer than recorded;
/// shorter files are caught at end of file. Either way the file is reported
/// as changed instead of producing a hash of partial content.
fn hash_full(path: &Path, expected_size: u64) -> Result<blake3::Hash, CandidateError> {
    let file = File::open(path)?;
    let mut reader = BufReader::with_capacity(READ_BUFFER_BYTES, file);
    let mut buffer = vec![0u8; READ_BUFFER_BYTES];
    let mut hasher = blake3::Hasher::new();
    let mut read_total: u64 = 0;

    loop {
        let bytes_read = reader.read(&mut buffer)?;
        if bytes_read == 0 {
            break;
        }
        read_total += bytes_read as u64;
        if read_total > expected_size {
            return Err(CandidateError::Changed { expected_size });
        }
        hasher.update(&buffer[..bytes_read]);
    }

    if read_total != expected_size {
        return Err(CandidateError::Changed { expected_size });
    }
    Ok(hasher.finalize())
}

/// A file that needs its full content hashed in the third stage.
struct FullCandidate {
    /// Size recorded during the walk, in bytes.
    size: u64,
    /// Path of the candidate.
    path: PathBuf,
}

/// Third stage: hashes remaining candidates in full, in parallel.
///
/// Prefix groups that already hold the full-file hash (small files) are passed
/// through without touching the disk again. Returns `((size, full hash), files)`
/// for buckets with at least two members, sorted by path.
fn verify_full(
    prefix_groups: Vec<PrefixGroup>,
    skipped: &mut Vec<SkippedEntry>,
) -> Vec<((u64, blake3::Hash), Vec<PathBuf>)> {
    let mut groups: BTreeMap<(u64, [u8; 32]), Vec<PathBuf>> = BTreeMap::new();
    let mut candidates: Vec<FullCandidate> = Vec::new();

    for group in prefix_groups {
        if group.already_full {
            groups.insert((group.size, *group.hash.as_bytes()), group.files);
        } else {
            candidates.extend(group.files.into_iter().map(|path| FullCandidate {
                size: group.size,
                path,
            }));
        }
    }

    let hashed: Vec<(u64, PathBuf, Result<blake3::Hash, CandidateError>)> = candidates
        .into_par_iter()
        .map(|candidate| {
            let result = hash_full(&candidate.path, candidate.size);
            (candidate.size, candidate.path, result)
        })
        .collect();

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
        .map(|((size, hash), files)| ((size, blake3::Hash::from_bytes(hash)), files))
        .collect()
}

/// One group of files with identical content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DuplicateGroup {
    /// Size of each copy in bytes.
    pub size: u64,
    /// Full BLAKE3 hash of the content, lowercase hex.
    pub hash: String,
    /// Paths of all copies, sorted.
    #[serde(serialize_with = "path_serde::serialize_vec")]
    pub files: Vec<PathBuf>,
    /// Space freed by keeping one copy, in bytes.
    pub reclaimable: u64,
}

/// Result of a `dupes` scan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DupesReport {
    /// Normalized scan root.
    #[serde(serialize_with = "path_serde::serialize")]
    pub root: PathBuf,
    /// Minimum file size that was considered, in bytes.
    pub min_size: u64,
    /// Number of regular files found by the walk.
    pub files_scanned: usize,
    /// Number of duplicate groups found, before the row limit is applied.
    pub total_groups: usize,
    /// Duplicate groups, sorted by reclaimable space descending.
    ///
    /// Holds at most `limit` groups (`0` keeps all of them). The totals below
    /// always describe the whole scan.
    pub groups: Vec<DuplicateGroup>,
    /// Total space that redundant copies occupy, in bytes.
    pub total_reclaimable: u64,
    /// Number of redundant copies across all groups (every copy beyond the first).
    pub redundant_files: usize,
    /// Items that could not be counted or read.
    pub skipped: Vec<SkippedEntry>,
}

/// Options for a `dupes` scan.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DupesOptions {
    /// Include hidden entries (names starting with a dot).
    pub include_hidden: bool,
    /// Maximum depth of files to consider; `None` scans the whole tree.
    pub max_depth: Option<usize>,
    /// Maximum number of groups to report; `0` reports all.
    pub limit: usize,
    /// Ignore files smaller than this many bytes.
    pub min_size: u64,
}

/// Scans `root` for duplicate files.
///
/// Only an invalid root is an error; files that cannot be read or change
/// during the scan end up in [`DupesReport::skipped`].
///
/// `max_depth` limits how far the walk descends, so files below that depth
/// are neither counted nor hashed. `limit` only trims [`DupesReport::groups`];
/// [`DupesReport::total_groups`], [`DupesReport::redundant_files`] and
/// [`DupesReport::total_reclaimable`] always describe the whole scan.
pub fn build_report(root: &Path, options: &DupesOptions) -> Result<DupesReport, Error> {
    scan::validate_root(root)?;
    let walk = scan::walk(
        root,
        WalkOptions {
            include_hidden: options.include_hidden,
            max_depth: options.max_depth,
        },
    );
    Ok(report_from_walk(walk, options))
}

/// Runs the funnel over a finished walk.
fn report_from_walk(walk: scan::WalkOutput, options: &DupesOptions) -> DupesReport {
    let files_scanned = walk
        .entries
        .iter()
        .filter(|entry| entry.kind == EntryKind::File)
        .count();
    let mut skipped = walk.skipped;

    let size_groups = group_by_size(&walk.entries, options.min_size);
    let prefix_groups = filter_by_prefix(size_groups, &mut skipped);
    let full_groups = verify_full(prefix_groups, &mut skipped);

    let mut groups: Vec<DuplicateGroup> = full_groups
        .into_iter()
        .map(|((size, hash), files)| DuplicateGroup {
            size,
            hash: hash.to_hex().to_string(),
            reclaimable: size.saturating_mul(files.len() as u64 - 1),
            files,
        })
        .collect();

    // Heaviest reclaimable space first; ties broken by file size, then hash.
    groups.sort_by(|a, b| {
        b.reclaimable
            .cmp(&a.reclaimable)
            .then_with(|| b.size.cmp(&a.size))
            .then_with(|| a.hash.cmp(&b.hash))
    });

    let total_groups = groups.len();
    let total_reclaimable = groups.iter().map(|group| group.reclaimable).sum();
    let redundant_files = groups.iter().map(|group| group.files.len() - 1).sum();
    if options.limit > 0 {
        groups.truncate(options.limit);
    }
    skipped.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.reason.cmp(&b.reason)));

    DupesReport {
        root: walk.root,
        min_size: options.min_size,
        files_scanned,
        total_groups,
        groups,
        total_reclaimable,
        redundant_files,
        skipped,
    }
}

/// Renders the duplicate report as a plain-text table with human-readable sizes.
///
/// The first line summarizes the whole scan. Each group then lists its files
/// in a `GROUP  COPIES  SIZE EACH  RECLAIMABLE  FILES` table, with the shared
/// columns printed on the group's first row and paths continuing below. When
/// `--limit` trimmed the groups, a closing line says how many are shown.
pub fn render_table(report: &DupesReport) -> String {
    use std::fmt::Write as _;

    let mut out = String::new();
    let _ = writeln!(
        out,
        "Scanning {}: {}, {}, {} reclaimable",
        report.root.display(),
        count_label(report.total_groups, "duplicate group", "duplicate groups"),
        count_label(report.redundant_files, "redundant file", "redundant files"),
        format_bytes(report.total_reclaimable)
    );

    if report.groups.is_empty() {
        out.push_str("\nNo duplicate files found.\n");
        return out;
    }

    let size_labels: Vec<String> = report
        .groups
        .iter()
        .map(|group| format_bytes(group.size))
        .collect();
    let reclaim_labels: Vec<String> = report
        .groups
        .iter()
        .map(|group| format_bytes(group.reclaimable))
        .collect();

    let group_width = report.groups.len().to_string().len().max("GROUP".len());
    let copy_width = report
        .groups
        .iter()
        .map(|group| group.files.len().to_string().len())
        .max()
        .unwrap_or(0)
        .max("COPIES".len());
    let size_width = size_labels
        .iter()
        .map(String::len)
        .max()
        .unwrap_or(0)
        .max("SIZE EACH".len());
    let reclaim_width = reclaim_labels
        .iter()
        .map(String::len)
        .max()
        .unwrap_or(0)
        .max("RECLAIMABLE".len());

    out.push('\n');
    let _ = writeln!(
        out,
        "{:<group_width$}  {:>copy_width$}  {:>size_width$}  {:>reclaim_width$}  FILES",
        "GROUP", "COPIES", "SIZE EACH", "RECLAIMABLE"
    );

    for (index, ((group, size), reclaim)) in report
        .groups
        .iter()
        .zip(&size_labels)
        .zip(&reclaim_labels)
        .enumerate()
    {
        for (copy_index, file) in group.files.iter().enumerate() {
            if copy_index == 0 {
                let _ = writeln!(
                    out,
                    "{:<group_width$}  {:>copy_width$}  {:>size_width$}  {:>reclaim_width$}  {}",
                    index + 1,
                    group.files.len(),
                    size,
                    reclaim,
                    file.display()
                );
            } else {
                let _ = writeln!(
                    out,
                    "{:<group_width$}  {:>copy_width$}  {:>size_width$}  {:>reclaim_width$}  {}",
                    "",
                    "",
                    "",
                    "",
                    file.display()
                );
            }
        }
    }

    if report.groups.len() < report.total_groups {
        let _ = writeln!(
            out,
            "\nShowing {} of {} (use --limit 0 to show all).",
            report.groups.len(),
            count_label(report.total_groups, "group", "groups")
        );
    }

    out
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

    fn file_at(path: &Path, size: u64) -> WalkEntry {
        WalkEntry {
            path: path.to_path_buf(),
            size,
            depth: 1,
            kind: EntryKind::File,
        }
    }

    fn file_entry(path: &str, size: u64) -> WalkEntry {
        file_at(Path::new(path), size)
    }

    /// Options for a scan with the given minimum size and no depth or row limit.
    fn options(min_size: u64) -> DupesOptions {
        DupesOptions {
            min_size,
            ..DupesOptions::default()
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

        assert_ne!(hash_prefix(&a, 100).unwrap(), hash_prefix(&b, 100).unwrap());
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

    #[test]
    fn hash_full_hashes_every_byte_and_verifies_size() {
        let dir = tempdir().unwrap();
        let content = bytes_with_tail(5000, 0xAB, 0);
        let a = write_file(dir.path(), "a.bin", &content);
        let b = write_file(dir.path(), "b.bin", &bytes_with_tail(5000, 0xAB, 1));
        // Larger than the 64 KiB read buffer so the loop runs several times.
        let large_content = bytes_with_tail(READ_BUFFER_BYTES * 2 + 17, 0x42, 9);
        let large = write_file(dir.path(), "large.bin", &large_content);

        let hash_a = hash_full(&a, 5000).unwrap();
        assert_eq!(hash_a, blake3::hash(&content));
        assert_ne!(hash_a, hash_full(&b, 5000).unwrap());
        assert_eq!(
            hash_full(&large, large_content.len() as u64).unwrap(),
            blake3::hash(&large_content)
        );

        for wrong_size in [4999, 5001, 10] {
            match hash_full(&a, wrong_size) {
                Err(CandidateError::Changed { expected_size }) => {
                    assert_eq!(expected_size, wrong_size);
                }
                other => panic!("expected Changed for size {wrong_size}, got {other:?}"),
            }
        }
    }

    #[test]
    fn verify_full_reuses_hashes_of_files_that_fit_in_the_prefix() {
        let hash = blake3::hash(b"small");
        let group = PrefixGroup {
            size: 5,
            hash,
            already_full: true,
            files: vec![PathBuf::from("ghost/a"), PathBuf::from("ghost/b")],
        };

        let mut skipped = Vec::new();
        let groups = verify_full(vec![group], &mut skipped);

        assert!(skipped.is_empty());
        assert_eq!(
            groups,
            vec![(
                (5, hash),
                vec![PathBuf::from("ghost/a"), PathBuf::from("ghost/b")]
            )]
        );
    }

    #[test]
    fn verify_full_rejects_large_files_that_only_share_a_prefix() {
        let dir = tempdir().unwrap();
        let a = write_file(dir.path(), "a.bin", &bytes_with_tail(5000, 0xAB, 0));
        let b = write_file(dir.path(), "b.bin", &bytes_with_tail(5000, 0xAB, 1));

        let mut size_groups = BTreeMap::new();
        size_groups.insert(5000, vec![a, b]);
        let mut skipped = Vec::new();
        let prefix_groups = filter_by_prefix(size_groups, &mut skipped);
        assert_eq!(prefix_groups.len(), 1);

        let groups = verify_full(prefix_groups, &mut skipped);

        assert!(groups.is_empty());
        assert!(skipped.is_empty());
    }

    #[test]
    fn verify_full_records_files_that_vanish_before_hashing() {
        let dir = tempdir().unwrap();
        let existing = write_file(dir.path(), "existing.bin", &bytes_with_tail(5000, 0xAB, 0));
        let missing = dir.path().join("missing.bin");
        let group = PrefixGroup {
            size: 5000,
            hash: blake3::hash(&vec![0xAB; 4096]),
            already_full: false,
            files: vec![existing, missing.clone()],
        };

        let mut skipped = Vec::new();
        let groups = verify_full(vec![group], &mut skipped);

        assert!(groups.is_empty());
        assert_eq!(skipped.len(), 1);
        assert_eq!(skipped[0].path, missing);
        assert!(skipped[0].reason.starts_with("io error:"));
    }

    #[test]
    fn report_groups_identical_files_and_counts_reclaimable_space() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let content = bytes_with_tail(6000, 0x5A, 7);
        let big1 = write_file(root, "a/one.bin", &content);
        let big2 = write_file(root, "b/two.bin", &content);
        let big3 = write_file(root, "c/three.bin", &content);
        let different = write_file(root, "d/other.bin", &bytes_with_tail(6000, 0x5A, 8));
        let small1 = write_file(root, "e/small1.bin", &[9u8; 100]);
        let small2 = write_file(root, "f/small2.bin", &[9u8; 100]);

        let report = report_from_walk(scan::walk(root, WalkOptions::default()), &options(1));

        assert_eq!(report.root, root);
        assert_eq!(report.min_size, 1);
        assert_eq!(report.files_scanned, 6);
        assert!(report.skipped.is_empty());
        assert_eq!(report.total_groups, 2);
        assert_eq!(report.groups.len(), 2);
        assert_eq!(report.redundant_files, 3);
        assert_eq!(report.total_reclaimable, 12_100);

        let big = &report.groups[0];
        assert_eq!(big.size, 6000);
        assert_eq!(big.hash, blake3::hash(&content).to_hex().as_str());
        assert_eq!(big.files, vec![big1, big2, big3]);
        assert_eq!(big.reclaimable, 12_000);
        assert!(!big.files.contains(&different));

        let small = &report.groups[1];
        assert_eq!(small.size, 100);
        assert_eq!(small.hash, blake3::hash(&[9u8; 100]).to_hex().as_str());
        assert_eq!(small.files, vec![small1, small2]);
        assert_eq!(small.reclaimable, 100);
    }

    #[test]
    fn report_applies_the_minimum_size_threshold() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        write_file(root, "a/one.bin", &bytes_with_tail(6000, 0x5A, 7));
        write_file(root, "b/two.bin", &bytes_with_tail(6000, 0x5A, 7));
        write_file(root, "e/small1.bin", &[9u8; 100]);
        write_file(root, "f/small2.bin", &[9u8; 100]);

        let report = report_from_walk(scan::walk(root, WalkOptions::default()), &options(1000));

        assert_eq!(report.min_size, 1000);
        assert_eq!(report.files_scanned, 4);
        assert_eq!(report.total_groups, 1);
        assert_eq!(report.groups.len(), 1);
        assert_eq!(report.groups[0].size, 6000);
        assert_eq!(report.total_reclaimable, 6000);
        assert_eq!(report.redundant_files, 1);
    }

    #[test]
    fn report_limit_keeps_the_heaviest_groups_but_totals_cover_all_of_them() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        write_file(root, "a/one.bin", &[0x11u8; 3000]);
        write_file(root, "b/one.bin", &[0x11u8; 3000]);
        write_file(root, "a/two.bin", &[0x22u8; 2000]);
        write_file(root, "b/two.bin", &[0x22u8; 2000]);
        write_file(root, "a/three.bin", &[0x33u8; 1000]);
        write_file(root, "b/three.bin", &[0x33u8; 1000]);
        write_file(root, "c/three.bin", &[0x33u8; 1000]);

        let walk = || scan::walk(root, WalkOptions::default());

        let limited = report_from_walk(
            walk(),
            &DupesOptions {
                limit: 2,
                ..options(1)
            },
        );
        assert_eq!(limited.total_groups, 3);
        assert_eq!(limited.groups.len(), 2);
        let sizes: Vec<u64> = limited.groups.iter().map(|group| group.size).collect();
        assert_eq!(sizes, vec![3000, 2000]);
        assert_eq!(limited.total_reclaimable, 3000 + 2000 + 2000);
        assert_eq!(limited.redundant_files, 1 + 1 + 2);
        assert_eq!(limited.files_scanned, 7);

        let all = report_from_walk(walk(), &options(1));
        assert_eq!(all.total_groups, 3);
        assert_eq!(all.groups.len(), 3);

        let one = report_from_walk(
            walk(),
            &DupesOptions {
                limit: 1,
                ..options(1)
            },
        );
        assert_eq!(one.total_groups, 3);
        assert_eq!(one.groups.len(), 1);
        assert_eq!(one.groups[0].size, 3000);
        assert_eq!(one.total_reclaimable, 7000);
    }

    #[test]
    fn build_report_depth_limits_which_files_are_considered() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        // Depth 1: directly under the root.
        write_file(root, "shallow-a.bin", &[1u8; 100]);
        write_file(root, "shallow-b.bin", &[1u8; 100]);
        // Depth 2: one directory down.
        write_file(root, "sub/mid-a.bin", &[2u8; 200]);
        write_file(root, "sub/mid-b.bin", &[2u8; 200]);
        // Depth 3: two directories down.
        write_file(root, "sub/deep/low-a.bin", &[3u8; 300]);
        write_file(root, "sub/deep/low-b.bin", &[3u8; 300]);
        write_file(root, "sub/deep/unique.bin", &[4u8; 301]);

        let scan_with_depth = |max_depth: Option<usize>| {
            build_report(
                root,
                &DupesOptions {
                    max_depth,
                    ..options(1)
                },
            )
            .unwrap()
        };

        let depth_zero = scan_with_depth(Some(0));
        assert_eq!(depth_zero.files_scanned, 0);
        assert_eq!(depth_zero.total_groups, 0);
        assert!(depth_zero.groups.is_empty());

        let depth_one = scan_with_depth(Some(1));
        assert_eq!(depth_one.files_scanned, 2);
        assert_eq!(depth_one.total_groups, 1);
        assert_eq!(depth_one.groups[0].size, 100);
        assert_eq!(depth_one.total_reclaimable, 100);

        let depth_two = scan_with_depth(Some(2));
        assert_eq!(depth_two.files_scanned, 4);
        assert_eq!(depth_two.total_groups, 2);
        let sizes: Vec<u64> = depth_two.groups.iter().map(|group| group.size).collect();
        assert_eq!(sizes, vec![200, 100]);
        assert_eq!(depth_two.total_reclaimable, 300);

        let unlimited = scan_with_depth(None);
        assert_eq!(unlimited.files_scanned, 7);
        assert_eq!(unlimited.total_groups, 3);
        let sizes: Vec<u64> = unlimited.groups.iter().map(|group| group.size).collect();
        assert_eq!(sizes, vec![300, 200, 100]);
        assert_eq!(unlimited.total_reclaimable, 600);
        assert_eq!(unlimited.redundant_files, 3);
    }

    #[test]
    fn report_includes_empty_files_only_when_minimum_size_is_zero() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let empty1 = write_file(root, "empty1.bin", b"");
        let empty2 = write_file(root, "empty2.bin", b"");

        let default_report =
            report_from_walk(scan::walk(root, WalkOptions::default()), &options(1));
        assert!(default_report.groups.is_empty());
        assert_eq!(default_report.total_groups, 0);
        assert_eq!(default_report.total_reclaimable, 0);
        assert_eq!(default_report.redundant_files, 0);

        let zero_report = report_from_walk(scan::walk(root, WalkOptions::default()), &options(0));
        assert_eq!(zero_report.total_groups, 1);
        assert_eq!(zero_report.groups.len(), 1);
        let group = &zero_report.groups[0];
        assert_eq!(group.size, 0);
        assert_eq!(group.reclaimable, 0);
        assert_eq!(group.files, vec![empty1, empty2]);
        assert_eq!(zero_report.redundant_files, 1);
        assert_eq!(zero_report.total_reclaimable, 0);
    }

    #[test]
    fn report_records_files_that_changed_size_after_the_walk() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        // Walked as 11 bytes but only 10 bytes are on disk: stage 2 notices.
        let shrunk_a = write_file(root, "shrunk_a.bin", &[1u8; 10]);
        let shrunk_b = write_file(root, "shrunk_b.bin", &[1u8; 10]);
        // Walked as 5000 bytes but 5001 bytes are on disk: stage 3 notices.
        let grown_a = write_file(root, "grown_a.bin", &bytes_with_tail(5001, 0x77, 2));
        let grown_b = write_file(root, "grown_b.bin", &bytes_with_tail(5001, 0x77, 2));

        let walk = scan::WalkOutput {
            root: root.to_path_buf(),
            entries: vec![
                file_at(&shrunk_a, 11),
                file_at(&shrunk_b, 11),
                file_at(&grown_a, 5000),
                file_at(&grown_b, 5000),
            ],
            skipped: Vec::new(),
        };

        let report = report_from_walk(walk, &options(1));

        assert!(report.groups.is_empty());
        assert_eq!(report.total_groups, 0);
        assert_eq!(report.total_reclaimable, 0);
        assert_eq!(report.redundant_files, 0);
        assert_eq!(report.files_scanned, 4);

        let skipped: Vec<_> = report
            .skipped
            .iter()
            .map(|s| (s.path.clone(), s.reason.as_str()))
            .collect();
        assert_eq!(
            skipped,
            vec![
                (grown_a, "file changed during scan (size was 5000 bytes)"),
                (grown_b, "file changed during scan (size was 5000 bytes)"),
                (shrunk_a, "file changed during scan (size was 11 bytes)"),
                (shrunk_b, "file changed during scan (size was 11 bytes)"),
            ]
        );
    }

    #[test]
    fn build_report_scans_a_real_directory() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let big_a = write_file(root, "a/one.bin", &bytes_with_tail(6000, 0x5A, 7));
        let big_b = write_file(root, "b/two.bin", &bytes_with_tail(6000, 0x5A, 7));
        write_file(root, "c/small1.bin", &[9u8; 100]);
        write_file(root, "c/small2.bin", &[9u8; 100]);
        // Same size as the big pair but a different tail.
        write_file(root, "d/unique.bin", &bytes_with_tail(6000, 0x5A, 8));
        // Same prefix as each other, different tails.
        write_file(root, "e/partial-a.bin", &bytes_with_tail(5000, 0x31, 1));
        write_file(root, "e/partial-b.bin", &bytes_with_tail(5000, 0x31, 2));

        let report = build_report(root, &options(1)).unwrap();

        assert_eq!(report.root, root);
        assert_eq!(report.min_size, 1);
        assert_eq!(report.files_scanned, 7);
        assert!(report.skipped.is_empty());
        assert_eq!(report.total_groups, 2);
        assert_eq!(report.groups.len(), 2);
        assert_eq!(report.groups[0].size, 6000);
        assert_eq!(report.groups[0].files, vec![big_a, big_b]);
        assert_eq!(report.groups[1].size, 100);
        assert_eq!(report.total_reclaimable, 6100);
        assert_eq!(report.redundant_files, 2);
    }

    #[test]
    fn build_report_rejects_a_missing_root() {
        let dir = tempdir().unwrap();
        let missing = dir.path().join("nope");
        assert!(build_report(&missing, &DupesOptions::default()).is_err());
    }

    fn group(size: u64, files: &[&str]) -> DuplicateGroup {
        DuplicateGroup {
            size,
            hash: "a".repeat(64),
            files: files.iter().map(PathBuf::from).collect(),
            reclaimable: size * (files.len() as u64 - 1),
        }
    }

    #[test]
    fn render_table_prints_summary_header_and_group_rows() {
        let report = DupesReport {
            root: PathBuf::from("root"),
            min_size: 1,
            files_scanned: 5,
            total_groups: 1,
            groups: vec![group(2048, &["root/a.bin", "root/b.bin"])],
            total_reclaimable: 2048,
            redundant_files: 1,
            skipped: Vec::new(),
        };

        let table = render_table(&report);
        let lines: Vec<&str> = table.lines().collect();
        assert_eq!(
            lines[0],
            "Scanning root: 1 duplicate group, 1 redundant file, 2.00 KiB reclaimable"
        );
        assert_eq!(lines[1], "");
        assert_eq!(lines[2], "GROUP  COPIES  SIZE EACH  RECLAIMABLE  FILES");
        assert_eq!(
            lines[3],
            "1           2   2.00 KiB     2.00 KiB  root/a.bin"
        );
        assert_eq!(lines[4], format!("{:39}root/b.bin", ""));
        assert_eq!(lines.len(), 5);
    }

    #[test]
    fn render_table_aligns_columns_across_groups() {
        let report = DupesReport {
            root: PathBuf::from("root"),
            min_size: 1,
            files_scanned: 8,
            total_groups: 2,
            groups: vec![
                group(3 * 1024 * 1024, &["root/a.mkv", "root/b.mkv", "root/c.mkv"]),
                group(2048, &["root/x.bin", "root/y.bin"]),
            ],
            total_reclaimable: 6 * 1024 * 1024 + 2048,
            redundant_files: 3,
            skipped: Vec::new(),
        };

        let table = render_table(&report);
        let lines: Vec<&str> = table.lines().collect();
        assert_eq!(
            lines[0],
            "Scanning root: 2 duplicate groups, 3 redundant files, 6.00 MiB reclaimable"
        );
        assert_eq!(lines[2], "GROUP  COPIES  SIZE EACH  RECLAIMABLE  FILES");
        assert_eq!(
            lines[3],
            "1           3   3.00 MiB     6.00 MiB  root/a.mkv"
        );
        assert_eq!(lines[4], format!("{:39}root/b.mkv", ""));
        assert_eq!(lines[5], format!("{:39}root/c.mkv", ""));
        assert_eq!(
            lines[6],
            "2           2   2.00 KiB     2.00 KiB  root/x.bin"
        );
        assert_eq!(lines[7], format!("{:39}root/y.bin", ""));
        assert_eq!(lines.len(), 8);
    }

    #[test]
    fn render_table_notes_when_groups_are_truncated() {
        let report = DupesReport {
            root: PathBuf::from("root"),
            min_size: 1,
            files_scanned: 40,
            total_groups: 15075,
            groups: vec![
                group(2048, &["root/a.bin", "root/b.bin"]),
                group(1024, &["root/c.bin", "root/d.bin"]),
            ],
            total_reclaimable: 3072,
            redundant_files: 2,
            skipped: Vec::new(),
        };

        let table = render_table(&report);
        assert!(table.starts_with(
            "Scanning root: 15075 duplicate groups, 2 redundant files, 3.00 KiB reclaimable\n\n"
        ));
        assert!(table.contains("GROUP  COPIES  SIZE EACH  RECLAIMABLE  FILES\n"));
        assert!(
            table.ends_with(
                "root/d.bin\n\nShowing 2 of 15075 groups (use --limit 0 to show all).\n"
            )
        );
    }

    #[test]
    fn render_table_reports_when_no_duplicates_exist() {
        let report = DupesReport {
            root: PathBuf::from("root"),
            min_size: 1,
            files_scanned: 3,
            total_groups: 0,
            groups: Vec::new(),
            total_reclaimable: 0,
            redundant_files: 0,
            skipped: Vec::new(),
        };

        assert_eq!(
            render_table(&report),
            "Scanning root: 0 duplicate groups, 0 redundant files, 0 B reclaimable\n\n\
             No duplicate files found.\n"
        );
    }
}
