//! The two ends of a check and of a deletion, as a scan has them too: one that
//! is polled, and a reporter for whatever does the work.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};

use super::{Checked, Failure, Gone, ItemResult, Outcome, Refusal, Request, Space};

const CRASHED: &str = "kspace stopped working on this unexpectedly";

enum Received<R> {
    Report(R),
    /// There will be no more, as the reporter is gone.
    Disconnected,
}

/// Takes one report if there is any.
fn poll<R>(receiver: &Receiver<R>) -> Option<Received<R>> {
    match receiver.try_recv() {
        Ok(report) => Some(Received::Report(report)),
        Err(TryRecvError::Empty) => None,
        Err(TryRecvError::Disconnected) => Some(Received::Disconnected),
    }
}

/// A check of some items and what it has found so far. Dropping it cancels it.
#[derive(Debug)]
pub struct Checking {
    results: Vec<Option<Checked>>,
    /// `None` once finished.
    receiver: Option<Receiver<(usize, Checked)>>,
    cancelled: Arc<AtomicBool>,
}

impl Checking {
    /// Creates a check of `count` items, and the reporter that feeds it.
    pub fn channel(count: usize) -> (Self, CheckReporter) {
        let (sender, receiver) = channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let checking = Self {
            results: vec![None; count],
            receiver: (count > 0).then_some(receiver),
            cancelled: Arc::clone(&cancelled),
        };
        (checking, CheckReporter { sender, cancelled })
    }

    /// Takes in results that have arrived, without waiting for more, and tells
    /// whether anything changed.
    pub fn update(&mut self) -> bool {
        let mut changed = false;
        while let Some(received) = self.receiver.as_ref().and_then(poll) {
            self.apply(received);
            changed = true;
        }
        changed
    }

    /// Blocks until every item has been checked.
    pub fn wait(&mut self) {
        while let Some(receiver) = &self.receiver {
            let received = match receiver.recv() {
                Ok(report) => Received::Report(report),
                Err(_) => Received::Disconnected,
            };
            self.apply(received);
        }
    }

    /// What is known about each item. `None` while it is still being checked,
    /// which must not be taken to mean that there is nothing to warn about.
    ///
    /// A refusal applies to either [`Method`](super::Method), and the deletion
    /// may still refuse what this allows.
    pub fn results(&self) -> &[Option<Checked>] {
        &self.results
    }

    pub fn is_finished(&self) -> bool {
        self.receiver.is_none()
    }

    fn apply(&mut self, received: Received<(usize, Checked)>) {
        if let Received::Report((index, result)) = received {
            self.results[index] = Some(result);
        } else {
            for result in &mut self.results {
                result.get_or_insert_with(|| {
                    Err(Refusal::Uncertain {
                        reason: CRASHED.into(),
                    })
                });
            }
        }
        if self.results.iter().all(Option::is_some) {
            self.receiver = None;
        }
    }
}

impl Drop for Checking {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

/// The producing end of a [`Checking`]. Items that nothing was reported about
/// when this is dropped are refused.
#[derive(Debug)]
pub struct CheckReporter {
    sender: Sender<(usize, Checked)>,
    cancelled: Arc<AtomicBool>,
}

impl CheckReporter {
    /// Reports about the item at this position, all at once.
    pub fn checked(&self, index: usize, result: Checked) {
        // Sending only fails once nobody wants the results any more.
        let _ = self.sender.send((index, result));
    }

    /// What becomes true once nobody wants the results any more.
    pub(super) fn cancelled(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.cancelled)
    }

    /// Whether to stop, because nobody wants the results any more.
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }
}

/// A deletion and what has come of it so far. Dropping it [stops](Self::stop)
/// it.
#[derive(Debug)]
pub struct Deletion {
    requests: Vec<Request>,
    outcomes: Vec<Option<Outcome>>,
    /// How much of each item was removed, in bytes. `None` if nothing was said
    /// about that.
    removed: Vec<Option<u64>>,
    /// The item being deleted.
    current: Option<usize>,
    freed: Option<u64>,
    history_problem: Option<String>,
    /// `None` once finished.
    receiver: Option<Receiver<Report>>,
    stopped: Arc<AtomicBool>,
}

#[derive(Debug)]
enum Report {
    Started(usize),
    Removed(u64),
    Ended(usize, Outcome),
    HistoryProblem(String),
    Finished(Option<u64>),
}

#[derive(Clone, Copy, Debug)]
pub struct DeletionProgress<'a> {
    /// Items that have ended, whatever came of them.
    pub done: usize,
    /// How much of the total size has been dealt with, in bytes.
    pub space: u64,
    /// The item being deleted.
    pub current: Option<&'a Request>,
}

impl Deletion {
    /// Creates a running deletion, and the reporter that feeds it.
    pub fn channel(requests: &[Request]) -> (Self, DeletionReporter) {
        let (sender, receiver) = channel();
        let stopped = Arc::new(AtomicBool::new(false));
        let deletion = Self {
            requests: requests.to_vec(),
            outcomes: vec![None; requests.len()],
            removed: vec![None; requests.len()],
            current: None,
            freed: None,
            history_problem: None,
            receiver: Some(receiver),
            stopped: Arc::clone(&stopped),
        };
        (deletion, DeletionReporter { sender, stopped })
    }

    /// Takes in what has arrived, without waiting for more, and tells whether
    /// anything changed.
    pub fn update(&mut self) -> bool {
        let mut changed = false;
        while let Some(received) = self.receiver.as_ref().and_then(poll) {
            self.apply(received);
            changed = true;
        }
        changed
    }

    /// Blocks until the deletion has finished.
    pub fn wait(&mut self) {
        while let Some(receiver) = &self.receiver {
            let received = match receiver.recv() {
                Ok(report) => Received::Report(report),
                Err(_) => Received::Disconnected,
            };
            self.apply(received);
        }
    }

    /// Asks to start on no further items. The current one is still completed,
    /// so go on polling until this has finished. If the program ends before
    /// then, a folder may be left half deleted.
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Relaxed);
    }

    /// Whether every item has its outcome and there is nothing more to come.
    pub fn is_finished(&self) -> bool {
        self.receiver.is_none()
    }

    pub fn progress(&self) -> DeletionProgress<'_> {
        let ended = self.results().filter(|result| result.outcome.is_some());
        let (done, mut space) = ended.fold((0, 0), |(done, space), result| {
            (done + 1, space + result.request.item().size())
        });
        let current = self.current.map(|index| {
            let request = &self.requests[index];
            // It may have grown since the scan.
            let removed = self.removed[index].unwrap_or_default();
            space += removed.min(request.item().size());
            request
        });
        DeletionProgress {
            done,
            space,
            current,
        }
    }

    /// Every item in the order requested, with what came of it so far.
    pub fn results(&self) -> impl Iterator<Item = ItemResult<'_>> {
        let outcomes = self.outcomes.iter().map(Option::as_ref);
        let results = self.requests.iter().zip(outcomes);
        results.map(|(request, outcome)| ItemResult { request, outcome })
    }

    pub fn space(&self) -> Space {
        let mut space = Space {
            in_trash: 0,
            deleted: 0,
            freed: self.freed,
        };
        for (result, removed) in self.results().zip(&self.removed) {
            let size = result.request.item().size();
            match result.outcome {
                Some(Outcome::Trashed) => space.in_trash += size,
                // Other hard links can still hold much of the size.
                Some(outcome) => space.deleted += outcome.deleted(removed.unwrap_or(size)),
                None => {}
            }
        }
        space
    }

    /// Why some of this may be missing from the history, for the user. The
    /// results are right all the same.
    pub fn history_problem(&self) -> Option<&str> {
        self.history_problem.as_deref()
    }

    fn apply(&mut self, received: Received<Report>) {
        match received {
            Received::Report(Report::Started(index)) => {
                self.fail_current();
                self.current = Some(index);
            }
            Received::Report(Report::Removed(size)) => {
                if let Some(index) = self.current {
                    *self.removed[index].get_or_insert(0) += size;
                }
            }
            Received::Report(Report::Ended(index, outcome)) => {
                self.outcomes[index] = Some(outcome);
                self.current.take_if(|current| *current == index);
            }
            Received::Report(Report::HistoryProblem(problem)) => {
                self.history_problem.get_or_insert(problem);
            }
            Received::Report(Report::Finished(freed)) => {
                self.freed = freed;
                self.end();
            }
            Received::Disconnected => {
                self.history_problem.get_or_insert(CRASHED.into());
                self.end();
            }
        }
    }

    /// Some of an item that was started may be gone, so if nothing was said
    /// about how it ended, it has failed.
    fn fail_current(&mut self) {
        if let Some(index) = self.current.take() {
            self.outcomes[index] = Some(Outcome::Failed(Failure {
                reason: CRASHED.into(),
                gone: Gone::Unknown,
            }));
        }
    }

    /// Gives every item an outcome, even if none was reported.
    fn end(&mut self) {
        self.fail_current();
        for outcome in &mut self.outcomes {
            outcome.get_or_insert(Outcome::Refused(Refusal::Stopped));
        }
        self.receiver = None;
    }
}

impl Drop for Deletion {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The producing end of a [`Deletion`].
///
/// If this is dropped without calling [`finish`](Self::finish), the item that
/// was started counts as failed, with an unknown part of it gone. So report
/// each item as started before touching it.
#[derive(Debug)]
pub struct DeletionReporter {
    sender: Sender<Report>,
    stopped: Arc<AtomicBool>,
}

impl DeletionReporter {
    /// Reports that the item at this position is next.
    pub fn started(&self, index: usize) {
        self.send(Report::Started(index));
    }

    /// Reports that more of the current item is gone, in bytes. Add up many
    /// small files into one report. Once anything was reported, the sum counts
    /// as what a deleted item took, instead of its size.
    pub fn removed(&self, size: u64) {
        self.send(Report::Removed(size));
    }

    /// Reports what came of the item at this position, started or not.
    pub fn ended(&self, index: usize, outcome: Outcome) {
        self.send(Report::Ended(index, outcome));
    }

    /// Reports that something couldn't be written to the history. The first
    /// problem is the one shown.
    pub fn history_problem(&self, problem: impl Into<String>) {
        self.send(Report::HistoryProblem(problem.into()));
    }

    /// Ends the deletion, with the measured increase in free disk space if it
    /// is known. Items without an outcome count as stopped.
    pub fn finish(self, freed: Option<u64>) {
        self.send(Report::Finished(freed));
    }

    /// Whether to start on no further items.
    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Relaxed)
    }

    fn send(&self, report: Report) {
        // Sending only fails once nobody wants the results any more.
        let _ = self.sender.send(report);
    }
}
