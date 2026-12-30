//! A made-up deleter for the items of [`reclaimable`](super::reclaimable).

use std::path::Path;

use crate::{
    Allowed, Checked, Checking, Deleter, Deletion, Failure, Gone, Level, Method, Outcome,
    Protection, Refusal, Request, ScannedItem, UnsavedWork, Warning,
};

/// Pretends to check and delete items, without ever looking at the disk. All
/// results are there at the first update.
///
/// It keeps the rules about levels, unfinished scans, typed names and deleting
/// several items. These items of [`reclaimable`](super::reclaimable) are
/// special, and any other is simply deleted:
///
/// | Item | What is special |
/// |---|---|
/// | `projects/notebooks` | a repo with most kinds of Unsaved Work |
/// | `projects/old-blog` | a repo with no remote |
/// | `projects/archive` | a repo that can't be checked |
/// | `projects/engine/target` | in use by two programs |
/// | `projects/archive/target` | may be in use, and isn't written to the history |
/// | `projects/shop/.next` | passes the check, but is refused as changed |
/// | `projects/old-blog/node_modules` | deleting it permanently fails half-way |
/// | `Movies/holiday.mov` | can't be moved to the Trash |
/// | `Library/Caches/Homebrew` | what deleting it freed is unknown |
///
/// A folder has the warnings of everything inside it, so `projects` has all.
pub fn deleter() -> impl Deleter {
    SampleDeleter
}

struct SampleDeleter;

impl Deleter for SampleDeleter {
    fn check(&self, items: Vec<ScannedItem>) -> Checking {
        let (checking, reporter) = Checking::channel(items.len());
        for (index, item) in items.iter().enumerate() {
            reporter.checked(index, check(item));
        }
        checking
    }

    fn delete(&self, requests: Vec<Request>) -> Deletion {
        let (deletion, reporter) = Deletion::channel(&requests);
        let mut freed = Some(0);
        for (index, request) in requests.iter().enumerate() {
            reporter.started(index);
            let outcome = delete(request, requests.len() == 1);
            let gone = outcome.deleted(request.item().size());
            if gone > 0 && is(request.item(), "Library/Caches/Homebrew") {
                freed = None;
            }
            // Copied files share some of their space, so not all of it is freed.
            freed = freed.map(|freed| freed + gone / 10 * 9);
            if is(request.item(), "projects/archive/target") {
                reporter.history_problem("the disk is full");
            }
            reporter.ended(index, outcome);
        }
        reporter.finish(freed);
        deletion
    }
}

fn is(item: &ScannedItem, path: &str) -> bool {
    item.path() == Path::new("/sample/sam").join(path)
}

fn check(item: &ScannedItem) -> Checked {
    if item.level() == Level::Protected {
        let keychains = item.path().iter().any(|name| name == "Keychains");
        return Err(Refusal::Protected(if keychains {
            Protection::WithContents
        } else {
            Protection::Itself
        }));
    }
    if !item.finished() {
        return Err(Refusal::Unfinished);
    }
    let warnings = warnings().into_iter();
    let inside = warnings.filter(|(place, _)| {
        let place = Path::new("/sample/sam/projects").join(place);
        place.starts_with(item.path())
    });
    Ok(Allowed {
        level: item.level(),
        warnings: inside.map(|(_, warning)| warning).collect(),
    })
}

fn delete(request: &Request, alone: bool) -> Outcome {
    let item = request.item();
    let confirmed = check(item).and_then(|allowed| request.confirm(&allowed, alone));
    if let Err(refusal) = confirmed {
        return Outcome::Refused(refusal);
    }
    if is(item, "projects/shop/.next") {
        return Outcome::Refused(Refusal::Changed);
    }
    match request.method() {
        Method::Trash if is(item, "Movies/holiday.mov") => {
            Outcome::Refused(Refusal::TrashUnavailable)
        }
        Method::Trash => Outcome::Trashed,
        Method::Permanent if is(item, "projects/old-blog/node_modules") => {
            Outcome::Failed(Failure {
                reason: "Permission denied".into(),
                gone: Gone::Part {
                    size: item.size() / 2,
                },
            })
        }
        Method::Permanent => Outcome::Deleted,
    }
}

/// Every warning, and the item in `projects` that it is about.
fn warnings() -> Vec<(&'static str, Warning)> {
    let unsaved = |name: &'static str, work| {
        let repo = Path::new("/sample/sam/projects").join(name);
        (name, Warning::UnsavedWork { repo, work })
    };
    vec![
        unsaved("notebooks", UnsavedWork::Uncommitted { files: 3 }),
        unsaved("notebooks", UnsavedWork::Untracked { files: 2 }),
        unsaved(
            "notebooks",
            UnsavedWork::Unpushed {
                branch: Some("main".into()),
                commits: 4,
            },
        ),
        unsaved(
            "notebooks",
            UnsavedWork::Unpushed {
                branch: None,
                commits: 1,
            },
        ),
        unsaved("notebooks", UnsavedWork::Stashes { count: 1 }),
        unsaved(
            "notebooks",
            UnsavedWork::Ignored {
                names: vec![".env".into(), "data/local.db".into()],
                more: 5,
            },
        ),
        unsaved("old-blog", UnsavedWork::NoRemote),
        unsaved("archive", UnsavedWork::Unchecked),
        (
            "engine/target",
            Warning::InUse {
                programs: vec!["cargo".into(), "rust-analyzer".into()],
            },
        ),
        ("archive/target", Warning::UseUnknown),
    ]
}
