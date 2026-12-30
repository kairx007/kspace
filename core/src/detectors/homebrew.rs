use std::fs::DirEntry;
use std::path::Path;

use crate::detector::{Candidate, Category, Detection, Detector, Evidence};

/// What Homebrew downloaded to install from. Only this part of its cache, as it
/// also keeps installed files there that were in its way.
pub(super) struct Downloads;

impl Detector for Downloads {
    fn detect(&self, candidate: &Candidate) -> Option<Detection> {
        const CATEGORY: Category = Category::new("Homebrew downloads");
        if !candidate.is_folder_named("downloads") {
            return None;
        }
        if candidate.holds_only(is_download) {
            let evidence = Evidence::new("names given by Homebrew");
            return Some(Detection::safe(CATEGORY, evidence));
        }
        let in_place = candidate.path().ends_with("Homebrew/downloads");
        in_place.then(|| Detection::careful(CATEGORY, None))
    }
}

/// Whether this is a file named by Homebrew, starting with the SHA-256 of the address, as in
/// `92ce1bea…--gh--2.108.0.bottle.tar.gz`.
fn is_download(entry: &DirEntry) -> bool {
    let name = entry.file_name();
    let Some((hash, rest)) = name.to_str().and_then(|name| name.split_at_checked(64)) else {
        return false;
    };
    entry.file_type().is_ok_and(|kind| kind.is_file())
        && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        && (rest.starts_with("--") || rest == ".incomplete")
}

/// Whether `path` is among what Homebrew installed, so that nothing there is
/// ever listed. For the folders that hold it, the name is enough, as a mistake
/// only leaves something out.
pub(super) fn is_installed(path: &Path) -> bool {
    const INSTALLED: [&str; 2] = ["Cellar", "Caskroom"];
    path.iter().any(|name| INSTALLED.iter().any(|&i| name == i))
        // Beside them are links to it, and packages added to it.
        || path.ancestors().any(|folder| {
            is_there(&folder.join("bin/brew"))
                && INSTALLED.iter().any(|name| is_there(&folder.join(name)))
        })
}

fn is_there(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}
