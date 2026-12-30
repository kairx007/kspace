use std::fs::{self, Metadata};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::{error, fmt, thread};

use crate::reporter::{NewEntry, Reporter};
use crate::scan::Scan;
use crate::tree::{EntryId, EntryKind, Unreadable};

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
/// This is a first version on one thread. It doesn't yet count hard links
/// once, recognise cloud-only entries, tell the reasons for unreadable folders
/// apart, stay on one disk, or split large folders into several reports,
/// and only notices a cancellation between folders.
pub fn scan(path: &Path) -> Result<Scan, StartError> {
    let failed = |source: io::Error| match source.kind() {
        io::ErrorKind::NotFound => StartError::NotFound(path.into()),
        _ => StartError::Other {
            path: path.into(),
            source,
        },
    };
    let root = fs::canonicalize(path).map_err(failed)?;
    let metadata = fs::symlink_metadata(&root).map_err(failed)?;
    if !metadata.is_dir() {
        return Err(StartError::NotAFolder(path.into()));
    }
    let (scan, reporter) = Scan::channel(&root, allocated(&metadata));
    thread::spawn(move || walk(root, &reporter));
    Ok(scan)
}

fn walk(root: PathBuf, reporter: &Reporter) {
    let mut folders = vec![(EntryId::ROOT, root)];
    while let Some((id, path)) = folders.pop() {
        if reporter.is_cancelled() {
            return;
        }
        match walk_folder(id, &path, &mut folders, reporter) {
            Ok(()) => reporter.folder_done(id),
            // Deleted since it was listed.
            Err(error) if error.kind() == io::ErrorKind::NotFound && id != EntryId::ROOT => {
                reporter.folder_done(id);
            }
            Err(error) => reporter.folder_unreadable(
                id,
                match error.kind() {
                    io::ErrorKind::PermissionDenied => Unreadable::Permission,
                    _ => Unreadable::Other,
                },
            ),
        }
    }
    reporter.finish(None);
}

/// Reports what is directly inside a folder and queues the folders among it.
fn walk_folder(
    id: EntryId,
    path: &Path,
    folders: &mut Vec<(EntryId, PathBuf)>,
    reporter: &Reporter,
) -> io::Result<()> {
    let mut entries = Vec::new();
    // Whatever can be read is still worth reporting after a failure.
    let mut result = Ok(());
    for item in fs::read_dir(path)? {
        match item.and_then(|item| new_entry(&item)) {
            Ok(entry) => entries.push(entry),
            // Deleted since it was listed.
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => result = Err(error),
        }
    }
    let inside: Vec<_> = entries
        .iter()
        .map(|entry| (entry.kind == EntryKind::Folder).then(|| path.join(&entry.name)))
        .collect();
    let ids = reporter.entries(id, entries);
    folders.extend(
        ids.into_iter()
            .zip(inside)
            .filter_map(|(id, path)| Some((id, path?))),
    );
    result
}

fn new_entry(item: &fs::DirEntry) -> io::Result<NewEntry> {
    let metadata = item.metadata()?;
    let kind = match metadata.file_type() {
        kind if kind.is_dir() => EntryKind::Folder,
        kind if kind.is_file() => EntryKind::File,
        kind if kind.is_symlink() => EntryKind::SymbolicLink,
        _ => EntryKind::Other,
    };
    Ok(NewEntry {
        name: item.file_name(),
        kind,
        size: allocated(&metadata),
        cloud_only: false,
    })
}

fn allocated(metadata: &Metadata) -> u64 {
    metadata.blocks() * 512
}
