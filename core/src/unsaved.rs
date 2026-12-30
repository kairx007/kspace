//! Finding out which Unsaved Work deleting an item would lose.
//!
//! A repo is not to be trusted: its settings can make git start any program,
//! hide work or reach a server. So git never sees a repo's folder as a repo.
//! This finds the repo's own files, refs and settings by itself, and compares
//! files by what they are, whatever git was told to ignore about them. Only
//! what takes git's knowledge of its formats is left to git, such as its stored
//! objects, `.gitignore` files and the text of settings. It then works from a
//! [`StandIn`](stand_in::StandIn).
//!
//! Whatever isn't understood, can't be read or takes too long is reported as
//! [`UnsavedWork::Unchecked`], and never left out.

mod files;
mod look;
mod stand_in;
mod store;

use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use std::{env, fs, thread};

use rustix::fs::{FileType, Stat};
use rustix::io::Errno;

use crate::cloud;
use crate::deletion::{UnsavedWork, Warning};
use crate::git::is_missing;
use crate::mac::Mac;
use crate::programs::Programs;
use files::{Files, Finder};
use look::{Kind, Look};
use store::{GitFolder, Stores};

/// How long to look at one item. Even the largest repos take a few seconds.
const LIMIT: Duration = Duration::from_secs(60);

/// Something that couldn't be found out.
#[derive(Debug)]
struct Unclear;

type Result<T> = std::result::Result<T, Unclear>;

impl From<std::io::Error> for Unclear {
    fn from(_: std::io::Error) -> Self {
        Self
    }
}

impl From<Errno> for Unclear {
    fn from(_: Errno) -> Self {
        Self
    }
}

/// Tells which Unsaved Work deleting the item at `path` would lose: in repos
/// that it is, holds, or is a part of. There is one warning for each kind of
/// work in each repo, and for each branch with unpushed commits, always in the
/// same order.
///
/// `path` must be a full path that doesn't lead through symbolic links, and
/// may be a file. This can take up to a minute or so, changes nothing, and
/// works on a thread of its own, so the caller's needn't have downloads
/// forbidden.
pub(crate) fn warnings(path: &Path, mac: &Mac, programs: &dyn Programs) -> Vec<Warning> {
    warnings_with(path, mac, programs, &Means::of_this_mac())
}

/// What a check has to work with, which tests change.
struct Means {
    /// `None` if git isn't installed.
    git: Option<PathBuf>,
    /// Where temporary folders go. `None` if that isn't known.
    temp: Option<PathBuf>,
    time: Duration,
    is_cloud_only: fn(&Stat) -> bool,
}

impl Means {
    fn of_this_mac() -> Self {
        Self {
            git: stand_in::find(),
            temp: fs::canonicalize(env::temp_dir()).ok(),
            time: LIMIT,
            is_cloud_only: cloud::is_cloud_only,
        }
    }
}

fn warnings_with(path: &Path, mac: &Mac, programs: &dyn Programs, means: &Means) -> Vec<Warning> {
    let temp = means.temp.as_deref().unwrap_or(path);
    // A temporary folder in the item would change it.
    let git = means.git.as_deref().filter(|_| !temp.starts_with(path));
    let look = Look {
        mac,
        programs,
        git,
        temp,
        deadline: Instant::now() + means.time,
        is_cloud_only: means.is_cloud_only,
    };
    let unchecked = || Warning::UnsavedWork {
        repo: path.into(),
        work: UnsavedWork::Unchecked,
    };
    thread::scope(|scope| {
        let check = scope.spawn(|| {
            cloud::forbid_downloads()?;
            let stores = Stores::new(&look);
            Ok::<_, Unclear>(Check::new(&stores, path).run())
        });
        // Even a repo that makes this panic is only one that isn't understood.
        check.join().unwrap_or(Err(Unclear))
    })
    .unwrap_or_else(|_| vec![unchecked()])
}

/// The repos in an item, before looking into any.
#[derive(Default)]
struct Repos {
    /// Folders with an entry called `.git`.
    working: Vec<PathBuf>,
    /// Folders with all that git keeps about a repo: a `.git` folder, that of
    /// a submodule, or a repo without a working folder.
    stores: Vec<PathBuf>,
    /// Folders that may be or hold repos that can't be looked at.
    unclear: Vec<PathBuf>,
}

struct Check<'s, 'a> {
    look: &'a Look<'a>,
    item: &'s Path,
    /// Every path that leads to the item.
    ways: Vec<PathBuf>,
    stores: &'s Stores<'a>,
    found: Vec<(PathBuf, UnsavedWork)>,
}

impl<'s, 'a> Check<'s, 'a> {
    fn new(stores: &'s Stores<'a>, item: &'s Path) -> Self {
        Self {
            look: stores.look,
            item,
            ways: stores.look.mac.paths(item).collect(),
            stores,
            found: Vec::new(),
        }
    }

    fn run(mut self) -> Vec<Warning> {
        let repos = self.search();
        for folder in &repos.unclear {
            self.unclear(folder);
        }
        let mut folders = HashMap::new();
        for working in &repos.working {
            match self.stores.git_folder(working) {
                Ok(git) => {
                    folders.insert(working.as_path(), git);
                }
                Err(Unclear) => self.unclear(working),
            }
        }
        for path in &repos.stores {
            // A repo is known by its working folder, if it has one.
            let name = if is_git(path.file_name()) {
                path.parent().unwrap_or(path)
            } else {
                let mut working = repos.working.iter();
                let working = working.find(|working| {
                    let git = folders.get(working.as_path());
                    git.is_some_and(|git| git.path == *path && git.store == *path)
                });
                working.unwrap_or(path)
            };
            let has_working_folder = folders.contains_key(name);
            if self.store(path, name, has_working_folder).is_err() {
                self.unclear(name);
            }
        }
        let nested = repos.working.iter().chain(&repos.stores).cloned().collect();
        let mut finder = Finder::new(self.stores, self.item, nested);
        for working in &repos.working {
            if let Some(git) = folders.get(working.as_path()) {
                self.working(&mut finder, working, git);
            }
        }
        self.around(&mut finder, &repos);
        self.into_warnings()
    }

    /// Finds the repos in the item, at any depth and wherever they are.
    fn search(&self) -> Repos {
        let mut repos = Repos::default();
        match rustix::fs::lstat(self.item) {
            Ok(stat) if FileType::from_raw_mode(stat.st_mode) != FileType::Directory => {
                return repos;
            }
            Ok(stat) if !(self.look.is_cloud_only)(&stat) => {}
            _ => {
                repos.unclear.push(self.item.into());
                return repos;
            }
        }
        let boundaries = self.look.mac.boundaries(self.item);
        let mut waiting = vec![self.item.to_path_buf()];
        while let Some(folder) = waiting.pop() {
            let entries = match self.look.list(&boundaries, &folder, false) {
                Ok(entries) => entries,
                // Deleted since it was listed.
                Err(Errno::NOENT) if folder != self.item => continue,
                // No time to look at the rest.
                Err(Errno::TIMEDOUT) => {
                    repos.unclear.push(self.item.into());
                    break;
                }
                Err(_) => {
                    repos.unclear.push(folder);
                    continue;
                }
            };
            if is_store(&folder) {
                repos.stores.push(folder.clone());
            } else if is_git(folder.file_name()) {
                // Damaged, or something else altogether.
                repos
                    .unclear
                    .push(folder.parent().unwrap_or(&folder).into());
            }
            if entries.iter().any(|entry| is_git(Some(&entry.name))) {
                repos.working.push(folder.clone());
            }
            for entry in entries {
                match entry.kind {
                    Kind::Folder => waiting.push(folder.join(entry.name)),
                    Kind::Closed => repos.unclear.push(folder.join(entry.name)),
                    Kind::File | Kind::Link | Kind::Other => {}
                }
            }
        }
        repos.working.sort_unstable();
        repos.stores.sort_unstable();
        repos
    }

    /// Reports what is lost with everything git keeps about a repo.
    fn store(&mut self, path: &Path, name: &Path, has_working_folder: bool) -> Result<()> {
        // It would only be a part of one.
        if path.join("commondir").symlink_metadata().is_ok() {
            return Err(Unclear);
        }
        let store = self.stores.open(path)?;
        let ways = self.ways.clone();
        let goes_too = |path: &Path| ways.iter().any(|way| path.starts_with(way));
        let remotes = store.remotes(name, &goes_too);
        if remotes.is_empty() {
            self.add(name, UnsavedWork::NoRemote);
        }
        let refs = store.refs(&remotes)?;
        let stashes = store.stashes()?;
        if stashes > 0 {
            self.add(name, UnsavedWork::Stashes { count: stashes });
        }
        for (branch, commits) in store.unpushed(&refs)? {
            self.add(name, UnsavedWork::Unpushed { branch, commits });
        }
        if !refs.only_commits {
            self.unclear(name);
        }
        // Others stop working, and what was staged in them is lost. One that
        // isn't where it was may have been moved.
        let mut worktrees = store.worktrees()?.into_iter();
        if !worktrees.all(|tree| self.stores.worktree_of(&tree).is_some_and(|p| goes_too(&p))) {
            self.unclear(name);
        }
        if !has_working_folder {
            // The files stay, but not those that were only staged.
            let staged = Files::staged(&store, path)?;
            self.add(name, UnsavedWork::Uncommitted { files: staged });
        }
        Ok(())
    }

    /// Reports what is lost with a working folder that is in the item.
    fn working(&mut self, finder: &mut Finder<'_, 'a>, working: &Path, git: &GitFolder) {
        self.files(finder, working, git, Path::new(""));
        if self.ways.iter().any(|way| git.store.starts_with(way)) {
            // The rest is reported with its store.
            return;
        }
        if self.goes_with_worktree(&git.store) {
            if self.store(&git.store, working, true).is_err() {
                self.unclear(working);
            }
        } else if git.path != git.store {
            // Its branches stay in the repo it is linked to, but not where it
            // was if that is on none of them.
            let store = self.stores.open(&git.store);
            let work = store.and_then(|store| store.only_at(&git.path));
            let work = work.map(|commits| UnsavedWork::Unpushed {
                branch: None,
                commits,
            });
            self.add(working, work.unwrap_or(UnsavedWork::Unchecked));
        }
    }

    /// Whether a store outside the item is that of a submodule in a linked
    /// worktree in the item. Git keeps it in the repo of the worktree, but
    /// clears it away once the worktree is gone.
    fn goes_with_worktree(&self, store: &Path) -> bool {
        let mut around = store.ancestors().skip(1);
        let worktree = around.find(|folder| folder.join("commondir").symlink_metadata().is_ok());
        worktree.is_some_and(|git_folder| {
            let place = self.stores.worktree_of(git_folder);
            // If that isn't known, it may be.
            place.is_none_or(|place| self.ways.iter().any(|way| place.starts_with(way)))
        })
    }

    /// Reports what is lost of the repos that the item is a part of.
    fn around(&mut self, finder: &mut Finder<'_, 'a>, repos: &Repos) {
        let own = |list: &[PathBuf]| list.iter().any(|path| path == self.item);
        let is_repo = own(&repos.working) || own(&repos.stores);
        if is_git(self.item.file_name()) && !own(&repos.stores) {
            // A file or link that leads to the rest.
            let working = self.item.parent().unwrap_or(self.item);
            self.unclear(working);
            return;
        }
        // Whether another repo is between the item and the folder around it.
        let mut within_other = is_repo;
        for folder in self.item.ancestors().skip(1) {
            if is_git(folder.file_name()) || is_store(folder) {
                // Nothing tells what losing a part of this does. A submodule's
                // is whole, though.
                if !within_other {
                    let working = folder.parent().filter(|_| is_git(folder.file_name()));
                    self.unclear(working.unwrap_or(folder));
                }
                within_other = true;
                continue;
            }
            match folder.join(".git").symlink_metadata() {
                Ok(_) => {}
                Err(error) if is_missing(&error) => continue,
                Err(_) => {
                    self.unclear(folder);
                    continue;
                }
            }
            let inside = self.item.strip_prefix(folder).expect("an ancestor");
            if !inside.iter().any(|name| is_git(Some(name))) {
                finder.within_other = within_other;
                match self.stores.git_folder(folder) {
                    Ok(git) => self.files(finder, folder, &git, inside),
                    Err(Unclear) => self.unclear(folder),
                }
            }
            within_other = true;
        }
    }

    /// Reports files at or in `inside`, or all if that is empty.
    fn files(
        &mut self,
        finder: &mut Finder<'_, 'a>,
        working: &Path,
        git: &GitFolder,
        inside: &Path,
    ) {
        let Ok(store) = self.stores.open(&git.store) else {
            return self.unclear(working);
        };
        let files = finder.find(&store, working, &git.path, inside);
        let Files {
            uncommitted,
            untracked,
            ignored,
            complete,
        } = files;
        self.add(working, UnsavedWork::Uncommitted { files: uncommitted });
        self.add(working, UnsavedWork::Untracked { files: untracked });
        if let Some(ignored) = ignored {
            self.add(working, ignored);
        }
        if !complete {
            self.unclear(working);
        }
    }

    fn unclear(&mut self, repo: &Path) {
        self.add(repo, UnsavedWork::Unchecked);
    }

    /// Leaves out what there is none of.
    fn add(&mut self, repo: &Path, work: UnsavedWork) {
        let is_none = matches!(
            work,
            UnsavedWork::Uncommitted { files: 0 }
                | UnsavedWork::Untracked { files: 0 }
                | UnsavedWork::Unpushed { commits: 0, .. }
        );
        let found = (repo.to_path_buf(), work);
        if !is_none && !self.found.contains(&found) {
            self.found.push(found);
        }
    }

    fn into_warnings(mut self) -> Vec<Warning> {
        self.found.sort_by_cached_key(|(repo, work)| {
            let (kind, branch) = match work {
                UnsavedWork::Uncommitted { .. } => (0, None),
                UnsavedWork::Untracked { .. } => (1, None),
                // Those on no branch come last.
                UnsavedWork::Unpushed {
                    branch: Some(branch),
                    ..
                } => (2, Some(branch.clone())),
                UnsavedWork::Unpushed { branch: None, .. } => (3, None),
                UnsavedWork::Stashes { .. } => (4, None),
                UnsavedWork::NoRemote => (5, None),
                UnsavedWork::Ignored { .. } => (6, None),
                UnsavedWork::Unchecked => (7, None),
            };
            (repo.clone(), kind, branch)
        });
        let found = self.found.into_iter();
        found
            .map(|(repo, work)| Warning::UnsavedWork { repo, work })
            .collect()
    }
}

/// Whether a folder has what git keeps about a repo. Without `HEAD` that is a
/// damaged one, while a folder with only the other names is no repo at all.
fn is_store(folder: &Path) -> bool {
    let has = |name| folder.join(name).symlink_metadata().is_ok();
    has("objects") && (has("HEAD") || has("refs/heads"))
}

/// Whether this is the name of what makes a folder a repo. On most disks,
/// letter case makes no difference to git.
fn is_git(name: Option<&OsStr>) -> bool {
    name.is_some_and(|name| name.eq_ignore_ascii_case(".git"))
}

#[cfg(test)]
mod tests;
