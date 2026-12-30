//! Finding out which files git tracks, without running git.
//!
//! A repo lists its tracked files in its index. Reading that one file can't
//! change the repo, reach a server, or start a program that the repo's
//! settings name, as running git could. Whatever isn't understood counts as
//! tracked, so the worst a surprise can do is make an item careful.

pub(crate) mod index;

use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use rustix::fs::OFlags;

use crate::mac::Mac;
use crate::memo::Memo;
use index::Index;

/// The largest index that is read. Repos with a million files stay below it.
pub(crate) const INDEX_LIMIT: u64 = 256 << 20;

/// The longest `.git` file, which only holds a path.
pub(crate) const LINK_LIMIT: u64 = 64 << 10;

/// The repos met during a scan. Each index is read once, when first needed.
pub(crate) struct Repos<'a> {
    mac: &'a Mac,
    /// By the folder that holds `.git`.
    by_folder: Memo<Repo>,
}

/// What a folder's `.git` says.
enum Repo {
    /// There is none, or nothing is tracked.
    Nothing,
    Tracks(Index),
    Unknown,
}

impl<'a> Repos<'a> {
    pub(crate) fn new(mac: &'a Mac) -> Self {
        Self {
            mac,
            by_folder: Memo::default(),
        }
    }

    /// Whether the item at `path` is, holds, or might hold files tracked by a
    /// repo around it, even one that starts far above. A repo inside the item
    /// is for the caller to notice.
    ///
    /// `path` must not lead through symbolic links, and the current thread
    /// must have downloads forbidden.
    pub(crate) fn may_track(&self, path: &Path) -> bool {
        path.ancestors().skip(1).any(|folder| {
            let repo = self.by_folder.get(folder, || self.read(folder));
            match &*repo {
                Repo::Nothing => false,
                Repo::Tracks(index) => {
                    let inside = path.strip_prefix(folder).expect("an ancestor");
                    index.may_hold(inside.as_os_str().as_bytes())
                }
                Repo::Unknown => true,
            }
        })
    }

    fn read(&self, folder: &Path) -> Repo {
        self.try_read(folder).unwrap_or(Repo::Unknown)
    }

    fn try_read(&self, folder: &Path) -> io::Result<Repo> {
        let git = folder.join(".git");
        let kind = match git.symlink_metadata() {
            Ok(metadata) => metadata.file_type(),
            Err(error) if is_missing(&error) => return Ok(Repo::Nothing),
            Err(error) => return Err(error),
        };
        // Worktrees and submodules have a file that says where the rest is.
        let git = if kind.is_file() {
            match self.linked(folder, &git)? {
                Some(git) => git,
                None => return Ok(Repo::Unknown),
            }
        } else if kind.is_dir() {
            git
        } else {
            return Ok(Repo::Unknown);
        };
        // Without this it is no repo, or a damaged one.
        let head = read_file(&git.join("HEAD"), LINK_LIMIT)?;
        Ok(match read_file(&git.join("index"), INDEX_LIMIT) {
            Ok(bytes) => Index::parse(&bytes).map_or(Repo::Unknown, Repo::Tracks),
            // Either nothing was ever added, or the index got lost.
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if head.starts_with(b"ref: ") && has_no_commits(&git)? {
                    Repo::Nothing
                } else {
                    Repo::Unknown
                }
            }
            Err(error) => return Err(error),
        })
    }

    /// Reads a `.git` file, such as `gitdir: ../.git/modules/library`.
    fn linked(&self, folder: &Path, file: &Path) -> io::Result<Option<PathBuf>> {
        let path = linked_path(folder, &read_file(file, LINK_LIMIT)?);
        Ok(path.filter(|path| self.mac.is_local(path)))
    }
}

/// Where a `.git` file in `folder` says that the rest of the repo is.
pub(crate) fn linked_path(folder: &Path, content: &[u8]) -> Option<PathBuf> {
    let path = content.strip_prefix(b"gitdir: ")?;
    let path = path.strip_suffix(b"\n").unwrap_or(path);
    Some(folder.join(std::ffi::OsStr::from_bytes(path)))
}

/// Whether a repo is as `git init` leaves it, without a single branch or tag.
/// Never so for a worktree, which has a file saying where those are.
fn has_no_commits(git: &Path) -> io::Result<bool> {
    for file in ["packed-refs", "commondir"] {
        match git.join(file).symlink_metadata() {
            Err(error) if is_missing(&error) => {}
            _ => return Ok(false),
        }
    }
    for kind in git.join("refs").read_dir()? {
        if kind?.path().read_dir()?.next().is_some() {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(crate) fn is_missing(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

/// Reads an ordinary file of limited size. Fails for anything else, such as a
/// pipe, which could keep a reader waiting forever, or a path through a
/// symbolic link, which could lead to a server.
pub(crate) fn read_file(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let flags = OFlags::NOFOLLOW_ANY | OFlags::NONBLOCK;
    let file: File = OpenOptions::new()
        .read(true)
        .custom_flags(flags.bits() as i32)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > limit {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    // It may have grown since.
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(bytes)
}
