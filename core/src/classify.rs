//! Works out, while a scan runs, what is reclaimable, at which level, and how
//! old it is.
//!
//! Each folder being scanned has a [`Folder`], which gathers what is found
//! inside. Once everything inside has been scanned, it passes on to the folder
//! around it what matters there, and is gone. Only what git tracks is kept for
//! longer, as other items may be in the same repo.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use rustix::fs::Stat;

use crate::detector::{Candidate, Detection, Detector, Level};
use crate::detectors;
use crate::git::Repos;
use crate::mac::Mac;
use crate::memo::Memo;
use crate::outside;
use crate::places::Places;
use crate::protected::{Place, Protected};
use crate::reclaimable::Protection;
use crate::reporter::Reporter;
use crate::tree::{EntryId, EntryKind};

/// Nanoseconds since 1970. Smaller than any real time if nothing is known.
pub(crate) type Time = i64;
pub(crate) const UNKNOWN: Time = Time::MIN;

/// What the workers of one scan share to classify what they find.
pub(crate) struct Classifier<'a> {
    reporter: &'a Reporter,
    mac: &'a Mac,
    detectors: Vec<Box<dyn Detector>>,
    protected: Protected,
    places: Places,
    repos: Repos<'a>,
    /// The ages of projects that start above the scanned folder.
    outside: Memo<Time>,
    /// Whether to find out how old projects are that start above the scan.
    ages: bool,
}

/// A folder that isn't completely scanned yet, or any other entry that is an
/// item.
pub(crate) struct Folder {
    pub(crate) id: EntryId,
    /// Its full path, not leading through symbolic links.
    pub(crate) path: PathBuf,
    around: Option<Arc<Self>>,
    role: Role,
    place: Place,
    /// The folders inside that aren't complete, and one for the folder itself.
    unfinished: AtomicUsize,
    /// When a file that counts was last modified in here.
    modified: AtomicI64,
    /// When this or a folder inside was last changed, for an item's own age.
    /// Downloaded files often come with the time they were made, so theirs
    /// isn't enough.
    changed: AtomicI64,
    /// Whether something in here speaks against being safe.
    doubtful: AtomicBool,
    /// The items whose project this is.
    items: Mutex<Vec<EntryId>>,
}

enum Role {
    Ordinary,
    /// Reclaimable, in the detector's opinion.
    Item {
        detection: Detection,
        /// Whether the project's folder isn't part of the scan.
        project_outside: bool,
    },
    InsideItem,
    /// Neither searched for items nor part of a project's age. This is for
    /// what is protected with its contents, and for `.git`. In there, a folder
    /// called `target` is a branch. Editors and `git status` keep changing
    /// files there too, which says nothing about work on the project.
    LeftAlone,
}

/// An entry just listed.
pub(crate) struct Listed<'a> {
    pub(crate) id: EntryId,
    pub(crate) name: &'a OsStr,
    pub(crate) kind: EntryKind,
    /// `None` if it can't be looked at.
    pub(crate) stat: Option<Stat>,
    /// Whether what is inside will be read.
    pub(crate) open: bool,
}

impl<'a> Classifier<'a> {
    /// The current thread must have downloads forbidden.
    pub(crate) fn new(
        reporter: &'a Reporter,
        mac: &'a Mac,
        protected: Protected,
        places: Places,
    ) -> Self {
        Self {
            reporter,
            mac,
            detectors: detectors::all(),
            protected,
            places: places.with_all_paths(mac),
            repos: Repos::new(mac),
            outside: Memo::default(),
            ages: true,
        }
    }

    /// Leaves out the ages of projects around the scanned folder, which take
    /// long to find out and make no difference to a level.
    pub(crate) fn without_ages(self) -> Self {
        Self {
            ages: false,
            ..self
        }
    }

    /// Classifies the scanned folder itself, or an item of another kind.
    pub(crate) fn root(&self, path: PathBuf, kind: EntryKind) -> Arc<Folder> {
        let place = self.protected.locate(&path, self.mac);
        let protection = self.protected.protection(&place);
        if let Some(protection) = protection {
            self.reporter.protected(EntryId::ROOT, protection);
        }
        let detection = self.detect(&path, kind);
        // Whatever is in an item belongs to it, even if the scan starts
        // further down. Without evidence it may be no item at all, though.
        let inside_item = || {
            let mut around = path.ancestors().skip(1);
            around.any(|path| {
                let detection = self.detect(path, EntryKind::Folder);
                detection.is_some_and(|detection| detection.evidence.is_some())
            })
        };
        let in_repo_data = path.iter().any(is_repo_data);
        let role = if protection == Some(Protection::WithContents) || in_repo_data {
            Role::LeftAlone
        } else if inside_item() {
            Role::InsideItem
        } else if let Some(detection) = detection {
            self.item(EntryId::ROOT, &path, detection, None)
        } else {
            Role::Ordinary
        };
        let modified = rustix::fs::lstat(&path).map_or(UNKNOWN, |stat| modified(&stat));
        Arc::new(Folder::new(
            EntryId::ROOT,
            path,
            None,
            role,
            place,
            modified,
        ))
    }

    /// Classifies some of the entries directly inside `folder`, which have
    /// just been reported. Returns the folders to read among them.
    pub(crate) fn entries<'e>(
        &self,
        folder: &Arc<Folder>,
        entries: impl Iterator<Item = Listed<'e>>,
    ) -> Vec<Arc<Folder>> {
        let mut queue = Vec::new();
        let mut latest = UNKNOWN;
        let mut latest_folder = UNKNOWN;
        // One path for all, as most entries need theirs only for a moment.
        let mut path = folder.path.clone();
        let covered = self.protected.protection(&folder.place) == Some(Protection::WithContents);
        for entry in entries {
            let is_folder = entry.kind == EntryKind::Folder;
            let identity = entry.stat.filter(|_| is_folder);
            // A location of a Cache Check has its whole path for a name, which
            // also takes the place of `path` below.
            let place = if Path::new(entry.name).is_absolute() {
                self.protected.locate(Path::new(entry.name), self.mac)
            } else {
                self.protected.enter(&folder.place, entry.name, identity)
            };
            let protection = self.protected.protection(&place);
            if let (Some(protection), false) = (protection, covered) {
                self.reporter.protected(entry.id, protection);
            }
            path.push(entry.name);
            let role = self.role(folder, &entry, &path, protection);
            let time = entry.stat.map_or(UNKNOWN, |stat| modified(&stat));
            if matches!(role, Role::Ordinary | Role::InsideItem) && shows_work(entry.name) {
                let latest = if is_folder {
                    &mut latest_folder
                } else {
                    &mut latest
                };
                *latest = time.max(*latest);
            }
            if matches!(role, Role::InsideItem) && is_doubtful(&entry, &path) {
                folder.doubtful.store(true, Ordering::Relaxed);
            }
            let is_item = matches!(role, Role::Item { .. });
            if is_item || (is_folder && entry.open) {
                folder.unfinished.fetch_add(1, Ordering::Relaxed);
                let around = Some(Arc::clone(folder));
                let start = if is_item { time } else { UNKNOWN };
                let found = Folder::new(entry.id, path.clone(), around, role, place, start);
                if entry.open {
                    queue.push(Arc::new(found));
                } else {
                    // A file is known by now, but a folder left closed isn't.
                    self.finish(&Arc::new(found), !is_folder);
                }
            }
            path.pop();
        }
        folder.modified.fetch_max(latest, Ordering::Relaxed);
        folder.changed.fetch_max(latest_folder, Ordering::Relaxed);
        queue
    }

    fn role(
        &self,
        folder: &Arc<Folder>,
        entry: &Listed,
        path: &Path,
        protection: Option<Protection>,
    ) -> Role {
        match folder.role {
            Role::LeftAlone => Role::LeftAlone,
            Role::Item { .. } | Role::InsideItem => Role::InsideItem,
            Role::Ordinary => {
                if protection == Some(Protection::WithContents) || is_repo_data(entry.name) {
                    return Role::LeftAlone;
                }
                match self.detect(path, entry.kind) {
                    Some(detection) => self.item(entry.id, path, detection, Some(folder)),
                    None => Role::Ordinary,
                }
            }
        }
    }

    /// Reports an item and ties it to its project.
    fn item(
        &self,
        id: EntryId,
        path: &Path,
        mut detection: Detection,
        around: Option<&Arc<Folder>>,
    ) -> Role {
        // Shared caches have no project, and are fine to clear in there.
        // A project can have installed software in it, as a home folder does.
        if detection.project.is_some()
            && let Some(folder) = path.parent()
            && self.protected.is_software(folder, self.mac)
        {
            detection = detection.into_careful();
        }
        // Until everything inside has been seen, it is too early for "safe".
        self.reporter.detected(id, detection.clone().into_careful());
        let mut project_outside = false;
        if let Some(project) = &detection.project {
            let mut folders = std::iter::successors(around, |folder| folder.around.as_ref());
            match folders.find(|folder| folder.path == *project) {
                Some(folder) => folder
                    .items
                    .lock()
                    .expect("no panics while adding")
                    .push(id),
                None => project_outside = true,
            }
        }
        Role::Item {
            detection,
            project_outside,
        }
    }

    pub(crate) fn detect(&self, path: &Path, kind: EntryKind) -> Option<Detection> {
        let candidate = Candidate::new(path, kind).with_places(&self.places);
        self.detectors
            .iter()
            .find_map(|detector| detector.detect(&candidate))
            // Unlike other software, Homebrew's isn't even listed as careful.
            .filter(|_| !detectors::is_installed(path))
    }

    /// Call this once for each folder, after its entries have been classified.
    /// `complete` is false if there is, or may be, anything else in it.
    ///
    /// A folder for which this is never called, as when the scan is cancelled,
    /// keeps every item around it careful.
    pub(crate) fn finish(&self, folder: &Arc<Folder>, complete: bool) {
        if !complete {
            folder.doubtful.store(true, Ordering::Relaxed);
        }
        let mut next = Some(folder);
        while let Some(folder) = next {
            if folder.unfinished.fetch_sub(1, Ordering::AcqRel) > 1 {
                break;
            }
            self.conclude(folder);
            next = folder.around.as_ref();
        }
    }

    /// Reports what is known now that everything in a folder is, or passes it
    /// on to the folder around it.
    fn conclude(&self, folder: &Folder) {
        let modified = folder.modified.load(Ordering::Relaxed);
        let changed = folder.changed.load(Ordering::Relaxed);
        let doubtful = folder.doubtful.load(Ordering::Relaxed);
        match &folder.role {
            Role::Item {
                detection,
                project_outside,
            } => {
                if detection.level == Level::Safe
                    && !doubtful
                    && !self.reporter.is_cancelled()
                    && !self.repos.may_track(&folder.path)
                {
                    self.reporter.detected(folder.id, detection.clone());
                }
                match &detection.project {
                    None => self.report_modified(folder.id, modified.max(changed)),
                    Some(_) if !self.ages => {}
                    Some(project) if *project_outside => {
                        self.report_modified(folder.id, self.outside_modified(project));
                    }
                    // Its project reports it.
                    Some(_) => {}
                }
                // What only has the name of an item may be anyone's work.
                if let (None, Some(around)) = (&detection.evidence, &folder.around) {
                    around.modified.fetch_max(modified, Ordering::Relaxed);
                }
            }
            Role::InsideItem => {
                if let Some(around) = &folder.around {
                    if folder.path.file_name().is_some_and(shows_work) {
                        around.modified.fetch_max(modified, Ordering::Relaxed);
                        around.changed.fetch_max(changed, Ordering::Relaxed);
                    }
                    around.doubtful.fetch_or(doubtful, Ordering::Relaxed);
                }
            }
            Role::Ordinary => {
                let items = folder.items.lock().expect("no panics while adding");
                for &id in items.iter() {
                    self.report_modified(id, modified);
                }
                // A project inside another has its own age.
                if let (true, Some(around)) = (items.is_empty(), &folder.around) {
                    around.modified.fetch_max(modified, Ordering::Relaxed);
                }
            }
            Role::LeftAlone => {}
        }
    }

    /// When a project that starts above the scanned folder was modified.
    fn outside_modified(&self, project: &Path) -> Time {
        *self.outside.get(project, || {
            // A home folder, say, holds far more than a project. Reading it
            // could also make macOS ask for access to folders nobody chose.
            let place = self.protected.locate(project, self.mac);
            if self.protected.protection(&place).is_some() {
                return UNKNOWN;
            }
            let detect = |path: &Path, kind| self.detect(path, kind);
            outside::modified(project, self.mac, &detect, self.reporter).unwrap_or(UNKNOWN)
        })
    }

    fn report_modified(&self, id: EntryId, time: Time) {
        if time != UNKNOWN {
            let distance = Duration::from_nanos(time.unsigned_abs());
            let time = if time < 0 {
                SystemTime::UNIX_EPOCH - distance
            } else {
                SystemTime::UNIX_EPOCH + distance
            };
            self.reporter.modified(id, time);
        }
    }
}

impl Folder {
    fn new(
        id: EntryId,
        path: PathBuf,
        around: Option<Arc<Self>>,
        role: Role,
        place: Place,
        changed: Time,
    ) -> Self {
        Self {
            id,
            path,
            around,
            role,
            place,
            unfinished: AtomicUsize::new(1),
            modified: AtomicI64::new(UNKNOWN),
            changed: AtomicI64::new(changed),
            doubtful: AtomicBool::new(false),
            items: Mutex::default(),
        }
    }
}

/// Whether finding this inside an item speaks against the item being safe: a
/// repo, which may hold someone's work, or anything kept from being read.
fn is_doubtful(entry: &Listed, path: &Path) -> bool {
    is_repo_data(entry.name)
        || (entry.name == "HEAD" && is_in_bare_repo(path))
        || match entry.kind {
            EntryKind::Folder => !entry.open,
            EntryKind::SkippedDisk(_) => true,
            EntryKind::File | EntryKind::SymbolicLink | EntryKind::Other => false,
        }
}

pub(crate) fn is_repo_data(name: &OsStr) -> bool {
    name.eq_ignore_ascii_case(".git")
}

/// A repo without a working folder has directly inside what others have in
/// `.git`.
fn is_in_bare_repo(head: &Path) -> bool {
    ["objects", "refs"].iter().all(|name| {
        let folder = head.with_file_name(name).symlink_metadata();
        folder.is_ok_and(|folder| folder.is_dir())
    })
}

/// Whether changes to an entry of this name are a sign of work on a project,
/// and not of looking at it with an editor, git or the Finder.
pub(crate) fn shows_work(name: &OsStr) -> bool {
    !is_repo_data(name) && name != ".DS_Store"
}

pub(crate) fn modified(stat: &Stat) -> Time {
    stat.st_mtime
        .saturating_mul(1_000_000_000)
        .saturating_add(stat.st_mtime_nsec)
}
