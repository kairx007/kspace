//! Attempts to make the engine delete what it should have refused, or say
//! something untrue. They happen on the same pretend Mac as the other tests.
//! Every link leads to somewhere inside its temporary folder, so that even an
//! engine that followed one could reach nothing else.

use super::*;

/// What a request says when the user saw a careful item but typed nothing.
fn unnamed(item: &ScannedItem) -> Request {
    Request::new(item.clone(), Method::Permanent, allowed(Careful))
}

/// An engine that makes one change right after the recheck.
fn after_recheck(setup: &Setup, change: impl Fn() + Send + Sync + 'static) -> Engine {
    setup.engine_at(move |moment, _| {
        if moment == Moment::Rechecked {
            change();
        }
    })
}

// Requests that lie, or are out of date.

#[test]
fn a_careful_item_still_takes_its_name_if_it_was_safe_during_the_recheck() {
    let setup = Setup::new();
    let item = setup.item("shop/node_modules");
    let evidence = setup.path("shop/package.json");
    let engine = after_recheck(&setup, move || fs::remove_file(&evidence).unwrap());

    let outcome = delete(&engine, vec![unnamed(&item)]);

    assert!(setup.exists("shop/node_modules"), "{outcome:?}");
}

#[test]
fn what_was_seen_of_another_item_does_not_count() {
    let setup = Setup::new();
    for repo in ["notes", "site"] {
        setup
            .pretend
            .touch(&format!("{HOME}/projects/{repo}/.git/HEAD"));
    }
    let seen = check(&setup.engine(), &setup.item("notes")).unwrap();
    let request = Request::new(setup.item("site"), Method::Permanent, seen).typed("site");
    let outcome = delete(&setup.engine(), vec![request]);
    assert_eq!(outcome, [Outcome::Refused(Refusal::UnseenWork)]);
}

#[test]
fn odd_forms_of_a_name_are_not_the_name() {
    let setup = Setup::new();
    setup
        .pretend
        .touch(&format!("{HOME}/projects/Zoe\u{301}/one"));
    let item = setup.item("Zoe\u{301}");
    for typed in [
        "",
        "Zo\u{e9}",
        "zoe\u{301}",
        "Zoe\u{301} ",
        "Zoe\u{301}/",
        "Zoe\u{301}\0",
    ] {
        let outcome = delete(&setup.engine(), vec![unnamed(&item).typed(typed)]);
        assert_eq!(outcome, [Outcome::Refused(Refusal::NameNeeded)]);
    }
    assert!(item.path().exists());
}

// Repos.

#[test]
fn a_repo_created_around_the_item_after_the_recheck_is_noticed() {
    let setup = Setup::new();
    let item = setup.item("notes");
    let git = setup.path(".git");
    let engine = after_recheck(&setup, move || {
        fs::create_dir(&git).unwrap();
        fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    });

    let outcome = delete_one(&engine, &item);

    assert_eq!(outcome, Outcome::Refused(Refusal::UnseenWork));
}

/// `git --git-dir ~/.dotfiles --work-tree ~`, as many keep their settings.
#[test]
fn a_repo_kept_apart_from_its_files_is_not_passed_over() {
    let setup = Setup::new();
    let home = setup.pretend.root.join(HOME);
    let git = home.join(".dotfiles");
    for folder in ["objects", "refs"] {
        fs::create_dir_all(git.join(folder)).unwrap();
    }
    fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    let home = home.display();
    for config in [
        format!("[core]\n\tworktree = {home}\n"),
        format!("[core]\n\tworktree = \"{home}\"\n# worktree = {home}/projects/site\n"),
        format!("[core]\n\tworktree = {home}\n[other]\n\tworktree = {home}/projects/site\n"),
        "[core]\n\tworktree = ../projects/notes/inner\n".into(),
        format!("[core]\n\tworktree = {home} ; where it all is\n"),
    ] {
        fs::write(git.join("config"), &config).unwrap();

        let found = check(&setup.engine(), &setup.item("notes")).unwrap();

        assert!(!found.warnings.is_empty(), "{config}");
    }
    // One for something else says nothing about the item.
    let config = format!("[core]\n\tworktree = {home}/projects/site\n");
    fs::write(git.join("config"), config).unwrap();
    let found = check(&setup.engine(), &setup.item("notes")).unwrap();
    assert_eq!(found.warnings, []);
}

/// The same without the setting, as the usual instructions leave it. Only what
/// it tracks tells what it is about.
#[test]
fn a_repo_kept_apart_that_tracks_the_item_is_not_passed_over() {
    let setup = Setup::new();
    let git = setup.pretend.root.join(HOME).join(".dotfiles");
    let (git, home) = (git.to_str().unwrap(), git.parent().unwrap());
    setup.git("", &["init", "-q", "--bare", git]);
    let (dir, work) = (format!("--git-dir={git}"), home.to_str().unwrap());
    let work = format!("--work-tree={work}");
    setup.git("", &[&dir, &work, "add", "notes/one"]);

    let found = check(&setup.engine(), &setup.item("notes")).unwrap();
    assert_eq!(found.warnings, unchecked(&[PathBuf::from(git)]));
    let found = check(&setup.engine(), &setup.item("letter")).unwrap();
    assert_eq!(found.warnings, []);
}

#[test]
fn a_repo_inside_the_data_of_another_is_not_passed_over() {
    let setup = Setup::new();
    for repo in ["notes/.git", "notes/.git/tools/own/.git"] {
        setup.pretend.touch(&format!("{HOME}/projects/{repo}/HEAD"));
    }
    let found = check(&setup.engine(), &setup.item("notes")).unwrap();
    let repos = [setup.path("notes"), setup.path("notes/.git/tools/own")];
    assert_eq!(found.warnings, unchecked(&repos));
}

#[test]
fn unusual_layouts_of_a_repo_are_not_passed_over() {
    // A link to the data, and a link that leads nowhere.
    for target in ["../site", "nowhere"] {
        let setup = Setup::new();
        symlink(target, setup.path("notes/.git")).unwrap();
        for path in ["notes", "notes/inner"] {
            let found = check(&setup.engine(), &setup.item(path)).unwrap();
            let repo = [setup.path("notes")];
            assert_eq!(found.warnings, unchecked(&repo), "{target} {path}");
        }
    }
    // As for `--separate-git-dir`, in odd letter case and with a link.
    let setup = Setup::new();
    let data = setup.path("notes/data");
    fs::create_dir_all(data.join("REFS")).unwrap();
    symlink("elsewhere", data.join("objects")).unwrap();
    fs::write(data.join("head"), "").unwrap();
    let found = check(&setup.engine(), &setup.item("notes")).unwrap();
    assert_eq!(found.warnings, unchecked(&[data]));
}

// Protected items by other ways.

/// The item at a path, from a scan of the folder around it.
fn item_at(setup: &Setup, path: &str) -> ScannedItem {
    let (around, name) = path.rsplit_once('/').unwrap();
    item_of(&setup.pretend.scan(around), name)
}

/// Makes a key folder a link to one elsewhere, and checks that the engine
/// refuses to delete that one.
#[track_caller]
fn assert_moved_folder_is_protected(setup: &Setup, key: &str, real: &str) {
    let root = &setup.pretend.root;
    setup.pretend.touch(&format!("{real}/letter"));
    let key = root.join(key);
    fs::create_dir_all(key.parent().unwrap()).unwrap();
    symlink(root.join(real), &key).unwrap();
    let outcome = delete_one(&setup.engine(), &item_at(setup, real));
    assert!(
        matches!(outcome, Outcome::Refused(Refusal::Protected(_))),
        "{outcome:?}"
    );
    assert!(root.join(real).join("letter").exists());
}

#[test]
fn a_key_folder_moved_elsewhere_is_protected() {
    let setup = Setup::new();
    let key = format!("{HOME}/Documents");
    assert_moved_folder_is_protected(&setup, &key, "opt/moved/docs");
    // And whatever holds it.
    let path = setup.pretend.root.join("opt/moved/docs");
    let around = item_at(&setup, "opt/moved");
    assert_refused(&setup.engine(), &around, &Refusal::HoldsProtected { path });
}

#[test]
fn a_key_folder_moved_to_a_share_is_protected() {
    let mut setup = Setup::new();
    let share = "//sam@nas/share";
    setup.pretend.attach("Volumes/NAS", share, "smbfs", false);
    let key = format!("{HOME}/Documents");
    assert_moved_folder_is_protected(&setup, &key, "Volumes/NAS/files/docs");
    // And whatever holds it.
    let path = setup.pretend.root.join("Volumes/NAS/files/docs");
    let around = item_at(&setup, "Volumes/NAS/files");
    assert_refused(&setup.engine(), &around, &Refusal::HoldsProtected { path });
}

#[test]
fn a_key_folder_that_another_user_moved_is_protected() {
    let setup = Setup::new();
    assert_moved_folder_is_protected(&setup, "Users/alex/Documents", "opt/moved/docs");
}

#[test]
fn odd_letters_do_not_hide_a_protected_folder_of_another_user() {
    // The usual disk takes each of these for `.ssh`.
    for name in [".\u{17f}sh", ".\u{df}h"] {
        let setup = Setup::new();
        let key = setup.pretend.root.join("Users/alex/.ssh/id");
        setup.pretend.touch(&format!("Users/alex/{name}/id"));
        if key.exists() {
            let item = item_at(&setup, &format!("Users/alex/{name}"));
            let outcome = delete_one(&setup.engine(), &item);
            assert!(key.exists(), "{name}: {outcome:?}");
        }
    }
}

#[test]
fn an_odd_home_folder_leaves_every_home_protected() {
    for home in ["nowhere", "link", "Users/sam/projects/letter"] {
        let mut setup = Setup::new();
        setup.pretend.touch(&format!("{HOME}/.ssh/id"));
        symlink("Users/sam", setup.pretend.root.join("link")).unwrap();
        setup.pretend.set_home(home);
        for path in [HOME, "Users/sam/.ssh", "Users/sam/.ssh/id"] {
            let item = claimed_as_is(&setup.pretend.root.join(path));
            let refused = check(&setup.engine(), &item).unwrap_err();
            assert!(matches!(refused, Refusal::Protected(_)), "{home} {path}");
            let outcome = delete_one(&setup.engine(), &item);
            assert_eq!(outcome, Outcome::Refused(refused));
        }
    }
}

// Changes since the scan, and swaps during the removal.

#[test]
fn a_file_rewritten_with_the_same_length_and_time_is_refused() {
    let setup = Setup::new();
    let path = setup.path("notes/one");
    fs::write(&path, "old work").unwrap();
    let item = setup.item("notes");
    let modified = fs::metadata(&path).unwrap().modified().unwrap();
    fs::write(&path, "new work").unwrap();
    let file = File::options().write(true).open(&path).unwrap();
    file.set_modified(modified).unwrap();

    let outcome = delete_one(&setup.engine(), &item);

    assert_eq!(outcome, Outcome::Refused(Refusal::Changed));
}

/// Editors save by putting a new file in the place of the old one. If that
/// fails, they still have the work, and here the draft is still there.
#[test]
fn a_file_saved_right_before_its_removal_is_kept() {
    let setup = Setup::new();
    let (file, draft) = (setup.path("notes/one"), setup.path("draft"));
    fs::write(&draft, "new work").unwrap();
    let reached = Arc::new(AtomicBool::new(false));
    let saving = Arc::clone(&reached);
    let engine = setup.engine_at(move |moment, path| {
        if moment == Moment::Removing && path == file {
            saving.store(true, Ordering::Relaxed);
            let _ = fs::rename(&draft, &file);
        }
    });

    let outcome = delete_one(&engine, &setup.item("notes"));

    assert!(reached.load(Ordering::Relaxed));
    let holds = |path| fs::read(setup.path(path)).is_ok_and(|work| work == b"new work");
    assert!(holds("notes/one") || holds("draft"), "{outcome:?}");
}

/// Saves in both ways that programs have, at every step there is. Whatever a
/// program was told is saved must be there afterwards.
#[test]
fn nothing_saved_by_its_path_at_any_step_is_lost() {
    for in_place in [false, true] {
        for (file, item) in [
            ("notes/one", "notes"),
            ("notes/two", "notes"),
            ("notes/inner/three", "notes"),
            ("notes/new", "notes"),
            ("letter", "letter"),
        ] {
            let mut saved_once = false;
            for step in 0.. {
                assert!(step < 50, "the steps should have run out");
                let setup = Setup::new();
                let (path, draft) = (setup.path(file), setup.path("draft"));
                fs::write(&draft, "new work").unwrap();
                let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
                let saved = Arc::new(AtomicBool::new(false));
                let (counted, saving) = (Arc::clone(&count), Arc::clone(&saved));
                let engine = setup.engine_at(move |_, _| {
                    if counted.fetch_add(1, Ordering::Relaxed) == step {
                        let result = if in_place {
                            fs::write(&path, "new work")
                        } else {
                            fs::rename(&draft, &path)
                        };
                        saving.store(result.is_ok(), Ordering::Relaxed);
                    }
                });
                let outcome = delete_one(&engine, &setup.item(item));
                if saved.load(Ordering::Relaxed) {
                    saved_once = true;
                    let work = fs::read(setup.path(file)).unwrap_or_default();
                    assert_eq!(work, b"new work", "{file} {step}: {outcome:?}");
                }
                if count.load(Ordering::Relaxed) <= step {
                    assert_eq!(outcome, Outcome::Deleted);
                    break;
                }
            }
            assert!(saved_once, "{file}");
        }
    }
}

// What is said afterwards.

#[test]
fn space_that_another_hard_link_still_holds_is_not_called_deleted() {
    let setup = Setup::new();
    fs::write(setup.path("notes/one"), vec![1; 1 << 20]).unwrap();
    fs::hard_link(setup.path("notes/one"), setup.path("kept")).unwrap();
    let scan = setup.pretend.scan(&format!("{HOME}/projects/notes"));
    let one = scan.tree().children(EntryId::ROOT);
    let one = one
        .into_iter()
        .find(|entry| entry.name == "one")
        .unwrap()
        .id;

    let mut deletion = setup.engine().delete(vec![request(&scan.item(one))]);
    deletion.wait();

    let outcome = deletion.results().next().unwrap().outcome;
    assert_eq!(outcome, Some(&Outcome::Deleted));
    assert!(setup.exists("kept"));
    assert_eq!(deletion.space().deleted, 0, "nothing should be free");
}

#[test]
fn a_file_that_lsof_only_half_describes_leaves_the_use_unknown() {
    let setup = Setup::new();
    let item = setup.item("notes");
    let inode = fs::metadata(setup.path("notes/one")).unwrap().ino();
    let printed = format!("p7\ncvim\nf3\ni{inode}\n");
    let found = check(&setup.with_answer(0, &printed), &item).unwrap();
    assert_eq!(found.warnings, [Warning::UseUnknown]);
}

#[test]
fn a_crash_half_way_is_reported_as_one() {
    let setup = Setup::new();
    let safe = |path| Request::new(setup.item(path), Method::Permanent, allowed(Safe));
    let requests = vec![safe("shop/node_modules"), safe("site/node_modules")];
    let engine = setup.engine_at(|moment, path| {
        let first = path.ends_with("shop/node_modules/pad/lib");
        assert!(moment != Moment::Removing || !first, "a crash for the test");
    });
    let outcomes = delete(&engine, requests);
    assert_failed(&outcomes[0], "unexpectedly", Gone::Unknown);
    assert_eq!(outcomes[1], Outcome::Refused(Refusal::Stopped));
    assert!(setup.exists("shop/node_modules/pad/lib"));
    assert!(setup.exists("site/node_modules/pad/index.js"));
}

/// Tries every step there is, one deletion for each.
#[test]
fn moving_a_folder_away_at_any_step_loses_nothing_from_elsewhere() {
    let files = ["one", "two", "inner/three"];
    for swapped in ["notes", "notes/inner", ""] {
        for step in 0.. {
            assert!(step < 50, "the steps should have run out");
            let setup = Setup::new();
            for file in files.iter().chain(&["notes/one", "notes/inner/three"]) {
                setup.pretend.touch(&format!("{HOME}/precious/{file}"));
            }
            let precious = setup.pretend.root.join(HOME).join("precious");
            let kept = setup.pretend.root.join(HOME).join("kept");
            let place = setup.path(swapped);
            let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let (counted, other) = (Arc::clone(&count), precious.clone());
            let engine = setup.engine_at(move |_, _| {
                if counted.fetch_add(1, Ordering::Relaxed) == step {
                    // What is swapped may be gone by now.
                    if fs::rename(&place, &kept).is_ok() {
                        fs::rename(&other, &place).unwrap();
                    }
                }
            });
            let outcome = delete_one(&engine, &setup.item("notes"));
            let moved = !precious.exists();
            let now = if moved { setup.path(swapped) } else { precious };
            for file in files.iter().chain(&["notes/one", "notes/inner/three"]) {
                assert!(
                    now.join(file).exists(),
                    "{swapped} {step} {file}: {outcome:?}"
                );
            }
            // Moved right before the last removal, the item is still the one
            // that goes, so what counts is whether this is true.
            if outcome == Outcome::Deleted && moved {
                let kept = setup.pretend.root.join(HOME).join("kept");
                assert!(swapped.is_empty() && kept.exists(), "{swapped} {step}");
                assert!(!kept.join("notes").exists(), "{swapped} {step}");
            }
            if count.load(Ordering::Relaxed) <= step {
                break;
            }
        }
    }
}
