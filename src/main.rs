//! `cruft` binary: parse arguments, run the chosen command and print its report.

use std::io::{self, Write};
use std::process::ExitCode;

use clap::Parser;

use cruft::cli::{Cli, Command, DupesArgs, TopArgs};
use cruft::dupes::{self, DupesOptions};
use cruft::error::Error;
use cruft::scan::SkippedEntry;
use cruft::top::{self, TopOptions};
use cruft::units::count_label;

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli.command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Runs the selected subcommand.
fn run(command: Command) -> Result<(), Error> {
    match command {
        Command::Top(args) => run_top(args),
        Command::Dupes(args) => run_dupes(args),
    }
}

/// Runs `cruft top`.
fn run_top(args: TopArgs) -> Result<(), Error> {
    let options = TopOptions {
        include_hidden: args.hidden,
        max_depth: args.depth,
        limit: args.limit,
    };
    let report = top::build_report(&args.path, &options)?;
    if args.json {
        write_output(&to_json(&report)?)
    } else {
        write_output(&top::render_table(&report))?;
        note_skipped(&report.skipped);
        Ok(())
    }
}

/// Runs `cruft dupes`.
fn run_dupes(args: DupesArgs) -> Result<(), Error> {
    let options = DupesOptions {
        include_hidden: args.hidden,
        max_depth: args.depth,
        limit: args.limit,
        min_size: args.min_size,
    };
    let report = dupes::build_report(&args.path, &options)?;
    if args.json {
        write_output(&to_json(&report)?)
    } else {
        write_output(&dupes::render_table(&report))?;
        note_skipped(&report.skipped);
        Ok(())
    }
}

/// Serializes a report as pretty JSON with a trailing newline.
fn to_json<T: serde::Serialize>(report: &T) -> Result<String, Error> {
    let mut json = serde_json::to_string_pretty(report)?;
    json.push('\n');
    Ok(json)
}

/// Writes text to stdout, treating a closed pipe (e.g. `cruft top | head`) as success.
fn write_output(text: &str) -> Result<(), Error> {
    let stdout = io::stdout();
    let mut handle = stdout.lock();
    match handle
        .write_all(text.as_bytes())
        .and_then(|()| handle.flush())
    {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        Err(error) => Err(Error::Output(error)),
    }
}

/// Reminds the user on stderr that some entries were left out (JSON mode lists them in full).
fn note_skipped(skipped: &[SkippedEntry]) {
    if skipped.is_empty() {
        return;
    }
    eprintln!(
        "note: skipped {} (run with --json to list them)",
        count_label(skipped.len(), "entry", "entries")
    );
}
