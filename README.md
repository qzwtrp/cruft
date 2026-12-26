# cruft

[![CI](https://github.com/qzwtrp/cruft/actions/workflows/ci.yml/badge.svg)](https://github.com/qzwtrp/cruft/actions/workflows/ci.yml)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)

A fast, minimalist CLI utility written in Rust to find disk space hogs and exact duplicate files by content.

`cruft` answers two everyday questions without digging through folders by hand and without wasting disk reads:

- **`cruft top`** — what is eating my disk? It walks a directory in parallel and rolls every file's size up into all of its parent directories, so `target/`, caches, backups and dumps show their real weight instead of zero.
- **`cruft dupes`** — what can I safely reclaim? It finds files with identical content, no matter their names, and reports how much space the redundant copies take.

Both commands are read-only: nothing is ever deleted.

## Installation

Requires a stable Rust toolchain (1.85 or newer).

```sh
git clone https://github.com/qzwtrp/cruft
cd cruft
cargo install --path .
```

Or build a release binary directly:

```sh
cargo build --release
# binary: target/release/cruft
```

## Usage

```text
cruft top   [OPTIONS] [PATH]
cruft dupes [OPTIONS] [PATH]
```

`PATH` defaults to `.`, and is the directory the scan starts from. Paths in the output are exactly as reached from that root.

### `cruft top`

| Option | Default | Description |
| --- | --- | --- |
| `-d, --depth <N>` | unlimited | Maximum depth to display relative to the scan root. `0` shows only the root row. |
| `-n, --limit <N>` | `20` | Maximum number of rows to show. `0` shows every row. |
| `--hidden` | off | Include hidden files and directories (names starting with a dot). Hidden entries are pruned from the walk otherwise. |
| `--json` | off | Print the report as JSON instead of a table. |

Each row is either a `dir` (with the accumulated size of every file below it, up to the root) or a `file` (its own size). Rows are sorted by size, heaviest first; ties put directories before files and then sort by path. Sizes are binary units (`1 KiB = 1024 B`). `--depth` and `--limit` only trim the displayed rows: the scan summary and the JSON totals always describe the whole tree.

```text
$ cruft top projects --depth 1
Scanning projects: 72.01 MiB in 8 files

     SIZE  KIND  PATH
72.01 MiB  dir   projects
56.00 MiB  dir   projects\target
12.00 MiB  dir   projects\node_modules
 4.00 MiB  dir   projects\assets
12.00 KiB  dir   projects\src
 1.50 KiB  file  projects\README.md
```

`cruft top projects --depth 0 --json` prints the same scan as JSON:

```json
{
  "root": "projects",
  "total_size": 75511296,
  "total_files": 8,
  "entries": [
    {
      "path": "projects",
      "size": 75511296,
      "kind": "dir",
      "depth": 0
    }
  ],
  "skipped": []
}
```

| Field | Meaning |
| --- | --- |
| `root` | Scan root after normalization. |
| `total_size` | Total bytes of all regular files below the root. |
| `total_files` | Number of regular files counted. |
| `entries[]` | Reported rows: `path`, `size` in bytes, `kind` (`"dir"` or `"file"`), `depth`. |
| `skipped[]` | Entries that could not be counted: `path` and a human-readable `reason`. |

### `cruft dupes`

| Option | Default | Description |
| --- | --- | --- |
| `-d, --depth <N>` | unlimited | Only consider files up to this depth relative to the scan root. Files directly under the root are depth `1`; `0` considers no files. Deeper directories are not visited at all. |
| `-n, --limit <N>` | `20` | Maximum number of duplicate groups to show. `0` shows every group. |
| `-m, --min-size <SIZE>` | `1` | Ignore files smaller than `SIZE`. A plain number is bytes; suffixes `K`/`KiB`, `M`/`MiB`, `G`/`GiB`, `T`/`TiB` are binary (1024-based), `KB`/`MB`/`GB`/`TB` are decimal. The default of `1` skips empty files; use `--min-size 0` to include them. |
| `--hidden` | off | Include hidden files and directories (names starting with a dot). |
| `--json` | off | Print the report as JSON instead of a table. |

```text
$ cruft dupes assets2
Scanning assets2: 2 duplicate groups, 3 redundant files, 3.00 MiB reclaimable

GROUP  COPIES  SIZE EACH  RECLAIMABLE  FILES
1           3   1.50 MiB     3.00 MiB  assets2\backup\final.mp4
                                       assets2\renders\final (1).mp4
                                       assets2\renders\final.mp4
2           2   4.00 KiB     4.00 KiB  assets2\docs\notes copy.md
                                       assets2\docs\notes.md
```

For each group the table shows the size of every copy, how many copies exist, the space that keeping one copy would free (`size × (copies − 1)`), and every redundant file path. Groups are sorted by reclaimable space, then by file size.

`--depth` applies to the scan itself: deeper directories are never entered, so their files are neither counted nor hashed. `--limit` only trims the listed groups: the summary line and the JSON totals always describe the whole scan, and a truncated table ends with a hint such as `Showing 20 of 15075 groups (use --limit 0 to show all).`

`cruft dupes assets2 --json` for the same tree:

```json
{
  "root": "assets2",
  "min_size": 1,
  "files_scanned": 5,
  "total_groups": 2,
  "groups": [
    {
      "size": 1572864,
      "hash": "361749612951d71d23cb4c59d5e539f12c6e6e71062f605ffef1911c34efa014",
      "files": [
        "assets2\\backup\\final.mp4",
        "assets2\\renders\\final (1).mp4",
        "assets2\\renders\\final.mp4"
      ],
      "reclaimable": 3145728
    },
    {
      "size": 4096,
      "hash": "a347c950dad2a215f5ab173ec437566190d8d6a8bd4a8d0bc845bae37ddcde8d",
      "files": [
        "assets2\\docs\\notes copy.md",
        "assets2\\docs\\notes.md"
      ],
      "reclaimable": 4096
    }
  ],
  "total_reclaimable": 3149824,
  "redundant_files": 3,
  "skipped": []
}
```

| Field | Meaning |
| --- | --- |
| `root`, `min_size` | Normalized scan root and the size threshold that was applied. |
| `files_scanned` | Regular files found by the walk (before the size threshold and within `--depth`). |
| `total_groups` | Number of duplicate groups found, before `--limit` is applied. |
| `groups[]` | Up to `--limit` heaviest duplicate groups (all of them when `--limit 0`): `size` of each copy in bytes, full BLAKE3 `hash` as lowercase hex, sorted `files`, and `reclaimable` bytes. |
| `total_reclaimable` | Sum of `reclaimable` over all groups, including any trimmed from `groups[]`. |
| `redundant_files` | Number of copies beyond the first in each group, across all groups. |
| `skipped[]` | Entries that could not be counted or read: `path` and `reason`. |

## How it works

### `top`: rolling sizes up to the root

`jwalk` traverses the tree with parallel directory reads. Every regular file's size is added to its parent directory, that directory's parent, and so on up to the scan root, so each directory row carries the full weight of its subtree. Directories without files still appear with `0 B`, and the root row always equals the scan total.

### `dupes`: a three-stage funnel

Reading whole files is the expensive part of duplicate detection, so `cruft` narrows the candidate set before touching file contents in full:

1. **Exact size.** Regular files below `--min-size` are dropped and the rest are grouped by their byte length (`--depth` has already kept the walk from descending past the limit). A file with a unique size cannot have a duplicate, so those groups leave the funnel immediately.
2. **Prefix hash.** For every file in a size group with at least two members, the first 4 KiB (`PREFIX_BYTES = 4096`) are hashed with BLAKE3 in parallel via `rayon`. Groups that no longer share `(size, prefix hash)` are discarded. Files of 4 KiB or less are hashed in full at this stage and never read again.
3. **Full hash.** Remaining candidates are hashed completely with BLAKE3 in parallel. Only files that still agree on `(size, full hash)` form duplicate groups, and each group's reclaimable space is `size × (copies − 1)`.

## Reliability

Real disks are messy, so per-entry trouble never aborts a scan:

- **Unreadable directories and vanishing entries** are recorded in `skipped` with the underlying error instead of stopping the walk.
- **Symlinks** are never followed (so a symlink loop cannot trap the walk) and are listed as `symlink (not followed)`. The one exception is the scan root itself: a root that is a symlink to a directory is followed.
- **Special files** (sockets, FIFOs, devices) are skipped and recorded.
- **Files that change during the scan** are excluded and recorded as `file changed during scan (...)`: the prefix stage checks the leading bytes, the full-hash stage verifies the total byte count. Either way, no hash of half-changed content can end up in a duplicate group.
- **Hidden entries** are pruned from the walk unless `--hidden` is passed, so their contents are never read or counted.
- **JSON output** renders paths lossily, so a single non-UTF-8 file name cannot break the report.

In table mode a short note on stderr mentions skipped items (`note: skipped 2 entries (run with --json to list them)`); `--json` keeps stderr empty and lists every skipped item in the `skipped` array. Exit codes: `0` success, `1` invalid root or output failure, `2` invalid command line. A closed stdout (for example `cruft top | head`) ends quietly with success.

## Limitations

- Sizes are logical file sizes; sparse files, transparent compression and filesystem block overhead are not taken into account.
- Hard links are counted as separate files, so two links to the same inode may be reported as a duplicate group.
- "Hidden" means a name starting with a dot on every platform (Windows hidden attributes are not consulted).
- Duplicate detection is exact-content only; there is no similarity or perceptual matching.

## Project layout

```text
src/
  main.rs        thin binary: dispatch, output writing, exit codes
  cli.rs         clap derive definitions for top and dupes
  error.rs       fatal error type (thiserror)
  units.rs       byte formatting and size parsing
  scan.rs        resilient jwalk walker shared by both commands
  top.rs         directory size accumulation, top report and table
  dupes.rs       three-stage duplicate funnel, report and table
  path_serde.rs  lossy path serialization for JSON
tests/
  common/mod.rs  shared CLI test helpers
  top_cli.rs     end-to-end tests for top
  dupes_cli.rs   end-to-end tests for dupes
```

Built with `clap`, `jwalk`, `rayon`, `blake3`, `serde`/`serde_json` and `thiserror`.

## Development

```sh
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo test
```

CI runs the same checks on Linux, Windows and macOS.

## Roadmap

- [ ] Filters: glob include/exclude patterns, extension filters
- [ ] Progress bar for long scans
- [ ] Interactive mode for picking redundant copies to remove
- [ ] `--one-file-system` to stay on a single mount point

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
