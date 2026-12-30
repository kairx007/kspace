use std::collections::HashSet;
use std::fs::{self, Metadata};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::{error, fmt, thread};

use crate::cloud;
use crate::reporter::{NewEntry, Reporter};
use crate::scan::Scan;
use crate::tree::{EntryId, EntryKind, Unreadable};

/// How many folders are read at once, and so how many are held open.
const WORKERS: usize = 8;

/// The most entries in one report.
const BATCH: usize = 1_000;

/// Why a scan couldn't start. Its text is fit to show to the user.
#[derive(Debug)]
pub enum StartError {
    NotFound(PathBuf),
    NotAFolder(PathBuf),
    Other { path: PathBuf, source: io::Error },
}

impl fmt::Display for StartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(path) => write!(f, "{} doesn't exist", path.display()),
            Self::NotAFolder(path) => write!(f, "{} is not a folder", path.display()),
            Self::Other { path, source } => {
                write!(f, "{} can't be scanned: {source}", path.display())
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
/// It doesn't yet stay on one disk or tell the reasons for unreadable folders
/// apart.
pub fn scan(path: &Path) -> Result<Scan, StartError> {
    // On its own thread, because it must not download anything and the
    // caller's thread is not ours to restrict.
    let (scan, reporter, root) = thread::scope(|scope| {
        scope
            .spawn(|| start(path))
            .join()
            .expect("starting a scan doesn't panic")
    })?;
    thread::spawn(move || walk(root, &reporter, cloud::is_cloud_only));
    Ok(scan)
}

fn start(path: &Path) -> Result<(Scan, Reporter, PathBuf), StartError> {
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
    let metadata = fs::symlink_metadata(&root).map_err(failed)?;
    if !metadata.is_dir() {
        return Err(StartError::NotAFolder(path.into()));
    }
    if cloud::is_cloud_only(&metadata) {
        return Err(cloud_only());
    }
    let (scan, reporter) = Scan::channel(&root, allocated(&metadata));
    Ok((scan, reporter, root))
}

/// Scans everything inside `root`, returning once done or cancelled.
///
/// `is_cloud_only` is a parameter because macOS doesn't let tests create
/// entries that really are.
fn walk(root: PathBuf, reporter: &Reporter, is_cloud_only: impl Fn(&Metadata) -> bool + Sync) {
    let walk = Walk {
        reporter,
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
        reporter.finish(None);
    }
}

/// What the workers of one scan share.
struct Walk<'a, C> {
    reporter: &'a Reporter,
    is_cloud_only: C,
    folders: Folders,
    /// Device and inode of every file seen that has several hard links.
    linked: Mutex<HashSet<(u64, u64)>>,
}

impl<C: Fn(&Metadata) -> bool> Walk<'_, C> {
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
                // Deleted since it was listed.
                Err(error)
                    if error.kind() == io::ErrorKind::NotFound && folder.id != EntryId::ROOT =>
                {
                    self.reporter.folder_done(folder.id);
                }
                Err(error) => self.reporter.folder_unreadable(
                    folder.id,
                    match error.kind() {
                        io::ErrorKind::PermissionDenied => Unreadable::Permission,
                        _ => Unreadable::Other,
                    },
                ),
            }
        }
    }

    /// Reports what is directly inside a folder and queues the folders among
    /// it. Stops early if the scan is cancelled.
    fn read(&self, folder: &Folder) -> io::Result<()> {
        let mut entries = Vec::new();
        // Whatever can be read is still worth reporting after a failure.
        let mut result = Ok(());
        for item in fs::read_dir(&folder.path)? {
            if self.reporter.is_cancelled() {
                return Ok(());
            }
            match item.and_then(|item| self.new_entry(&item)) {
                Ok(entry) => entries.push(entry),
                // Deleted since it was listed.
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => result = Err(error),
            }
            if entries.len() == BATCH {
                self.report(folder, std::mem::take(&mut entries));
            }
        }
        self.report(folder, entries);
        result
    }

    fn report(&self, folder: &Folder, entries: Vec<NewEntry>) {
        if entries.is_empty() {
            return;
        }
        // Each folder's path, or `None` if it is cloud-only.
        let inside: Vec<_> = entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.kind == EntryKind::Folder)
            .map(|(index, entry)| {
                let path = (!entry.cloud_only).then(|| folder.path.join(&entry.name));
                (index, path)
            })
            .collect();
        let ids = self.reporter.entries(folder.id, entries);
        let mut found = Vec::new();
        for (index, path) in inside {
            let id = ids[index];
            match path {
                Some(path) => found.push(Folder { id, path }),
                None => self.reporter.folder_done(id),
            }
        }
        self.folders.add(found);
    }

    fn new_entry(&self, item: &fs::DirEntry) -> io::Result<NewEntry> {
        let metadata = item.metadata()?;
        let kind = match metadata.file_type() {
            kind if kind.is_dir() => EntryKind::Folder,
            kind if kind.is_file() => EntryKind::File,
            kind if kind.is_symlink() => EntryKind::SymbolicLink,
            _ => EntryKind::Other,
        };
        let counted = kind != EntryKind::Folder && metadata.nlink() > 1 && {
            let mut linked = self.linked.lock().expect("no panics while adding");
            !linked.insert((metadata.dev(), metadata.ino()))
        };
        Ok(NewEntry {
            name: item.file_name(),
            kind,
            size: if counted { 0 } else { allocated(&metadata) },
            cloud_only: (self.is_cloud_only)(&metadata),
        })
    }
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
    /// Taken from the end, which goes deep before wide and so keeps this short.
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
    fn next(&self, reporter: &Reporter) -> Option<Taken<'_>> {
        let mut state = self.lock();
        loop {
            if reporter.is_cancelled() {
                return None;
            }
            if let Some(folder) = state.waiting.pop() {
                state.reading += 1;
                return Some(Taken {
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
struct Taken<'a> {
    folder: Folder,
    folders: &'a Folders,
}

impl std::ops::Deref for Taken<'_> {
    type Target = Folder;

    fn deref(&self) -> &Folder {
        &self.folder
    }
}

impl Drop for Taken<'_> {
    fn drop(&mut self) {
        let mut state = self.folders.lock();
        state.reading -= 1;
        if state.reading == 0 {
            self.folders.changed.notify_all();
        }
    }
}

fn allocated(metadata: &Metadata) -> u64 {
    metadata.blocks() * 512
}

/// What can't be arranged or seen from outside: entries that count as
/// cloud-only, and what happens part-way through a folder.
#[cfg(test)]
mod tests {
    use std::fs::Permissions;
    use std::os::macos::fs::MetadataExt;
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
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
        walk(temp.path().into(), &reporter, |metadata| {
            metadata.st_flags() & STAND_IN != 0
        });
        scan.wait();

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
    fn every_thread_that_reads_the_disk_forbids_downloads() {
        let temp = tempfile::tempdir().unwrap();
        for folder in 0..50 {
            let folder = temp.path().join(folder.to_string());
            fs::create_dir(&folder).unwrap();
            files(&folder, 10);
        }
        let allowed = AtomicUsize::new(0);

        let (mut scan, reporter) = Scan::channel(temp.path(), 0);
        walk(temp.path().into(), &reporter, |_| {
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

        walk(temp.path().into(), &reporter, |_| {
            if read.fetch_add(1, Ordering::Relaxed) == 2_400 {
                let mut scan = scan.lock().unwrap();
                while scan.update() {}
                shown.store(scan.progress().items as usize, Ordering::Relaxed);
            }
            false
        });

        assert_eq!(shown.into_inner(), 2_000);
    }

    #[test]
    fn cancelling_stops_in_the_middle_of_a_folder() {
        let temp = tempfile::tempdir().unwrap();
        files(temp.path(), 500);
        let (scan, reporter) = Scan::channel(temp.path(), 0);
        let scan = Mutex::new(scan);
        let read = AtomicUsize::new(0);

        walk(temp.path().into(), &reporter, |_| {
            if read.fetch_add(1, Ordering::Relaxed) == 9 {
                scan.lock().unwrap().cancel();
            }
            false
        });

        assert_eq!(read.into_inner(), 10);
        assert_eq!(scan.into_inner().unwrap().state(), ScanState::Cancelled);
    }
}
