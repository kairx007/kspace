//! An item as it was scanned, so that a replacement or change can be noticed
//! before it is deleted.

use std::borrow::Cow;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use rustix::fs::Stat;

use crate::classify;
use crate::detector::Level;
use crate::scan::Scan;
use crate::tree::{EntryId, EntryKind, Tree};

/// Which file or folder an entry was, and when it last changed.
///
/// The time is that of the content: for a folder, of what is directly inside.
/// The time macOS keeps for any change isn't part of it, as deleting one hard
/// link changes it for the others. A deletion looks at that of folders itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Identity {
    pub(crate) device: i32,
    pub(crate) inode: u64,
    /// Stands for when it was modified and how long it is. A program can set
    /// back the time, but the length then still tells of most changes.
    pub(crate) state: u64,
}

impl Identity {
    pub(crate) fn of(stat: &Stat) -> Self {
        let mut state = DefaultHasher::new();
        (classify::modified(stat), stat.st_size).hash(&mut state);
        Self {
            device: stat.st_dev,
            inode: stat.st_ino,
            state: state.finish(),
        }
    }

    /// Whether this is the same file or folder, changed or not.
    pub(crate) fn is_same_entry(self, other: Self) -> bool {
        (self.device, self.inode) == (other.device, other.inode)
    }
}

/// Stands for the identities of an item and everything inside it, however many.
/// It differs once anything in there was added, removed, renamed, replaced or
/// written to, unless a program kept the length and set back the time of the
/// change. The order in which they are added makes no difference.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Contents(u64);

impl Contents {
    pub(crate) fn add(&mut self, identity: Identity) {
        let mut hasher = DefaultHasher::new();
        identity.hash(&mut hasher);
        self.0 = self.0.wrapping_add(hasher.finish());
    }

    /// `None` unless the scan saw all of it.
    pub(crate) fn scanned(tree: &Tree, item: EntryId) -> Option<Self> {
        let mut contents = Self::default();
        // Its own time tells of anything renamed directly inside.
        contents.add(tree.identity(item)?);
        let mut folders = vec![item];
        while let Some(folder) = folders.pop() {
            let entry = tree.entry(folder);
            let left_alone = entry.cloud_only && entry.kind == EntryKind::Folder;
            if !entry.finished || entry.unreadable.is_some() || left_alone {
                return None;
            }
            for entry in tree.children(folder) {
                contents.add(tree.identity(entry.id)?);
                if entry.kind == EntryKind::Folder {
                    folders.push(entry.id);
                }
            }
        }
        Some(contents)
    }
}

/// One entry of a scan, as the scan knew it when this was made.
///
/// Only [`Scan::item`] makes these, so an interface can't claim that an item
/// has another level, or that its scan has finished. Nor is what this says
/// ever enough to delete anything: `core` checks the disk again.
#[derive(Clone, Debug)]
pub struct ScannedItem {
    id: EntryId,
    path: PathBuf,
    kind: EntryKind,
    size: u64,
    level: Level,
    finished: bool,
    identity: Option<Identity>,
    contents: Option<Contents>,
    scanned: SystemTime,
}

impl ScannedItem {
    pub(crate) fn new(scan: &Scan, id: EntryId) -> Self {
        let entry = scan.tree().entry(id);
        Self {
            id,
            path: scan.tree().path(id),
            kind: entry.kind,
            size: entry.size,
            level: scan.level(id),
            finished: entry.finished,
            identity: scan.tree().identity(id),
            contents: Contents::scanned(scan.tree(), id),
            scanned: scan.started(),
        }
    }

    /// Which entry of its scan this is.
    pub fn id(&self) -> EntryId {
        self.id
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The last part of the path, which is what the user types to confirm.
    /// Whatever isn't valid text is replaced, so that this can be shown.
    pub fn name(&self) -> Cow<'_, str> {
        // Only the root of the Mac has no name.
        let name = self.path.file_name().unwrap_or(self.path.as_os_str());
        name.to_string_lossy()
    }

    /// Whether the user typed this item's name. An interface can ask while the
    /// user types, but `core` asks again.
    pub fn is_named(&self, typed: &str) -> bool {
        self.name() == typed
    }

    pub fn kind(&self) -> EntryKind {
        self.kind
    }

    /// Disk space the item occupies, in bytes: an estimate of what deleting it
    /// would free.
    pub fn size(&self) -> u64 {
        self.size
    }

    /// The level of the item alone, whatever it holds. A check may find that a
    /// stricter one applies.
    pub fn level(&self) -> Level {
        self.level
    }

    /// Whether the scan was done with everything inside, readable or not. If
    /// it wasn't, the item is refused, so make a new one of the same entry
    /// once it is.
    pub fn finished(&self) -> bool {
        self.finished
    }

    /// `None` if the scan couldn't tell, as for made-up entries and for disks
    /// it left out. Such an item is refused.
    pub fn identity(&self) -> Option<Identity> {
        self.identity
    }

    /// When the scan began, so what it saw is from later.
    pub(crate) fn scanned(&self) -> SystemTime {
        self.scanned
    }

    /// The item with everything inside. `None` if the scan didn't see all of
    /// it: it hadn't finished, or something is unreadable, only in the cloud or
    /// on another disk.
    pub fn contents(&self) -> Option<Contents> {
        self.contents
    }
}
