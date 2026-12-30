use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::reporter::{MacUsage, Queue, Report, Reporter};
use crate::tree::{DiskKind, EntryId, EntryKind, Tree, Unreadable};

/// The longest an update may hold up the caller, give or take one report.
const UPDATE_BUDGET: Duration = Duration::from_millis(8);

/// A scan and what it has found so far. Dropping it cancels it.
///
/// Results only appear when the caller asks for them with
/// [`update`](Self::update), so the tree never changes in the middle of
/// drawing it.
#[derive(Debug)]
pub struct Scan {
    tree: Tree,
    state: ScanState,
    usage: Option<MacUsage>,
    skipped_disks: Vec<EntryId>,
    unreadable: Vec<(Unreadable, u64)>,
    receiver: Option<Receiver<Report>>,
    cancelled: Arc<AtomicBool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScanState {
    Running,
    Finished,
    Cancelled,
    /// The scan stopped unexpectedly, so what it found is incomplete.
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    /// Entries found inside the scanned folder.
    pub items: u64,
    /// Disk space found, in bytes.
    pub space: u64,
}

/// How the space found compares with what macOS reports for the whole Mac.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MacSummary {
    /// Space macOS reports as used, in bytes.
    pub used: u64,
    /// Space the scan found, in bytes. This can exceed `used`, because copied
    /// files can share space.
    pub found: u64,
    /// Likely causes of the unaccounted space.
    pub causes: Vec<Cause>,
    pub skipped_disks: Vec<SkippedDisk>,
}

impl MacSummary {
    /// Used space the scan didn't find, in bytes. Zero when it found more than
    /// macOS reports.
    pub fn unaccounted(&self) -> u64 {
        self.used.saturating_sub(self.found)
    }
}

/// A likely cause of unaccounted space.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cause {
    UnreadableFolders {
        reason: Unreadable,
        count: u64,
    },
    /// Local snapshots, whose size macOS doesn't tell.
    Snapshots {
        count: u64,
    },
    /// A volume macOS keeps for itself, such as the one for virtual memory.
    SystemVolume {
        name: String,
        size: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkippedDisk {
    /// Where the disk is attached. The last part is normally the disk's name.
    pub path: PathBuf,
    pub kind: DiskKind,
}

impl Scan {
    /// Creates a running scan of the folder at `path`, and the reporter that
    /// feeds it. `size` is the space the folder itself occupies.
    pub fn channel(path: &Path, size: u64) -> (Self, Reporter) {
        let (sender, receiver) = channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let scan = Self {
            tree: Tree::new(path, size),
            state: ScanState::Running,
            usage: None,
            skipped_disks: Vec::new(),
            unreadable: Vec::new(),
            receiver: Some(receiver),
            cancelled: Arc::clone(&cancelled),
        };
        let reporter = Reporter {
            queue: Arc::new(Mutex::new(Queue { next_id: 1, sender })),
            cancelled,
        };
        (scan, reporter)
    }

    /// Takes in results that have arrived, without waiting for more, and tells
    /// whether anything changed. Returns within milliseconds even when many
    /// are waiting, so call it again soon after it returns `true`.
    pub fn update(&mut self) -> bool {
        let deadline = Instant::now() + UPDATE_BUDGET;
        let mut changed = false;
        while let Some(receiver) = &self.receiver {
            match receiver.try_recv() {
                Ok(report) => self.apply(report),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => self.stop(ScanState::Failed),
            }
            changed = true;
            if Instant::now() >= deadline {
                break;
            }
        }
        changed
    }

    /// Blocks until the scan is no longer running.
    pub fn wait(&mut self) {
        while let Some(receiver) = &self.receiver {
            match receiver.recv() {
                Ok(report) => self.apply(report),
                Err(_) => self.stop(ScanState::Failed),
            }
        }
    }

    /// Stops a running scan at once, keeping what has been taken in so far.
    pub fn cancel(&mut self) {
        if self.state == ScanState::Running {
            self.cancelled.store(true, Ordering::Relaxed);
            self.stop(ScanState::Cancelled);
        }
    }

    /// Whether the scan as a whole is still going. For a single folder, see
    /// [`Entry::finished`](crate::Entry::finished).
    pub fn state(&self) -> ScanState {
        self.state
    }

    pub fn tree(&self) -> &Tree {
        &self.tree
    }

    pub fn progress(&self) -> Progress {
        Progress {
            items: self.tree.len() as u64 - 1,
            space: self.tree.root().size,
        }
    }

    /// The whole-Mac summary, once a scan of `/` has finished. `None` for a
    /// scan of anything else.
    pub fn summary(&self) -> Option<MacSummary> {
        let usage = self.usage.as_ref()?;
        let unreadable = self
            .unreadable
            .iter()
            .map(|&(reason, count)| Cause::UnreadableFolders { reason, count });
        Some(MacSummary {
            used: usage.used,
            found: self.tree.root().size,
            causes: unreadable.chain(usage.causes.iter().cloned()).collect(),
            skipped_disks: self.skipped_disks().collect(),
        })
    }

    fn skipped_disks(&self) -> impl Iterator<Item = SkippedDisk> {
        self.skipped_disks
            .iter()
            .filter_map(|&id| match self.tree.entry(id).kind {
                EntryKind::SkippedDisk(kind) => Some(SkippedDisk {
                    path: self.tree.path(id),
                    kind,
                }),
                _ => None,
            })
    }

    fn apply(&mut self, report: Report) {
        match report {
            Report::Entries(folder, entries) => {
                let first = self.tree.len() as u32;
                self.tree.add(folder, &entries);
                let skipped = (first..).zip(&entries).filter_map(|(id, entry)| {
                    matches!(entry.kind, EntryKind::SkippedDisk(_)).then_some(EntryId(id))
                });
                self.skipped_disks.extend(skipped);
            }
            Report::Unreadable(folder, reason) => {
                self.tree.mark_unreadable(folder, reason);
                self.tree.end(folder);
                match self.unreadable.iter_mut().find(|(r, _)| *r == reason) {
                    Some((_, count)) => *count += 1,
                    None => self.unreadable.push((reason, 1)),
                }
            }
            Report::Done(folder) => self.tree.end(folder),
            Report::Finished(usage) => {
                debug_assert!(self.tree.root().finished, "finished with folders left");
                self.usage = usage;
                self.stop(ScanState::Finished);
            }
        }
    }

    fn stop(&mut self, state: ScanState) {
        self.state = state;
        self.receiver = None;
    }
}

impl Drop for Scan {
    fn drop(&mut self) {
        self.cancel();
    }
}
