use std::collections::HashSet;
use std::ffi::{CStr, OsStr};
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::{error, fmt, fs, io, thread};

use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, Stat};
use rustix::io::Errno;

use crate::cloud;
use crate::mac::{Boundaries, Boundary, Mac};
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
    // On its own thread, because it must not download anything and the
    // caller's thread is not ours to restrict.
    let (scan, reporter, root, mac) = thread::scope(|scope| {
        scope
            .spawn(|| start(path))
            .join()
            .expect("starting a scan doesn't panic")
    })?;
    thread::spawn(move || walk(root, &reporter, &mac, cloud::is_cloud_only));
    Ok(scan)
}

fn start(path: &Path) -> Result<(Scan, Reporter, PathBuf, Mac), StartError> {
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
    let mac = Mac::read().map_err(other)?;
    let (scan, reporter) = Scan::channel(&root, allocated(&stat));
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
    let whole_mac = mac.is_root(&root);
    let walk = Walk {
        reporter,
        mac,
        boundaries: mac.boundaries(&root),
        is_cloud_only,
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
            match result {
                Ok(()) => self.reporter.folder_done(folder.id),
                // Deleted since it was listed, or replaced by something else.
                Err(Errno::NOENT | Errno::NOTDIR | Errno::LOOP) if folder.id != EntryId::ROOT => {
                    self.reporter.folder_done(folder.id);
                }
                Err(errno) => self
                    .reporter
                    .folder_unreadable(folder.id, self.mac.unreadable(errno, &folder.path)),
            }
        }
    }

    /// Reports what is directly inside a folder and queues the folders among
    /// it. Stops early if the scan is cancelled.
    fn read(&self, folder: &Folder) -> rustix::io::Result<()> {
        // Any link in the path took a folder's place after it was listed.
        // Refusing it keeps the scan inside the scanned folder.
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW_ANY;
        let opened: OwnedFd = rustix::fs::open(&folder.path, flags, Mode::empty())?;
        let mut items = Dir::new(opened)?;
        let boundaries = self.boundaries.inside(&folder.path);
        let mut entries = Vec::new();
        // Whatever can be read is still worth reporting after a failure.
        let mut result = Ok(());
        while let Some(item) = items.read() {
            if self.reporter.is_cancelled() {
                return Ok(());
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
                Err(Errno::NOENT) => {}
                Err(errno) => result = Err(errno),
            }
            if entries.len() == BATCH {
                self.report(folder, std::mem::take(&mut entries));
            }
        }
        self.report(folder, entries);
        result
    }

    fn report(&self, folder: &Folder, found: Vec<Found>) {
        if found.is_empty() {
            return;
        }
        let (entries, opens): (Vec<_>, Vec<_>) = found
            .into_iter()
            .map(|found| (found.entry, found.open))
            .unzip();
        // Each folder's path, or `None` if it isn't to be opened.
        let inside: Vec<_> = entries
            .iter()
            .zip(opens)
            .enumerate()
            .filter(|(_, (entry, _))| entry.kind == EntryKind::Folder)
            .map(|(index, (entry, open))| (index, open.then(|| folder.path.join(&entry.name))))
            .collect();
        let ids = self.reporter.entries(folder.id, entries);
        let mut queue = Vec::new();
        for (index, path) in inside {
            let id = ids[index];
            match path {
                Some(path) => queue.push(Folder { id, path }),
                None => self.reporter.folder_done(id),
            }
        }
        self.folders.add(queue);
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
        let kind = match boundary {
            Boundary::Enter => return self.look(folder, name).map(Some),
            Boundary::Repeated => return Ok(None),
            Boundary::Empty => EntryKind::Folder,
            Boundary::Skip(kind) => EntryKind::SkippedDisk(*kind),
            Boundary::SkipDevice { device, otherwise } => {
                EntryKind::SkippedDisk(self.mac.disk_kind(device).unwrap_or(*otherwise))
            }
        };
        Ok(Some(Found::unopened(name, kind)))
    }

    fn look(&self, folder: &Dir, name: &CStr) -> rustix::io::Result<Found> {
        let stat = rustix::fs::statat(folder.fd()?, name, AtFlags::SYMLINK_NOFOLLOW)?;
        let kind = match FileType::from_raw_mode(stat.st_mode) {
            FileType::Directory => EntryKind::Folder,
            FileType::RegularFile => EntryKind::File,
            FileType::Symlink => EntryKind::SymbolicLink,
            _ => EntryKind::Other,
        };
        if kind == EntryKind::Folder && !self.boundaries.covers(stat.st_dev) {
            return Ok(Found::unopened(
                name,
                EntryKind::SkippedDisk(DiskKind::Other),
            ));
        }
        let already_counted = kind != EntryKind::Folder && stat.st_nlink > 1 && {
            let mut linked = self.linked.lock().expect("no panics while adding");
            !linked.insert((stat.st_dev, stat.st_ino))
        };
        let cloud_only = (self.is_cloud_only)(&stat);
        Ok(Found {
            entry: NewEntry {
                name: os_str(name).into(),
                kind,
                size: if already_counted { 0 } else { allocated(&stat) },
                cloud_only,
            },
            open: kind == EntryKind::Folder && !cloud_only,
        })
    }
}

struct Found {
    entry: NewEntry,
    /// Whether to read what is inside.
    open: bool,
}

impl Found {
    /// Something left alone, known only by name.
    fn unopened(name: &CStr, kind: EntryKind) -> Self {
        Self {
            entry: NewEntry {
                name: os_str(name).into(),
                kind,
                size: 0,
                cloud_only: false,
            },
            open: false,
        }
    }
}

fn os_str(name: &CStr) -> &OsStr {
    OsStr::from_bytes(name.to_bytes())
}

struct Folder {
    id: EntryId,
    path: PathBuf,
}

/// The folders still to be read, shared between workers.
struct Folders {
    state: Mutex<FoldersState>,
    changed: Condvar,
}

struct FoldersState {
    /// Reading from the end, which goes deep before wide and so keeps this short.
    waiting: Vec<Folder>,
    /// How many are being read, and might still add more.
    reading: usize,
}

impl Folders {
    fn new(root: PathBuf) -> Self {
        Self {
            state: Mutex::new(FoldersState {
                waiting: vec![Folder {
                    id: EntryId::ROOT,
                    path: root,
                }],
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

    fn add(&self, found: Vec<Folder>) {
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
    folder: Folder,
    folders: &'a Folders,
}

impl std::ops::Deref for Reading<'_> {
    type Target = Folder;

    fn deref(&self) -> &Folder {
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

fn allocated(stat: &Stat) -> u64 {
    stat.st_blocks.unsigned_abs() * 512
}

/// What can't be arranged or seen from outside: entries that count as
/// cloud-only, and what happens part-way through a folder.
#[cfg(test)]
mod tests {
    use std::fs::Permissions;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::process::Command;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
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
