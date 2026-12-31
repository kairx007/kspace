//! Moving items to the Trash, which is a pretend one in the temporary folder.

use super::*;

const TRASH: &str = "Users/sam/.Trash";

fn in_trash(setup: &Setup, path: &str) -> PathBuf {
    setup.pretend.root.join(TRASH).join(path)
}

/// What was asked of the Trash.
fn asked(setup: &Setup) -> Vec<String> {
    let mut recorded = setup.pretend.programs.recorded();
    recorded.retain(|command| command.starts_with("trash "));
    recorded
}

fn safe(setup: &Setup, path: &str) -> Request {
    Request::new(setup.item(path), Method::Trash, allowed(Safe))
}

#[test]
fn files_folders_and_links_are_moved_whole_and_nothing_else() {
    let setup = Setup::new();
    symlink(setup.path("shop"), setup.path("link")).unwrap();
    symlink(setup.path("nowhere"), setup.path("broken")).unwrap();

    for path in ["letter", "notes", "link", "broken"] {
        let before = inode(&setup.path(path));
        let item = setup.item(path);
        assert_eq!(trash_one(&setup.engine(), &item), Outcome::Trashed);
        assert!(!setup.exists(path), "{path}");
        assert_eq!(inode(&in_trash(&setup, path)), before, "{path}");
    }

    assert!(in_trash(&setup, "notes/inner/three").exists());
    assert!(setup.exists("shop/node_modules/pad/lib/deep/a.js"));
}

#[test]
fn an_item_can_be_moved_back() {
    let setup = Setup::new();
    let request = Request::new(setup.item("notes"), Method::Trash, allowed(Careful));
    // No name is needed, as nothing is lost.
    assert_eq!(delete(&setup.engine(), vec![request]), [Outcome::Trashed]);

    fs::rename(in_trash(&setup, "notes"), setup.path("notes")).unwrap();

    for file in ["one", "two", "inner/three"] {
        assert!(setup.exists(&format!("notes/{file}")), "{file}");
    }
}

#[test]
fn several_items_of_one_name_are_all_kept() {
    let setup = Setup::new();
    let requests = ["shop/node_modules", "site/node_modules"].map(|path| safe(&setup, path));
    let size: u64 = requests.iter().map(|request| request.item().size()).sum();
    let mut deletion = setup.engine().delete(requests.into());
    deletion.wait();

    let outcomes = deletion.results().map(|result| result.outcome.unwrap());
    assert!(outcomes.eq([&Outcome::Trashed; 2]));
    let space = deletion.space();
    assert_eq!((space.in_trash, space.deleted), (size, 0));
    assert_eq!(space.freed, Some(0), "nothing is freed yet");
    assert!(in_trash(&setup, "node_modules/pad/lib/deep/a.js").exists());
    assert!(in_trash(&setup, "node_modules 2/pad/index.js").exists());
}

#[test]
fn without_a_trash_the_item_stays_and_nothing_else_is_tried() {
    let setup = Setup::new();
    let programs = crate::programs::tests::PretendPrograms::default();
    let mac = setup.pretend.mac.clone().with_programs(programs.clone());
    let engine = setup.engine_on(move || Ok(mac.clone()), |_, _| {});

    let requests = ["shop/node_modules", "site/node_modules"].map(|path| safe(&setup, path));
    let outcomes = delete(&engine, requests.into());

    let refused = Outcome::Refused(Refusal::TrashUnavailable);
    assert_eq!(outcomes, [refused.clone(), refused]);
    assert_eq!(programs.recorded().len(), 2);
    assert!(setup.exists("shop/node_modules/pad/lib/deep/a.js"));
    assert!(setup.exists("site/node_modules/pad/index.js"));
}

#[test]
fn a_move_that_fails_leaves_the_item_and_says_why() {
    let setup = Setup::new();
    let trash = in_trash(&setup, "");
    fs::create_dir(&trash).unwrap();
    mode(&trash, 0o500);

    let outcome = trash_one(&setup.engine(), &setup.item("notes"));

    mode(&trash, 0o700);
    assert_failed(&outcome, "Permission denied", Gone::Nothing);
    assert!(setup.exists("notes/one") && setup.exists("notes/inner/three"));
}

#[test]
fn a_refused_item_never_gets_as_far_as_the_trash() {
    let setup = Setup::new();
    let changed = safe(&setup, "shop/node_modules");
    fs::write(setup.path("shop/node_modules/new"), "").unwrap();
    let requests = vec![changed, safe(&setup, "site/node_modules")];

    let outcomes = delete(&setup.engine(), requests);

    // The rest go on.
    assert_eq!(
        outcomes,
        [Outcome::Refused(Refusal::Changed), Outcome::Trashed]
    );
    let moved = setup.path("site/node_modules");
    assert_eq!(asked(&setup), [format!("trash {}", moved.display())]);
}

#[test]
fn a_swap_before_the_last_look_is_refused() {
    let when = (Moment::Rechecked, "notes");
    let (setup, outcome) = swap_by(Method::Trash, when, "notes", link);
    assert_eq!(outcome, Outcome::Refused(Refusal::Replaced));
    assert!(kept(&setup, "one") && asked(&setup).is_empty());

    let (setup, outcome) = swap_by(Method::Trash, when, "", link);
    let Outcome::Refused(Refusal::Uncertain { .. }) = outcome else {
        panic!("{outcome:?}");
    };
    assert!(kept(&setup, "notes/one") && asked(&setup).is_empty());
}

#[test]
fn what_took_the_place_of_the_item_is_put_back() {
    let folder = |place: &Path, _: &Path| {
        fs::create_dir(place).unwrap();
        fs::write(place.join("mine"), "").unwrap();
    };
    let when = (Moment::Trashing, "notes");
    // `swap` checks that whatever a link leads to is still there. The last
    // swaps the folder around, so the Trash gets the `notes` in another.
    for (swapped, (setup, outcome)) in [
        ("folder", swap_by(Method::Trash, when, "notes", folder)),
        ("link", swap_by(Method::Trash, when, "notes", link)),
        ("around", swap_by(Method::Trash, when, "", link)),
    ] {
        assert_failed(&outcome, "it was put back from the Trash", Gone::Nothing);
        assert!(inode(&in_trash(&setup, "notes")).is_none(), "{swapped}");
        assert_eq!(asked(&setup).len(), 1, "{swapped}");
        match swapped {
            "folder" => assert!(setup.exists("notes/mine") && kept(&setup, "inner/three")),
            "link" => assert!(setup.path("notes").is_symlink() && kept(&setup, "inner/three")),
            _ => assert!(kept(&setup, "notes/inner/three")),
        }
    }
}

/// Moves `notes` to the Trash after a file took its place, and lets `then`
/// change something before what was moved is looked at.
fn replaced(then: impl Fn(&Path) + Send + Sync + 'static) -> (Setup, Outcome) {
    let setup = Setup::new();
    let kept = setup.pretend.root.join(HOME).join("kept");
    let engine = setup.engine_at(move |moment, path| match moment {
        Moment::Trashing => {
            fs::rename(path, &kept).unwrap();
            fs::write(path, "other").unwrap();
        }
        Moment::Trashed => then(path),
        _ => {}
    });
    let outcome = trash_one(&engine, &setup.item("notes"));
    (setup, outcome)
}

#[test]
fn putting_back_never_overwrites_anything() {
    let (setup, outcome) = replaced(|path| fs::write(path, "newer").unwrap());

    let there = in_trash(&setup, "notes");
    let expected = format!("in the Trash as \"{}\"", there.display());
    assert_failed(&outcome, &expected, Gone::Unknown);
    assert_failed(&outcome, "couldn't be put back: File exists", Gone::Unknown);
    assert_eq!(fs::read(setup.path("notes")).unwrap(), b"newer");
    assert_eq!(fs::read(there).unwrap(), b"other");
    assert!(kept(&setup, "inner/three"));
}

#[test]
fn an_item_that_vanishes_before_the_move_is_not_called_trashed() {
    let setup = Setup::new();
    let kept = setup.pretend.root.join(HOME).join("kept");
    let engine = setup.engine_at(move |moment, path| {
        if moment == Moment::Trashing {
            fs::rename(path, &kept).unwrap();
        }
    });

    let outcome = trash_one(&engine, &setup.item("notes"));

    assert_failed(&outcome, "no longer where it was", Gone::Unknown);
    assert!(self::kept(&setup, "inner/three"));
}

/// Moves an item to a Trash that kspace may not look into afterwards, as macOS
/// can decide.
fn hidden(path: &str, before: impl Fn(&Path) + Send + Sync + 'static) -> (Setup, Outcome) {
    let setup = Setup::new();
    symlink("one", setup.path("link")).unwrap();
    let trash = in_trash(&setup, "");
    let hide = trash.clone();
    let engine = setup.engine_at(move |moment, path| match moment {
        Moment::Trashing => before(path),
        Moment::Trashed => mode(&hide, 0o000),
        _ => {}
    });
    let outcome = trash_one(&engine, &setup.item(path));
    mode(&trash, 0o700);
    (setup, outcome)
}

#[test]
fn an_item_is_found_in_a_trash_that_cannot_be_looked_into() {
    for path in ["notes", "letter"] {
        let (setup, outcome) = hidden(path, |_| {});
        assert_eq!(outcome, Outcome::Trashed, "{path}");
        assert!(in_trash(&setup, path).exists());
    }
}

#[test]
fn what_cannot_be_checked_in_the_trash_is_said_to_be_uncertain() {
    // Something else took the place of the item.
    let (setup, outcome) = hidden("letter", |path| {
        fs::rename(path, path.with_file_name("old")).unwrap();
        fs::write(path, "other").unwrap();
    });
    assert_failed(&outcome, "that couldn't be checked", Gone::Unknown);
    let old = format!("The item itself is at \"{}\"", setup.path("old").display());
    assert_failed(&outcome, &old, Gone::Unknown);
    assert!(in_trash(&setup, "letter").exists() && setup.exists("old"));
    // A link can't be followed there.
    let (_, outcome) = hidden("link", |_| {});
    assert_failed(&outcome, "that couldn't be checked", Gone::Unknown);
}

#[test]
fn a_trashed_item_is_no_longer_where_it_was() {
    let setup = Setup::new();
    let item = setup.item("letter");
    assert_eq!(trash_one(&setup.engine(), &item), Outcome::Trashed);
    assert_refused(&setup.engine(), &item, &Refusal::Missing);
    assert!(in_trash(&setup, "letter").exists());
}

/// On exFAT an empty file gets another inode by being moved, and nothing can be
/// put back for sure without overwriting.
#[test]
fn an_empty_file_on_an_exfat_disk_is_recognised_in_the_trash() {
    let setup = Setup::new();
    let image = Image::formatted("ExFAT");
    let disk = setup.path("notes/inner");
    image.attach(&disk);
    let trash = disk.join("pretend trash");
    let programs = &setup.pretend.programs;
    programs.set_trash(&setup.pretend.root, trash.clone());
    let folder = format!("{HOME}/projects/notes/inner");
    let item = || item_of(&setup.pretend.scan(&folder), "on the disk");
    let before = inode(&disk.join("on the disk"));

    assert_eq!(trash_one(&setup.engine(), &item()), Outcome::Trashed);
    assert_ne!(inode(&trash.join("on the disk")), before);

    fs::write(disk.join("on the disk"), "one").unwrap();
    let kept = disk.join("kept");
    let engine = setup.engine_at(move |moment, path| {
        if moment == Moment::Trashing {
            fs::rename(path, &kept).unwrap();
            fs::write(path, "other").unwrap();
        }
    });
    let outcome = trash_one(&engine, &item());
    assert_failed(&outcome, "couldn't be put back", Gone::Unknown);
    let other = trash.join("on the disk 2");
    assert_failed(&outcome, &other.display().to_string(), Gone::Unknown);
    assert_eq!(fs::read(other).unwrap(), b"other");
    assert_eq!(fs::read(disk.join("kept")).unwrap(), b"one");
}
