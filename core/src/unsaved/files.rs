use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use rustix::fs::{FileType, Stat};

use super::look::{Kind, Look};
use super::store::{Store, Stores};
use super::{Result, Unclear, is_git};
use crate::deletion::UnsavedWork;
use crate::detector::{Candidate, Detector};
use crate::detectors;
use crate::git::index::{self, FILE, FOLDER, KIND, LINK, REPO};
use crate::git::{INDEX_LIMIT, is_missing, read_file};
use crate::mac::{Boundaries, Boundary};
use crate::places::Places;
use crate::protected::Protected;
use crate::tree::EntryKind;

/// The most ignored files to name for one repo.
const NAMES_LIMIT: usize = 100;

/// The longest path that macOS opens, in bytes.
const PATH_LIMIT: usize = 1024;

/// What is lost of the files in a working folder.
#[derive(Default)]
pub(super) struct Files {
    pub(super) uncommitted: u64,
    pub(super) untracked: u64,
    pub(super) ignored: Option<UnsavedWork>,
    /// Whether that is all there is.
    pub(super) complete: bool,
}

impl Files {
    /// How many files are staged that differ from what is committed.
    pub(super) fn staged(store: &Store, git_folder: &Path) -> Result<u64> {
        let (tracked, _) = read_index(store, git_folder)?;
        if tracked.is_empty() {
            // As in a repo without a working folder.
            return Ok(0);
        }
        let mut committed = committed(store, git_folder, None)?;
        let changed = tracked.iter().filter(|file| {
            let known = committed.remove(&file.path);
            file.mode & KIND != FOLDER && !file.is_as(known.as_ref())
        });
        Ok(changed.count() as u64)
    }
}

/// Which file something is, whatever the letter case and form of its name.
type Id = (i32, u64);

fn id(stat: &Stat) -> Id {
    (stat.st_dev, stat.st_ino)
}

/// A file that git tracks, as in the index.
struct Tracked {
    path: Vec<u8>,
    mode: u32,
    hash: Vec<u8>,
    changed: [u32; 2],
    modified: [u32; 2],
    inode: u32,
    size: u32,
    /// Whether it differs from any commit, whatever its hash.
    unfinished: bool,
    skipped: bool,
}

/// The mode and hash of a file.
type Version = (u32, Vec<u8>);

impl Tracked {
    fn is_as(&self, committed: Option<&Version>) -> bool {
        let same = |(mode, hash): &Version| *mode == self.mode && *hash == self.hash;
        !self.unfinished && committed.is_some_and(same)
    }

    /// Whether a file can't have changed since git last looked. `written` is
    /// when the index was. A file from the same moment may have changed again.
    fn is_untouched(&self, stat: &Stat, written: [u32; 2]) -> bool {
        self.changed == [stat.st_ctime as u32, stat.st_ctime_nsec as u32]
            && self.modified == modified(stat)
            && self.modified < written
            && self.inode == stat.st_ino as u32
            && self.size == stat.st_size as u32
    }
}

fn modified(stat: &Stat) -> [u32; 2] {
    [stat.st_mtime as u32, stat.st_mtime_nsec as u32]
}

/// The files that git tracks, and when the index was written.
fn read_index(store: &Store, git_folder: &Path) -> Result<(Vec<Tracked>, [u32; 2])> {
    let path = git_folder.join("index");
    let stat = match rustix::fs::lstat(&path) {
        Ok(stat) => stat,
        Err(errno) if is_missing(&errno.into()) => return Ok((Vec::new(), [0; 2])),
        Err(errno) => return Err(errno.into()),
    };
    let bytes = read_file(&path, INDEX_LIMIT)?;
    let mut tracked: Vec<Tracked> = Vec::new();
    index::read(&bytes, store.hash, &mut |entry| {
        if let Some(last) = tracked.last_mut()
            && last.path == entry.path
        {
            // Another side of the same conflict.
            last.unfinished = true;
            return;
        }
        tracked.push(Tracked {
            path: entry.path.into(),
            mode: entry.mode,
            hash: entry.hash.into(),
            changed: entry.changed,
            modified: entry.modified,
            inode: entry.inode,
            size: entry.size,
            unfinished: entry.in_conflict || entry.announced,
            skipped: entry.skipped,
        });
    })
    .ok_or(Unclear)?;
    Ok((tracked, modified(&stat)))
}

/// The files in the last commit, or only those at or in some paths.
fn committed(
    store: &Store,
    git_folder: &Path,
    paths: Option<&[&[u8]]>,
) -> Result<HashMap<Vec<u8>, Version>> {
    match store.commit(git_folder)? {
        Some(commit) => list(store, &commit, paths.unwrap_or_default()),
        None => Ok(HashMap::new()),
    }
}

/// The files in a commit or a stored folder.
fn list(store: &Store, tree: &str, paths: &[&[u8]]) -> Result<HashMap<Vec<u8>, Version>> {
    let arguments = [
        "--literal-pathspecs",
        "ls-tree",
        "-r",
        "-z",
        "--full-tree",
        tree,
        "--",
    ]
    .map(OsStr::new);
    let paths = paths.iter().map(|path| OsStr::from_bytes(path));
    let printed = store.git.run(arguments.into_iter().chain(paths))?;
    let mut files = HashMap::new();
    for line in printed.split(|&byte| byte == 0).filter(|l| !l.is_empty()) {
        // `100644 blob <hash>`, a tab and the path.
        let tab = line.iter().position(|&byte| byte == b'\t').ok_or(Unclear)?;
        let about = str::from_utf8(&line[..tab]).map_err(|_| Unclear)?;
        let mut words = about.split(' ');
        let mode = words
            .next()
            .and_then(|mode| u32::from_str_radix(mode, 8).ok());
        let hash = words.nth(1);
        let hash = hash.and_then(|hash| super::stand_in::from_hex(hash.as_bytes()));
        let version = (mode.ok_or(Unclear)?, hash.ok_or(Unclear)?);
        files.insert(line[tab + 1..].to_vec(), version);
    }
    Ok(files)
}

/// Looks for changed, untracked and ignored files.
pub(super) struct Finder<'s, 'a> {
    look: &'a Look<'a>,
    stores: &'s Stores<'a>,
    item: &'s Path,
    /// The repos in the item, which are looked into by themselves.
    nested: HashSet<PathBuf>,
    /// Whether the item is, or is in, a repo inside the one being looked at.
    pub(super) within_other: bool,
    recogniser: OnceCell<(Vec<Box<dyn Detector>>, Places)>,
}

impl<'s, 'a> Finder<'s, 'a> {
    pub(super) fn new(stores: &'s Stores<'a>, item: &'s Path, nested: HashSet<PathBuf>) -> Self {
        Self {
            look: stores.look,
            stores,
            item,
            nested,
            within_other: false,
            recogniser: OnceCell::new(),
        }
    }

    /// Looks at the files in a working folder, or only at those at or in the
    /// path `inside` it, which is then the item.
    pub(super) fn find(
        &self,
        store: &Store<'a>,
        working: &Path,
        git_folder: &Path,
        inside: &Path,
    ) -> Files {
        let mut search = Search {
            finder: self,
            store,
            working,
            inside,
            boundaries: self.look.mac.boundaries(working),
            folders: HashMap::new(),
            files: HashSet::new(),
            paths: HashSet::new(),
            found: Files {
                complete: true,
                ..Files::default()
            },
            ignored: Vec::new(),
        };
        let looked = search.tracked(git_folder).and_then(|()| {
            if self.within_other {
                return Ok(());
            }
            search.others()
        });
        search.found.complete &= looked.is_ok();
        search.finish()
    }

    /// Whether a detector recognises this, and has evidence. What only has the
    /// name of a reclaimable item could be anyone's work, so it counts too.
    fn is_surely_reclaimable(&self, path: &Path, kind: Kind) -> bool {
        let kind = match kind {
            Kind::Folder | Kind::Closed => EntryKind::Folder,
            Kind::Link => EntryKind::SymbolicLink,
            Kind::File => EntryKind::File,
            Kind::Other => EntryKind::Other,
        };
        let (detectors, places) = self.recogniser.get_or_init(|| {
            let mac = self.look.mac;
            let places = Places::usual(mac, &Protected::read(mac)).with_all_paths(mac);
            (detectors::all(), places)
        });
        let candidate = Candidate::new(path, kind).with_places(places);
        detectors::detect(detectors, &candidate).is_some_and(|found| found.evidence.is_some())
    }
}

struct Search<'s, 'a> {
    finder: &'s Finder<'s, 'a>,
    store: &'s Store<'a>,
    working: &'s Path,
    inside: &'s Path,
    boundaries: Boundaries,
    /// Folders by their paths in the index. `None` for those that are gone.
    folders: HashMap<Vec<u8>, Option<Id>>,
    /// The tracked files that exist.
    files: HashSet<Id>,
    paths: HashSet<Vec<u8>>,
    found: Files,
    ignored: Vec<PathBuf>,
}

/// Something that git doesn't track.
struct Other {
    /// Relative to the working folder.
    path: PathBuf,
    kind: Kind,
    /// Whether it is in a reclaimable item.
    in_reclaimable: bool,
}

impl Search<'_, '_> {
    fn finish(mut self) -> Files {
        self.ignored.sort_unstable();
        self.ignored.dedup();
        if !self.ignored.is_empty() {
            let more = self.ignored.len().saturating_sub(NAMES_LIMIT) as u64;
            self.ignored.truncate(NAMES_LIMIT);
            self.found.ignored = Some(UnsavedWork::Ignored {
                names: self.ignored,
                more,
            });
        }
        self.found
    }

    /// Finds tracked files that differ from the last commit. All flags with
    /// which git can be told to overlook some make no difference.
    fn tracked(&mut self, git_folder: &Path) -> Result<()> {
        let whole = self.inside.as_os_str().is_empty();
        let (tracked, written) = read_index(self.store, git_folder)?;
        if tracked.is_empty() && self.store.is_bare() {
            // This only leads to a repo without a working folder, so nothing is
            // missing, but nor are any files here saved in it.
            return Ok(());
        }
        let mut tracked = self.open_folders(tracked)?;
        if tracked.iter().any(|file| file.path.len() > PATH_LIMIT) {
            return Err(Unclear);
        }
        let mut spellings = HashSet::from([self.inside.as_os_str().as_bytes().to_vec()]);
        if !whole {
            let mut known = HashMap::new();
            let mut kept = Vec::new();
            for file in tracked {
                if let Some(spelling) = self.spelling(&file.path, &mut known)? {
                    spellings.insert(spelling);
                    kept.push(file);
                }
            }
            tracked = kept;
        }
        // Known before anything can fail, so that untracked files can be told.
        let mut present = Vec::new();
        for file in &tracked {
            let Ok(stat) = self.stat(&file.path) else {
                self.found.complete = false;
                present.push(None);
                continue;
            };
            if let Some(stat) = &stat {
                self.files.insert(id(stat));
                self.paths.insert(file.path.clone());
            }
            present.push(stat);
        }
        let spellings: Vec<_> = spellings.iter().map(Vec::as_slice).collect();
        let committed = committed(self.store, git_folder, (!whole).then_some(&spellings));
        let mut committed = committed.map_err(|_| self.found.complete = false).ok();
        let mut unsure = Vec::new();
        for (file, stat) in tracked.iter().zip(&present) {
            let known = committed.as_mut().map(|known| known.remove(&file.path));
            let is_committed = known.is_none_or(|known| file.is_as(known.as_ref()));
            let Some(stat) = stat else {
                // Nothing of it is in an item that is only a part of the repo.
                let is_changed = !file.skipped || !is_committed;
                self.found.uncommitted += u64::from(whole && is_changed);
                continue;
            };
            match self.compare(file, stat, written) {
                _ if !is_committed => self.found.uncommitted += 1,
                Compared::Same => {}
                Compared::Different => self.found.uncommitted += 1,
                Compared::Unsure => unsure.push((file, stat)),
                Compared::Unclear => self.found.complete = false,
            }
        }
        if whole {
            // Those that were removed from the index.
            self.found.uncommitted += committed.map_or(0, |rest| rest.len()) as u64;
        }
        match self.count_changed(&unsure) {
            Ok(changed) => self.found.uncommitted += changed,
            Err(Unclear) => self.found.complete = false,
        }
        Ok(())
    }

    /// Replaces the folders that an index can list without what is inside.
    fn open_folders(&self, tracked: Vec<Tracked>) -> Result<Vec<Tracked>> {
        let mut opened = Vec::with_capacity(tracked.len());
        for entry in tracked {
            if entry.mode & KIND != FOLDER {
                opened.push(entry);
                continue;
            }
            let tree: String = entry
                .hash
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            for (path, (mode, hash)) in list(self.store, &tree, &[])? {
                opened.push(Tracked {
                    path: [&entry.path, &b"/"[..], &path].concat(),
                    mode,
                    hash,
                    changed: [0; 2],
                    modified: [0; 2],
                    inode: 0,
                    size: 0,
                    unfinished: false,
                    skipped: true,
                });
            }
        }
        Ok(opened)
    }

    /// How the index writes the path of the item, if this file is at or in it.
    /// It can use other letter case, or another form of an accent.
    fn spelling(&self, file: &[u8], known: &mut HashMap<Vec<u8>, bool>) -> Result<Option<Vec<u8>>> {
        let inside = self.inside.as_os_str().as_bytes();
        let names = inside.split(|&byte| byte == b'/').count();
        let mut ends = file.iter().enumerate().filter(|(_, byte)| **byte == b'/');
        let end = ends.nth(names - 1).map_or(file.len(), |(end, _)| end);
        let start = &file[..end];
        if start == inside {
            return Ok(Some(start.into()));
        }
        if index::comparable(start) != index::comparable(inside) {
            return Ok(None);
        }
        let is_item = match known.get(start) {
            Some(&is_item) => is_item,
            None => {
                let identity = |path| rustix::fs::lstat(path).map(|stat| id(&stat));
                let found = identity(self.working.join(OsStr::from_bytes(start)));
                let is_item = match found {
                    Ok(found) => found == identity(self.finder.item.to_path_buf())?,
                    Err(errno) if is_missing(&errno.into()) => false,
                    Err(errno) => return Err(errno.into()),
                };
                known.insert(start.into(), is_item);
                is_item
            }
        };
        Ok(is_item.then(|| start.into()))
    }

    /// Looks at a tracked file. `None` if it is gone, or a folder on the way
    /// was replaced by a link.
    fn stat(&mut self, path: &[u8]) -> Result<Option<Stat>> {
        if self.finder.look.is_late() {
            return Err(Unclear);
        }
        let folder = path.iter().rposition(|&byte| byte == b'/');
        if self.folder(&path[..folder.unwrap_or(0)])?.is_none() {
            return Ok(None);
        }
        let full = self.working.join(OsStr::from_bytes(path));
        if self.is_elsewhere(&full) {
            return Err(Unclear);
        }
        match rustix::fs::lstat(&full) {
            Ok(stat) => Ok(Some(stat)),
            Err(errno) if is_missing(&errno.into()) => Ok(None),
            Err(errno) => Err(errno.into()),
        }
    }

    /// Looks at the folder of a tracked file.
    fn folder(&mut self, path: &[u8]) -> Result<Option<Id>> {
        if let Some(&known) = self.folders.get(path) {
            return Ok(known);
        }
        let stat = if path.is_empty() {
            Some(rustix::fs::lstat(self.working)?)
        } else {
            self.stat(path)?
        };
        let is_folder = |stat: &Stat| FileType::from_raw_mode(stat.st_mode) == FileType::Directory;
        let stat = stat.filter(is_folder);
        if let Some(stat) = &stat
            && (!self.boundaries.covers(stat.st_dev) || (self.finder.look.is_cloud_only)(stat))
        {
            return Err(Unclear);
        }
        let found = stat.as_ref().map(id);
        self.folders.insert(path.into(), found);
        Ok(found)
    }

    /// Whether another disk is attached at a path.
    fn is_elsewhere(&self, path: &Path) -> bool {
        let boundary = path.parent().and_then(|folder| {
            let inside = self.boundaries.inside(folder)?;
            inside.get(path.file_name()?)
        });
        boundary.is_some_and(|boundary| *boundary != Boundary::Enter)
    }

    /// Compares a file with what the index says about it.
    fn compare(&mut self, file: &Tracked, stat: &Stat, written: [u32; 2]) -> Compared {
        let kind = match FileType::from_raw_mode(stat.st_mode) {
            FileType::RegularFile => FILE,
            FileType::Symlink => LINK,
            FileType::Directory => REPO,
            _ => 0,
        };
        if kind != file.mode & KIND {
            return Compared::Different;
        }
        if kind == REPO {
            return self.compare_repo(file);
        }
        // Git only keeps whether the owner may execute a file.
        let is_program = |mode: u32| mode & 0o100 != 0;
        if kind == FILE
            && is_program(file.mode) != is_program(stat.st_mode.into())
            && self.store.has_modes()
        {
            Compared::Different
        } else if file.is_untouched(stat, written) {
            Compared::Same
        } else if (self.finder.look.is_cloud_only)(stat) {
            Compared::Unclear
        } else {
            Compared::Unsure
        }
    }

    /// Compares the commit that a submodule is at. What else is in there is
    /// for the check of that repo.
    fn compare_repo(&mut self, file: &Tracked) -> Compared {
        let path = self.working.join(OsStr::from_bytes(&file.path));
        // Files may have been put there without making it a repo.
        if self.folder(&file.path).is_err() {
            return Compared::Unclear;
        }
        if !self.inside.as_os_str().is_empty() {
            // Which commit that is stays known in the repo around it.
            return Compared::Same;
        }
        match self.finder.stores.commit_of(&path) {
            Ok(None) => Compared::Same,
            Ok(Some(commit)) if commit == file.hash => Compared::Same,
            Ok(Some(_)) => Compared::Different,
            Err(Unclear) => Compared::Unclear,
        }
    }

    /// How many of these files have other content than in the index.
    fn count_changed(&self, files: &[(&Tracked, &Stat)]) -> Result<u64> {
        let mut paths = Vec::with_capacity(files.len());
        for (number, (file, stat)) in files.iter().enumerate() {
            let path = self.working.join(OsStr::from_bytes(&file.path));
            let path = if file.mode & KIND == LINK {
                let target = std::fs::read_link(&path)?;
                self.store.git.copy_link(number, target.as_os_str())?
            } else {
                path
            };
            paths.push((path, stat.st_size as u64));
        }
        let hashes = self.store.git.hashes(&paths)?;
        let files = files.iter().zip(hashes);
        Ok(files.filter(|((file, _), hash)| file.hash != *hash).count() as u64)
    }

    /// Finds files that git doesn't track, ignored or not.
    fn others(&mut self) -> Result<()> {
        let mut others = Vec::new();
        self.check_rules_around()?;
        if self.inside.as_os_str().is_empty() {
            self.among_tracked(&mut others)?;
        } else {
            let stat = rustix::fs::lstat(self.finder.item)?;
            let in_reclaimable = self.reclaimable_around();
            let kind = match FileType::from_raw_mode(stat.st_mode) {
                FileType::RegularFile => Kind::File,
                FileType::Symlink => Kind::Link,
                FileType::Directory => Kind::Folder,
                _ => return Ok(()),
            };
            if kind == Kind::Folder && self.is_tracked_folder(&stat) {
                self.among_tracked(&mut others)?;
            } else if kind == Kind::Folder || !self.is_tracked(self.inside, &stat) {
                others.push(Other {
                    path: self.inside.into(),
                    kind,
                    in_reclaimable,
                });
            }
        }
        // One level at a time, as git takes many paths at once, and needn't be
        // asked about anything in an ignored folder.
        while !others.is_empty() {
            let paths: Vec<_> = others.iter().map(|other| other.path.clone()).collect();
            let ignored = self.store.git.ignored(self.working, &paths)?;
            let mut inside = Vec::new();
            for other in others {
                let path = self.working.join(&other.path);
                let in_reclaimable =
                    other.in_reclaimable || self.finder.is_surely_reclaimable(&path, other.kind);
                if ignored.contains(&other.path) {
                    if !in_reclaimable {
                        self.add_ignored(other);
                    }
                } else if other.kind == Kind::Folder {
                    if self.list(&other.path, in_reclaimable, &mut inside).is_err() {
                        self.found.complete = false;
                    }
                } else {
                    self.found.untracked += 1;
                }
            }
            others = inside;
        }
        Ok(())
    }

    /// Makes sure that git can read what it is told to ignore in the folders
    /// around the item.
    fn check_rules_around(&self) -> Result<()> {
        for folder in self.finder.item.ancestors().skip(1) {
            if !folder.starts_with(self.working) {
                break;
            }
            match rustix::fs::lstat(folder.join(".gitignore")) {
                Ok(stat) if (self.finder.look.is_cloud_only)(&stat) => return Err(Unclear),
                Ok(_) => {}
                Err(errno) if is_missing(&errno.into()) => {}
                Err(errno) => return Err(errno.into()),
            }
        }
        Ok(())
    }

    /// Whether the item is in a reclaimable one that is in the same repo.
    fn reclaimable_around(&self) -> bool {
        if self.inside.as_os_str().is_empty() {
            return false;
        }
        let around = self.finder.item.ancestors().skip(1);
        let mut around = around.take_while(|folder| *folder != self.working);
        around.any(|folder| self.finder.is_surely_reclaimable(folder, Kind::Folder))
    }

    fn is_tracked(&self, path: &Path, stat: &Stat) -> bool {
        // The same file can have another name, which then isn't tracked.
        let by_name = || self.paths.contains(path.as_os_str().as_bytes());
        self.files.contains(&id(stat)) && (stat.st_nlink == 1 || by_name())
    }

    /// Whether a folder holds tracked files, or is a submodule.
    fn is_tracked_folder(&self, stat: &Stat) -> bool {
        self.folders
            .values()
            .any(|folder| *folder == Some(id(stat)))
    }

    /// Adds what isn't tracked in the folders that hold tracked files.
    fn among_tracked(&mut self, others: &mut Vec<Other>) -> Result<()> {
        let tracked: HashSet<_> = self.folders.values().flatten().copied().collect();
        let mut waiting = vec![(self.inside.to_path_buf(), self.reclaimable_around())];
        while let Some((folder, in_reclaimable)) = waiting.pop() {
            let mut found = Vec::new();
            if self.list(&folder, in_reclaimable, &mut found).is_err() {
                self.found.complete = false;
                continue;
            }
            for other in found {
                let path = self.working.join(&other.path);
                let is_tracked = other.kind == Kind::Folder
                    && rustix::fs::lstat(&path).is_ok_and(|stat| tracked.contains(&id(&stat)));
                if is_tracked {
                    let in_reclaimable =
                        in_reclaimable || self.finder.is_surely_reclaimable(&path, Kind::Folder);
                    waiting.push((other.path, in_reclaimable));
                } else {
                    others.push(other);
                }
            }
        }
        Ok(())
    }

    /// Adds everything in a folder that is neither a tracked file nor another
    /// repo.
    fn list(&mut self, folder: &Path, in_reclaimable: bool, others: &mut Vec<Other>) -> Result<()> {
        let look = self.finder.look;
        let entries = look.list(&self.boundaries, &self.working.join(folder), true)?;
        for entry in entries {
            let path = folder.join(&entry.name);
            let stat = entry.stat.as_ref();
            // What the Finder leaves is nobody's work.
            if is_git(Some(&entry.name)) || entry.name == ".DS_Store" {
                continue;
            }
            if entry.name == ".gitignore" && stat.is_some_and(look.is_cloud_only) {
                return Err(Unclear);
            }
            match entry.kind {
                Kind::Closed => self.found.complete = false,
                Kind::Other => {}
                Kind::Folder if self.finder.nested.contains(&self.working.join(&path)) => {}
                Kind::File | Kind::Link if stat.is_some_and(|s| self.is_tracked(&path, s)) => {}
                kind => others.push(Other {
                    path,
                    kind,
                    in_reclaimable,
                }),
            }
        }
        Ok(())
    }

    fn add_ignored(&mut self, other: Other) {
        if other.kind != Kind::Folder {
            self.ignored.push(other.path);
            return;
        }
        match self.in_ignored(&other.path) {
            Ok(work) => self.ignored.extend(work.names),
            Err(Unclear) => {
                self.found.complete = false;
                self.ignored.push(other.path);
            }
        }
    }

    /// Names what is in an ignored folder: just the folder, unless something
    /// in there doesn't count.
    fn in_ignored(&mut self, folder: &Path) -> Result<Work> {
        let mut entries = Vec::new();
        self.list(folder, false, &mut entries)?;
        let full = self.working.join(folder);
        let nested = &self.finder.nested;
        let mut work = Work {
            names: Vec::new(),
            is_all: !nested.iter().any(|repo| repo.parent() == Some(&full)),
        };
        for entry in entries {
            let path = self.working.join(&entry.path);
            if self.finder.is_surely_reclaimable(&path, entry.kind) {
                work.is_all = false;
            } else if entry.kind == Kind::Folder {
                let inside = self.in_ignored(&entry.path)?;
                work.is_all &= inside.is_all;
                work.names.extend(inside.names);
            } else {
                work.names.push(entry.path);
            }
        }
        if work.is_all && !work.names.is_empty() {
            work.names = vec![folder.into()];
        }
        Ok(work)
    }
}

/// What counts in an ignored folder.
struct Work {
    names: Vec<PathBuf>,
    /// Whether everything in there does.
    is_all: bool,
}

enum Compared {
    Same,
    Different,
    /// Only reading it can tell.
    Unsure,
    Unclear,
}
