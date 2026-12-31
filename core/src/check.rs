//! The Cache Check: finds the places where developer tools keep their caches,
//! to be scanned instead of one folder.
//!
//! A tool's settings files, such as `.npmrc` and `pip.conf`, can move its cache
//! too. They aren't read, so a cache moved by one is only found by a scan of
//! the folder it is in.

mod wanted;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::{fs, io, thread};

use crate::classify::Classifier;
use crate::cloud;
use crate::disk::{StartError, walk_caches};
use crate::mac::Mac;
use crate::places::{Places, Resolved, Tool, is_version, resolve};
use crate::protected::Protected;
use crate::scan::Scan;
use crate::tree::EntryKind;
pub(crate) use wanted::Environment;
use wanted::wanted;

/// Starts looking for developer caches across the Mac in the background,
/// without walking every folder.
///
/// The result is like a [`scan`](crate::scan) of `/`, except that directly
/// inside the root are the places looked at, each with its full path for a
/// name. None is inside another. Places that don't exist are left out, so a
/// check that finds nothing finishes with an empty root. There is no
/// [summary](Scan::summary).
///
/// Follows the variables with which each tool's cache can be moved, in the
/// environment of this program.
pub fn check_caches() -> Result<Scan, StartError> {
    check_on(Environment::read(), Mac::read)
}

/// Like [`check_caches`], on a Mac that may be a pretend one.
fn check_on(
    environment: Environment,
    mac: impl FnOnce() -> io::Result<Mac> + Send,
) -> Result<Scan, StartError> {
    // Reading about the Mac must not download anything, and the caller's
    // thread is not ours to restrict.
    let mac = thread::scope(|scope| {
        let read = scope.spawn(|| cloud::forbid_downloads().and_then(|()| mac()));
        read.join().expect("reading about the Mac doesn't panic")
    });
    let mac = mac.map_err(|source| StartError::Other {
        path: "/".into(),
        source,
    })?;
    let (scan, reporter) = Scan::channel(mac.root(), 0);
    thread::spawn(move || walk_caches(&environment, &reporter, &mac, cloud::is_cloud_only));
    Ok(scan)
}

/// What exists of the places to look at.
pub(crate) struct Locations {
    pub(crate) places: Places,
    list: Vec<Location>,
}

#[derive(Debug)]
struct Location {
    path: PathBuf,
    /// Whether to look at it even if no detector recognises it, as each folder
    /// inside may be an item of its own.
    trusted: bool,
}

impl Locations {
    /// The current thread must have downloads forbidden.
    pub(crate) fn find(environment: &Environment, mac: &Mac, protected: &Protected) -> Self {
        let is_protected = |path: &Path| {
            let place = protected.locate(path, mac);
            protected.protection(&place).is_some()
        };
        let mut places = Places::usual(mac, protected);
        // Any folder can be named here, and one of work must not be taken for
        // a folder of caches.
        let moved = environment.first(&["XDG_CACHE_HOME"]).map(Path::new);
        let moved = moved.filter(|path| path.is_absolute());
        if let Some(Resolved::Local(moved)) = moved.and_then(|moved| resolve(moved, mac)) {
            let name = moved.file_name().unwrap_or_default().to_string_lossy();
            let name = name.to_lowercase();
            let mut words = name.split(|c: char| !c.is_alphanumeric());
            let says_so = words.any(|word| word == "cache" || word == "caches");
            if says_so && !is_protected(&moved) {
                places.general.push(moved);
            }
        }

        let general = places.general.iter().map(|path| Location {
            path: path.clone(),
            trusted: true,
        });
        let mut list: Vec<_> = general.collect();
        let mut add = |path: &Path, tool: Tool, usual: bool| match resolve(path, mac) {
            None => {}
            // Kept to show that something may be missing.
            Some(Resolved::OnShare { share: path, .. } | Resolved::Hidden(path)) => {
                list.push(Location {
                    path,
                    trusted: true,
                })
            }
            // It can't be a cache, whatever a variable says.
            Some(Resolved::Local(real)) if is_protected(&real) => {}
            Some(Resolved::Local(real)) => {
                if !usual || real != path {
                    places.named.push((tool, real.clone()));
                }
                list.push(Location {
                    trusted: usual && real.file_name() == path.file_name(),
                    path: real,
                });
            }
        };
        for wanted in wanted(environment, mac.home()) {
            if !wanted.versions {
                add(&wanted.path, wanted.tool, !wanted.named);
                continue;
            }
            match versions(&wanted.path, mac) {
                Some(versions) => {
                    for version in versions {
                        add(&wanted.path.join(version), wanted.tool, !wanted.named);
                    }
                }
                None => add(&wanted.path, wanted.tool, !wanted.named),
            }
        }
        Self { places, list }
    }

    /// Chooses what to scan: whatever is in a usual place, and what a variable
    /// names if a detector recognises it. Anything else could be a folder of
    /// any size, and with anything in it. What can't be looked into is kept, to
    /// show that something may be missing.
    pub(crate) fn choose(self, classifier: &Classifier) -> Vec<PathBuf> {
        let is_unreadable = |path: &Path| {
            let read = fs::read_dir(path);
            read.is_err_and(|error| error.kind() == io::ErrorKind::PermissionDenied)
        };
        let list = self.list.into_iter().filter(|Location { path, trusted }| {
            let detect = || classifier.detect(path, EntryKind::Folder);
            *trusted || detect().is_some() || is_unreadable(path)
        });
        list.map(|location| location.path).collect()
    }
}

/// The names in a folder that are `v` and a number, as pnpm and Yarn have for
/// each version of their format. `None` if that can't be seen.
fn versions(folder: &Path, mac: &Mac) -> Option<Vec<OsString>> {
    let Resolved::Local(folder) = resolve(folder, mac)? else {
        return None;
    };
    let entries = fs::read_dir(folder).ok()?;
    let names = entries.map(|entry| Some(entry.ok()?.file_name()));
    let versions = names.filter(|name| name.as_ref().is_none_or(|name| is_version(name)));
    versions.collect()
}

/// Needs a pretend Mac and environment, which only tests inside the crate can
/// pass in.
#[cfg(test)]
mod tests;
