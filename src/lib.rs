//! `cruft` finds disk space hogs and exact duplicate files.
//!
//! The crate is split into a small library of testable building blocks and a
//! thin binary that parses CLI arguments and prints results.

pub mod cli;
pub mod dupes;
pub mod error;
pub mod path_serde;
pub mod scan;
pub mod top;
pub mod units;
