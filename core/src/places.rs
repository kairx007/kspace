//! Where the user's caches are: the general cache folders, and the folders
//! that environment variables name.

use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};
use std::{fs, io};

use crate::mac::Mac;
use crate::protected::Protected;

/// The folders in which every program keeps a cache of its own.
const GENERAL: [&str; 2] = ["Library/Caches", ".cache"];

/// The most symbolic links macOS follows in one path.
const LINK_LIMIT: usize = 32;

/// Whose cache a variable names, as each detector knows only its own tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tool {
    Bun,
    Cargo,
    Gradle,
    Homebrew,
    Maven,
    Npm,
    Pip,
    Pnpm,
    Uv,
    Xcode,
    Yarn,
}

/// What detectors know about places, apart from the names and contents of
/// folders. No path in here leads through symbolic links.
#[derive(Debug, Default)]
pub(crate) struct Places {
    /// The general cache folders.
    pub(crate) general: Vec<PathBuf>,
    /// Folders said to be a cache by a variable, or by a link in the usual
    /// place. They can have any name, and hold anything.
    pub(crate) named: Vec<(Tool, PathBuf)>,
}

impl Places {
    /// The places that need no environment variables to be found. The current
    /// thread must have downloads forbidden.
    pub(crate) fn usual(mac: &Mac, protected: &Protected) -> Self {
        let general = mac.home().into_iter().flat_map(|home| {
            GENERAL.iter().filter_map(|folder| {
                let usual = home.join(folder);
                let Some(Resolved::Local(real)) = resolve(&usual, mac) else {
                    return None;
                };
                // Someone may have linked it to a folder with more in it.
                let place = protected.locate(&real, mac);
                (real == usual || protected.protection(&place).is_none()).then_some(real)
            })
        });
        Self {
            general: general.collect(),
            named: Vec::new(),
        }
    }

    /// Adds the paths through the Data volume, by which a scan can get to the
    /// same folders.
    pub(crate) fn with_all_paths(self, mac: &Mac) -> Self {
        let general = self.general.iter().flat_map(|folder| mac.paths(folder));
        let named = self.named.iter().flat_map(|(tool, folder)| {
            let paths = mac.paths(folder);
            paths.map(|path| (*tool, path))
        });
        Self {
            general: general.collect(),
            named: named.collect(),
        }
    }
}

/// What a path leads to.
#[derive(Debug, PartialEq)]
pub(crate) enum Resolved {
    /// The full path of something that exists, without links.
    Local(PathBuf),
    /// It leads to a network share, so it isn't known whether it exists.
    OnShare {
        /// Where the share is attached.
        share: PathBuf,
        /// The full path, as far as it can be told without asking the server.
        path: PathBuf,
    },
    /// The folder on the way there that keeps from telling whether it exists.
    Hidden(PathBuf),
}

/// Follows the links in an absolute path one by one, so that none can lead to
/// a server that doesn't answer. `None` if the path leads nowhere, or can't be
/// followed. The current thread must have downloads forbidden.
pub(crate) fn resolve(path: &Path, mac: &Mac) -> Option<Resolved> {
    let mut links = 0;
    let mut real = PathBuf::new();
    let mut rest = Vec::new();
    push_names(&mut rest, path);
    while let Some(name) = rest.pop() {
        if name == ".." {
            real.pop();
            continue;
        }
        // The root replaces everything before it.
        real.push(&name);
        if let Some(share) = mac.share(&real) {
            let share = share.into();
            for name in rest.into_iter().rev() {
                if name == ".." {
                    real.pop();
                } else {
                    real.push(name);
                }
            }
            return Some(Resolved::OnShare { share, path: real });
        }
        let metadata = match real.symlink_metadata() {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                real.pop();
                return Some(Resolved::Hidden(real));
            }
            Err(_) => return None,
        };
        if metadata.is_symlink() {
            links += 1;
            if links > LINK_LIMIT {
                return None;
            }
            let target = fs::read_link(&real).ok()?;
            real.pop();
            push_names(&mut rest, &target);
        }
    }
    // The same path, but in the letter case it has on the disk.
    fs::canonicalize(real).ok().map(Resolved::Local)
}

/// Puts the names in `path` on top of `rest`, the first one uppermost.
fn push_names(rest: &mut Vec<OsString>, path: &Path) {
    let names = path.components().rev();
    let names = names.filter(|component| *component != Component::CurDir);
    rest.extend(names.map(|component| component.as_os_str().to_owned()));
}

/// Whether a name is `v` and a number, as pnpm and Yarn have for each version
/// of their format.
pub(crate) fn is_version(name: &OsStr) -> bool {
    let number = name.to_str().and_then(|name| name.strip_prefix('v'));
    number.is_some_and(|number| {
        !number.is_empty() && number.bytes().all(|digit| digit.is_ascii_digit())
    })
}
