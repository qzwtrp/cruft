\# cruft



A fast, minimalist CLI utility written in Rust to find disk space hogs and exact duplicate files by content.



\## Overview

Clear out disk clutter without digging through folders manually:

\- \*\*`top`\*\* — identifies the heaviest directories and files (forgotten build artifacts like `target/`, caches, backups, dumps).

\- \*\*`dupes`\*\* — detects true duplicate files by content rather than filename and calculates reclaimable disk space.



\## Architecture

<!-- TODO: Add architecture details -->



\## Features (Planned)

\- Multi-threaded filesystem traversal with safe handling of permission errors and symlinks.

\- Three-stage duplicate detection pipeline (`size` → `partial prefix hash` → `full BLAKE3`) to minimize unnecessary I/O.

\- Human-readable terminal tables and `--json` output for scripting.



