//! Serde helpers that serialize paths as lossy UTF-8 strings.
//!
//! `PathBuf`'s own `Serialize` implementation fails on non-UTF-8 paths, which
//! would abort `--json` output because of one oddly named file. These helpers
//! emit `to_string_lossy()` instead so a report always gets written.

use std::path::{Path, PathBuf};

use serde::Serializer;

/// Serializes a single path as a lossy string.
pub fn serialize<S>(path: &Path, serializer: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    serializer.serialize_str(&path.to_string_lossy())
}

/// Serializes a slice of paths as an array of lossy strings.
pub fn serialize_vec<S>(paths: &[PathBuf], serializer: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    serializer.collect_seq(paths.iter().map(|path| path.to_string_lossy()))
}

#[cfg(test)]
mod tests {
    use serde::Serialize;

    use super::*;

    #[derive(Serialize)]
    struct Sample {
        #[serde(serialize_with = "serialize")]
        path: PathBuf,
        #[serde(serialize_with = "serialize_vec")]
        paths: Vec<PathBuf>,
    }

    #[test]
    fn serializes_paths_as_json_strings() {
        let sample = Sample {
            path: PathBuf::from("dir/file.txt"),
            paths: vec![PathBuf::from("a"), PathBuf::from("b")],
        };
        let json = serde_json::to_string(&sample).unwrap();
        assert_eq!(json, r#"{"path":"dir/file.txt","paths":["a","b"]}"#);
    }

    #[cfg(unix)]
    #[test]
    fn serializes_non_utf8_paths_lossily_instead_of_failing() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let sample = Sample {
            path: PathBuf::from(OsStr::from_bytes(b"bad\xffname")),
            paths: vec![PathBuf::from(OsStr::from_bytes(b"\xff"))],
        };
        let json = serde_json::to_string(&sample).unwrap();
        assert_eq!(
            json,
            "{\"path\":\"bad\u{fffd}name\",\"paths\":[\"\u{fffd}\"]}"
        );
    }
}
