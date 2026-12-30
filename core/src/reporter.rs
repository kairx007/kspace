use std::ffi::OsString;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

use crate::scan::Cause;
use crate::tree::{EntryId, EntryKind, Unreadable};

/// The producing end of a [`Scan`](crate::Scan), created by
/// [`Scan::channel`](crate::Scan::channel).
///
/// Clones report to the same scan, so several threads can share the work.
/// Reports never block, and are dropped once the scan is cancelled. Dropping
/// every clone without calling [`finish`](Self::finish) makes the scan
/// [`Failed`](crate::ScanState::Failed).
///
/// Every folder reported, and the root, must be ended exactly once with
/// [`folder_done`](Self::folder_done) or
/// [`folder_unreadable`](Self::folder_unreadable), even when its contents were
/// left alone, as for a cloud-only folder.
#[derive(Clone, Debug)]
pub struct Reporter {
    pub(crate) queue: Arc<Mutex<Queue>>,
    pub(crate) cancelled: Arc<AtomicBool>,
}

/// Held together so that reports arrive in the order their ids were given out.
#[derive(Debug)]
pub(crate) struct Queue {
    pub(crate) next_id: u32,
    pub(crate) sender: Sender<Report>,
}

#[derive(Debug)]
pub(crate) enum Report {
    Entries(EntryId, Vec<NewEntry>),
    Unreadable(EntryId, Unreadable),
    Done(EntryId),
    Finished(Option<MacUsage>),
}

/// An entry as first reported.
#[derive(Clone, Debug)]
pub struct NewEntry {
    pub name: OsString,
    pub kind: EntryKind,
    /// Disk space the entry itself occupies, in bytes, without its contents.
    /// Zero for a hard link whose file is counted at another of its links,
    /// which may be reported before or after this one.
    pub size: u64,
    pub cloud_only: bool,
}

/// What macOS says about the whole Mac, for scans of `/`.
#[derive(Clone, Debug)]
pub struct MacUsage {
    /// Space macOS reports as used, in bytes.
    pub used: u64,
    /// Likely causes of unaccounted space, apart from unreadable folders,
    /// which the scan adds itself.
    pub causes: Vec<Cause>,
}

impl Reporter {
    /// Reports entries directly inside `folder` and returns their ids in the
    /// same order. A folder's entries may be split over several calls: keep
    /// each to about a thousand so that the receiving side stays responsive.
    pub fn entries(&self, folder: EntryId, entries: Vec<NewEntry>) -> Vec<EntryId> {
        let mut queue = self.queue.lock().expect("no panics while reporting");
        let first = queue.next_id;
        let count = u32::try_from(entries.len()).expect("fewer than 2^32 entries");
        queue.next_id = first.checked_add(count).expect("fewer than 2^32 entries");
        // Sending only fails once the scan is cancelled.
        let _ = queue.sender.send(Report::Entries(folder, entries));
        (first..first + count).map(EntryId).collect()
    }

    /// Reports that everything directly inside `folder` has been reported. The
    /// folder counts as finished once the folders inside it are too.
    pub fn folder_done(&self, folder: EntryId) {
        self.send(Report::Done(folder));
    }

    /// Ends a folder that couldn't be read, or only in part.
    pub fn folder_unreadable(&self, folder: EntryId, reason: Unreadable) {
        self.send(Report::Unreadable(folder, reason));
    }

    /// Ends the scan, after every folder has been ended. Pass the usage when
    /// the whole Mac was scanned.
    pub fn finish(&self, usage: Option<MacUsage>) {
        self.send(Report::Finished(usage));
    }

    /// Whether to stop scanning, because nobody wants the results any more.
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    fn send(&self, report: Report) {
        let queue = self.queue.lock().expect("no panics while reporting");
        // Sending only fails once the scan is cancelled.
        let _ = queue.sender.send(report);
    }
}
