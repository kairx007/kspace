use std::borrow::Cow;
use std::ffi::OsStr;
use std::fmt;
use std::fs::{DirEntry, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::places::{Places, Tool};
use crate::tree::EntryKind;

/// See <https://bford.info/cachedir/>.
pub(crate) const CACHE_TAG: &str = "CACHEDIR.TAG";

/// How careful to be with an item, from the least strict to the strictest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Level {
    /// Can be rebuilt or downloaded again, and evidence confirms what it is.
    Safe,
    /// Anything that is neither safe nor protected.
    Careful,
    /// Never deleted.
    Protected,
}

/// A kind of reclaimable item. Whoever detects it defines it, so there is no
/// list of categories anywhere. Two with the same name are the same category.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Category {
    name: &'static str,
}

impl Category {
    /// `name` is shown to the user, such as "JavaScript dependencies".
    pub const fn new(name: &'static str) -> Self {
        Self { name }
    }

    pub fn name(self) -> &'static str {
        self.name
    }
}

/// What confirmed what an item is, in a few words for the user, such as
/// "package.json". The item's name alone is not evidence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Evidence(Cow<'static, str>);

impl Evidence {
    pub fn new(found: impl Into<Cow<'static, str>>) -> Self {
        Self(found.into())
    }
}

impl fmt::Display for Evidence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(&self.0)
    }
}

/// What a detector says about an item it recognised. It can't be safe without
/// evidence, and is never protected.
#[derive(Clone, Debug)]
pub struct Detection {
    pub(crate) category: Category,
    pub(crate) level: Level,
    pub(crate) evidence: Option<Evidence>,
    pub(crate) project: Option<PathBuf>,
}

impl Detection {
    pub fn safe(category: Category, evidence: Evidence) -> Self {
        Self {
            category,
            level: Level::Safe,
            evidence: Some(evidence),
            project: None,
        }
    }

    /// For an item without evidence, or whose category is never safe.
    pub fn careful(category: Category, evidence: Option<Evidence>) -> Self {
        Self {
            category,
            level: Level::Careful,
            evidence,
            project: None,
        }
    }

    /// Names the project the item belongs to: the nearest folder whose
    /// evidence identifies it. Shared caches have none.
    pub fn in_project(self, folder: impl Into<PathBuf>) -> Self {
        Self {
            project: Some(folder.into()),
            ..self
        }
    }

    /// The same item, but careful because of something the detector doesn't
    /// know, such as files inside that are tracked by git.
    pub fn into_careful(self) -> Self {
        Self {
            level: Level::Careful,
            ..self
        }
    }
}

/// Knows how to recognise one category of reclaimable items.
///
/// Several threads use the same detector at once. It may look at the disk
/// around a candidate, but never changes anything.
pub trait Detector: Send + Sync {
    /// `None` if the candidate isn't of this category. One that only has the
    /// right name is careful.
    fn detect(&self, candidate: &Candidate) -> Option<Detection>;
}

/// Something found on the disk that a detector might recognise.
///
/// Its surroundings are looked up when asked for, not taken from what was
/// listed so far, because evidence may be listed after the item.
#[derive(Clone, Copy, Debug)]
pub struct Candidate<'a> {
    path: &'a Path,
    /// Kept because every detector asks for it, for every entry of a scan.
    name: &'a OsStr,
    kind: EntryKind,
    /// `None` if nothing is known about places.
    places: Option<&'a Places>,
}

impl<'a> Candidate<'a> {
    /// `path` is the full path, not leading through symbolic links.
    pub fn new(path: &'a Path, kind: EntryKind) -> Self {
        Self {
            path,
            name: path.file_name().unwrap_or_default(),
            kind,
            places: None,
        }
    }

    pub(crate) fn with_places(self, places: &'a Places) -> Self {
        Self {
            places: Some(places),
            ..self
        }
    }

    pub fn path(&self) -> &'a Path {
        self.path
    }

    pub fn name(&self) -> &'a OsStr {
        self.name
    }

    /// A file or symbolic link can have the name of a folder that is
    /// reclaimable, so check this too.
    pub fn kind(&self) -> EntryKind {
        self.kind
    }

    /// Whether this is a folder of exactly this name.
    pub fn is_folder_named(&self, name: &str) -> bool {
        self.kind == EntryKind::Folder && self.name == name
    }

    /// The folder holding the candidate.
    pub fn folder(&self) -> &'a Path {
        self.path.parent().unwrap_or(self.path)
    }

    /// Whether the same folder holds a file of this name. Folders and symbolic
    /// links don't count.
    pub fn has_file_beside(&self, name: &str) -> bool {
        is_file(&self.path.with_file_name(name))
    }

    /// Whether the candidate is a folder that directly holds a file of this
    /// name. Folders and symbolic links don't count.
    pub fn has_file_inside(&self, name: &str) -> bool {
        self.kind == EntryKind::Folder && is_file(&self.path.join(name))
    }

    /// Whether the candidate is a folder that directly holds something, and
    /// only what `expected` accepts. What the Finder leaves doesn't count.
    pub(crate) fn holds_only(&self, expected: impl Fn(&DirEntry) -> bool) -> bool {
        let Ok(entries) = self.path.read_dir() else {
            return false;
        };
        let mut found = false;
        for entry in entries {
            match entry {
                Ok(entry) if entry.file_name() == ".DS_Store" => {}
                Ok(entry) if expected(&entry) => found = true,
                _ => return false,
            }
        }
        found
    }

    /// Whether the candidate is a folder that directly holds a folder of this
    /// name. Symbolic links don't count.
    pub fn has_folder_inside(&self, name: &str) -> bool {
        let inside = || self.path.join(name).symlink_metadata();
        self.kind == EntryKind::Folder && inside().is_ok_and(|metadata| metadata.is_dir())
    }

    /// Whether the candidate is a folder with the file that many tools leave in
    /// their caches, and `tool` says in it that it was the one.
    pub(crate) fn is_tagged_by(&self, tool: &str) -> bool {
        let tag = read_mark(&self.path.join(CACHE_TAG)).unwrap_or_default();
        let text = String::from_utf8_lossy(&tag);
        self.kind == EntryKind::Folder && text.contains(&format!("created by {tool}"))
    }

    /// Whether this is directly inside a folder in which every program keeps a
    /// cache of its own, such as `~/Library/Caches`.
    pub(crate) fn is_app_cache(&self) -> bool {
        // Compared as text, because this is asked for every entry of a scan.
        let folder = self.folder().as_os_str();
        let mut general = self.places.iter().flat_map(|places| &places.general);
        general.any(|general| general.as_os_str() == folder)
    }

    /// Whether this is a folder that a variable, or a link in the usual place,
    /// says is this tool's cache. It may have any name, and hold anything.
    pub(crate) fn is_named_cache(&self, tool: Tool) -> bool {
        let mut named = self.places.iter().flat_map(|places| &places.named);
        self.kind == EntryKind::Folder
            && named
                .any(|(whose, named)| *whose == tool && named.as_os_str() == self.path.as_os_str())
    }
}

/// The start of a file that a tool leaves as a mark, which is never long.
/// `None` if there is no such file, or it can't be read.
pub(crate) fn read_mark(path: &Path) -> Option<Vec<u8>> {
    const LIMIT: u64 = 64 * 1024;
    if !is_file(path) {
        return None;
    }
    let mut text = Vec::new();
    let file = File::open(path).ok()?;
    file.take(LIMIT).read_to_end(&mut text).ok()?;
    Some(text)
}

/// Folders and symbolic links don't count.
pub(crate) fn is_file(path: &Path) -> bool {
    path.symlink_metadata()
        .is_ok_and(|metadata| metadata.is_file())
}
