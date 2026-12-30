use std::collections::HashSet;
use std::ffi::{CStr, OsStr};
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::{error, fmt, fs, io, thread};

use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, Stat};
use rustix::io::Errno;

use crate::check::{Environment, Locations};
use crate::classify::{Classifier, Folder, Listed};
use crate::cloud;
use crate::item::Identity;
use crate::mac::{Boundaries, Boundary, Mac};
use crate::places::Places;
use crate::protected::Protected;
use crate::reporter::{NewEntry, Reporter};
use crate::scan::Scan;
use crate::tree::{DiskKind, EntryId, EntryKind};

/// How many folders are read at once, and so how many are held open.
const WORKERS: usize = 8;

/// The most entries in one report.
const BATCH: usize = 1_000;

/// Why a scan couldn't start. Its text is fit to show to the user, once any
/// unprintable characters in the path are dealt with.
#[derive(Debug)]
pub enum StartError {
    NotFound(PathBuf),
    NotAFolder(PathBuf),
    Other { path: PathBuf, source: io::Error },
}

impl fmt::Display for StartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(path) => write!(f, "\"{}\" doesn't exist", path.display()),
            Self::NotAFolder(path) => write!(f, "\"{}\" is not a folder", path.display()),
            Self::Other { path, source } => {
                write!(f, "\"{}\" can't be scanned: {source}", path.display())
            }
        }
    }
}

impl error::Error for StartError {}

/// Starts scanning the folder at `path` in the background.
///
/// If `path` is a symbolic link, the folder it points to is scanned. Links
/// found inside are listed but never followed. A folder that exists but can't
/// be read still starts, and is reported as an unreadable root.
///
/// Nothing is ever downloaded: cloud-only folders inside are reported without
/// their contents, and scanning one directly fails to start.
///
/// The scan stays on the disk that holds `path`, and names the others it finds
/// attached inside. Scanning `/` covers the whole startup disk, and ends with
/// a [summary](Scan::summary).
pub fn scan(path: &Path) -> Result<Scan, StartError> {
    scan_on(path, Mac::read)
}

/// Like [`scan`], on a Mac that may be a pretend one.
pub(crate) fn scan_on(
    path: &Path,
    mac: impl FnOnce() -> io::Result<Mac> + Send,
) -> Result<Scan, StartError> {
    // On its own thread, because it must not download anything and the
    // caller's thread is not ours to restrict.
    let (scan, reporter, root, mac) = thread::scope(|scope| {
        scope
            .spawn(|| start(path, mac))
            .join()
            .expect("starting a scan doesn't panic")
    })?;
    thread::spawn(move || walk(root, &reporter, &mac, cloud::is_cloud_only));
    Ok(scan)
}

/// Classifies an item without looking at what is inside, apart from what tells
/// what it is. The result is a finished scan with nothing but the item. The
/// current thread must have downloads forbidden.
pub(crate) fn classify_alone(
    path: &Path,
    kind: EntryKind,
    environment: &Environment,
    mac: &Mac,
) -> Scan {
    let (mut scan, reporter) = Scan::channel(path, 0);
    let protected = Protected::read(mac);
    let places = Locations::find(environment, mac, &protected).places;
    let classifier = Classifier::new(&reporter, mac, protected, places).without_ages();
    let root = classifier.root(path.into(), kind);
    reporter.folder_done(EntryId::ROOT);
    classifier.finish(&root, true);
    reporter.finish(None);
    scan.wait();
    scan
}

fn start(
    path: &Path,
    mac: impl FnOnce() -> io::Result<Mac>,
) -> Result<(Scan, Reporter, PathBuf, Mac), StartError> {
    let other = |source| StartError::Other {
        path: path.into(),
        source,
    };
    let cloud_only = || other(io::Error::other("it is in the cloud and not downloaded"));
    let failed = |source: io::Error| match source.kind() {
        io::ErrorKind::NotFound => StartError::NotFound(path.into()),
        // Something on the way there is cloud-only.
        io::ErrorKind::Deadlock => cloud_only(),
        _ => other(source),
    };
    cloud::forbid_downloads().map_err(other)?;
    let root = fs::canonicalize(path).map_err(failed)?;
    let stat = rustix::fs::lstat(&root).map_err(|errno| failed(errno.into()))?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::Directory {
        return Err(StartError::NotAFolder(path.into()));
    }
    if cloud::is_cloud_only(&stat) {
        return Err(cloud_only());
    }
    let mac = mac().map_err(other)?;
    let (mut scan, reporter) = Scan::channel(&root, allocated(&stat));
    scan.identify_root(Identity::of(&stat));
    Ok((scan, reporter, root, mac))
}

/// Scans everything inside `root`, returning once done or cancelled. `root`
/// must not lead through symbolic links.
///
/// `is_cloud_only` is a parameter because macOS doesn't let tests create
/// entries that really are.
pub(crate) fn walk(
    root: PathBuf,
    reporter: &Reporter,
    mac: &Mac,
    is_cloud_only: impl Fn(&Stat) -> bool + Sync,
) {
    walk_from(root, Purpose::Folder, reporter, mac, is_cloud_only);
}

/// Like [`walk`], but for the folder at `root` as an item to delete.
pub(crate) fn walk_item(
    root: PathBuf,
    environment: &Environment,
    reporter: &Reporter,
    mac: &Mac,
    is_cloud_only: impl Fn(&Stat) -> bool + Sync,
) {
    let purpose = Purpose::Item(environment);
    walk_from(root, purpose, reporter, mac, is_cloud_only);
}

/// Like [`walk`], but for a Cache Check.
pub(crate) fn walk_caches(
    environment: &Environment,
    reporter: &Reporter,
    mac: &Mac,
    is_cloud_only: impl Fn(&Stat) -> bool + Sync,
) {
    let root = mac.root().to_path_buf();
    walk_from(
        root,
        Purpose::Caches(environment),
        reporter,
        mac,
        is_cloud_only,
    );
}

/// What a walk is for.
enum Purpose<'a> {
    Folder,
    /// The locations of developer caches, instead of what is inside the root.
    Caches(&'a Environment),
    /// Checking an item again, wherever it was found.
    Item(&'a Environment),
}

fn walk_from(
    root: PathBuf,
    purpose: Purpose,
    reporter: &Reporter,
    mac: &Mac,
    is_cloud_only: impl Fn(&Stat) -> bool + Sync,
) {
    let whole_mac = mac.is_root(&root) && matches!(purpose, Purpose::Folder);
    let boundaries = mac.boundaries(&root);
    // Classifying the root reads the disk, which the caller's thread may not
    // do without downloading.
    let prepared = thread::scope(|scope| {
        let prepare = scope.spawn(|| {
            cloud::forbid_downloads().ok()?;
            let protected = Protected::read(mac);
            let new = |protected, places| Classifier::new(reporter, mac, protected, places);
            let (classifier, locations) = match purpose {
                Purpose::Folder => {
                    let places = Places::usual(mac, &protected);
                    (new(protected, places), None)
                }
                Purpose::Caches(environment) => {
                    let mut locations = Locations::find(environment, mac, &protected);
                    let places = std::mem::take(&mut locations.places);
                    let classifier = new(protected, places);
                    let locations = locations.choose(&classifier);
                    (classifier, Some(locations))
                }
                Purpose::Item(environment) => {
                    let places = Locations::find(environment, mac, &protected).places;
                    (new(protected, places).without_ages(), None)
                }
            };
            let root = classifier.root(root, EntryKind::Folder);
            Some((classifier, root, locations))
        });
        prepare.join().expect("preparing a scan doesn't panic")
    });
    // The scan fails, because the reporter goes away without finishing it.
    let Some((classifier, root, locations)) = prepared else {
        return;
    };
    let walk = Walk {
        reporter,
        mac,
        boundaries,
        is_cloud_only,
        classifier,
        locations,
        folders: Folders::new(root),
        linked: Mutex::default(),
    };
    thread::scope(|scope| {
        for _ in 0..WORKERS {
            scope.spawn(|| walk.work());
        }
    });
    // Folders are left over if no worker was able to forbid downloads. The
    // scan then fails, because the reporter goes away without finishing it.
    if !reporter.is_cancelled() && walk.folders.lock().waiting.is_empty() {
        match whole_mac.then(|| mac.usage(&walk.boundaries)) {
            None => reporter.finish(None),
            Some(Ok(usage)) => reporter.finish(Some(usage)),
            // Without its summary, a scan of the whole Mac has failed too.
            Some(Err(_)) => {}
        }
    }
}

/// What the workers of one scan share.
struct Walk<'a, C> {
    reporter: &'a Reporter,
    mac: &'a Mac,
    boundaries: Boundaries,
    is_cloud_only: C,
    classifier: Classifier<'a>,
    /// What to report as being in the root, instead of what is there.
    locations: Option<Vec<PathBuf>>,
    folders: Folders,
    /// Device and inode of every file seen that has several hard links.
    linked: Mutex<HashSet<(i32, u64)>>,
}

impl<C: Fn(&Stat) -> bool> Walk<'_, C> {
    fn work(&self) {
        if cloud::forbid_downloads().is_err() {
            return;
        }
        while let Some(folder) = self.folders.next(self.reporter) {
            let result = self.read(&folder);
            if self.reporter.is_cancelled() {
                return;
            }
            // What is gone may only have been renamed.
            let complete = matches!(result, Ok(Read::Everything));
            match result {
                Ok(_) => self.reporter.folder_done(folder.id),
                // Deleted since it was listed, or replaced by something else.
                Err(Errno::NOENT | Errno::NOTDIR | Errno::LOOP) if folder.id != EntryId::ROOT => {
                    self.reporter.folder_done(folder.id);
                }
                Err(errno) => self
                    .reporter
                    .folder_unreadable(folder.id, self.mac.unreadable(errno, &folder.path)),
            }
            self.classifier.finish(&folder, complete);
        }
    }

    /// Reports what is directly inside a folder and queues the folders among
    /// it. Stops early if the scan is cancelled.
    fn read(&self, folder: &Arc<Folder>) -> rustix::io::Result<Read> {
        if let (EntryId::ROOT, Some(locations)) = (folder.id, &self.locations) {
            self.report(folder, self.locate(locations));
            return Ok(Read::Everything);
        }
        // Any link in the path took a folder's place after it was listed.
        // Refusing it keeps the scan inside the scanned folder.
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW_ANY;
        let opened: OwnedFd = rustix::fs::open(&folder.path, flags, Mode::empty())?;
        let mut items = Dir::new(opened)?;
        let boundaries = self.boundaries.inside(&folder.path);
        let mut entries = Vec::new();
        // Whatever can be read is still worth reporting after a failure.
        let mut result = Ok(Read::Everything);
        while let Some(item) = items.read() {
            if self.reporter.is_cancelled() {
                return Ok(Read::Partly);
            }
            let entry = item.and_then(|item| match item.file_name() {
                name if name == c"." || name == c".." => Ok(None),
                name => {
                    let boundary = boundaries.and_then(|inside| inside.get(os_str(name)));
                    self.visit(&items, name, boundary.unwrap_or(&Boundary::Enter))
                }
            });
            match entry {
                Ok(entry) => entries.extend(entry),
                // Deleted since it was listed.
                Err(Errno::NOENT) => result = result.and(Ok(Read::Partly)),
                Err(errno) => result = Err(errno),
            }
            if entries.len() == BATCH {
                self.report(folder, std::mem::take(&mut entries));
            }
        }
        self.report(folder, entries);
        result
    }

    fn report(&self, folder: &Arc<Folder>, found: Vec<Found>) {
        if found.is_empty() {
            return;
        }
        // Reporting takes the names, but classifying needs them too.
        let entries = found.iter().map(|found| found.entry.clone()).collect();
        let ids = self.reporter.entries(folder.id, entries);
        for (&id, found) in ids.iter().zip(&found) {
            if found.entry.kind == EntryKind::Folder && !found.open {
                self.reporter.folder_done(id);
            }
        }
        let listed = ids.into_iter().zip(&found).map(|(id, found)| Listed {
            id,
            name: &found.entry.name,
            kind: found.entry.kind,
            stat: found.stat,
            open: found.open,
        });
        self.folders.add(self.classifier.entries(folder, listed));
    }

    /// Looks at one entry. `None` if it belongs elsewhere in the tree.
    ///
    /// Beyond a boundary, even reading metadata could wait for a server or
    /// make macOS attach something, so the name has to do.
    fn visit(
        &self,
        folder: &Dir,
        name: &CStr,
        boundary: &Boundary,
    ) -> rustix::io::Result<Option<Found>> {
        if *boundary == Boundary::Enter {
            return self.look(folder, name).map(Some);
        }
        let kind = self.left_alone(boundary);
        Ok(kind.map(|kind| Found::unopened(os_str(name), kind)))
    }

    /// What to show for a folder that isn't entered. `None` for nothing.
    fn left_alone(&self, boundary: &Boundary) -> Option<EntryKind> {
        match boundary {
            Boundary::Enter | Boundary::Repeated => None,
            Boundary::Empty => Some(EntryKind::Folder),
            Boundary::Skip(kind) => Some(EntryKind::SkippedDisk(*kind)),
            Boundary::SkipDevice { device, otherwise } => {
                let kind = self.mac.disk_kind(device).unwrap_or(*otherwise);
                Some(EntryKind::SkippedDisk(kind))
            }
        }
    }

    /// Looks at the locations, which have their full paths for names. Leaves
    /// out what is inside another, or the same.
    fn locate(&self, locations: &[PathBuf]) -> Vec<Found> {
        let mut paths = Vec::new();
        let mut disks = Vec::new();
        for path in locations {
            match self.disk_around(path) {
                None => paths.push(path.as_path()),
                Some(disk) => disks.push(disk),
            }
        }
        // Compared by identity, as a folder can have several paths.
        let identity = |path: &Path| {
            let stat = rustix::fs::lstat(path).ok()?;
            Some((stat.st_dev, stat.st_ino))
        };
        let all: HashSet<_> = paths.iter().filter_map(|path| identity(path)).collect();
        // Looks only at the folders around it, as a disk may not answer.
        let is_inside = |path: &Path| {
            let mut around = path.ancestors().skip(1).filter_map(identity);
            around.any(|folder| all.contains(&folder))
        };
        let mut known = HashSet::new();
        let mut found = Vec::new();
        for path in paths {
            let Ok(stat) = rustix::fs::lstat(path) else {
                continue;
            };
            if known.insert((stat.st_dev, stat.st_ino)) && !is_inside(path) {
                found.push(self.found(path.as_os_str(), stat));
            }
        }
        let mut named = HashSet::new();
        for (path, boundary) in disks {
            if *boundary != Boundary::Empty
                && named.insert(path)
                && !is_inside(path)
                && let Some(kind) = self.left_alone(boundary)
            {
                found.push(Found::unopened(path.as_os_str(), kind));
            }
        }
        found
    }

    /// Where the disk is attached that holds a location, if it isn't scanned.
    fn disk_around<'p>(&self, path: &'p Path) -> Option<(&'p Path, &Boundary)> {
        let inside_root = path.ancestors().take_while(|path| !self.mac.is_root(path));
        let disks = inside_root.filter_map(|path| {
            let boundary = self
                .boundaries
                .inside(path.parent()?)?
                .get(path.file_name()?)?;
            let entered = matches!(boundary, Boundary::Enter | Boundary::Repeated);
            (!entered).then_some((path, boundary))
        });
        // The outermost counts, as in a scan on its way down.
        disks.last()
    }

    fn look(&self, folder: &Dir, name: &CStr) -> rustix::io::Result<Found> {
        let stat = rustix::fs::statat(folder.fd()?, name, AtFlags::SYMLINK_NOFOLLOW)?;
        Ok(self.found(os_str(name), stat))
    }

    fn found(&self, name: &OsStr, stat: Stat) -> Found {
        let kind = kind_of(FileType::from_raw_mode(stat.st_mode));
        if kind == EntryKind::Folder && !self.boundaries.covers(stat.st_dev) {
            return Found::unopened(name, EntryKind::SkippedDisk(DiskKind::Other));
        }
        let already_counted = kind != EntryKind::Folder && stat.st_nlink > 1 && {
            let mut linked = self.linked.lock().expect("no panics while adding");
            !linked.insert((stat.st_dev, stat.st_ino))
        };
        let cloud_only = (self.is_cloud_only)(&stat);
        Found {
            entry: NewEntry {
                name: name.into(),
                kind,
                size: if already_counted { 0 } else { allocated(&stat) },
                cloud_only,
                identity: Some(Identity::of(&stat)),
            },
            open: kind == EntryKind::Folder && !cloud_only,
            stat: Some(stat),
        }
    }
}

/// How much of a folder was read.
enum Read {
    Everything,
    /// Something was deleted or renamed meanwhile, or the scan was cancelled.
    Partly,
}

struct Found {
    entry: NewEntry,
    /// Whether to read what is inside.
    open: bool,
    /// `None` for something left alone.
    stat: Option<Stat>,
}

impl Found {
    /// Something left alone, known only by name.
    fn unopened(name: &OsStr, kind: EntryKind) -> Self {
        Self {
            entry: NewEntry {
                name: name.into(),
                kind,
                size: 0,
                cloud_only: false,
                identity: None,
            },
            open: false,
            stat: None,
        }
    }
}

pub(crate) fn os_str(name: &CStr) -> &OsStr {
    OsStr::from_bytes(name.to_bytes())
}

pub(crate) fn kind_of(file_type: FileType) -> EntryKind {
    match file_type {
        FileType::Directory => EntryKind::Folder,
        FileType::RegularFile => EntryKind::File,
        FileType::Symlink => EntryKind::SymbolicLink,
        _ => EntryKind::Other,
    }
}

/// The folders still to be read, shared between workers.
struct Folders {
    state: Mutex<FoldersState>,
    changed: Condvar,
}

struct FoldersState {
    /// Reading from the end, which goes deep before wide and so keeps this short.
    waiting: Vec<Arc<Folder>>,
    /// How many are being read, and might still add more.
    reading: usize,
}

impl Folders {
    fn new(root: Arc<Folder>) -> Self {
        Self {
            state: Mutex::new(FoldersState {
                waiting: vec![root],
                reading: 0,
            }),
            changed: Condvar::new(),
        }
    }

    /// Waits for a folder to read. `None` once there will be no more, or the
    /// scan is cancelled.
    fn next(&self, reporter: &Reporter) -> Option<Reading<'_>> {
        let mut state = self.lock();
        loop {
            if reporter.is_cancelled() {
                return None;
            }
            if let Some(folder) = state.waiting.pop() {
                state.reading += 1;
                return Some(Reading {
                    folder,
                    folders: self,
                });
            }
            if state.reading == 0 {
                return None;
            }
            state = self.changed.wait(state).expect("no panics while queueing");
        }
    }

    fn add(&self, found: Vec<Arc<Folder>>) {
        if !found.is_empty() {
            self.lock().waiting.extend(found);
            self.changed.notify_all();
        }
    }

    fn lock(&self) -> MutexGuard<'_, FoldersState> {
        self.state.lock().expect("no panics while queueing")
    }
}

/// A folder being read. Dropping it, even in a panic, says that it adds no
/// more, so that the other workers never wait for it in vain.
struct Reading<'a> {
    folder: Arc<Folder>,
    folders: &'a Folders,
}

impl std::ops::Deref for Reading<'_> {
    type Target = Arc<Folder>;

    fn deref(&self) -> &Arc<Folder> {
        &self.folder
    }
}

impl Drop for Reading<'_> {
    fn drop(&mut self) {
        let mut state = self.folders.lock();
        state.reading -= 1;
        if state.reading == 0 {
            self.folders.changed.notify_all();
        }
    }
}

pub(crate) fn allocated(stat: &Stat) -> u64 {
    stat.st_blocks.unsigned_abs() * 512
}

/// What can't be arranged or seen from outside: entries that count as
/// cloud-only, and what happens part-way through a folder.
#[cfg(test)]
mod tests {
    use std::fs::Permissions;
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
    use std::process::Command;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::detector::Level;
    use crate::mac::tests::bare;
    use crate::scan::ScanState;

    /// Only macOS can mark an entry cloud-only, so these tests put a harmless
    /// flag that anyone can set, "nodump", in its place. That macOS sets the
    /// real flag, and doesn't download anything, is not tested.
    const STAND_IN: u32 = 1;

    fn mark(path: &Path) {
        let chflags = Command::new("/usr/bin/chflags")
            .arg("nodump")
            .arg(path)
            .status()
            .unwrap();
        assert!(chflags.success());
    }

    fn files(folder: &Path, count: usize) {
        for number in 0..count {
            fs::write(folder.join(number.to_string()), "").unwrap();
        }
    }

    #[test]
    fn cloud_only_entries_are_listed_but_never_opened() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("folder");
        fs::create_dir(&folder).unwrap();
        fs::write(temp.path().join("file"), "").unwrap();
        fs::write(temp.path().join("local"), "").unwrap();
        mark(&folder);
        mark(&temp.path().join("file"));
        // Trying to open either would now fail and be reported.
        for name in ["folder", "file"] {
            fs::set_permissions(temp.path().join(name), Permissions::from_mode(0o000)).unwrap();
        }

        let (mut scan, reporter) = Scan::channel(temp.path(), 0);
        let root = fs::canonicalize(temp.path()).unwrap();
        walk(root.clone(), &reporter, &bare(&root), |stat| {
            stat.st_flags & STAND_IN != 0
        });
        scan.wait();
        // So that the temporary folder can be removed.
        fs::set_permissions(&folder, Permissions::from_mode(0o700)).unwrap();

        assert_eq!(scan.state(), ScanState::Finished);
        let tree = scan.tree();
        assert!(!tree.root().unreadable_inside);
        assert_eq!(tree.children(EntryId::ROOT).count(), 3);
        for entry in tree.children(EntryId::ROOT) {
            assert_eq!(entry.cloud_only, entry.name != "local");
            assert!(entry.finished);
            assert_eq!(entry.unreadable, None);
        }
    }

    /// Scans a project of which part is marked, and returns the level of its
    /// `node_modules`.
    fn level_with_marked(part: &str) -> Level {
        let temp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        fs::create_dir_all(root.join("node_modules/pad")).unwrap();
        fs::write(root.join("package.json"), "").unwrap();
        if !part.is_empty() {
            mark(&root.join(part));
        }
        let (mut scan, reporter) = Scan::channel(&root, 0);
        walk(root.clone(), &reporter, &bare(&root), |stat| {
            stat.st_flags & STAND_IN != 0
        });
        scan.wait();
        scan.reclaimable().next().unwrap().level
    }

    #[test]
    fn an_item_that_is_partly_in_the_cloud_is_careful() {
        assert_eq!(level_with_marked(""), Level::Safe);
        assert_eq!(level_with_marked("node_modules/pad"), Level::Careful);
        assert_eq!(level_with_marked("node_modules"), Level::Careful);
    }

    #[test]
    fn an_item_with_a_folder_renamed_meanwhile_is_careful() {
        let temp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        let listed = root.join("node_modules/pad");
        fs::create_dir_all(listed.join("lib")).unwrap();
        fs::write(root.join("package.json"), "").unwrap();
        let inode = fs::metadata(&listed).unwrap().ino();
        let (mut scan, reporter) = Scan::channel(&root, 0);

        walk(root.clone(), &reporter, &bare(&root), |stat| {
            // The scan has just seen it, and won't look for a new name.
            if stat.st_ino == inode && listed.exists() {
                fs::rename(&listed, root.join("node_modules/new")).unwrap();
            }
            false
        });
        scan.wait();

        assert_eq!(scan.state(), ScanState::Finished);
        assert_eq!(scan.reclaimable().next().unwrap().level, Level::Careful);
    }

    #[test]
    fn an_item_is_careful_until_everything_inside_is_scanned() {
        let temp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        fs::create_dir_all(root.join("node_modules/pad/lib")).unwrap();
        fs::write(root.join("package.json"), "").unwrap();
        fs::write(root.join("node_modules/pad/lib/last"), "x").unwrap();
        let last = root.join("node_modules/pad/lib/last");
        let last = fs::metadata(last).unwrap().ino();
        let (scan, reporter) = Scan::channel(&root, 0);
        let scan = Mutex::new(scan);

        walk(root.clone(), &reporter, &bare(&root), |stat| {
            if stat.st_ino == last {
                let mut scan = scan.lock().unwrap();
                while scan.update() {}
                assert_eq!(scan.reclaimable().next().unwrap().level, Level::Careful);
                scan.cancel();
            }
            false
        });

        let scan = scan.into_inner().unwrap();
        assert_eq!(scan.state(), ScanState::Cancelled);
        assert_eq!(scan.reclaimable().next().unwrap().level, Level::Careful);
    }

    #[test]
    fn a_folder_swapped_for_a_link_is_not_followed() {
        let elsewhere = tempfile::tempdir().unwrap();
        files(elsewhere.path(), 5);
        let temp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        let folder = root.join("folder");
        fs::create_dir(&folder).unwrap();

        let (mut scan, reporter) = Scan::channel(&root, 0);
        walk(root.clone(), &reporter, &bare(&root), |_| {
            // The scan has just seen a folder here, and goes on to open it.
            if folder.is_dir() && !folder.is_symlink() {
                fs::remove_dir(&folder).unwrap();
                symlink(elsewhere.path(), &folder).unwrap();
            }
            false
        });
        scan.wait();

        assert_eq!(scan.state(), ScanState::Finished);
        assert_eq!(scan.progress().items, 1);
    }

    #[test]
    fn every_thread_that_reads_the_disk_forbids_downloads() {
        let temp = tempfile::tempdir().unwrap();
        for folder in 0..50 {
            let folder = temp.path().join(folder.to_string());
            fs::create_dir(&folder).unwrap();
            files(&folder, 10);
        }
        let allowed = AtomicUsize::new(0);

        let (mut scan, reporter) = Scan::channel(temp.path(), 0);
        let root = fs::canonicalize(temp.path()).unwrap();
        walk(root.clone(), &reporter, &bare(&root), |_| {
            if !cloud::downloads_forbidden() {
                allowed.fetch_add(1, Ordering::Relaxed);
            }
            false
        });
        scan.wait();

        assert_eq!(scan.progress().items, 550);
        assert_eq!(allowed.into_inner(), 0);
        assert!(
            !cloud::downloads_forbidden(),
            "left the caller's thread alone"
        );
    }

    #[test]
    fn a_large_folder_shows_up_while_it_is_still_being_read() {
        let temp = tempfile::tempdir().unwrap();
        files(temp.path(), 2_500);
        let (scan, reporter) = Scan::channel(temp.path(), 0);
        let scan = Mutex::new(scan);
        let read = AtomicUsize::new(0);
        let shown = AtomicUsize::new(0);

        let root = fs::canonicalize(temp.path()).unwrap();
        walk(root.clone(), &reporter, &bare(&root), |_| {
            if read.fetch_add(1, Ordering::Relaxed) == 2_400 {
                let mut scan = scan.lock().unwrap();
                while scan.update() {}
                shown.store(scan.progress().items as usize, Ordering::Relaxed);
            }
            false
        });

        let shown = shown.into_inner();
        assert!(shown > 0 && shown < 2_500, "{shown} entries");
    }

    #[test]
    fn cancelling_stops_in_the_middle_of_a_folder() {
        let temp = tempfile::tempdir().unwrap();
        files(temp.path(), 500);
        let (scan, reporter) = Scan::channel(temp.path(), 0);
        let scan = Mutex::new(scan);
        let read = AtomicUsize::new(0);

        let root = fs::canonicalize(temp.path()).unwrap();
        walk(root.clone(), &reporter, &bare(&root), |_| {
            if read.fetch_add(1, Ordering::Relaxed) == 9 {
                scan.lock().unwrap().cancel();
            }
            false
        });

        let read = read.into_inner();
        assert!(read < 20, "{read} entries read");
        assert_eq!(scan.into_inner().unwrap().state(), ScanState::Cancelled);
    }
}
