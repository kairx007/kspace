//! Removing an item for good, one entry at a time.
//!
//! First the item gets another name, in the folder it is in. Programs reach
//! files by their paths, so from then on none of them can save anything into
//! it, and everything in there is looked at once more. Only then is anything
//! removed. If something isn't as expected, before or after, whatever there is
//! of the item gets its own name back, but never in the place of something new.
//!
//! Every entry is removed by its name in a folder held open, never by a path,
//! so no link or other folder that takes the place of one on the way there can
//! lead anywhere else. Only what the recheck saw is removed. Anything else
//! that turns up, or any folder that moves, ends it.
//!
//! What remains is a program that looks for the new name, that already has a
//! folder or file in the item open, or that runs in there. macOS can't remove
//! an entry on the condition that it is a certain one. So between the last look
//! at an entry and its removal, such a program can still write to a file, or
//! put another file, link or empty folder of the same name in its place, which
//! is then lost. Nothing that a link leads to, or a folder holds, is.
//!
//! If kspace itself is stopped half-way, the rest keeps the other name, which
//! says where it comes from.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::hash::{BuildHasher, Hasher, RandomState};
use std::os::fd::{AsFd, OwnedFd};
use std::path::{Path, PathBuf};

use rustix::fs::{AtFlags, Mode, OFlags, RenameFlags, Stat};
use rustix::io::Errno;

use super::recheck::{Context, Rechecked, kind, look, names, path_of, said};
use super::{Failure, Gone, Outcome};
use crate::disk::allocated;
use crate::item::Identity;
use crate::tree::{EntryId, EntryKind, Tree};

/// How many entries are removed between two reports.
const BATCH: u32 = 256;

/// The longest name macOS takes, in bytes.
const NAME_LIMIT: usize = 255;

/// A moment at which a test can change something. Paths are those from before
/// the item got another name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Moment {
    /// Everything was looked at, and the last look is next.
    Rechecked,
    /// The item is about to get another name.
    Renaming,
    /// The item has another name, and is about to be looked at.
    Renamed,
    /// The entry at the path was looked at under the new name, and nothing is
    /// removed yet.
    Verified,
    /// The folder at the path is about to be opened, to remove what is inside.
    Opening,
    /// The entry at the path was checked for the last time.
    Removing,
}

pub(super) type AtMoment = dyn Fn(Moment, &Path) + Send + Sync;

/// A new name for an item while it is removed: its own, so that the user knows
/// it if it is ever left behind, and something that no other has.
pub(super) fn name_aside(name: &OsStr) -> OsString {
    let random = RandomState::new().build_hasher().finish();
    let ending = format!(".kspace-deleting-{random:016x}");
    // Not every disk takes names that aren't text.
    let name = name.to_str().unwrap_or("item");
    let mut end = name.len().min(NAME_LIMIT - ending.len());
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{ending}", &name[..end]).into()
}

pub(super) struct Removal<'a> {
    item: &'a Rechecked,
    tree: &'a Tree,
    at: &'a AtMoment,
    context: &'a Context<'a>,
    /// Told how much more is gone, in bytes.
    report: &'a dyn Fn(u64),
    /// The name of the item while it is removed.
    aside: OsString,
    /// Whether the item has that name now.
    is_aside: bool,
    /// The metadata of the item from right before it got that name, which
    /// counts as a change.
    before: Option<Stat>,
    /// Whether entries are only looked at.
    looking: bool,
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
        context: &'a Context<'a>,
        report: &'a dyn Fn(u64),
    ) -> Self {
        Self {
            item,
            tree: item.tree(),
            at,
            context,
            report,
            aside: name_aside(&item.name),
            is_aside: false,
            before: None,
            looking: true,
            path: item.folder_path.clone(),
            gone: None,
            unreported: Unreported::default(),
        }
    }

    pub(super) fn run(mut self) -> Outcome {
        let result = self.rename().and_then(|()| {
            self.everything()?;
            self.looking = false;
            self.everything()
        });
        self.flush();
        let Err(mut reason) = result else {
            return Outcome::Deleted;
        };
        if let Err(errno) = self.rename_back() {
            // It is where its folder is, wherever that is now.
            let folder = path_of(&self.item.folder);
            let folder = folder.unwrap_or_else(|_| self.item.folder_path.clone());
            let left = folder.join(&self.aside);
            let left = left.display();
            reason += &match errno {
                Errno::NOENT => format!(". Something moved it away from \"{left}\""),
                errno => {
                    let now = look(&self.item.folder, &self.aside).map(|stat| Identity::of(&stat));
                    let is_it = now.is_ok_and(|now| now.is_same_entry(self.item.identity()));
                    let what = if is_it {
                        "What is left of it"
                    } else {
                        "Something that took its place"
                    };
                    format!(". {what} is now \"{left}\": {}", said(errno))
                }
            };
        }
        Outcome::Failed(Failure {
            reason,
            gone: match self.gone {
                None => Gone::Nothing,
                Some(size) => Gone::Part { size },
            },
        })
    }

    /// Gives the item its other name, and checks that it was the item that got
    /// it.
    fn rename(&mut self) -> Step<()> {
        let (folder, name) = (&self.item.folder, &self.item.name);
        let path = self.path.join(name);
        if path_of(folder).ok().as_ref() != Some(&self.path) {
            return Err(changed(&self.path));
        }
        // The new name counts as a change, so this is the time to look.
        let stat = look(folder, name).map_err(|errno| gone_or_failed(&path, errno))?;
        if self.is_changed(&stat) {
            return Err(changed(&path));
        }
        self.before = Some(stat);
        (self.at)(Moment::Renaming, &path);
        rename(folder, name, &self.aside).map_err(|errno| match errno {
            Errno::NOTSUP | Errno::INVAL => {
                let path = path.display();
                format!("\"{path}\" is on a disk that kspace can't safely delete from")
            }
            errno => gone_or_failed(&path, errno),
        })?;
        self.is_aside = true;
        (self.at)(Moment::Renamed, &path);
        let stat = look(folder, &self.aside).map_err(|errno| gone_or_failed(&path, errno))?;
        if Identity::of(&stat) != self.item.identity() || kind(&stat) != self.item.kind {
            return Err(changed(&path));
        }
        Ok(())
    }

    /// Gives what is left of the item its own name back, unless something else
    /// has it now.
    fn rename_back(&mut self) -> rustix::io::Result<()> {
        if std::mem::take(&mut self.is_aside) {
            rename(&self.item.folder, &self.aside, &self.item.name)?;
        }
        Ok(())
    }

    /// Goes through the item, to look at everything or to remove it.
    fn everything(&mut self) -> Step<()> {
        match self.item.kind {
            EntryKind::Folder => self.folder(),
            _ => self.entry(&self.item.folder, EntryId::ROOT),
        }
    }

    /// Goes through the folders without recursion, holding no more than two of
    /// them open besides the one around the item. So depth costs little.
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
                None => self.entry(&item.folder, EntryId::ROOT)?,
                Some(&(around, _)) => {
                    open = self.back(&open, around)?;
                    self.entry(&open, folder)?;
                }
            }
        }
        Ok(())
    }

    fn name(&self, id: EntryId) -> OsString {
        match id {
            EntryId::ROOT => self.aside.clone(),
            id => self.tree.entry(id).name.into(),
        }
    }

    /// The path that the user knows for one under the item's other name.
    fn known(&self, path: &Path) -> PathBuf {
        let aside = self.item.folder_path.join(&self.aside);
        let own = self.item.folder_path.join(&self.item.name);
        match path.strip_prefix(aside) {
            // Joining an empty path would add a slash.
            Ok(inside) if inside.as_os_str().is_empty() => own,
            Ok(inside) => own.join(inside),
            Err(_) => path.into(),
        }
    }

    /// Whether the metadata of an entry shows a change since the recheck that
    /// its identity doesn't.
    fn is_changed(&self, stat: &Stat) -> bool {
        let unlinked = self.context.unlinked;
        unlinked.hides_change(stat, self.item.looked)
    }

    /// Opens a folder, checks that it is the one seen before with nothing more
    /// or less in it, and deals with all but the folders inside. Returns those.
    fn enter(&mut self, around: &OwnedFd, id: EntryId) -> Step<(OwnedFd, Vec<EntryId>)> {
        let name = self.name(id);
        let path = self.path.join(&name);
        let known = self.known(&path);
        if !self.looking {
            (self.at)(Moment::Opening, &known);
        }
        let folder = open(around, &name).map_err(|errno| gone_or_failed(&known, errno))?;
        let stat = rustix::fs::fstat(&folder).map_err(|errno| failed(&known, errno))?;
        // The device is part of it, so this is no disk attached meanwhile.
        if Some(Identity::of(&stat)) != self.tree.identity(id)
            || (id != EntryId::ROOT && self.is_changed(&stat))
        {
            return Err(changed(&known));
        }
        self.path = path;
        let found = names(&folder).map_err(|errno| failed(&known, errno))?;
        let seen: HashSet<_> = self.tree.children(id).map(|entry| entry.name).collect();
        if found.len() != seen.len() || !found.iter().all(|name| seen.contains(&**name)) {
            return Err(changed(&known));
        }
        let mut folders = Vec::new();
        for entry in self.tree.children(id) {
            if entry.kind == EntryKind::Folder {
                folders.push(entry.id);
            } else {
                self.entry(&folder, entry.id)?;
            }
        }
        Ok((folder, folders))
    }

    /// Returns to the folder around an open one, whatever is at its path.
    fn back(&self, folder: &OwnedFd, around: EntryId) -> Step<OwnedFd> {
        let known = self.known(&self.path);
        let opened = open(folder, OsStr::new("..")).map_err(|errno| failed(&known, errno))?;
        let stat = rustix::fs::fstat(&opened).map_err(|errno| failed(&known, errno))?;
        // Its time has changed if something was removed from it.
        let expected = self.tree.identity(around);
        if expected.is_none_or(|expected| !expected.is_same_entry(Identity::of(&stat))) {
            return Err(changed(&known));
        }
        Ok(opened)
    }

    /// Looks at one entry of an open folder, and then removes it unless this is
    /// only about looking. A folder has to be empty for that, which macOS makes
    /// sure of.
    fn entry(&mut self, folder: &OwnedFd, id: EntryId) -> Step<()> {
        let name = self.name(id);
        let known = self.known(&self.path.join(&name));
        // Someone may be saving the item by moving a folder around it.
        if path_of(folder).ok().as_ref() != Some(&self.path) {
            return Err(changed(&self.known(&self.path)));
        }
        let stat = look(folder, &name).map_err(|errno| gone_or_failed(&known, errno))?;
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
        // The item's other name counts as a change.
        let is_changed = !is_folder && id != EntryId::ROOT && self.is_changed(&stat);
        if !same || kind != expected_kind {
            return Err(changed(&known));
        }
        if (self.context.is_cloud_only)(&stat) {
            let known = known.display();
            return Err(format!("\"{known}\" is only in the cloud now"));
        }
        if is_changed {
            return Err(changed(&known));
        }
        if self.looking {
            (self.at)(Moment::Verified, &known);
            return Ok(());
        }
        self.remove(folder, &name, &stat, &known)?;
        let mut before = &stat;
        if id == EntryId::ROOT {
            self.is_aside = false;
            before = self.before.as_ref().unwrap_or(&stat);
        }
        if !is_folder {
            self.context.unlinked.add(before);
        }
        Ok(())
    }

    fn remove(&mut self, folder: &OwnedFd, name: &OsStr, stat: &Stat, known: &Path) -> Step<()> {
        let is_folder = kind(stat) == EntryKind::Folder;
        let flags = if is_folder {
            AtFlags::REMOVEDIR
        } else {
            AtFlags::empty()
        };
        (self.at)(Moment::Removing, known);
        rustix::fs::unlinkat(folder.as_fd(), name, flags).map_err(|errno| match errno {
            Errno::NOTEMPTY => changed(known),
            errno => gone_or_failed(known, errno),
        })?;
        // The space of a file goes with the last of its links.
        let size = if is_folder || stat.st_nlink == 1 {
            allocated(stat)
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

/// Even if kspace crashes, the item shouldn't keep its other name.
impl Drop for Removal<'_> {
    fn drop(&mut self) {
        let _ = self.rename_back();
    }
}

fn open(around: &OwnedFd, name: &OsStr) -> rustix::io::Result<OwnedFd> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    rustix::fs::openat(around, name, flags, Mode::empty())
}

/// Renames an entry within a folder, unless something has the new name.
fn rename(folder: &OwnedFd, from: &OsStr, to: &OsStr) -> rustix::io::Result<()> {
    rustix::fs::renameat_with(folder, from, folder, to, RenameFlags::NOREPLACE)
}

fn changed(path: &Path) -> String {
    let path = path.display();
    format!("\"{path}\" was changed, moved or replaced during the deletion")
}

fn failed(path: &Path, errno: Errno) -> String {
    format!("\"{}\" can't be deleted: {}", path.display(), said(errno))
}

fn gone_or_failed(path: &Path, errno: Errno) -> String {
    match errno {
        Errno::NOENT | Errno::NOTDIR | Errno::LOOP => changed(path),
        errno => failed(path, errno),
    }
}
