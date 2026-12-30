use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::detector::{Category, Detection, Evidence, Level};
use crate::tree::{Entry, EntryId, Tree};

/// How far the protection of an entry reaches.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Protection {
    /// Only the entry, as for the home folder.
    Itself,
    /// Everything inside too, as for macOS's own files.
    WithContents,
}

/// An item that a detector recognised, and what is known about it so far.
#[derive(Clone, Copy)]
pub struct Reclaimable<'a> {
    /// Its name, size, and whether everything inside has been scanned.
    pub entry: Entry<'a>,
    pub category: Category,
    /// Safe or careful, never protected.
    pub level: Level,
    /// Always there for a safe item.
    pub evidence: Option<&'a Evidence>,
    /// The project's folder, which may be outside the scanned folder. `None`
    /// for a shared cache, or an item that nothing ties to a project.
    pub project: Option<&'a Path>,
    /// When the project was last modified, leaving out reclaimable items
    /// inside it. For an item without a project, when the item itself was.
    /// `None` while unknown, and it may still get later until the scan ends.
    pub modified: Option<SystemTime>,
    tree: &'a Tree,
}

impl Reclaimable<'_> {
    /// The item's full path.
    pub fn path(&self) -> PathBuf {
        self.tree.path(self.entry.id)
    }
}

/// What makes some entries of a tree more than ordinary, careful ones. Kept
/// apart from the tree because they are few.
#[derive(Debug, Default)]
pub(crate) struct Levels {
    protected: BTreeMap<EntryId, Protection>,
    /// None is inside another, is protected, or holds anything protected.
    items: BTreeMap<EntryId, Item>,
}

#[derive(Debug)]
struct Item {
    detection: Detection,
    modified: Option<SystemTime>,
}

impl Levels {
    pub(crate) fn level(&self, tree: &Tree, id: EntryId) -> Level {
        if self.is_protected(tree, id) {
            return Level::Protected;
        }
        self.items
            .get(&id)
            .map_or(Level::Careful, |item| item.detection.level)
    }

    pub(crate) fn items<'a>(&'a self, tree: &'a Tree) -> impl Iterator<Item = Reclaimable<'a>> {
        self.items.iter().map(|(&id, item)| Reclaimable {
            entry: tree.entry(id),
            category: item.detection.category,
            level: item.detection.level,
            evidence: item.detection.evidence.as_ref(),
            project: item.detection.project.as_deref(),
            modified: item.modified,
            tree,
        })
    }

    pub(crate) fn detect(&mut self, tree: &Tree, id: EntryId, detection: Detection) {
        if let Some(item) = self.items.get_mut(&id) {
            item.detection = detection;
            return;
        }
        let inside_item = tree
            .with_ancestors(id)
            .any(|around| self.items.contains_key(&around));
        let holds_protected = self
            .protected
            .range(id..)
            .any(|(&inside, _)| tree.is_inside(inside, id));
        if inside_item || holds_protected || self.is_protected(tree, id) {
            return;
        }
        self.remove_inside(tree, id);
        let item = Item {
            detection,
            modified: None,
        };
        self.items.insert(id, item);
    }

    pub(crate) fn modify(&mut self, id: EntryId, time: SystemTime) {
        if let Some(item) = self.items.get_mut(&id) {
            item.modified = item.modified.max(Some(time));
        }
    }

    pub(crate) fn protect(&mut self, tree: &Tree, id: EntryId, protection: Protection) {
        let known = self.protected.entry(id).or_insert(protection);
        *known = protection.max(*known);
        for around in tree.with_ancestors(id) {
            self.items.remove(&around);
        }
        if protection == Protection::WithContents {
            self.remove_inside(tree, id);
        }
    }

    pub(crate) fn any_protected(&self) -> Option<EntryId> {
        self.protected.keys().next().copied()
    }

    fn is_protected(&self, tree: &Tree, id: EntryId) -> bool {
        self.protected.contains_key(&id)
            || tree
                .with_ancestors(id)
                .any(|around| self.protected.get(&around) == Some(&Protection::WithContents))
    }

    fn remove_inside(&mut self, tree: &Tree, folder: EntryId) {
        // Entries get their ids after the folder they are in, so usually there
        // is little to check.
        let inside: Vec<_> = self
            .items
            .range(folder..)
            .map(|(&id, _)| id)
            .filter(|&id| tree.is_inside(id, folder))
            .collect();
        for id in inside {
            self.items.remove(&id);
        }
    }
}
