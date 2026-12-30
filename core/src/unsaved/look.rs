use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Instant;

use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, Stat};
use rustix::io::Errno;

use super::{Result, Unclear};
use crate::disk::os_str;
use crate::mac::{Boundaries, Boundary, Mac};
use crate::places::{self, Resolved};
use crate::programs::Programs;

/// How to look at the disk without following links, entering other disks,
/// downloading anything or taking forever.
pub(super) struct Look<'a> {
    pub(super) mac: &'a Mac,
    pub(super) programs: &'a dyn Programs,
    /// `None` if git can't be used.
    pub(super) git: Option<&'a Path>,
    /// Where temporary folders go.
    pub(super) temp: &'a Path,
    pub(super) deadline: Instant,
    pub(super) is_cloud_only: fn(&Stat) -> bool,
}

pub(super) struct Entry {
    pub(super) name: OsString,
    pub(super) kind: Kind,
    /// Always there for folders, and for the rest if asked for.
    pub(super) stat: Option<Stat>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    File,
    Folder,
    Link,
    /// A folder that is on another disk, or only in the cloud.
    Closed,
    /// Holds nothing, such as a socket.
    Other,
}

impl Look<'_> {
    /// What is directly inside a folder. Fails with [`Errno::TIMEDOUT`] once
    /// the time is up.
    pub(super) fn list(
        &self,
        boundaries: &Boundaries,
        folder: &Path,
        with_stats: bool,
    ) -> rustix::io::Result<Vec<Entry>> {
        if self.is_late() {
            return Err(Errno::TIMEDOUT);
        }
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW_ANY;
        let mut items = Dir::new(rustix::fs::open(folder, flags, Mode::empty())?)?;
        let inside = boundaries.inside(folder);
        let mut entries = Vec::new();
        while let Some(item) = items.read() {
            let item = item?;
            let name = os_str(item.file_name());
            if name == "." || name == ".." {
                continue;
            }
            let boundary = inside.and_then(|inside| inside.get(name));
            if boundary.is_some_and(|boundary| *boundary != Boundary::Enter) {
                entries.push(Entry {
                    name: name.into(),
                    kind: Kind::Closed,
                    stat: None,
                });
                continue;
            }
            let mut file_type = item.file_type();
            let mut stat = None;
            if with_stats || matches!(file_type, FileType::Directory | FileType::Unknown) {
                let flags = AtFlags::SYMLINK_NOFOLLOW;
                match rustix::fs::statat(items.fd()?, item.file_name(), flags) {
                    Ok(found) => {
                        file_type = FileType::from_raw_mode(found.st_mode);
                        stat = Some(found);
                    }
                    // Deleted since it was listed.
                    Err(Errno::NOENT) => continue,
                    Err(errno) => return Err(errno),
                }
            }
            let is_closed =
                |stat: &Stat| !boundaries.covers(stat.st_dev) || (self.is_cloud_only)(stat);
            let kind = match file_type {
                FileType::RegularFile => Kind::File,
                FileType::Symlink => Kind::Link,
                FileType::Directory if stat.as_ref().is_some_and(is_closed) => Kind::Closed,
                FileType::Directory => Kind::Folder,
                _ => Kind::Other,
            };
            entries.push(Entry {
                name: name.into(),
                kind,
                stat,
            });
        }
        Ok(entries)
    }

    pub(super) fn is_late(&self) -> bool {
        Instant::now() >= self.deadline
    }

    /// The full path of something that exists on this Mac, without links.
    pub(super) fn resolve(&self, path: &Path) -> Result<PathBuf> {
        match places::resolve(path, self.mac) {
            Some(Resolved::Local(path)) => Ok(path),
            _ => Err(Unclear),
        }
    }
}
