//! Deleting what a scan found: what is asked for, what to warn about, and what
//! came of it.
//!
//! It takes two steps, both in the background. [`Deleter::check`] tells what to
//! show before the user chooses, and [`Deleter::delete`] does what was chosen.
//! Both are polled like a [`Scan`](crate::Scan). The deletion makes every
//! check again. All it takes from the first is what the user has seen.

mod background;
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the kspace command can't delete yet")
)]
mod engine;
mod history;
mod in_use;
mod recheck;
mod removal;
mod repos;
mod space;
mod trashing;

use std::fmt;
use std::path::PathBuf;

pub use background::{CheckReporter, Checking, Deletion, DeletionProgress, DeletionReporter};

use crate::detector::Level;
use crate::item::ScannedItem;
use crate::reclaimable::Protection;

/// Checks and deletes items. [`RealDeleter`] does so on this Mac, and
/// [`sample::deleter`](crate::sample::deleter) only pretends.
pub trait Deleter {
    /// Starts finding out what the user should know before choosing. The
    /// results are in the order of `items`.
    fn check(&self, items: Vec<ScannedItem>) -> Checking;

    /// Starts deleting, one item after another. When one is refused or fails,
    /// the rest go on. The results are in the order of `requests`.
    fn delete(&self, requests: Vec<Request>) -> Deletion;
}

/// Deletes from the disk of this Mac. Tests must never use it, so it has to be
/// asked for by name: nothing falls back to it.
///
/// It isn't connected to what deletes yet, so for now it refuses everything.
#[derive(Debug)]
pub struct RealDeleter(());

impl RealDeleter {
    /// Only for the `kspace` command itself.
    pub fn for_this_mac() -> Self {
        Self(())
    }
}

impl Deleter for RealDeleter {
    fn check(&self, items: Vec<ScannedItem>) -> Checking {
        let (checking, reporter) = Checking::channel(items.len());
        for index in 0..items.len() {
            reporter.checked(index, Err(not_built()));
        }
        checking
    }

    fn delete(&self, requests: Vec<Request>) -> Deletion {
        let (deletion, reporter) = Deletion::channel(&requests);
        for index in 0..requests.len() {
            reporter.ended(index, Outcome::Refused(not_built()));
        }
        reporter.finish(None);
        deletion
    }
}

fn not_built() -> Refusal {
    Refusal::Uncertain {
        reason: "this version of kspace can't delete yet".into(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    /// Moves the item to the Trash. If that can't be done the item stays: it is
    /// never deleted permanently instead.
    Trash,
    Permanent,
}

/// The user's choice for one item, made after seeing what a check found.
#[derive(Clone, Debug)]
pub struct Request {
    item: ScannedItem,
    method: Method,
    seen: Allowed,
    typed: Option<String>,
}

impl Request {
    /// `seen` is what the user was shown about the item. If there turns out to
    /// be other Unsaved Work, the item is refused.
    pub fn new(item: ScannedItem, method: Method, seen: Allowed) -> Self {
        Self {
            item,
            method,
            seen,
            typed: None,
        }
    }

    /// Adds what the user typed as the item's name. Pass it on as it was typed,
    /// because `core` compares it.
    pub fn typed(self, name: impl Into<String>) -> Self {
        Self {
            typed: Some(name.into()),
            ..self
        }
    }

    pub fn item(&self) -> &ScannedItem {
        &self.item
    }

    pub fn method(&self) -> Method {
        self.method
    }

    /// Whether the user may have this, going by a check made just now. `alone`
    /// says that nothing else is deleted with it.
    pub(crate) fn confirm(&self, allowed: &Allowed, alone: bool) -> Result<(), Refusal> {
        if allowed.level == Level::Protected {
            return Err(Refusal::Protected(Protection::Itself));
        }
        let unseen = |warning: &Warning| {
            matches!(warning, Warning::UnsavedWork { .. }) && !self.seen.warnings.contains(warning)
        };
        if allowed.warnings.iter().any(unseen) {
            return Err(Refusal::UnseenWork);
        }
        if !alone && allowed.level != Level::Safe {
            return Err(Refusal::OnlyAlone);
        }
        let named = || {
            let typed = self.typed.as_deref();
            typed.is_some_and(|typed| self.item.is_named(typed))
        };
        if self.method == Method::Permanent && allowed.needs_name() && !named() {
            return Err(Refusal::NameNeeded);
        }
        Ok(())
    }
}

/// What a check found about an item, or why it can't be deleted.
pub type Checked = Result<Allowed, Refusal>;

/// What a check found about an item that may be deleted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Allowed {
    /// The item's level as it is now, or a stricter one that something inside
    /// calls for. Never protected. That what is inside a safe item is careful
    /// by itself doesn't count.
    pub level: Level,
    pub warnings: Vec<Warning>,
}

impl Allowed {
    /// Whether deleting this permanently takes typing its name. Moving it to
    /// the Trash never does.
    pub fn needs_name(&self) -> bool {
        let unsaved = |warning: &Warning| matches!(warning, Warning::UnsavedWork { .. });
        self.level != Level::Safe || self.warnings.iter().any(unsaved)
    }
}

/// What the user should know before deleting an item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Warning {
    /// Deleting the item loses work for good. There is one of these for each
    /// kind of work in each repo.
    UnsavedWork {
        /// The repo's folder, which may be the item or anywhere inside or
        /// around it.
        repo: PathBuf,
        work: UnsavedWork,
    },
    /// These running programs seem to be using the item.
    InUse { programs: Vec<String> },
    /// Couldn't tell for sure whether any program, or any other than those
    /// found, is using the item.
    UseUnknown,
}

/// One kind of Unsaved Work in a repo.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UnsavedWork {
    /// Tracked files with changes that aren't committed.
    Uncommitted {
        files: u64,
    },
    Untracked {
        files: u64,
    },
    /// Commits that are on no remote.
    Unpushed {
        /// `None` for commits that are on no branch.
        branch: Option<String>,
        commits: u64,
    },
    Stashes {
        count: u64,
    },
    /// The repo has no remote, so nothing in it is anywhere else.
    NoRemote,
    /// Files that git was told to leave out, apart from Reclaimable items.
    /// Never says what is in them.
    Ignored {
        /// Paths inside the repo. A folder ignored as a whole is one of them.
        names: Vec<PathBuf>,
        /// How many there are beside those named.
        more: u64,
    },
    /// The repo couldn't be checked, so it may hold any of these.
    Unchecked,
}

/// Why `core` doesn't delete an item, which is then left as it was.
///
/// Its text is a sentence for the user without a full stop, once any
/// unprintable characters in a path are dealt with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    Protected(Protection),
    /// Something inside is protected.
    HoldsProtected {
        path: PathBuf,
    },
    /// The item's own scan hadn't finished.
    Unfinished,
    /// Nothing is at the path any more.
    Missing,
    /// Something else is at the path now.
    Replaced,
    /// It is the same item, but it or something inside changed since the scan.
    Changed,
    /// Another disk is attached at the item or inside it.
    HoldsDisk {
        path: PathBuf,
    },
    /// The item, or something inside, is only in the cloud, so deleting it
    /// here could delete it everywhere.
    CloudOnly {
        path: PathBuf,
    },
    /// There is Unsaved Work that the user wasn't shown before choosing.
    UnseenWork,
    /// The item's name has to be typed, and wasn't or not correctly.
    NameNeeded,
    /// Items that aren't safe can't be deleted together with others.
    OnlyAlone,
    TrashUnavailable,
    /// The deletion was stopped before it got to this item.
    Stopped,
    /// A check failed, so it isn't known whether this may be deleted.
    Uncertain {
        /// For the user, such as "the folder can't be read".
        reason: String,
    },
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            Self::Protected(Protection::Itself) => {
                "This is a key folder of your Mac or your account, which kspace never deletes"
            }
            Self::Protected(Protection::WithContents) => {
                "Your Mac or your account depends on this, so kspace never deletes it"
            }
            Self::HoldsProtected { path } => {
                let path = path.display();
                return write!(f, "It holds \"{path}\", which kspace never deletes");
            }
            Self::Unfinished => "Its scan hasn't finished",
            Self::Missing => "It is no longer there",
            Self::Replaced => "It was replaced by something else since the scan",
            Self::Changed => "It has changed since the scan",
            Self::HoldsDisk { path } => {
                return write!(f, "Another disk is attached at \"{}\"", path.display());
            }
            Self::CloudOnly { path } => {
                let path = path.display();
                return write!(f, "\"{path}\" is only in the cloud");
            }
            Self::UnseenWork => "It has unsaved work that wasn't shown before",
            Self::NameNeeded => "Its name has to be typed first",
            Self::OnlyAlone => "It isn't Safe, so it can only be deleted one at a time",
            Self::TrashUnavailable => "The Trash isn't available for it",
            Self::Stopped => "The deletion was stopped before this item",
            Self::Uncertain { reason } => {
                return write!(f, "It couldn't be checked: {reason}");
            }
        };
        f.write_str(text)
    }
}

/// What came of deleting one item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// It is in the Trash, and its space isn't freed yet.
    Trashed,
    /// It is gone for good.
    Deleted,
    /// Nothing was touched.
    Refused(Refusal),
    /// Something went wrong on the way.
    Failed(Failure),
}

impl Outcome {
    /// How much of an item of this size was permanently deleted, in bytes, as
    /// far as is known.
    pub(crate) fn deleted(&self, size: u64) -> u64 {
        match self {
            Self::Deleted => size,
            Self::Failed(Failure {
                gone: Gone::Part { size },
                ..
            }) => *size,
            _ => 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    /// For the user, such as "Permission denied".
    pub reason: String,
    pub gone: Gone,
}

/// How much of an item is gone although deleting it failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gone {
    Nothing,
    /// Some of what was inside a folder.
    Part {
        /// Disk space that part occupied, in bytes.
        size: u64,
    },
    /// Any of it may be.
    Unknown,
}

/// One item of a deletion.
#[derive(Clone, Copy, Debug)]
pub struct ItemResult<'a> {
    pub request: &'a Request,
    /// `None` while still to come.
    pub outcome: Option<&'a Outcome>,
}

/// What a deletion did for the disk so far.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Space {
    /// The size of what is now in the Trash, in bytes. Not freed until the
    /// Trash is emptied.
    pub in_trash: u64,
    /// The size of what was permanently deleted, in bytes: an estimate of what
    /// that should have freed.
    pub deleted: u64,
    /// The measured increase in free disk space, in bytes. `None` until the
    /// deletion has finished, and if it couldn't be measured or free space
    /// didn't grow but shrank.
    ///
    /// It is measured right before and after each permanent deletion, so it is
    /// zero if there was none. What other programs write or delete in those
    /// moments is part of it, and what macOS frees later isn't.
    pub freed: Option<u64>,
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::disk::scan;
    use crate::tree::EntryId;

    #[test]
    fn a_protected_item_is_refused_whatever_else_is_right() {
        let mut scan = crate::sample::folder();
        scan.wait();
        let item = scan.item(EntryId::ROOT);
        let protected = Allowed {
            level: Level::Protected,
            warnings: vec![],
        };
        for method in [Method::Trash, Method::Permanent] {
            let request = Request::new(item.clone(), method, protected.clone());
            let confirmed = request.typed("projects").confirm(&protected, true);
            assert!(matches!(confirmed, Err(Refusal::Protected(_))));
        }
    }

    #[test]
    fn nothing_is_deleted_until_deleting_is_connected() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("file"), "").unwrap();
        let mut scan = scan(temp.path()).unwrap();
        scan.wait();
        let file = scan.tree().children(EntryId::ROOT).next().unwrap().id;
        let item = scan.item(file);
        let deleter = RealDeleter(());

        let mut checking = deleter.check(vec![item.clone()]);
        checking.wait();
        assert!(matches!(checking.results(), [Some(Err(_))]));

        let seen = Allowed {
            level: Level::Careful,
            warnings: vec![],
        };
        for method in [Method::Trash, Method::Permanent] {
            let request = Request::new(item.clone(), method, seen.clone()).typed("file");
            let mut deletion = deleter.delete(vec![request]);
            deletion.wait();
            let outcome = deletion.results().next().unwrap().outcome;
            assert!(matches!(outcome, Some(Outcome::Refused(_))));
        }
        assert!(temp.path().join("file").exists());
    }
}
