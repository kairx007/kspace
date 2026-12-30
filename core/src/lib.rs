//! Scanning for kspace. This crate knows nothing about how results are shown.
//!
//! [`scan`] starts a [`Scan`], which fills a [`Tree`] while it runs. The
//! caller polls [`Scan::update`] and reads the tree. Whatever produces results
//! does so through a [`Reporter`], so sample data and the real disk look the
//! same to the caller.
//!
//! [`check_caches`] starts a [`Scan`] too, of the places where developer tools
//! keep their caches instead of one folder.
//!
//! A [`Detector`] recognises one kind of reclaimable item. What it finds is
//! reported like everything else, and read with [`Scan::reclaimable`].
//!
//! [`Scan::item`] picks an entry to delete. A [`Deleter`] first checks it and
//! then, as the user chose in a [`Request`], deletes it.

mod check;
mod classify;
mod cloud;
mod deletion;
mod detector;
mod detectors;
mod disk;
mod git;
mod item;
mod mac;
mod memo;
mod outside;
mod places;
mod programs;
mod protected;
mod reclaimable;
mod reporter;
pub mod sample;
mod scan;
mod tree;
#[cfg_attr(not(test), expect(dead_code, reason = "nothing is deleted yet"))]
mod unsaved;

pub use check::check_caches;
pub use deletion::{
    Allowed, CheckReporter, Checked, Checking, Deleter, Deletion, DeletionProgress,
    DeletionReporter, Failure, Gone, ItemResult, Method, Outcome, RealDeleter, Refusal, Request,
    Space, UnsavedWork, Warning,
};
pub use detector::{Candidate, Category, Detection, Detector, Evidence, Level};
pub use disk::{StartError, scan};
pub use item::{Contents, Identity, ScannedItem};
pub use reclaimable::{Protection, Reclaimable};
pub use reporter::{MacUsage, NewEntry, Reporter};
pub use scan::{Cause, MacSummary, Progress, Scan, ScanState, SkippedDisk};
pub use tree::{DiskKind, Entry, EntryId, EntryKind, Tree, Unreadable};
