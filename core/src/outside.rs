//! The age of a project whose folder is above the scanned one.

use std::path::Path;

use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags};

use crate::classify::{Time, UNKNOWN, modified as modified_time, shows_work};
use crate::cloud;
use crate::detector::Detection;
use crate::disk::{kind_of, os_str};
use crate::mac::{Boundaries, Boundary, Mac};
use crate::reporter::Reporter;
use crate::tree::EntryKind;

/// The most entries to look at. This takes well under a second, and the user
/// asked about another folder.
const LIMIT: usize = 50_000;

/// When anything in the project at `path` was last modified, by the same rules
/// as in a scan. `None` if the project is too large to find out, or the scan
/// is cancelled. The current thread must have downloads forbidden.
pub(crate) fn modified(
    path: &Path,
    mac: &Mac,
    detect: &dyn Fn(&Path, EntryKind) -> Option<Detection>,
    reporter: &Reporter,
) -> Option<Time> {
    let mut search = Search {
        boundaries: mac.boundaries(path),
        detect,
        reporter,
        left: LIMIT,
    };
    search.folder(path, true)
}

struct Search<'a> {
    boundaries: Boundaries,
    detect: &'a dyn Fn(&Path, EntryKind) -> Option<Detection>,
    reporter: &'a Reporter,
    left: usize,
}

impl Search<'_> {
    /// `None` to give up. What can't be read is left out.
    fn folder(&mut self, folder: &Path, is_project: bool) -> Option<Time> {
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW_ANY;
        let Ok(mut items) = rustix::fs::open(folder, flags, Mode::empty()).and_then(Dir::new)
        else {
            return Some(UNKNOWN);
        };
        let mut latest = UNKNOWN;
        let mut inside = Vec::new();
        while let Some(Ok(item)) = items.read() {
            let name = item.file_name();
            if name == c"." || name == c".." || !shows_work(os_str(name)) {
                continue;
            }
            self.left = self.left.checked_sub(1)?;
            if self.reporter.is_cancelled() {
                return None;
            }
            let boundaries = self.boundaries.inside(folder);
            let boundary = boundaries.and_then(|inside| inside.get(os_str(name)));
            if boundary.is_some_and(|boundary| *boundary != Boundary::Enter) {
                continue;
            }
            let stat = items
                .fd()
                .and_then(|fd| rustix::fs::statat(fd, name, AtFlags::SYMLINK_NOFOLLOW));
            let Ok(stat) = stat else { continue };
            let path = folder.join(os_str(name));
            let kind = kind_of(FileType::from_raw_mode(stat.st_mode));
            let detection = (self.detect)(&path, kind);
            // Without evidence, it only has the name of an item.
            if let Some(detection) = detection.filter(|found| found.evidence.is_some()) {
                // A project inside this one, with its own age.
                if !is_project && detection.project.as_deref() == Some(folder) {
                    return Some(UNKNOWN);
                }
            } else if kind != EntryKind::Folder {
                latest = latest.max(modified_time(&stat));
            } else if self.boundaries.covers(stat.st_dev) && !cloud::is_cloud_only(&stat) {
                inside.push(path);
            }
        }
        // Closed first, so that few folders are open at once.
        drop(items);
        for path in inside {
            latest = latest.max(self.folder(&path, false)?);
        }
        Some(latest)
    }
}
