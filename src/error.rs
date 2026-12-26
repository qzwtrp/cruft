//! Crate-wide error type.
//!
//! Only problems that abort a whole command end up here. Per-entry trouble
//! (permission denied, vanished files, symlinks) is never an error: it is
//! collected as [`crate::scan::SkippedEntry`] and reported with the results.

use std::io;
use std::path::PathBuf;

/// Errors that abort a command.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The scan root does not exist or cannot be inspected.
    #[error("cannot access `{}`: {source}", path.display())]
    Root {
        /// Path that was passed as the scan root.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: io::Error,
    },

    /// The scan root exists but is not a directory.
    #[error("`{}` is not a directory", path.display())]
    NotADirectory {
        /// Path that was passed as the scan root.
        path: PathBuf,
    },

    /// Writing the report to stdout failed.
    #[error("failed to write output: {0}")]
    Output(#[from] io::Error),

    /// Serializing a JSON report failed.
    #[error("failed to serialize JSON output: {0}")]
    Json(#[from] serde_json::Error),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_root_errors_with_path_and_cause() {
        let io_error = io::Error::new(io::ErrorKind::NotFound, "No such file or directory");
        let error = Error::Root {
            path: PathBuf::from("missing/dir"),
            source: io_error,
        };
        assert_eq!(
            error.to_string(),
            "cannot access `missing/dir`: No such file or directory"
        );

        let error = Error::NotADirectory {
            path: PathBuf::from("file.txt"),
        };
        assert_eq!(error.to_string(), "`file.txt` is not a directory");
    }
}
