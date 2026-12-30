//! Scanning for kspace. This crate knows nothing about how results are shown.
//!
//! [`scan`] starts a [`Scan`], which fills a [`Tree`] while it runs. The
//! caller polls [`Scan::update`] and reads the tree. Whatever produces results
//! does so through a [`Reporter`], so sample data and the real disk look the
//! same to the caller.

mod cloud;
mod disk;
mod mac;
mod programs;
mod reporter;
pub mod sample;
mod scan;
mod tree;

pub use disk::{StartError, scan};
pub use reporter::{MacUsage, NewEntry, Reporter};
pub use scan::{Cause, MacSummary, Progress, Scan, ScanState, SkippedDisk};
pub use tree::{DiskKind, Entry, EntryId, EntryKind, Tree, Unreadable};
