//! Finding the repos that deleting an item could take work from.

use std::io;
use std::path::{Path, PathBuf};

use super::{UnsavedWork, Warning};
use crate::classify::is_repo_data;
use crate::tree::{EntryId, EntryKind, Tree};

/// What a repo without a working folder has directly inside.
const BARE: [&str; 3] = ["HEAD", "objects", "refs"];

/// Warns about the Unsaved Work in every repo in, at or around an item. This
/// is the one place where repos are checked. None can be yet, so each may hold
/// anything.
pub(super) fn unsaved_work(item: &Path, tree: &Tree) -> Vec<Warning> {
    let mut repos: Vec<_> = around(item).chain(inside(tree)).collect();
    repos.sort();
    repos.dedup();
    let unchecked = |repo| Warning::UnsavedWork {
        repo,
        work: UnsavedWork::Unchecked,
    };
    repos.into_iter().map(unchecked).collect()
}

fn around(item: &Path) -> impl Iterator<Item = PathBuf> {
    let folders = item.ancestors().skip(1);
    let repos = folders.filter(|folder| {
        // Whatever can't be looked at may be there.
        let may_exist = |name: &str| match folder.join(name).symlink_metadata() {
            Ok(_) => true,
            Err(error) => !matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ),
        };
        let is_data = folder.file_name().is_some_and(is_repo_data);
        may_exist(".git") || (!is_data && BARE.into_iter().all(may_exist))
    });
    repos.map(Path::to_path_buf)
}

fn inside(tree: &Tree) -> impl Iterator<Item = PathBuf> {
    let folders = tree.ids().filter(|&id| {
        tree.entry(id).kind == EntryKind::Folder && !tree.path(id).iter().any(is_repo_data)
    });
    let repos = folders.filter(|&id| {
        let has = |name: &str| {
            let mut entries = tree.children(id);
            entries.any(|entry| entry.name.eq_ignore_ascii_case(name))
        };
        has(".git") || BARE.into_iter().all(has)
    });
    repos.map(|id: EntryId| tree.path(id))
}
