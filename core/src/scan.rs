use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use crate::detector::Level;
use crate::item::{Identity, ScannedItem};
use crate::reclaimable::{Levels, Reclaimable};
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
    levels: Levels,
    state: ScanState,
    usage: Option<MacUsage>,
    skipped_disks: Vec<(EntryId, DiskKind)>,
    /// How many folders were unreadable for each reason.
    unreadable: Vec<(Unreadable, u64)>,
    receiver: Option<Receiver<Report>>,
    cancelled: Arc<AtomicBool>,
    started: SystemTime,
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
    /// Disks left out, apart from volumes that are among the causes.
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
        /// Where it is attached, if it is.
        path: Option<PathBuf>,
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
        Self::cancelled_by(path, size, Arc::default())
    }

    /// Like [`channel`](Self::channel), but `cancelled` stops it too.
    pub(crate) fn cancelled_by(
        path: &Path,
        size: u64,
        cancelled: Arc<AtomicBool>,
    ) -> (Self, Reporter) {
        let (sender, receiver) = channel();
        let scan = Self {
            tree: Tree::new(path, size),
            levels: Levels::default(),
            state: ScanState::Running,
            usage: None,
            skipped_disks: Vec::new(),
            unreadable: Vec::new(),
            receiver: Some(receiver),
            cancelled: Arc::clone(&cancelled),
            started: SystemTime::now(),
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

    /// The reclaimable items found so far, in the order their entries were
    /// found. None is inside another, so their sizes can be added up.
    pub fn reclaimable(&self) -> impl Iterator<Item = Reclaimable<'_>> {
        self.levels.items(&self.tree)
    }

    /// The level of any entry, reclaimable or not. What is inside a safe item
    /// is careful, as only the item as a whole is known to be safe. `id` must
    /// come from this scan.
    pub fn level(&self, id: EntryId) -> Level {
        self.levels.level(&self.tree, id)
    }

    /// An entry as an item to check or delete. Walks everything inside it, which
    /// takes a moment for millions of entries, so call this when the user asks
    /// and not to draw. `id` must come from this scan.
    pub fn item(&self, id: EntryId) -> ScannedItem {
        ScannedItem::new(self, id)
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
        let mut causes = self.unreadable_folders();
        causes.extend(usage.causes.iter().cloned());
        // The kind matters too, because another disk attached at the same path
        // would hide the volume.
        let is_cause = |disk: &SkippedDisk| {
            disk.kind == DiskKind::SystemVolume
                && causes.iter().any(|cause| {
                    matches!(cause, Cause::SystemVolume { path: Some(path), .. } if *path == disk.path)
                })
        };
        let mut skipped_disks = self.skipped_disks();
        skipped_disks.retain(|disk| !is_cause(disk));
        Some(MacSummary {
            used: usage.used,
            found: self.tree.root().size,
            causes,
            skipped_disks,
        })
    }

    /// The unreadable folders found so far, one [`Cause::UnreadableFolders`]
    /// for each reason, in any scan at any time.
    pub fn unreadable_folders(&self) -> Vec<Cause> {
        self.unreadable
            .iter()
            .map(|&(reason, count)| Cause::UnreadableFolders { reason, count })
            .collect()
    }

    /// Other disks found and left out so far, in any scan at any time.
    pub fn skipped_disks(&self) -> Vec<SkippedDisk> {
        self.skipped_disks
            .iter()
            .map(|&(id, kind)| SkippedDisk {
                path: self.tree.path(id),
                kind,
            })
            .collect()
    }

    /// When the scan began to look at the disk.
    pub(crate) fn started(&self) -> SystemTime {
        self.started
    }

    /// The first entry found that kspace must never delete, the scanned folder
    /// included.
    pub(crate) fn any_protected(&self) -> Option<EntryId> {
        self.levels.any_protected()
    }

    /// Says which folder the scanned one is. Without this it can't be deleted.
    pub(crate) fn identify_root(&mut self, identity: Identity) {
        self.tree.identify_root(identity);
    }

    fn apply(&mut self, report: Report) {
        match report {
            Report::Entries(folder, entries) => {
                let ids = self.tree.add(folder, &entries);
                for (id, entry) in ids.zip(&entries) {
                    if let EntryKind::SkippedDisk(kind) = entry.kind {
                        self.skipped_disks.push((id, kind));
                    }
                }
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
            Report::Protected(id, protection) => self.levels.protect(&self.tree, id, protection),
            Report::Detected(id, detection) => self.levels.detect(&self.tree, id, detection),
            Report::Modified(id, time) => self.levels.modify(id, time),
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
