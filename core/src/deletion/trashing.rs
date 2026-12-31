//! Moving an item to the Trash.
//!
//! macOS takes a path for this, and between the last look at the item and the
//! move, something else can take its place there. So what was moved is compared
//! with the item afterwards, and put back if it is anything else.
//!
//! Nothing here deletes, whatever goes wrong.

use std::io;
use std::os::fd::OwnedFd;
use std::path::Path;

use rustix::fs::{CWD, Mode, OFlags, RenameFlags, Stat};

use super::recheck::{Rechecked, look, path_of, said};
use super::removal::{AtMoment, Moment};
use super::{Failure, Gone, Outcome, Refusal};
use crate::item::Identity;
use crate::programs::Programs;
use crate::tree::EntryKind;

pub(super) fn trash(item: &Rechecked, programs: &dyn Programs, at: &AtMoment) -> Outcome {
    let path = item.folder_path.join(&item.name);
    let held = hold(item);
    at(Moment::Trashing, &path);
    let moved = match programs.trash(&path) {
        Ok(moved) => moved,
        Err(error) => return not_moved(item, &error),
    };
    at(Moment::Trashed, &path);
    let item_path = held.as_ref().and_then(|held| path_of(held).ok());
    if item_path.as_ref() == Some(&moved) {
        return Outcome::Trashed;
    }
    match rustix::fs::lstat(&moved) {
        Ok(found) if item.is(&found) => Outcome::Trashed,
        Ok(found) => put_back(&moved, &path, &found),
        Err(errno) => {
            let (path, moved, said) = (path.display(), moved.display(), said(errno));
            let mut reason = format!(
                "What was at \"{path}\" should be in the Trash as \"{moved}\", but that couldn't \
                 be checked: {said}"
            );
            if let Some(item_path) = item_path {
                reason += &format!(". The item itself is at \"{}\"", item_path.display());
            }
            failed(reason, Gone::Unknown)
        }
    }
}

fn failed(reason: String, gone: Gone) -> Outcome {
    Outcome::Failed(Failure { reason, gone })
}

/// Opens the item to follow where it goes. This works even if macOS keeps
/// kspace from looking into the Trash, and on disks such as exFAT, where an
/// empty file gets another inode by being moved. `None` if it can't be opened
/// or isn't the item, which is no reason to stop.
fn hold(item: &Rechecked) -> Option<OwnedFd> {
    // Opening a pipe or a device could do something.
    if !matches!(item.kind, EntryKind::File | EntryKind::Folder) {
        return None;
    }
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let held = rustix::fs::openat(&item.folder, &item.name, flags, Mode::empty()).ok()?;
    let stat = rustix::fs::fstat(&held).ok()?;
    item.is(&stat).then_some(held)
}

/// macOS promises that a failed move moved nothing, but it is easy to check.
/// It may also have moved the item without saying where to.
fn not_moved(item: &Rechecked, error: &io::Error) -> Outcome {
    if !look(&item.folder, &item.name).is_ok_and(|stat| item.is(&stat)) {
        let reason = format!("It is no longer where it was and may be in the Trash: {error}");
        return failed(reason, Gone::Unknown);
    }
    match error.kind() {
        io::ErrorKind::Unsupported => Outcome::Refused(Refusal::TrashUnavailable),
        _ => failed(
            format!("It can't be moved to the Trash: {error}"),
            Gone::Nothing,
        ),
    }
}

/// Returns what isn't the item to where it was, and tells what came of it.
fn put_back(moved: &Path, path: &Path, found: &Stat) -> Outcome {
    let (shown, trashed) = (path.display(), moved.display());
    let other = format!("\"{shown}\" was no longer the item that was checked");
    // By the same path as it was taken from. Fails if anything is there now, and
    // on disks such as exFAT, where macOS can't make sure of that.
    let renamed = rustix::fs::renameat_with(CWD, moved, CWD, path, RenameFlags::NOREPLACE);
    if let Err(errno) = renamed {
        let said = said(errno);
        let reason = format!(
            "{other}. It is in the Trash as \"{trashed}\" and couldn't be put back: {said}"
        );
        return failed(reason, Gone::Unknown);
    }
    let found = Identity::of(found);
    if rustix::fs::lstat(path).is_ok_and(|now| Identity::of(&now).is_same_entry(found)) {
        let reason = format!("{other}, so it was put back from the Trash");
        return failed(reason, Gone::Nothing);
    }
    let reason = format!("{other}. It was put back from the Trash, but isn't there any more");
    failed(reason, Gone::Unknown)
}
