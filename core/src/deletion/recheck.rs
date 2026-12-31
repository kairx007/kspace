//! Looking at an item again just before it is deleted. Nothing the scan or the
//! request says is relied on, only compared with what is on the disk.

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::UNIX_EPOCH;

use rustix::fs::{Access, AtFlags, Dir, FileType, Mode, OFlags, Stat};
use rustix::io::Errno;

use super::{Refusal, Request, Warning, repos};
use crate::check::Environment;
use crate::classify::{Time, modified};
use crate::detector::Level;
use crate::disk::{allocated, classify_alone, kind_of, walk_item};
use crate::item::{Contents, Identity, ScannedItem};
use crate::mac::Mac;
use crate::protected::Protected;
use crate::reclaimable::Protection;
use crate::scan::{Scan, ScanState};
use crate::tree::{EntryId, EntryKind, Tree};

/// From <sys/stat.h>: flags of the user and of macOS that keep a file from
/// being changed or removed, whatever its permissions.
const UNCHANGEABLE: u32 = 0x2 | 0x4 | 0x80 | 0x2_0000 | 0x4_0000 | 0x8_0000 | 0x10_0000;

/// From <sys/unistd.h>: asks `access` whether an entry may be deleted.
const DELETE_OK: i32 = 1 << 12;

/// What a recheck needs to know, apart from the Mac.
pub(super) struct Context<'a> {
    pub(super) environment: &'a Environment,
    pub(super) is_cloud_only: fn(&Stat) -> bool,
}

/// An item that passed every check but those of the request, with everything
/// that was seen inside. Whatever deletes it must not touch anything else.
pub(super) struct Rechecked {
    scan: Scan,
    pub(super) level: Level,
    /// About Unsaved Work only.
    pub(super) warnings: Vec<Warning>,
    /// The folder holding the item. Kept open, so that it stays the same one
    /// whatever happens to its path.
    pub(super) folder: OwnedFd,
    /// Where macOS says that folder is.
    pub(super) folder_path: PathBuf,
    pub(super) name: OsString,
    pub(super) kind: EntryKind,
    identity: Identity,
}

pub(super) fn uncertain(reason: impl Into<String>) -> Refusal {
    Refusal::Uncertain {
        reason: reason.into(),
    }
}

/// What macOS says about an error, for the user.
pub(super) fn said(errno: Errno) -> String {
    let text = io::Error::from(errno).to_string();
    match text.split_once(" (os error") {
        Some((text, _)) => text.into(),
        None => text,
    }
}

/// Where macOS says an open folder is now.
pub(super) fn path_of(folder: &OwnedFd) -> rustix::io::Result<PathBuf> {
    let path = rustix::fs::getpath(folder)?;
    Ok(OsStr::from_bytes(path.to_bytes()).into())
}

pub(super) fn look(folder: &OwnedFd, name: &OsStr) -> rustix::io::Result<Stat> {
    rustix::fs::statat(folder, name, AtFlags::SYMLINK_NOFOLLOW)
}

pub(super) fn kind(stat: &Stat) -> EntryKind {
    kind_of(FileType::from_raw_mode(stat.st_mode))
}

/// The names in an open folder.
pub(super) fn names(folder: &OwnedFd) -> rustix::io::Result<Vec<OsString>> {
    let mut names = Vec::new();
    for entry in Dir::read_from(folder)? {
        let entry = entry?;
        let name = OsStr::from_bytes(entry.file_name().to_bytes());
        if name != "." && name != ".." {
            names.push(name.to_owned());
        }
    }
    Ok(names)
}

impl Rechecked {
    /// Looks at the item and everything inside. The current thread must have
    /// downloads forbidden.
    pub(super) fn new(
        item: &ScannedItem,
        mac: &Mac,
        context: &Context,
        cancelled: Arc<AtomicBool>,
    ) -> Result<Self, Refusal> {
        let path = item.path();
        check_place(item, mac)?;
        if !item.finished() {
            return Err(Refusal::Unfinished);
        }
        if let EntryKind::SkippedDisk(_) = item.kind() {
            return Err(Refusal::HoldsDisk { path: path.into() });
        }
        let expected = item.identity();
        let expected = expected.ok_or_else(|| uncertain("the scan couldn't tell what it is"))?;

        let around = path
            .parent()
            .ok_or(Refusal::Protected(Protection::Itself))?;
        let name = path.file_name().unwrap_or_default().to_owned();
        let (folder, folder_path) = open_around(around, mac)?;
        // The path macOS gives has the letter case and form of the disk.
        check_protected(&folder_path.join(&name), mac)?;
        let listed = names(&folder).map_err(|errno| unreadable(around, errno))?;
        if !listed.contains(&name) {
            return Err(Refusal::Missing);
        }
        let stat = look(&folder, &name).map_err(gone_or_uncertain)?;
        let kind = kind(&stat);
        let identity = Identity::of(&stat);
        if !identity.is_same_entry(expected) || kind != item.kind() {
            return Err(Refusal::Replaced);
        }
        if (context.is_cloud_only)(&stat) {
            return Err(Refusal::CloudOnly { path: path.into() });
        }
        let outside = rustix::fs::fstat(&folder).map_err(gone_or_uncertain)?;
        if outside.st_dev != stat.st_dev {
            return Err(Refusal::HoldsDisk { path: path.into() });
        }

        let doubts = Doubts::new(item);
        doubts.add(&stat);
        let mut scan = if kind == EntryKind::Folder {
            let is_cloud_only = |stat: &Stat| {
                doubts.add(stat);
                (context.is_cloud_only)(stat)
            };
            let (mut scan, reporter) = Scan::cancelled_by(path, allocated(&stat), cancelled);
            thread::scope(|scope| {
                let environment = context.environment;
                let root = path.to_path_buf();
                scope.spawn(move || walk_item(root, environment, &reporter, mac, is_cloud_only));
                scan.wait();
            });
            scan
        } else {
            classify_alone(path, kind, context.environment, mac)
        };
        if scan.state() != ScanState::Finished {
            return Err(uncertain("looking at it again didn't work"));
        }
        scan.identify_root(identity);
        check_inside(scan.tree(), &scan, identity.device)?;
        // Its own time is part of its contents.
        if item.contents().is_none()
            || item.contents() != Contents::scanned(scan.tree(), EntryId::ROOT)
        {
            return Err(Refusal::Changed);
        }
        doubts.check(scan.tree())?;
        check_removable(around, scan.tree(), kind)?;
        Ok(Self {
            // What the scan knew may be stricter, as it saw what is around.
            level: scan.level(EntryId::ROOT).max(item.level()),
            warnings: repos::unsaved_work(path, scan.tree()),
            scan,
            folder,
            folder_path,
            name,
            kind,
            identity,
        })
    }

    pub(super) fn tree(&self) -> &Tree {
        self.scan.tree()
    }

    /// Whether this is the item, changed or not.
    pub(super) fn is(&self, stat: &Stat) -> bool {
        Identity::of(stat).is_same_entry(self.identity)
    }

    /// Checks once more what can have changed while the rest was looked at:
    /// disks, protection, evidence, and whether the item is still there. This
    /// takes moments, so call it right before touching anything.
    pub(super) fn last_look(
        &self,
        request: &Request,
        mac: &Mac,
        context: &Context,
    ) -> Result<(), Refusal> {
        let item = request.item();
        check_place(item, mac)?;
        let scan = classify_alone(item.path(), self.kind, context.environment, mac);
        if scan.level(EntryId::ROOT) > request.seen.level {
            return Err(Refusal::Changed);
        }
        if path_of(&self.folder).ok().as_ref() != Some(&self.folder_path) {
            return Err(moved());
        }
        let stat = look(&self.folder, &self.name).map_err(gone_or_uncertain)?;
        let now = Identity::of(&stat);
        if !now.is_same_entry(self.identity) || kind(&stat) != self.kind {
            return Err(Refusal::Replaced);
        }
        if now != self.identity {
            return Err(Refusal::Changed);
        }
        Ok(())
    }
}

fn moved() -> Refusal {
    uncertain("a folder around it was moved or replaced")
}

fn unreadable(path: &Path, errno: Errno) -> Refusal {
    uncertain(format!(
        "\"{}\" can't be read: {}",
        path.display(),
        said(errno)
    ))
}

fn gone_or_uncertain(errno: Errno) -> Refusal {
    match errno {
        Errno::NOENT | Errno::NOTDIR => Refusal::Missing,
        errno => uncertain(said(errno)),
    }
}

/// Checks what the path alone says, before looking at anything there.
fn check_place(item: &ScannedItem, mac: &Mac) -> Result<(), Refusal> {
    let path = item.path();
    let plain = |part| matches!(part, Component::RootDir | Component::Normal(_));
    if !path.is_absolute() || !path.components().all(plain) || !path.starts_with(mac.root()) {
        return Err(uncertain("its path isn't a full one on this Mac"));
    }
    if mac.is_root(path) {
        return Err(Refusal::Protected(Protection::Itself));
    }
    // Before anything else, as a share that doesn't answer could hold up
    // whoever looks at it.
    if mac
        .share(path)
        .is_some_and(|share| mac.paths(share).any(|share| share == path))
    {
        return Err(Refusal::HoldsDisk { path: path.into() });
    }
    check_protected(path, mac)?;
    if item.level() == Level::Protected {
        return Err(Refusal::Protected(Protection::Itself));
    }
    match mac.attached_in(path) {
        Some(disk) => Err(Refusal::HoldsDisk { path: disk.into() }),
        None => Ok(()),
    }
}

fn check_protected(path: &Path, mac: &Mac) -> Result<(), Refusal> {
    let protected = Protected::read(mac);
    match protected.protection(&protected.locate(path, mac)) {
        Some(protection) => Err(Refusal::Protected(protection)),
        None => Ok(()),
    }
}

/// Opens the folder around an item. No part of its path may be a link, and it
/// has to be the very path that macOS has for the folder.
fn open_around(path: &Path, mac: &Mac) -> Result<(OwnedFd, PathBuf), Refusal> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW_ANY;
    let folder = rustix::fs::open(path, flags, Mode::empty()).map_err(|errno| match errno {
        Errno::NOENT | Errno::NOTDIR => Refusal::Missing,
        Errno::LOOP => moved(),
        errno => unreadable(path, errno),
    })?;
    let real = path_of(&folder).map_err(|errno| unreadable(path, errno))?;
    // Compared as text, so that no other way to write a path passes.
    if !mac
        .paths(path)
        .any(|path| path.as_os_str() == real.as_os_str())
    {
        return Err(moved());
    }
    Ok((folder, real))
}

/// Checks everything that was found inside, whatever the first scan said.
fn check_inside(tree: &Tree, scan: &Scan, device: i32) -> Result<(), Refusal> {
    if let Some(id) = scan.any_protected() {
        return Err(match id {
            EntryId::ROOT => Refusal::Protected(Protection::Itself),
            id => Refusal::HoldsProtected {
                path: tree.path(id),
            },
        });
    }
    for id in tree.ids() {
        let entry = tree.entry(id);
        let elsewhere = tree.identity(id).is_none_or(|found| found.device != device);
        if elsewhere || matches!(entry.kind, EntryKind::SkippedDisk(_)) {
            return Err(Refusal::HoldsDisk {
                path: tree.path(id),
            });
        }
        if entry.cloud_only {
            return Err(Refusal::CloudOnly {
                path: tree.path(id),
            });
        }
        if entry.unreadable.is_some() {
            let path = tree.path(id);
            return Err(uncertain(format!("\"{}\" can't be read", path.display())));
        }
    }
    Ok(())
}

/// Checks that everything can be removed, so that a deletion doesn't stop
/// half-way for a reason that could be known before. This covers what others
/// own in a shared folder, and lists that deny deleting.
fn check_removable(around: &Path, tree: &Tree, item: EntryKind) -> Result<(), Refusal> {
    let refuse = |path: &Path, errno| {
        let (path, said) = (path.display(), said(errno));
        Err(uncertain(format!("\"{path}\" can't be changed: {said}")))
    };
    let holding = tree.ids().filter(|&id| tree.children(id).next().is_some());
    let folders = std::iter::once(around.to_path_buf()).chain(holding.map(|id| tree.path(id)));
    for folder in folders {
        if let Err(errno) = rustix::fs::access(&folder, Access::WRITE_OK | Access::EXEC_OK) {
            return refuse(&folder, errno);
        }
    }
    for id in tree.ids() {
        // This would ask about what a link leads to.
        let kind = match id {
            EntryId::ROOT => item,
            id => tree.entry(id).kind,
        };
        if kind == EntryKind::SymbolicLink {
            continue;
        }
        let path = tree.path(id);
        // Not every disk can tell, and then the removal does.
        let asked = rustix::fs::access(&path, Access::from_bits_retain(DELETE_OK));
        if let Err(errno @ (Errno::ACCESS | Errno::PERM)) = asked {
            return refuse(&path, errno);
        }
    }
    Ok(())
}

/// What the metadata of entries says against deleting them, beyond what a scan
/// keeps.
struct Doubts {
    /// When the scan that found the item began.
    scanned: Time,
    found: Mutex<Vec<(u64, Doubt)>>,
}

#[derive(Clone, Copy)]
enum Doubt {
    Unchangeable,
    ChangedSince,
}

impl Doubts {
    fn new(item: &ScannedItem) -> Self {
        let since = item
            .scanned()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        Self {
            scanned: Time::try_from(since.as_nanos()).unwrap_or(Time::MAX),
            found: Mutex::default(),
        }
    }

    fn add(&self, stat: &Stat) {
        // A program can set back the time a folder was modified, but not the
        // time of doing so. For files this can't be used: deleting one hard
        // link counts as a change of the others, and folders have none.
        let changed = stat.st_ctime.saturating_mul(1_000_000_000);
        let changed = changed.saturating_add(stat.st_ctime_nsec);
        let set_back =
            kind(stat) == EntryKind::Folder && changed > self.scanned && changed > modified(stat);
        let doubt = if stat.st_flags & UNCHANGEABLE != 0 {
            Doubt::Unchangeable
        } else if set_back {
            Doubt::ChangedSince
        } else {
            return;
        };
        let mut found = self.found.lock().expect("no panics while adding");
        found.push((stat.st_ino, doubt));
    }

    fn check(&self, tree: &Tree) -> Result<(), Refusal> {
        let found = self.found.lock().expect("no panics while adding");
        let Some(&(inode, doubt)) = found.first() else {
            return Ok(());
        };
        match doubt {
            Doubt::ChangedSince => Err(Refusal::Changed),
            Doubt::Unchangeable => {
                let mut ids = tree.ids();
                let is_it = |id: &EntryId| tree.identity(*id).is_some_and(|i| i.inode == inode);
                let path = tree.path(ids.find(is_it).unwrap_or(EntryId::ROOT));
                let path = path.display();
                Err(uncertain(format!(
                    "\"{path}\" has a flag that keeps it from being deleted"
                )))
            }
        }
    }
}
