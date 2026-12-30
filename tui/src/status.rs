//! Words for how far a scan has got and which sizes are too low.

use kspace_core::{DiskKind, Entry, EntryId, EntryKind, Level, Scan, ScanState, Unreadable};

use crate::text;

/// How to let kspace read folders that macOS privacy protection blocks.
pub(crate) const FULL_DISK_ACCESS: [&str; 6] = [
    "macOS keeps apps without Full Disk Access out of some folders. To grant it:",
    "1. Open System Settings > Privacy & Security > Full Disk Access.",
    "2. Turn it on for your terminal app.",
    "3. Quit and reopen the terminal app, then run kspace again.",
    "Using sudo doesn't get around this.",
    // Nothing tells such folders apart from those that it does open.
    "Some folders may stay blocked, because macOS opens them only to Apple's own programs.",
];

/// What is being shown. Both are a [`Scan`], but a Cache Check has no folder of
/// its own.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Subject {
    Scan,
    CacheCheck,
}

/// One line about the scan as a whole.
pub(crate) fn scan(scan: &Scan, subject: Subject) -> String {
    let progress = scan.progress();
    let items = text::count(progress.items, "item", "items");
    let found = format!("{items}, {} found", text::size(progress.space));
    let (running, name) = match subject {
        Subject::Scan => ("Scanning", "Scan"),
        Subject::CacheCheck => ("Checking", "Cache Check"),
    };
    match scan.state() {
        ScanState::Running => format!("{running}… {found} so far"),
        ScanState::Cancelled => format!("{name} incomplete (cancelled): {found}"),
        ScanState::Failed => format!("{name} incomplete (failed): {found}"),
        ScanState::Finished => {
            let mut except = String::new();
            if is_partly_unreadable(&scan.tree().root()) {
                except += ", partly unreadable";
            }
            if misses_a_disk(scan, subject) {
                let skipped = scan.skipped_disks().len() as u64;
                except += &format!(", {} skipped", text::count(skipped, "disk", "disks"));
            }
            let unaccounted = scan.summary().map_or(String::new(), |summary| {
                let size = text::size(summary.unaccounted());
                format!(", {size} unaccounted")
            });
            format!("{name} finished{except}: {found}{unaccounted}")
        }
    }
}

/// Whether a disk was skipped that may hold a cache. A Cache Check only comes
/// across disks where a cache should be, while a scan leaves them out on purpose.
pub(crate) fn misses_a_disk(scan: &Scan, subject: Subject) -> bool {
    subject == Subject::CacheCheck && !scan.skipped_disks().is_empty()
}

/// A size as a total that says when it is too low because `folder` isn't
/// completely scanned, in at most `max` columns.
pub(crate) fn total(size: u64, folder: &Entry, scan: &Scan, subject: Subject, max: u16) -> String {
    let size = text::size(size);
    let (long, short) = if !folder.finished && scan.state() == ScanState::Running {
        (format!("{size} so far"), format!("{size}…"))
    } else if is_incomplete(folder) || (folder.id == EntryId::ROOT && misses_a_disk(scan, subject))
    {
        (format!("At least {size}"), format!("{size}+"))
    } else {
        (format!("Total {size}"), size)
    };
    if text::width(&long) <= max.into() {
        long
    } else {
        text::keep_start(&short, max)
    }
}

/// Whether an entry's size is, or may be, lower than the space it occupies.
pub(crate) fn is_incomplete(entry: &Entry) -> bool {
    !entry.finished || is_partly_unreadable(entry)
}

/// Whether an entry, or anything inside it, couldn't be read.
fn is_partly_unreadable(entry: &Entry) -> bool {
    entry.unreadable.is_some() || entry.unreadable_inside
}

/// A one-column mark for an entry whose size is too low. `…` means it is still
/// being added up, and `!` that something will stay missing.
pub(crate) fn mark(entry: &Entry, state: ScanState) -> char {
    if is_partly_unreadable(entry) || (!entry.finished && state != ScanState::Running) {
        '!'
    } else if !entry.finished {
        '…'
    } else {
        ' '
    }
}

/// Like [`mark`], for a size that is too low if anything at all was missed.
pub(crate) fn mark_whole(scan: &Scan, subject: Subject) -> char {
    match mark(&scan.tree().root(), scan.state()) {
        ' ' if misses_a_disk(scan, subject) => '!',
        mark => mark,
    }
}

/// What to say beside an entry's name, if anything.
pub(crate) fn note(entry: &Entry, state: ScanState) -> String {
    let unfinished = (!entry.finished).then_some(match state {
        ScanState::Running => "scanning",
        _ => "not fully scanned",
    });
    let unreadable = match entry.unreadable {
        Some(Unreadable::Permission) => Some("no permission"),
        Some(Unreadable::PrivacyProtection) => Some("needs Full Disk Access"),
        Some(Unreadable::Other) => Some("couldn't be read"),
        None => entry.unreadable_inside.then_some("partly unreadable"),
    };
    let skipped = match entry.kind {
        EntryKind::SkippedDisk(kind) => Some(format!("{}, skipped", disk(kind))),
        _ => None,
    };
    let notes: Vec<_> = [unfinished, unreadable, skipped.as_deref()]
        .into_iter()
        .flatten()
        .collect();
    notes.join(", ")
}

pub(crate) fn disk(kind: DiskKind) -> &'static str {
    match kind {
        DiskKind::External => "external disk",
        DiskKind::Network => "network disk",
        DiskKind::DiskImage => "disk image",
        DiskKind::SystemVolume => "macOS volume",
        DiskKind::Other => "another disk",
    }
}

/// Why a folder has no entries to show.
pub(crate) fn nothing_to_list(
    folder: &Entry,
    state: ScanState,
    subject: Subject,
) -> &'static [&'static str] {
    match folder.unreadable {
        Some(Unreadable::PrivacyProtection) => &FULL_DISK_ACCESS,
        Some(Unreadable::Permission) => &["You don't have permission to read this folder"],
        Some(Unreadable::Other) => &["This folder couldn't be read"],
        None if !folder.finished && state == ScanState::Running => &["Nothing found yet"],
        None if subject == Subject::CacheCheck && folder.id == EntryId::ROOT => {
            if folder.finished {
                &["No known cache folders exist"]
            } else {
                &["The Cache Check is incomplete"]
            }
        }
        None if !folder.finished => &["This folder wasn't fully scanned"],
        None if folder.cloud_only => &["This folder is only in the cloud"],
        None => &["This folder is empty"],
    }
}

/// Why there are no reclaimable items to show.
pub(crate) fn nothing_reclaimable(scan: &Scan, subject: Subject) -> String {
    let (nothing, name) = match subject {
        Subject::Scan => ("Nothing reclaimable found", "scan"),
        Subject::CacheCheck => ("No developer caches found", "Cache Check"),
    };
    match scan.state() {
        ScanState::Running => format!("{nothing} yet"),
        ScanState::Cancelled | ScanState::Failed => {
            format!("{nothing}, but the {name} is incomplete")
        }
        ScanState::Finished if is_incomplete(&scan.tree().root()) => {
            format!("{nothing}, but some folders couldn't be read")
        }
        ScanState::Finished if misses_a_disk(scan, subject) => {
            format!("{nothing}, but a skipped disk may hold some")
        }
        ScanState::Finished => nothing.into(),
    }
}

pub(crate) fn level(level: Level) -> &'static str {
    match level {
        Level::Safe => "Safe",
        Level::Careful => "Careful",
        Level::Protected => "Protected",
    }
}
