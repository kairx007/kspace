//! What a caller of `core` sees of a deletion before anything is deleted: the
//! item as it was scanned, the checks, and the results.

use std::fs::{self, File, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use kspace_core::{
    Allowed, Checking, Deleter, Deletion, EntryId, EntryKind, Failure, Gone, Level, Method,
    NewEntry, Outcome, Protection, Refusal, Request, Scan, ScannedItem, UnsavedWork, Warning,
    sample, scan,
};

/// The item at a path inside the scanned folder, as it was scanned.
#[track_caller]
fn item(scan: &Scan, path: &str) -> ScannedItem {
    let id = Path::new(path).iter().fold(EntryId::ROOT, |folder, name| {
        let mut inside = scan.tree().children(folder);
        let entry = inside.find(|entry| entry.name == name);
        entry.unwrap_or_else(|| panic!("nothing at {path}")).id
    });
    scan.item(id)
}

fn finished(mut scan: Scan) -> Scan {
    scan.wait();
    scan
}

/// Scans a folder with a project in it, changes something, and returns what
/// the project was before and after.
fn before_and_after(change: impl FnOnce(&Path)) -> (ScannedItem, ScannedItem) {
    let temp = tempfile::tempdir().unwrap();
    let app = temp.path().join("app");
    fs::create_dir_all(app.join("src/deep")).unwrap();
    fs::write(app.join("src/deep/main.rs"), "one").unwrap();
    let scan = || item(&finished(scan(temp.path()).unwrap()), "app");
    let before = scan();
    change(&app);
    (before, scan())
}

#[test]
fn an_item_left_alone_stays_the_same() {
    let (before, after) = before_and_after(|_| {});

    assert!(before.identity().is_some());
    assert_eq!(before.identity(), after.identity());
    assert!(before.contents().is_some());
    assert_eq!(before.contents(), after.contents());
}

#[test]
fn the_contents_are_unknown_if_the_scan_did_not_see_all_of_them() {
    let temp = tempfile::tempdir().unwrap();
    let locked = temp.path().join("app/src/locked");
    fs::create_dir_all(&locked).unwrap();
    fs::set_permissions(&locked, Permissions::from_mode(0o000)).unwrap();
    let scan = finished(scan(temp.path()).unwrap());
    // So that the temporary folder can be removed.
    fs::set_permissions(&locked, Permissions::from_mode(0o700)).unwrap();

    for path in ["app", "app/src/locked"] {
        assert!(item(&scan, path).finished());
        assert_eq!(item(&scan, path).contents(), None, "{path}");
    }
}

#[test]
fn an_item_replaced_since_the_scan_can_be_told_apart() {
    let (before, after) = before_and_after(|app| {
        let modified = fs::metadata(app).unwrap().modified().unwrap();
        fs::rename(app, app.with_file_name("old")).unwrap();
        fs::create_dir_all(app.join("src/deep")).unwrap();
        fs::write(app.join("src/deep/main.rs"), "one").unwrap();
        // Even one made to look as old.
        File::open(app).unwrap().set_modified(modified).unwrap();
    });

    assert_eq!(before.path(), after.path());
    assert_ne!(before.identity(), after.identity());
}

#[test]
fn a_change_anywhere_inside_an_item_can_be_noticed() {
    for change in [
        (|deep| fs::write(deep.join("main.rs"), "two").unwrap()) as fn(&Path),
        |deep| fs::write(deep.join("new.rs"), "").unwrap(),
        |deep| fs::remove_file(deep.join("main.rs")).unwrap(),
        |deep| fs::rename(deep.join("main.rs"), deep.join("lib.rs")).unwrap(),
    ] {
        let (before, after) = before_and_after(|app| change(&app.join("src/deep")));

        assert_eq!(before.identity(), after.identity());
        assert_ne!(before.contents(), after.contents());
    }
    let (before, after) =
        before_and_after(|app| fs::rename(app.join("src"), app.join("lib")).unwrap());
    assert_ne!(before.contents(), after.contents());
}

#[test]
fn deleting_another_hard_link_is_no_change() {
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir(temp.path().join("app")).unwrap();
    fs::create_dir(temp.path().join("store")).unwrap();
    fs::write(temp.path().join("store/pad.js"), "one").unwrap();
    let link = temp.path().join("app/pad.js");
    fs::hard_link(temp.path().join("store/pad.js"), link).unwrap();
    let scan = || item(&finished(scan(temp.path()).unwrap()), "app");

    let before = scan();
    fs::remove_file(temp.path().join("store/pad.js")).unwrap();

    assert_eq!(before.contents(), scan().contents());
}

#[test]
fn the_scanned_folder_itself_can_be_an_item() {
    let temp = tempfile::tempdir().unwrap();
    let scan = finished(scan(temp.path()).unwrap());

    assert!(scan.item(EntryId::ROOT).identity().is_some());
}

#[test]
fn an_item_is_recorded_as_the_scan_knows_it() {
    let (mut scan, _reporter) = sample::reclaimable_unfinished();
    while scan.update() {}

    let modules = item(&scan, "projects/shop/node_modules");
    assert_eq!(
        modules.path(),
        Path::new("/sample/sam/projects/shop/node_modules")
    );
    assert_eq!(modules.name(), "node_modules");
    assert_eq!(modules.size(), 1_200_000_000);
    assert_eq!(modules.level(), Level::Safe);
    assert!(modules.finished());
    assert_eq!(item(&scan, "Library").level(), Level::Protected);
    // Its own scan counts, not that of the whole folder.
    assert!(!item(&scan, "projects/engine/target").finished());
}

#[test]
fn a_location_of_a_cache_check_is_named_like_any_other_item() {
    let (mut scan, reporter) = Scan::channel(Path::new("/"), 0);
    let entry = NewEntry {
        name: "/sample/sam/.npm/_cacache".into(),
        kind: EntryKind::Folder,
        size: 0,
        cloud_only: false,
        identity: None,
    };
    let id = reporter.entries(EntryId::ROOT, vec![entry])[0];
    while scan.update() {}

    let cache = scan.item(id);
    assert_eq!(cache.path(), Path::new("/sample/sam/.npm/_cacache"));
    assert_eq!(cache.name(), "_cacache");
    // Whoever reported it didn't say which one it was.
    assert_eq!(cache.identity(), None);
}

/// Items of the sample, in this order.
fn sample_items(paths: &[&str]) -> Vec<ScannedItem> {
    let scan = finished(sample::reclaimable());
    paths.iter().map(|path| item(&scan, path)).collect()
}

/// Requests by a user who saw what the sample warns about.
fn requests(paths: &[&str], method: Method) -> Vec<Request> {
    let items = sample_items(paths).into_iter();
    let requests = items.map(|item| {
        let mut checking = sample::deleter().check(vec![item.clone()]);
        checking.wait();
        let seen = checking.results()[0].clone().unwrap().unwrap();
        Request::new(item, method, seen)
    });
    requests.collect()
}

fn trash(paths: &[&str]) -> Vec<Request> {
    requests(paths, Method::Trash)
}

fn permanent(paths: &[&str]) -> Vec<Request> {
    requests(paths, Method::Permanent)
}

fn nothing_to_warn_about() -> Allowed {
    Allowed {
        level: Level::Safe,
        warnings: vec![],
    }
}

/// The outcomes so far, by position.
fn outcomes(deletion: &Deletion) -> Vec<Option<&Outcome>> {
    let results = deletion.results();
    results.map(|result| result.outcome).collect()
}

const MODULES: &str = "projects/shop/node_modules";
const NEXT: &str = "projects/shop/.next";
const HALF_DELETED: &str = "projects/old-blog/node_modules";

#[test]
fn checks_arrive_one_by_one_without_waiting() {
    let (mut checking, reporter) = Checking::channel(2);
    assert!(!checking.update());

    let allowed = Allowed {
        level: Level::Safe,
        warnings: vec![Warning::UseUnknown],
    };
    reporter.checked(1, Ok(allowed.clone()));
    assert!(checking.update());
    assert_eq!(checking.results(), [None, Some(Ok(allowed))]);
    assert!(!checking.is_finished());

    reporter.checked(0, Err(Refusal::Unfinished));
    assert!(checking.update());
    assert_eq!(checking.results()[0], Some(Err(Refusal::Unfinished)));
    assert!(checking.is_finished());
    assert!(!checking.update());
}

#[test]
fn a_check_that_ends_early_refuses_what_it_did_not_get_to() {
    let (mut checking, reporter) = Checking::channel(2);
    reporter.checked(0, Err(Refusal::Missing));
    drop(reporter);
    checking.wait();

    assert!(checking.is_finished());
    assert_eq!(checking.results()[0], Some(Err(Refusal::Missing)));
    assert!(matches!(
        checking.results()[1],
        Some(Err(Refusal::Uncertain { .. }))
    ));
}

#[test]
fn a_check_nobody_wants_any_more_is_cancelled() {
    let (checking, reporter) = Checking::channel(1);
    assert!(!reporter.is_cancelled());
    drop(checking);
    assert!(reporter.is_cancelled());
}

#[test]
fn progress_covers_all_items_and_the_inside_of_a_large_one() {
    // 1.2 GB and 400 MB.
    let (mut deletion, reporter) = Deletion::channel(&permanent(&[MODULES, NEXT]));
    let mut progress = move || {
        while deletion.update() {}
        let progress = deletion.progress();
        let current = progress.current.map(|request| request.item().path());
        let current = current.map(|path| path.file_name().unwrap().to_owned());
        (progress.done, progress.space, current)
    };
    const MB: u64 = 1_000_000;

    assert_eq!(progress(), (0, 0, None));
    reporter.started(0);
    reporter.removed(300 * MB);
    reporter.removed(300 * MB);
    assert_eq!(progress(), (0, 600 * MB, Some("node_modules".into())));
    reporter.ended(0, Outcome::Deleted);
    assert_eq!(progress(), (1, 1_200 * MB, None));
    reporter.started(1);
    assert_eq!(progress(), (1, 1_200 * MB, Some(".next".into())));
    // An item can turn out larger than it was.
    reporter.removed(900 * MB);
    assert_eq!(progress(), (1, 1_600 * MB, Some(".next".into())));
}

#[test]
fn a_deletion_that_ends_early_never_looks_complete() {
    let requests = permanent(&[MODULES, HALF_DELETED, NEXT]);
    let (mut deletion, reporter) = Deletion::channel(&requests);
    reporter.started(0);
    reporter.ended(0, Outcome::Deleted);
    reporter.started(1);
    drop(reporter);
    deletion.wait();

    assert!(deletion.is_finished());
    let outcomes = outcomes(&deletion);
    assert_eq!(outcomes[0], Some(&Outcome::Deleted));
    assert!(matches!(
        outcomes[1],
        Some(Outcome::Failed(Failure {
            gone: Gone::Unknown,
            ..
        }))
    ));
    assert_eq!(outcomes[2], Some(&Outcome::Refused(Refusal::Stopped)));
    assert_eq!(deletion.space().freed, None);
    assert!(deletion.history_problem().is_some());
}

#[test]
fn an_item_that_was_started_never_counts_as_untouched() {
    let requests = permanent(&[MODULES, HALF_DELETED, NEXT]);
    let failed = |outcome: Option<&Outcome>| matches!(outcome, Some(Outcome::Failed(_)));

    // Whatever is said about other items meanwhile.
    let (mut deletion, reporter) = Deletion::channel(&requests);
    reporter.started(0);
    reporter.ended(1, Outcome::Refused(Refusal::Missing));
    drop(reporter);
    deletion.wait();
    assert!(failed(outcomes(&deletion)[0]));

    let (mut deletion, reporter) = Deletion::channel(&requests);
    reporter.started(0);
    reporter.started(1);
    reporter.finish(Some(0));
    deletion.wait();
    assert!(failed(outcomes(&deletion)[0]));
    assert!(failed(outcomes(&deletion)[1]));
}

#[test]
fn sample_deletion_refuses_unsaved_work_that_the_user_was_not_shown() {
    let notebooks = || sample_items(&["projects/notebooks"]).remove(0);
    let refused = Outcome::Refused(Refusal::UnseenWork);

    for method in [Method::Trash, Method::Permanent] {
        let request = Request::new(notebooks(), method, nothing_to_warn_about());
        let deletion = delete(vec![request.typed("notebooks")]);
        assert_eq!(outcomes(&deletion), [Some(&refused)]);
    }
    let deletion = delete(trash(&["projects/notebooks"]));
    assert_eq!(outcomes(&deletion), [Some(&Outcome::Trashed)]);
    // Programs come and go, so these are no reason to refuse.
    let target = sample_items(&["projects/engine/target"]).remove(0);
    let request = Request::new(target, Method::Trash, nothing_to_warn_about());
    let deletion = delete(vec![request]);
    assert_eq!(outcomes(&deletion), [Some(&Outcome::Trashed)]);
}

#[test]
fn stopping_a_deletion_asks_for_no_further_items() {
    let (deletion, reporter) = Deletion::channel(&permanent(&[MODULES, NEXT]));
    assert!(!reporter.is_stopped());
    deletion.stop();
    assert!(reporter.is_stopped());

    let (deletion, reporter) = Deletion::channel(&permanent(&[MODULES]));
    drop(deletion);
    assert!(reporter.is_stopped());
}

#[test]
fn space_in_the_trash_is_never_counted_as_freed() {
    let requests = [trash(&[MODULES]), permanent(&[HALF_DELETED])].concat();
    let (mut deletion, reporter) = Deletion::channel(&requests);
    reporter.ended(0, Outcome::Trashed);
    reporter.ended(1, Outcome::Deleted);
    reporter.finish(Some(750_000_000));
    deletion.wait();

    let space = deletion.space();
    assert_eq!(space.in_trash, 1_200_000_000);
    assert_eq!(space.deleted, 800_000_000);
    assert_eq!(space.freed, Some(750_000_000));
}

#[test]
fn a_history_problem_hides_no_result() {
    let (mut deletion, reporter) = Deletion::channel(&trash(&[MODULES]));
    reporter.ended(0, Outcome::Trashed);
    reporter.history_problem("the disk is full");
    reporter.finish(Some(0));
    deletion.wait();

    assert_eq!(outcomes(&deletion), [Some(&Outcome::Trashed)]);
    assert_eq!(deletion.history_problem(), Some("the disk is full"));
}

#[test]
fn a_name_is_needed_for_careful_items_and_unsaved_work() {
    let needs_name = |level, warnings| Allowed { level, warnings }.needs_name();
    let unsaved = |work| Warning::UnsavedWork {
        repo: "/sample/sam/projects/shop".into(),
        work,
    };

    assert!(!needs_name(Level::Safe, vec![]));
    assert!(needs_name(Level::Careful, vec![]));
    let programs = vec!["node".into()];
    assert!(!needs_name(Level::Safe, vec![Warning::InUse { programs }]));
    assert!(!needs_name(Level::Safe, vec![Warning::UseUnknown]));
    for work in every_kind_of_unsaved_work() {
        assert!(needs_name(Level::Safe, vec![unsaved(work)]));
    }
}

fn every_kind_of_unsaved_work() -> Vec<UnsavedWork> {
    vec![
        UnsavedWork::Uncommitted { files: 1 },
        UnsavedWork::Untracked { files: 1 },
        UnsavedWork::Unpushed {
            branch: Some("main".into()),
            commits: 1,
        },
        UnsavedWork::Stashes { count: 1 },
        UnsavedWork::NoRemote,
        UnsavedWork::Ignored {
            names: vec![".env".into()],
            more: 0,
        },
        UnsavedWork::Unchecked,
    ]
}

/// Deletes with the sample until it is done.
fn delete(requests: Vec<Request>) -> Deletion {
    let mut deletion = sample::deleter().delete(requests);
    deletion.wait();
    deletion
}

#[track_caller]
fn check(path: &str) -> Result<Allowed, Refusal> {
    let mut checking = sample::deleter().check(sample_items(&[path]));
    checking.wait();
    checking.results()[0].clone().unwrap()
}

#[test]
fn sample_warnings_cover_every_kind_even_deep_inside_a_folder() {
    let shop = check(MODULES).unwrap();
    assert_eq!((shop.level, shop.warnings), (Level::Safe, vec![]));

    let projects = check("projects").unwrap();
    assert_eq!(projects.level, Level::Careful);
    for kind in every_kind_of_unsaved_work() {
        let same_kind = |warning: &Warning| match warning {
            Warning::UnsavedWork { repo, work } => {
                assert!(repo.starts_with("/sample/sam/projects/"));
                std::mem::discriminant(work) == std::mem::discriminant(&kind)
            }
            _ => false,
        };
        assert!(projects.warnings.iter().any(same_kind), "{kind:?}");
    }
    let has = |found: fn(&Warning) -> bool| projects.warnings.iter().any(found);
    assert!(has(|warning| matches!(warning, Warning::InUse { .. })));
    assert!(has(|warning| *warning == Warning::UseUnknown));

    let blog = check("projects/old-blog").unwrap();
    let no_remote = Warning::UnsavedWork {
        repo: "/sample/sam/projects/old-blog".into(),
        work: UnsavedWork::NoRemote,
    };
    assert_eq!(blog.warnings, [no_remote]);
}

#[test]
fn sample_checks_refuse_what_must_never_be_deleted() {
    let library = check("Library");
    assert_eq!(library, Err(Refusal::Protected(Protection::Itself)));
    let keychains = Refusal::Protected(Protection::WithContents);
    assert_eq!(check("Library/Keychains"), Err(keychains));

    let (mut scan, _reporter) = sample::reclaimable_unfinished();
    while scan.update() {}
    let target = item(&scan, "projects/engine/target");
    let mut checking = sample::deleter().check(vec![target.clone()]);
    checking.wait();
    assert_eq!(checking.results(), [Some(Err(Refusal::Unfinished))]);
    let deletion = delete(vec![Request::new(
        target,
        Method::Trash,
        nothing_to_warn_about(),
    )]);
    let refused = Outcome::Refused(Refusal::Unfinished);
    assert_eq!(outcomes(&deletion), [Some(&refused)]);
}

#[test]
fn sample_deletion_succeeds_either_way() {
    let deletion = delete(trash(&[MODULES]));
    assert_eq!(outcomes(&deletion), [Some(&Outcome::Trashed)]);
    assert_eq!(deletion.space().in_trash, 1_200_000_000);
    assert_eq!(deletion.space().freed, Some(0));

    let deletion = delete(permanent(&[MODULES]));
    assert_eq!(outcomes(&deletion), [Some(&Outcome::Deleted)]);
    let space = deletion.space();
    assert_eq!(space.in_trash, 0);
    // What is freed is measured, so it isn't quite the estimate.
    assert!(space.freed.unwrap() < space.deleted);
    assert_eq!(deletion.history_problem(), None);
}

#[test]
fn sample_deletion_of_several_goes_on_after_a_refusal_and_a_failure() {
    let deletion = delete(permanent(&[NEXT, HALF_DELETED, MODULES]));

    let outcomes = outcomes(&deletion);
    assert_eq!(outcomes[0], Some(&Outcome::Refused(Refusal::Changed)));
    let Some(Outcome::Failed(failure)) = outcomes[1] else {
        panic!("{outcomes:?}");
    };
    assert_eq!(failure.gone, Gone::Part { size: 400_000_000 });
    assert_eq!(outcomes[2], Some(&Outcome::Deleted));
    // The half that is gone counts too.
    assert_eq!(deletion.space().deleted, 1_600_000_000);
}

#[test]
fn sample_deletion_can_find_no_trash_no_history_and_no_measure() {
    let movie = "Movies/holiday.mov";
    let deletion = delete(trash(&[movie]));
    let unavailable = Outcome::Refused(Refusal::TrashUnavailable);
    assert_eq!(outcomes(&deletion), [Some(&unavailable)]);

    let deletion = delete(trash(&["projects/archive/target"]));
    assert_eq!(outcomes(&deletion), [Some(&Outcome::Trashed)]);
    assert!(deletion.history_problem().is_some());

    let deletion = delete(permanent(&["Library/Caches/Homebrew"]));
    assert_eq!(outcomes(&deletion), [Some(&Outcome::Deleted)]);
    assert_eq!(deletion.space().freed, None);
}

#[test]
fn sample_deletion_needs_the_name_of_a_careful_item() {
    let venv = "projects/notebooks/.venv";
    let request = || permanent(&[venv]).remove(0);
    let refused = Outcome::Refused(Refusal::NameNeeded);

    for request in [request(), request().typed(""), request().typed(".VENV")] {
        let deletion = delete(vec![request]);
        assert_eq!(outcomes(&deletion), [Some(&refused)]);
    }
    let deletion = delete(vec![request().typed(".venv")]);
    assert_eq!(outcomes(&deletion), [Some(&Outcome::Deleted)]);
    let deletion = delete(trash(&[venv]));
    assert_eq!(outcomes(&deletion), [Some(&Outcome::Trashed)]);
}

#[test]
fn sample_deletion_takes_careful_items_only_one_at_a_time() {
    let mut requests = trash(&[MODULES, "projects/notebooks/.venv"]);
    requests.extend(permanent(&["projects/archive/target"]));
    requests[2] = requests[2].clone().typed("target");

    let deletion = delete(requests);

    let refused = Outcome::Refused(Refusal::OnlyAlone);
    assert_eq!(
        outcomes(&deletion),
        [Some(&Outcome::Trashed), Some(&refused), Some(&refused)]
    );
}

#[test]
fn every_refusal_says_why_in_one_sentence() {
    let path = || "/sample/sam/inside".into();
    for (refusal, expected) in [
        (Refusal::Protected(Protection::Itself), "never deletes"),
        (Refusal::HoldsProtected { path: path() }, "/sam/inside"),
        (Refusal::Unfinished, "scan"),
        (Refusal::Missing, "no longer there"),
        (Refusal::Replaced, "something else"),
        (Refusal::Changed, "changed"),
        (Refusal::HoldsDisk { path: path() }, "/sam/inside"),
        (Refusal::CloudOnly { path: path() }, "cloud"),
        (Refusal::UnseenWork, "wasn't shown"),
        (Refusal::NameNeeded, "name"),
        (Refusal::OnlyAlone, "one at a time"),
        (Refusal::TrashUnavailable, "Trash"),
        (Refusal::Stopped, "stopped"),
        (
            Refusal::Uncertain {
                reason: "it can't be read".into(),
            },
            "it can't be read",
        ),
    ] {
        let text = refusal.to_string();
        assert!(text.contains(expected), "{text}");
        assert!(!text.contains('\n') && !text.ends_with('.'), "{text}");
    }
}
