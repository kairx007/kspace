use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::reporter::NewEntry;

/// Identifies one entry for as long as its scan exists. Ids are never reused,
/// so a selection held as an id survives new results.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EntryId(pub(crate) u32);

impl EntryId {
    /// The scanned folder itself.
    pub const ROOT: Self = Self(0);

    fn index(self) -> usize {
        self.0 as usize
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    Folder,
    File,
    /// Listed but never followed.
    SymbolicLink,
    /// Sockets, pipes and devices.
    Other,
    /// Where another disk is attached. Its contents are not scanned.
    SkippedDisk(DiskKind),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiskKind {
    External,
    Network,
    DiskImage,
    /// A volume macOS keeps for itself, which users don't think of as a disk.
    SystemVolume,
    /// Anything else that isn't part of the scanned disk.
    Other,
}

/// Why a folder couldn't be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unreadable {
    /// Ordinary file permissions, which administrator access gets past.
    Permission,
    /// macOS privacy protection, which only Full Disk Access gets past.
    PrivacyProtection,
    /// Any other failure, such as a disk error.
    Other,
}

/// What is known about an entry so far.
#[derive(Clone, Copy, Debug)]
pub struct Entry<'a> {
    pub id: EntryId,
    /// The entry's file name. For the root, the whole path. Locations far apart
    /// that are listed directly inside the root have their whole path too.
    pub name: &'a OsStr,
    pub kind: EntryKind,
    /// Disk space occupied, in bytes, including everything found inside so far.
    pub size: u64,
    /// Kept in the cloud and not downloaded.
    pub cloud_only: bool,
    /// Whether everything inside has been scanned. Always true for anything
    /// but a folder. Folders that were still being scanned when a scan was
    /// cancelled stay unfinished.
    pub finished: bool,
    /// Set when this folder couldn't be read, or only in part.
    pub unreadable: Option<Unreadable>,
    /// Whether some folder below this one is unreadable, making `size` too low.
    pub unreadable_inside: bool,
}

/// Everything a scan has found so far.
///
/// Built for millions of entries: nodes are small and names share one buffer.
#[derive(Debug)]
pub struct Tree {
    nodes: Vec<Node>,
    names: Vec<u8>,
}

#[derive(Debug)]
struct Node {
    size: u64,
    name_start: usize,
    name_len: u32,
    parent: EntryId,
    // The root is nobody's child, so its id marks the end of these lists.
    first_child: EntryId,
    next_sibling: EntryId,
    /// Folders inside still being scanned, plus one until this folder's own
    /// contents have all been reported.
    unfinished: u32,
    kind: EntryKind,
    cloud_only: bool,
    unreadable: Option<Unreadable>,
    unreadable_inside: bool,
}

impl Tree {
    pub(crate) fn new(path: &Path, size: u64) -> Self {
        let mut tree = Self {
            nodes: Vec::new(),
            names: Vec::new(),
        };
        tree.push(
            EntryId::ROOT,
            &NewEntry {
                name: path.into(),
                kind: EntryKind::Folder,
                size,
                cloud_only: false,
            },
        );
        tree
    }

    pub fn root(&self) -> Entry<'_> {
        self.entry(EntryId::ROOT)
    }

    /// Looks up an entry. `id` must come from this tree's scan.
    pub fn entry(&self, id: EntryId) -> Entry<'_> {
        let node = &self.nodes[id.index()];
        Entry {
            id,
            name: self.name(id),
            kind: node.kind,
            size: node.size,
            cloud_only: node.cloud_only,
            finished: node.unfinished == 0,
            unreadable: node.unreadable,
            unreadable_inside: node.unreadable_inside,
        }
    }

    /// The entries directly inside a folder, in no particular order. Empty for
    /// anything but a folder.
    pub fn children(&self, folder: EntryId) -> impl Iterator<Item = Entry<'_>> {
        let listed = |id: EntryId| (id != EntryId::ROOT).then_some(id);
        std::iter::successors(listed(self.nodes[folder.index()].first_child), move |id| {
            listed(self.nodes[id.index()].next_sibling)
        })
        .map(|id| self.entry(id))
    }

    /// The folder holding an entry, or `None` for the root.
    pub fn parent(&self, id: EntryId) -> Option<EntryId> {
        (id != EntryId::ROOT).then(|| self.nodes[id.index()].parent)
    }

    /// The full path of an entry.
    pub fn path(&self, id: EntryId) -> PathBuf {
        let mut names: Vec<_> = self.with_ancestors(id).map(|id| self.name(id)).collect();
        names.reverse();
        names.into_iter().collect()
    }

    pub(crate) fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Adds entries to a folder and returns their ids, which follow on from
    /// the last one given out.
    pub(crate) fn add(
        &mut self,
        folder: EntryId,
        entries: &[NewEntry],
    ) -> impl Iterator<Item = EntryId> + use<> {
        let first = self.nodes.len() as u32;
        debug_assert!(
            self.nodes[folder.index()].unfinished > 0,
            "entries reported inside a finished folder"
        );
        let mut size = 0;
        let mut folders = 0;
        for entry in entries {
            let id = self.push(folder, entry);
            let parent = &mut self.nodes[folder.index()];
            let next = std::mem::replace(&mut parent.first_child, id);
            self.nodes[id.index()].next_sibling = next;
            size += entry.size;
            folders += u32::from(entry.kind == EntryKind::Folder);
        }
        self.nodes[folder.index()].unfinished += folders;
        let mut next = Some(folder);
        while let Some(id) = next {
            self.nodes[id.index()].size += size;
            next = self.parent(id);
        }
        (first..).map(EntryId)
    }

    pub(crate) fn mark_unreadable(&mut self, folder: EntryId, reason: Unreadable) {
        self.nodes[folder.index()].unreadable = Some(reason);
        let mut next = self.parent(folder);
        while let Some(id) = next {
            let node = &mut self.nodes[id.index()];
            if node.unreadable_inside {
                break;
            }
            node.unreadable_inside = true;
            next = self.parent(id);
        }
    }

    /// Records that a folder's own contents are all reported, which may finish
    /// the folders around it.
    pub(crate) fn end(&mut self, folder: EntryId) {
        let mut next = Some(folder);
        while let Some(id) = next {
            let node = &mut self.nodes[id.index()];
            debug_assert!(node.unfinished > 0, "folder ended twice");
            node.unfinished -= 1;
            if node.unfinished > 0 {
                break;
            }
            next = self.parent(id);
        }
    }

    fn push(&mut self, parent: EntryId, entry: &NewEntry) -> EntryId {
        let id = EntryId(u32::try_from(self.nodes.len()).expect("fewer than 2^32 entries"));
        let name = entry.name.as_bytes();
        let name_start = self.names.len();
        self.names.extend_from_slice(name);
        self.nodes.push(Node {
            size: entry.size,
            name_start,
            name_len: u32::try_from(name.len()).expect("names are short"),
            parent,
            first_child: EntryId::ROOT,
            next_sibling: EntryId::ROOT,
            unfinished: u32::from(entry.kind == EntryKind::Folder),
            kind: entry.kind,
            cloud_only: entry.cloud_only,
            unreadable: None,
            unreadable_inside: false,
        });
        id
    }

    fn name(&self, id: EntryId) -> &OsStr {
        let node = &self.nodes[id.index()];
        OsStr::from_bytes(&self.names[node.name_start..][..node.name_len as usize])
    }

    /// Whether an entry is `folder` or anywhere inside it.
    pub(crate) fn is_inside(&self, id: EntryId, folder: EntryId) -> bool {
        self.with_ancestors(id).any(|around| around == folder)
    }

    /// An entry, the folder holding it, and so on up to the root.
    pub(crate) fn with_ancestors(&self, id: EntryId) -> impl Iterator<Item = EntryId> {
        std::iter::successors(Some(id), |id| self.parent(*id))
    }
}
