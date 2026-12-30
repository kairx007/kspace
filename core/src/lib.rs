//! Scanning for kspace. This crate knows nothing about how results are shown.
//!
//! [`scan`] starts a [`Scan`], which fills a [`Tree`] while it runs. The
//! caller polls [`Scan::update`] and reads the tree. Whatever produces results
//! does so through a [`Reporter`], so sample data and the real disk look the
//! same to the caller.
//!
//! A [`Detector`] recognises one kind of reclaimable item. What it finds is
//! reported like everything else, and read with [`Scan::reclaimable`].

mod classify;
mod cloud;
mod detector;
mod detectors;
mod disk;
mod git;
mod mac;
mod memo;
mod outside;
mod programs;
mod protected;
mod reclaimable;
mod reporter;
pub mod sample;
mod scan;
mod tree;

pub use detector::{Candidate, Category, Detection, Detector, Evidence, Level};
pub use disk::{StartError, scan};
pub use reclaimable::{Protection, Reclaimable};
pub use reporter::{MacUsage, NewEntry, Reporter};
pub use scan::{Cause, MacSummary, Progress, Scan, ScanState, SkippedDisk};
pub use tree::{DiskKind, Entry, EntryId, EntryKind, Tree, Unreadable};
