//! Command-line interface definitions.
//!
//! The CLI is intentionally small: two subcommands, `top` and `dupes`, each
//! taking an optional path and a handful of flags.

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};

use crate::units::parse_size;

/// Find disk space hogs and exact duplicate files.
#[derive(Debug, Parser)]
#[command(name = "cruft", version, about, long_about = None)]
pub struct Cli {
    /// Subcommand to run
    #[command(subcommand)]
    pub command: Command,
}

/// Available subcommands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Show the heaviest directories and files under a path
    Top(TopArgs),
    /// Find duplicate files by content and report reclaimable space
    Dupes(DupesArgs),
}

/// Arguments of `cruft top`.
#[derive(Debug, Clone, Args)]
pub struct TopArgs {
    /// Directory to scan
    #[arg(default_value = ".")]
    pub path: PathBuf,

    /// Maximum depth to display, relative to the scan root (0 shows only the root)
    #[arg(short, long, value_name = "N")]
    pub depth: Option<usize>,

    /// Maximum number of rows to show (0 shows all)
    #[arg(short = 'n', long, value_name = "N", default_value_t = 20)]
    pub limit: usize,

    /// Include hidden files and directories (names starting with a dot)
    #[arg(long)]
    pub hidden: bool,

    /// Print the report as JSON instead of a table
    #[arg(long)]
    pub json: bool,
}

/// Arguments of `cruft dupes`.
#[derive(Debug, Clone, Args)]
pub struct DupesArgs {
    /// Directory to scan
    #[arg(default_value = ".")]
    pub path: PathBuf,

    /// Maximum depth of files to consider, relative to the scan root (files directly under the root are depth 1)
    #[arg(short, long, value_name = "N")]
    pub depth: Option<usize>,

    /// Maximum number of duplicate groups to show (0 shows all)
    #[arg(short = 'n', long, value_name = "N", default_value_t = 20)]
    pub limit: usize,

    /// Minimum file size to consider, e.g. 4096, 64KiB or 10MiB
    #[arg(
        short,
        long,
        value_name = "SIZE",
        default_value = "1",
        value_parser = parse_size,
    )]
    pub min_size: u64,

    /// Include hidden files and directories (names starting with a dot)
    #[arg(long)]
    pub hidden: bool,

    /// Print the report as JSON instead of a table
    #[arg(long)]
    pub json: bool,
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;

    #[test]
    fn top_defaults_to_current_directory_with_twenty_rows() {
        let cli = Cli::try_parse_from(["cruft", "top"]).unwrap();
        let Command::Top(args) = cli.command else {
            panic!("expected top command");
        };
        assert_eq!(args.path, PathBuf::from("."));
        assert_eq!(args.depth, None);
        assert_eq!(args.limit, 20);
        assert!(!args.hidden);
        assert!(!args.json);
    }

    #[test]
    fn top_parses_all_flags() {
        let cli = Cli::try_parse_from([
            "cruft", "top", "/data", "--depth", "3", "--limit", "0", "--hidden", "--json",
        ])
        .unwrap();
        let Command::Top(args) = cli.command else {
            panic!("expected top command");
        };
        assert_eq!(args.path, PathBuf::from("/data"));
        assert_eq!(args.depth, Some(3));
        assert_eq!(args.limit, 0);
        assert!(args.hidden);
        assert!(args.json);
    }

    #[test]
    fn top_accepts_short_flags() {
        let cli = Cli::try_parse_from(["cruft", "top", "-d", "1", "-n", "5"]).unwrap();
        let Command::Top(args) = cli.command else {
            panic!("expected top command");
        };
        assert_eq!(args.depth, Some(1));
        assert_eq!(args.limit, 5);
    }

    #[test]
    fn dupes_defaults_to_one_byte_minimum_and_twenty_groups() {
        let cli = Cli::try_parse_from(["cruft", "dupes"]).unwrap();
        let Command::Dupes(args) = cli.command else {
            panic!("expected dupes command");
        };
        assert_eq!(args.path, PathBuf::from("."));
        assert_eq!(args.depth, None);
        assert_eq!(args.limit, 20);
        assert_eq!(args.min_size, 1);
        assert!(!args.hidden);
        assert!(!args.json);
    }

    #[test]
    fn dupes_parses_depth_and_limit_flags() {
        let cli = Cli::try_parse_from([
            "cruft", "dupes", "photos", "--depth", "2", "--limit", "0", "--hidden", "--json",
        ])
        .unwrap();
        let Command::Dupes(args) = cli.command else {
            panic!("expected dupes command");
        };
        assert_eq!(args.path, PathBuf::from("photos"));
        assert_eq!(args.depth, Some(2));
        assert_eq!(args.limit, 0);
        assert!(args.hidden);
        assert!(args.json);

        let cli = Cli::try_parse_from([
            "cruft", "dupes", "-d", "1", "-n", "5", "-m", "64KiB", "photos",
        ])
        .unwrap();
        let Command::Dupes(args) = cli.command else {
            panic!("expected dupes command");
        };
        assert_eq!(args.depth, Some(1));
        assert_eq!(args.limit, 5);
        assert_eq!(args.min_size, 64 * 1024);
        assert_eq!(args.path, PathBuf::from("photos"));
    }

    #[test]
    fn dupes_parses_human_readable_min_size() {
        let cli =
            Cli::try_parse_from(["cruft", "dupes", "photos", "--min-size", "64KiB", "--json"])
                .unwrap();
        let Command::Dupes(args) = cli.command else {
            panic!("expected dupes command");
        };
        assert_eq!(args.path, PathBuf::from("photos"));
        assert_eq!(args.min_size, 64 * 1024);
        assert!(args.json);
    }

    #[test]
    fn dupes_rejects_invalid_min_size() {
        let error = Cli::try_parse_from(["cruft", "dupes", "-m", "12XB"]).unwrap_err();
        let message = error.to_string();
        assert!(message.contains("invalid size `12XB`"), "{message}");
    }

    #[test]
    fn requires_a_subcommand() {
        assert!(Cli::try_parse_from(["cruft"]).is_err());
    }
}
