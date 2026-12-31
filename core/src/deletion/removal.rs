//! Removing an item for good, one entry at a time.
//!
//! Every entry is removed by its name in a folder held open, never by a path,
//! so no link or other folder that takes the place of one on the way there can
//! lead anywhere else. Only what the recheck saw is removed. Anything else
//! that turns up, or any folder that moves, ends it.
//!
//! macOS can't remove an entry on the condition that it is a certain one. So
//! between the last look at an entry and its removal, a program can still put
//! another file, link or empty folder of the same name in its place, which is
//! then removed instead. Nothing it leads to, or holds, is.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::os::fd::{AsFd, OwnedFd};
use std::path::{Path, PathBuf};

use rustix::fs::{AtFlags, Mode, OFlags, Stat};
use rustix::io::Errno;

use super::recheck::{Rechecked, kind, look, names, path_of, said};
use super::{Failure, Gone, Outcome};
use crate::disk::allocated;
use crate::item::Identity;
use crate::tree::{EntryId, EntryKind, Tree};

/// How many entries are removed between two reports.
const BATCH: u32 = 256;

/// A moment at which a test can change something.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Moment {
    /// Everything was looked at, and the last look is next.
    Rechecked,
    /// The folder at the path is about to be opened.
    Opening,
    /// The entry at the path was checked for the last time.
    Removing,
    /// The item at the path is about to be moved to the Trash.
    Trashing,
    /// Something was moved to the Trash from the path, and is checked next.
    Trashed,
}

pub(super) type AtMoment = dyn Fn(Moment, &Path) + Send + Sync;

pub(super) struct Removal<'a> {
    item: &'a Rechecked,
    tree: &'a Tree,
    at: &'a AtMoment,
    is_cloud_only: fn(&Stat) -> bool,
    /// Told how much more is gone, in bytes.
    report: &'a dyn Fn(u64),
    /// Where the open folder should be.
    path: PathBuf,
    /// How much is gone, if anything is.
    gone: Option<u64>,
    unreported: Unreported,
}

/// What was removed since the last report.
#[derive(Default)]
struct Unreported {
    entries: u32,
    size: u64,
}

type Step<T> = Result<T, String>;

impl<'a> Removal<'a> {
    pub(super) fn new(
        item: &'a Rechecked,
        at: &'a AtMoment,
        is_cloud_only: fn(&Stat) -> bool,
        report: &'a dyn Fn(u64),
    ) -> Self {
        Self {
            item,
            tree: item.tree(),
            at,
            is_cloud_only,
            report,
            path: item.folder_path.clone(),
            gone: None,
            unreported: Unreported::default(),
        }
    }

    pub(super) fn run(mut self) -> Outcome {
        let result = match self.item.kind {
            EntryKind::Folder => self.folder(),
            _ => self.remove(&self.item.folder, EntryId::ROOT),
        };
        self.flush();
        match result {
            Ok(()) => Outcome::Deleted,
            Err(reason) => Outcome::Failed(Failure {
                reason,
                gone: match self.gone {
                    None => Gone::Nothing,
                    Some(size) => Gone::Part { size },
                },
            }),
        }
    }

    /// Goes through the folders without recursion, holding no more
    /// than two of them open besides the one around the item. So depth costs little.
    fn folder(&mut self) -> Step<()> {
        let item = self.item;
        let (mut open, inside) = self.enter(&item.folder, EntryId::ROOT)?;
        // The folders entered, each with the ones inside that are left.
        let mut entered = vec![(EntryId::ROOT, inside)];
        while let Some((folder, left)) = entered.last_mut() {
            if let Some(next) = left.pop() {
                let (inner, inside) = self.enter(&open, next)?;
                open = inner;
                entered.push((next, inside));
                continue;
            }
            let folder = *folder;
            entered.pop();
            self.path.pop();
            match entered.last() {
                None => self.remove(&item.folder, EntryId::ROOT)?,
                Some(&(around, _)) => {
                    open = self.back(&open, around)?;
                    self.remove(&open, folder)?;
                }
            }
        }
        Ok(())
    }

    fn name(&self, id: EntryId) -> &'a OsStr {
        match id {
            EntryId::ROOT => &self.item.name,
            id => self.tree.entry(id).name,
        }
    }

    /// Opens a folder, checks that it is the one seen before with nothing more
    /// or less in it, and removes all but the folders inside. Returns those.
    fn enter(&mut self, around: &OwnedFd, id: EntryId) -> Step<(OwnedFd, Vec<EntryId>)> {
        let name = self.name(id);
        let path = self.path.join(name);
        (self.at)(Moment::Opening, &path);
        let folder = open(around, name).map_err(|errno| match errno {
            Errno::NOENT | Errno::NOTDIR | Errno::LOOP => changed(&path),
            errno => failed(&path, errno),
        })?;
        let stat = rustix::fs::fstat(&folder).map_err(|errno| failed(&path, errno))?;
        // The device is part of it, so this is no disk attached meanwhile.
        if Some(Identity::of(&stat)) != self.tree.identity(id) {
            return Err(changed(&path));
        }
        self.path = path;
        let found = names(&folder).map_err(|errno| failed(&self.path, errno))?;
        let seen: HashSet<_> = self.tree.children(id).map(|entry| entry.name).collect();
        if found.len() != seen.len() || !found.iter().all(|name| seen.contains(&**name)) {
            return Err(changed(&self.path));
        }
        let mut folders = Vec::new();
        for entry in self.tree.children(id) {
            if entry.kind == EntryKind::Folder {
                folders.push(entry.id);
            } else {
                self.remove(&folder, entry.id)?;
            }
        }
        Ok((folder, folders))
    }

    /// Returns to the folder around an open one, whatever is at its path.
    fn back(&self, folder: &OwnedFd, around: EntryId) -> Step<OwnedFd> {
        let opened = open(folder, OsStr::new("..")).map_err(|errno| failed(&self.path, errno))?;
        let stat = rustix::fs::fstat(&opened).map_err(|errno| failed(&self.path, errno))?;
        // Its time has changed, as something was removed from it.
        let expected = self.tree.identity(around);
        if expected.is_none_or(|expected| !expected.is_same_entry(Identity::of(&stat))) {
            return Err(changed(&self.path));
        }
        Ok(opened)
    }

    /// Removes one entry from an open folder. A folder has to be empty, which
    /// macOS makes sure of.
    fn remove(&mut self, folder: &OwnedFd, id: EntryId) -> Step<()> {
        let name = self.name(id);
        let path = self.path.join(name);
        // Someone may be saving the item by moving a folder around it.
        if path_of(folder).ok().as_ref() != Some(&self.path) {
            return Err(changed(&self.path));
        }
        let stat = look(folder, name).map_err(|errno| match errno {
            Errno::NOENT => changed(&path),
            errno => failed(&path, errno),
        })?;
        let kind = kind(&stat);
        let now = Identity::of(&stat);
        let is_folder = kind == EntryKind::Folder;
        let expected_kind = match id {
            EntryId::ROOT => self.item.kind,
            id => self.tree.entry(id).kind,
        };
        let same = self.tree.identity(id).is_some_and(|seen| {
            // Emptying a folder changed its time.
            let same_state = is_folder || seen.state == now.state;
            seen.is_same_entry(now) && same_state
        });
        if !same || kind != expected_kind {
            return Err(changed(&path));
        }
        if (self.is_cloud_only)(&stat) {
            let path = path.display();
            return Err(format!("\"{path}\" is only in the cloud now"));
        }
        let flags = if is_folder {
            AtFlags::REMOVEDIR
        } else {
            AtFlags::empty()
        };
        (self.at)(Moment::Removing, &path);
        rustix::fs::unlinkat(folder.as_fd(), name, flags).map_err(|errno| match errno {
            Errno::NOENT | Errno::NOTDIR | Errno::NOTEMPTY => changed(&path),
            errno => failed(&path, errno),
        })?;
        // The space of a file goes with the last of its links.
        let size = if is_folder || stat.st_nlink == 1 {
            allocated(&stat)
        } else {
            0
        };
        *self.gone.get_or_insert(0) += size;
        self.unreported.entries += 1;
        self.unreported.size += size;
        if self.unreported.entries == BATCH {
            self.flush();
        }
        Ok(())
    }

    fn flush(&mut self) {
        let unreported = std::mem::take(&mut self.unreported);
        if unreported.entries > 0 {
            (self.report)(unreported.size);
        }
    }
}

fn open(around: &OwnedFd, name: &OsStr) -> rustix::io::Result<OwnedFd> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    rustix::fs::openat(around, name, flags, Mode::empty())
}

fn changed(path: &Path) -> String {
    let path = path.display();
    format!("\"{path}\" was changed, moved or replaced during the deletion")
}

fn failed(path: &Path, errno: Errno) -> String {
    format!("\"{}\" can't be deleted: {}", path.display(), said(errno))
}
