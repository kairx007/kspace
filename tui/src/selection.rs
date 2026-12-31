//! The items the user selected to delete together. There is one selection for
//! all views, and only the user adds to it.

use std::collections::BTreeSet;
use std::{iter, mem};

use kspace_core::{Entry, EntryId, Gone, ItemResult, Level, Outcome, Refusal, Scan, ScanState};

use crate::panel::LeftOut;
use crate::status;
use crate::text::{self, count, size};

/// Marks a selected item. Such an item is completely scanned, so this takes the
/// place of the marks for a size that is too low.
const MARK: char = '*';

/// `core` keeps recognised items out of each other, and only those are ever
/// Safe. So nothing in here is inside something else, or counted twice.
#[derive(Default)]
pub(crate) struct Selection {
    items: BTreeSet<EntryId>,
    /// Were selected until the scan found out more. Kept until the user has
    /// seen which they are.
    dropped: BTreeSet<EntryId>,
    /// Were deleted, or are no longer as the scan knows them.
    outdated: BTreeSet<EntryId>,
    /// Why the last key selected nothing.
    hint: Option<String>,
}

/// Why an entry can't be part of a selection, if there is a reason.
pub(crate) fn obstacle(scan: &Scan, id: EntryId) -> Option<String> {
    let entry = scan.tree().entry(id);
    let level = scan.level(id);
    if level != Level::Safe {
        let level = status::level(level);
        Some(format!("it is {level}. Only Safe items can be selected"))
    } else if !entry.finished && scan.state() == ScanState::Running {
        Some("it is still being scanned".into())
    } else if !entry.finished {
        Some("it wasn't fully scanned".into())
    } else if status::is_incomplete(&entry) {
        Some("part of it couldn't be read".into())
    } else {
        None
    }
}

impl Selection {
    /// Selects the entry at the cursor, or clears it.
    pub(crate) fn toggle(&mut self, scan: &Scan, id: EntryId) {
        if self.items.remove(&id) {
            return;
        }
        let obstacle = if is_in(scan, id, &self.outdated) {
            Some("it was deleted or has changed since the scan".into())
        } else {
            obstacle(scan, id)
        };
        match obstacle {
            Some(obstacle) => self.explain(format!("Not selected: {obstacle}")),
            None => {
                self.items.insert(id);
                // Whatever is inside goes with it now.
                self.dropped.retain(|&id| !is_in(scan, id, &self.items));
            }
        }
    }

    /// Says why nothing was selected, until the next key.
    pub(crate) fn explain(&mut self, hint: impl Into<String>) {
        self.hint = Some(hint.into());
    }

    pub(crate) fn key_pressed(&mut self) {
        self.hint = None;
    }

    /// Clears what can't be selected any more. Call this after every update that
    /// changed the scan.
    pub(crate) fn refresh(&mut self, scan: &Scan) {
        let (kept, dropped): (BTreeSet<_>, BTreeSet<_>) = mem::take(&mut self.items)
            .into_iter()
            .partition(|&id| obstacle(scan, id).is_none());
        self.items = kept;
        self.dropped.extend(dropped);
    }

    /// Takes in what came of a deletion. What was refused or failed without a
    /// trace stays selected, to try again.
    pub(crate) fn settle<'a>(
        &mut self,
        scan: &Scan,
        results: impl Iterator<Item = ItemResult<'a>>,
    ) {
        let outdated = results.filter(|result| match result.outcome {
            Some(Outcome::Trashed | Outcome::Deleted) => true,
            Some(Outcome::Failed(failure)) => failure.gone != Gone::Nothing,
            Some(Outcome::Refused(refusal)) => is_outdated(refusal),
            None => false,
        });
        let ids = outdated.map(|result| result.request.item().id());
        self.outdate(scan, ids);
    }

    /// Takes in what the user was shown to be left out of a deletion.
    pub(crate) fn acknowledge(&mut self, scan: &Scan, left_out: &[LeftOut]) {
        for left_out in left_out {
            self.dropped.remove(&left_out.item.id());
        }
        let outdated = left_out.iter().filter(|left_out| left_out.outdated);
        self.outdate(scan, outdated.map(|left_out| left_out.item.id()));
    }

    fn outdate(&mut self, scan: &Scan, ids: impl Iterator<Item = EntryId>) {
        self.outdated.extend(ids);
        for ids in [&mut self.items, &mut self.dropped] {
            ids.retain(|&id| !is_in(scan, id, &self.outdated));
        }
    }

    /// Whether there is nothing for `d` to be about. The user may not know yet
    /// that everything was dropped, so that counts too.
    pub(crate) fn is_empty(&self) -> bool {
        self.items.is_empty() && self.dropped.is_empty()
    }

    pub(crate) fn items(&self) -> impl Iterator<Item = EntryId> {
        self.items.iter().copied()
    }

    /// What was dropped and the user hasn't seen yet.
    pub(crate) fn dropped(&self) -> impl Iterator<Item = EntryId> {
        self.dropped.iter().copied()
    }

    /// The mark of an entry's row.
    pub(crate) fn mark(&self, entry: &Entry, state: ScanState) -> char {
        if self.items.contains(&entry.id) {
            MARK
        } else {
            status::mark(entry, state)
        }
    }

    /// How much is selected, if anything, as fully as fits.
    pub(crate) fn line(&self, scan: &Scan, width: u16) -> Option<String> {
        if self.items.is_empty() {
            return None;
        }
        let sizes = self.items.iter().map(|&id| scan.tree().entry(id).size);
        let size = size(sizes.sum());
        let number = self.items.len();
        let selected = format!("{number} selected, {size}");
        let lines = [
            format!("{selected}: d is for the selection, not the cursor"),
            format!("{selected}: d is for the selection"),
            selected,
        ];
        let fitting = lines
            .into_iter()
            .find(|line| text::width(line) <= width.into());
        Some(fitting.unwrap_or_else(|| text::keep_start(&format!("{number}: {size}"), width)))
    }

    /// What else there is to say about the selection.
    pub(crate) fn note(&self) -> Option<String> {
        if self.hint.is_some() {
            return self.hint.clone();
        }
        let dropped = self.dropped.len() as u64;
        (dropped > 0).then(|| {
            let items = count(dropped, "item isn't", "items aren't");
            format!("{items} Safe any more, so not selected. d shows more.")
        })
    }
}

/// Whether an item refused for this is no longer as the scan knows it, so that
/// asking again is no use.
pub(crate) fn is_outdated(refusal: &Refusal) -> bool {
    matches!(
        refusal,
        Refusal::Missing | Refusal::Replaced | Refusal::Changed
    )
}

/// Whether an entry is one of `ids` or inside one.
fn is_in(scan: &Scan, id: EntryId, ids: &BTreeSet<EntryId>) -> bool {
    iter::successors(Some(id), |&id| scan.tree().parent(id)).any(|id| ids.contains(&id))
}
