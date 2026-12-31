//! The `tui` seam for selecting and deleting several items: press keys and
//! check the text on an in-memory screen. Nothing here ever touches the disk.

#[allow(dead_code, reason = "each test file uses a part of it")]
mod support;

use std::path::Path;

use kspace_core::{
    Allowed, Category, Checked, DeletionReporter, Detection, EntryId, EntryKind, Evidence, Failure,
    Gone, Level, Method, Outcome, Protection, Refusal, Reporter, Scan, Unreadable, UnsavedWork,
    Warning, sample,
};
use kspace_tui::App;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::KeyCode;

use support::{Asked, ENTER, ESC, Screen, entry};

const TAB: KeyCode = KeyCode::Tab;

fn sample_app() -> Screen {
    Screen::new(App::new(sample::reclaimable(), sample::deleter()))
}

/// Presses Space on entries of the folder browser, each from the top.
#[track_caller]
fn select(screen: &mut Screen, paths: &[&str]) {
    for path in paths {
        for _ in 0..5 {
            screen.press('h');
        }
        screen.go_to(path);
        screen.press(' ');
    }
}

fn resize(screen: &mut Screen, width: u16, height: u16) {
    screen.terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
}

fn safe() -> Detection {
    Detection::safe(Category::new("Rust"), Evidence::new("Cargo.toml"))
}

/// A running scan of `/files`, with these finished Safe folders. The first is
/// 1 GB, the second 2 GB, and so on.
fn safe_folders(names: &[String]) -> (Scan, Reporter, Vec<EntryId>) {
    let (scan, reporter) = Scan::channel(Path::new("/files"), 0);
    let folders = names.iter().map(|name| entry(name, EntryKind::Folder, 0));
    let ids = reporter.entries(EntryId::ROOT, folders.collect());
    for (index, &id) in ids.iter().enumerate() {
        let size = (index as u64 + 1) * 1_000_000_000;
        reporter.entries(id, vec![entry("file", EntryKind::File, size)]);
        reporter.detected(id, safe());
        reporter.folder_done(id);
    }
    (scan, reporter, ids)
}

/// Folders `a`, `b` and so on, all selected.
fn all_selected(count: u8) -> (Screen, Asked, Reporter, Vec<EntryId>) {
    let names: Vec<_> = (0..count)
        .map(|n| char::from(b'a' + n).to_string())
        .collect();
    let (scan, reporter, ids) = safe_folders(&names);
    let asked = Asked::default();
    let mut screen = Screen::new(App::new(scan, asked.clone()));
    for _ in 0..count {
        screen.press(' ');
        screen.press('j');
    }
    (screen, asked, reporter, ids)
}

#[test]
fn space_selects_and_clears_a_safe_item_in_the_browser() {
    let mut screen = sample_app();
    screen.assert_lacks(&["selected"]);

    select(&mut screen, &["projects/shop/node_modules"]);
    screen.assert_shows(&["1 selected, 1.2 GB", "\">*  1.2 GB", "d delete"]);

    select(&mut screen, &["projects/engine/target"]);
    screen.assert_shows(&["2 selected, 6.2 GB"]);

    screen.press(' ');
    screen.assert_shows(&["1 selected, 1.2 GB"]);
    select(&mut screen, &["projects/shop/node_modules"]);
    screen.assert_lacks(&["selected", "*"]);
}

#[test]
fn space_works_in_reclaimable_and_a_cache_check_with_one_selection_for_all_views() {
    let mut screen = sample_app();
    select(&mut screen, &["projects/engine/target"]);

    screen.press(TAB);
    screen.assert_shows(&["Reclaimable in", "1 selected, 5.0 GB"]);
    // Rust build output, where the biggest is the one just selected.
    screen.press('l');
    screen.assert_shows(&["*  5.0 GB Safe", "1 selected, 5.0 GB"]);
    screen.press(' ');
    screen.assert_lacks(&["selected"]);
    screen.press(' ');
    screen.press(TAB);
    screen.assert_shows(&["1 selected, 5.0 GB"]);

    let mut screen = Screen::new(App::cache_check(sample::reclaimable(), sample::deleter()));
    screen.press('l');
    screen.press(' ');
    screen.assert_shows(&["1 selected, 5.0 GB"]);
}

#[test]
fn space_on_anything_else_says_why_nothing_happened() {
    for (path, reason) in [
        ("projects/notebooks/.venv", "it is Careful. Only Safe items"),
        ("projects", "it is Careful"),
        ("Library", "it is Protected"),
    ] {
        let mut screen = sample_app();
        select(&mut screen, &[path]);
        screen.assert_shows(&["Not selected", reason]);
        screen.assert_lacks(&["1 selected"]);
        // Until the next key.
        screen.press('j');
        screen.assert_lacks(&["Not selected"]);
    }
    let mut screen = sample_app();
    screen.press(TAB);
    screen.press(' ');
    screen.assert_shows(&["Open a category to select items in it"]);

    let (scan, reporter) = Scan::channel(Path::new("/files"), 0);
    let mut screen = Screen::new(App::new(scan, Asked::default()));
    screen.press(' ');
    screen.assert_shows(&["Nothing here to select"]);
    let id = reporter.entries(EntryId::ROOT, vec![entry("a", EntryKind::Folder, 0)])[0];
    reporter.detected(id, safe());
    screen.press(' ');
    screen.assert_shows(&["Not selected: it is still being scanned"]);
    reporter.folder_unreadable(id, Unreadable::Permission);
    screen.press(' ');
    screen.assert_shows(&["Not selected: part of it couldn't be read"]);
}

#[test]
fn an_item_whose_scan_ended_early_can_not_be_selected() {
    let (scan, reporter) = Scan::channel(Path::new("/files"), 0);
    let id = reporter.entries(EntryId::ROOT, vec![entry("a", EntryKind::Folder, 0)])[0];
    reporter.detected(id, safe());
    drop(reporter);
    let mut screen = Screen::new(App::new(scan, Asked::default()));
    screen.press(' ');
    screen.assert_shows(&["Not selected: it wasn't fully scanned"]);
}

#[test]
fn an_item_that_is_no_longer_safe_is_cleared_and_the_user_told_until_seen() {
    let careful = Detection::careful(Category::new("Rust"), None);
    type Change = Box<dyn Fn(&Reporter, EntryId)>;
    let changes: [Change; 2] = [
        Box::new(move |reporter, id| reporter.detected(id, careful.clone())),
        Box::new(|reporter, id| reporter.protected(id, Protection::Itself)),
    ];
    for change in changes {
        let (mut screen, _asked, reporter, ids) = all_selected(2);
        screen.assert_shows(&["2 selected, 3.0 GB"]);

        change(&reporter, ids[0]);

        screen.assert_shows(&["1 selected, 2.0 GB", "1 item isn't Safe any more"]);
        // Not only until the next key, which may already be on its way.
        screen.press('j');
        screen.assert_shows(&["1 item isn't Safe any more"]);
    }
}

#[test]
fn an_item_found_to_be_inside_another_is_not_counted_with_it() {
    let (scan, reporter) = Scan::channel(Path::new("/files"), 0);
    let outer = reporter.entries(EntryId::ROOT, vec![entry("outer", EntryKind::Folder, 0)])[0];
    let inner = reporter.entries(outer, vec![entry("inner", EntryKind::Folder, 0)])[0];
    reporter.entries(inner, vec![entry("file", EntryKind::File, 1_000)]);
    reporter.detected(inner, safe());
    reporter.folder_done(inner);
    let mut screen = Screen::new(App::new(scan, Asked::default()));
    select(&mut screen, &["outer/inner"]);
    screen.assert_shows(&["1 selected, 1.0 KB"]);

    reporter.detected(outer, safe());
    reporter.folder_done(outer);

    screen.assert_lacks(&["1 selected"]);
    select(&mut screen, &["outer"]);
    screen.assert_shows(&["1 selected, 1.0 KB"]);
}

#[test]
fn the_selection_stays_visible_in_every_window() {
    let (mut screen, ..) = all_selected(3);
    for tab in [false, true, true] {
        if tab {
            screen.press(TAB);
            screen.press('l');
        }
        for width in 9..80 {
            for height in 1..12 {
                resize(&mut screen, width, height);
                let text = screen.text();
                assert!(text.contains("6.0 GB"), "{width}x{height}\n{text}");
                let count = if width < 18 {
                    "3: 6.0 GB"
                } else {
                    "3 selected, 6.0 GB"
                };
                assert!(text.contains(count), "{width}x{height}\n{text}");
                if height >= 3 {
                    assert!(text.contains("\">"), "{width}x{height}\n{text}");
                }
            }
        }
        for (width, height) in [(0, 0), (1, 1), (5, 3), (8, 5)] {
            resize(&mut screen, width, height);
            screen.draw();
        }
        resize(&mut screen, 70, 24);
    }
    // The reason has a place in low windows too, beside the selection.
    for height in 1..8 {
        let mut screen = sample_app();
        select(&mut screen, &["projects/engine/target", "projects"]);
        resize(&mut screen, 70, height);
        screen.assert_shows(&["1 selected, 5.0 GB", "Not selected"]);
    }
}

#[test]
fn nothing_is_selected_without_space() {
    let mut screen = sample_app();
    for key in ['j', 'l', 'j', 'h', 'o', 's', 's', 'k'] {
        screen.press(key);
        screen.assert_lacks(&["selected"]);
        screen.press(TAB);
        screen.assert_lacks(&["selected"]);
    }
}

/// Allows every item of the last check, apart from those with another result.
fn answer(asked: &Asked, mut special: Vec<(&str, Checked)>) {
    let notes = asked.0.borrow();
    let (items, reporter) = notes.checks.last().unwrap();
    for (index, item) in items.iter().enumerate() {
        let result = match special.iter().position(|(name, _)| item.name() == *name) {
            Some(position) => special.swap_remove(position).1,
            None => allowed(Level::Safe, vec![]),
        };
        reporter.checked(index, result);
    }
    assert!(special.is_empty());
}

fn allowed(level: Level, warnings: Vec<Warning>) -> Checked {
    Ok(Allowed { level, warnings })
}

fn no_remote() -> Warning {
    Warning::UnsavedWork {
        repo: "/files/repo".into(),
        work: UnsavedWork::NoRemote,
    }
}

/// The names in the last deletion asked for.
fn requested(asked: &Asked) -> Vec<String> {
    let notes = asked.0.borrow();
    let requests = notes
        .deletions
        .last()
        .into_iter()
        .flat_map(|(requests, _)| requests);
    requests
        .map(|request| request.item().name().into_owned())
        .collect()
}

/// Everything in the panel, by scrolling through it a line at a time.
fn read_all(screen: &mut Screen) -> String {
    let mut all = screen.text();
    let mut steps = 0;
    while screen.text().contains("↓ scroll") {
        screen.press('j');
        all += &screen.text();
        steps += 1;
        assert!(steps < 1_000, "{all}");
    }
    all
}

/// A deletion of `a`, `b` and so on, by the key `t` or `P`.
fn deleting(count: u8, key: char) -> (Screen, Asked, DeletionReporter) {
    let (mut screen, asked, ..) = all_selected(count);
    screen.press('d');
    answer(&asked, vec![]);
    screen.press(key);
    let reporter = asked.deletion();
    (screen, asked, reporter)
}

#[test]
fn d_is_about_the_selection_wherever_the_cursor_is() {
    let mut screen = sample_app();
    select(
        &mut screen,
        &[
            "projects/shop/node_modules",
            "projects/engine/target",
            "Movies",
        ],
    );
    for tabs in 0..2 {
        if tabs == 1 {
            screen.press(TAB);
        }
        screen.press('d');
        screen.assert_shows(&[
            "\"Delete 2 selected items, 6.2 GB",
            "2 Safe items, 6.2 GB in total.",
            "/sample/sam/projects/shop/node_modules",
            "/sample/sam/projects/engine/target",
            // With its warning.
            "running programs seem to be using this",
            "  rust-analyzer",
            "> Esc   Cancel",
            "t     Move 2 items to Trash",
            "P     Delete 2 items permanently",
        ]);
        screen.assert_lacks(&["Movies"]);
        screen.press(ESC);
        screen.assert_shows(&["2 selected, 6.2 GB"]);
    }

    // One selected item isn't the one at the cursor either.
    let mut screen = sample_app();
    select(&mut screen, &["projects/engine/target", "Movies"]);
    screen.press('d');
    screen.assert_shows(&[
        "Delete 1 selected item, 5.0 GB",
        "engine/target",
        "Delete 1 item perm",
    ]);
    screen.assert_lacks(&["Movies"]);
}

#[test]
fn the_whole_selection_goes_to_the_trash_or_is_deleted_permanently() {
    for (key, method) in [('t', Method::Trash), ('P', Method::Permanent)] {
        let (mut screen, asked, ..) = all_selected(3);
        screen.press('d');
        answer(&asked, vec![]);
        screen.press(key);
        assert_eq!(asked.methods(), [method; 3]);
        // Biggest first, as listed.
        assert_eq!(requested(&asked), ["c", "b", "a"]);
    }
}

#[test]
fn results_come_with_reasons_and_what_went_wrong_first() {
    let paths = [
        "projects/shop/node_modules",
        "projects/shop/.next",
        "projects/old-blog/node_modules",
    ];
    let mut screen = sample_app();
    select(&mut screen, &paths);
    screen.press('d');
    screen.press('P');

    let text = screen.text();
    let places: Vec<_> = [
        "1 item deleted permanently",
        "1 item failed",
        "1 item refused",
        "In Trash  0 B",
        "Freed     1.4 GB",
        "Failed. Part of it is already gone: 400.0 MB.",
        "Permission denied.",
        "/sample/sam/projects/old-blog/node_modules",
        "Not deleted. Nothing was touched.",
        "It has changed since the scan.",
        "/sample/sam/projects/shop/.next",
    ]
    .iter()
    .map(|expected| {
        text.find(expected)
            .unwrap_or_else(|| panic!("{expected} in\n{text}"))
    })
    .collect();
    assert!(places.is_sorted(), "{text}");
    assert!(read_all(&mut screen).contains("Deleted permanently:"));

    // Nothing gone or changed stays selected, or can be selected again.
    screen.press(ESC);
    screen.assert_lacks(&["selected"]);
    select(&mut screen, &paths[..1]);
    screen.assert_shows(&["Not selected: it was deleted or has changed"]);

    let mut screen = sample_app();
    select(
        &mut screen,
        &["projects/shop/node_modules", "projects/engine/target"],
    );
    screen.press('d');
    screen.press('t');
    screen.assert_shows(&[
        "2 items moved to the Trash",
        "In Trash  6.2 GB",
        "Freed     0 B",
    ]);
}

#[test]
fn what_was_left_as_it_was_stays_selected() {
    let (mut screen, _asked, reporter) = deleting(4, 't');
    let failed = |gone| {
        Outcome::Failed(Failure {
            reason: "Permission denied".into(),
            gone,
        })
    };
    reporter.ended(0, failed(Gone::Nothing));
    reporter.ended(1, Outcome::Refused(Refusal::TrashUnavailable));
    reporter.ended(2, Outcome::Refused(Refusal::Missing));
    reporter.ended(3, failed(Gone::Unknown));
    reporter.finish(None);
    screen.assert_shows(&["2 items failed", "2 items refused", "Freed     unknown"]);
    screen.press(ESC);
    // `d` and `c`.
    screen.assert_shows(&["2 selected, 7.0 GB"]);
}

#[test]
fn refused_items_and_those_that_need_a_name_are_left_out_and_said_to_be() {
    let (mut screen, asked, ..) = all_selected(5);
    screen.press('d');
    let refusal = Refusal::HoldsDisk {
        path: "/files/a/usb".into(),
    };
    answer(
        &asked,
        vec![
            ("a", Err(refusal)),
            ("b", allowed(Level::Careful, vec![])),
            ("c", allowed(Level::Safe, vec![no_remote()])),
            ("d", allowed(Level::Safe, vec![Warning::UseUnknown])),
        ],
    );

    screen.assert_shows(&["Delete 2 of 5 selected items, 9.0 GB"]);
    let all = read_all(&mut screen);
    for expected in [
        "Left out, so it stays:",
        "Another disk is attached at \"/files/a/usb\".",
        "It isn't Safe, so it can only be deleted one at a time.",
        "It has unsaved work, so it can only be deleted one at a time.",
        "/files/repo",
        "no remote",
        "To delete one at a time, clear the selection with Space first.",
        "a running program may be using this",
    ] {
        assert!(all.contains(expected), "no {expected:?} in\n{all}");
    }
    screen.assert_shows(&["Move 2 items to Trash"]);
    screen.press('t');

    assert_eq!(requested(&asked), ["e", "d"]);
    let seen = format!("{:?}", asked.0.borrow().deletions[0].0[1]);
    assert!(seen.contains("UseUnknown"), "{seen}");
    let reporter = asked.deletion();
    reporter.ended(0, Outcome::Trashed);
    reporter.ended(1, Outcome::Trashed);
    reporter.finish(Some(0));
    screen.assert_shows(&["2 items moved to the Trash", "3 items left out before"]);
    screen.press(ESC);
    screen.assert_shows(&["3 selected, 6.0 GB"]);
}

#[test]
fn a_selection_that_can_not_be_deleted_at_all_offers_nothing() {
    let (mut screen, asked, ..) = all_selected(2);
    screen.press('d');
    answer(
        &asked,
        vec![("a", Err(Refusal::Missing)), ("b", Err(Refusal::Replaced))],
    );
    screen.assert_shows(&[
        "Nothing that was selected can be deleted",
        "no longer there",
        "replaced",
    ]);
    screen.assert_lacks(&["Move", "permanently"]);
    for key in ['t', 'P', 'j', 'j'] {
        screen.press(key);
    }
    screen.press(ENTER);
    assert_eq!(asked.methods(), []);
}

#[test]
fn a_change_during_the_scan_takes_an_item_out_of_an_open_panel() {
    for checked in [false, true] {
        let (mut screen, asked, reporter, ids) = all_selected(3);
        screen.press('d');
        if checked {
            answer(&asked, vec![]);
            screen.press('j');
            screen.assert_shows(&["> t     Move 3 items"]);
        }

        reporter.detected(ids[0], Detection::careful(Category::new("Rust"), None));
        screen.draw();
        // Too late for what was chosen before.
        screen.press_at_once(ENTER);
        assert_eq!(asked.methods(), []);

        // Enter closed it while checking; what matters is what comes next.
        if screen.text().contains("d delete") {
            screen.press('d');
        }
        answer(&asked, vec![]);
        screen.assert_shows(&[
            "Delete 2 of 3 selected items, 5.0 GB",
            "It is Careful now",
            "/files/a",
        ]);
        screen.press('t');
        assert_eq!(requested(&asked), ["c", "b"]);
    }
}

#[test]
fn d_after_the_whole_selection_was_dropped_is_not_about_the_cursor() {
    let (mut screen, asked, reporter, ids) = all_selected(1);
    reporter.protected(ids[0], Protection::Itself);
    screen.draw();

    screen.press('d');

    screen.assert_shows(&[
        "Nothing that was selected",
        "/files/a",
        "It is Protected now",
    ]);
    assert_eq!(asked.checks(), 0);
    screen.press(ESC);
    // The user knows now.
    screen.assert_lacks(&["Safe any more"]);
    screen.press('d');
    screen.assert_shows(&["Checking for", "Path      /files/a"]);
}

#[test]
fn hundreds_of_items_can_be_read_by_holding_a_key_and_only_then_chosen() {
    let names: Vec<_> = (0..300).map(|n| format!("folder{n:03}")).collect();
    for key in [KeyCode::Down, KeyCode::Char('j'), KeyCode::PageDown] {
        let (scan, _reporter, _) = safe_folders(&names);
        let asked = Asked::default();
        let mut screen = Screen::new(App::new(scan, asked.clone()));
        for _ in 0..300 {
            screen.press_at_once(' ');
            screen.press_at_once('j');
        }
        screen.assert_shows(&["300 selected, 45.1 TB"]);
        screen.press('d');
        answer(&asked, vec![]);
        screen.assert_shows(&["folder299", "↓ scroll", "300 Safe items, 45.1 TB in total"]);

        let mut all = String::new();
        let mut presses = 0;
        while !screen.text().contains("Move 300 items to Trash") {
            all += &screen.text();
            for choice in ['t', 'P'] {
                screen.press_at_once(choice);
            }
            screen.stream(&[key], 90);
            presses += 1;
            assert!(presses < 400, "{}", screen.text());
        }
        all += &screen.text();
        for name in &names {
            assert!(all.contains(name), "{name}");
        }
        // Still held: it stays on Cancel.
        screen.stream(&[key; 30], 90);
        screen.assert_shows(&["> Esc"]);
        assert_eq!(asked.methods(), []);
        if key == KeyCode::PageDown {
            assert!(presses < 25, "{presses}");
        }

        screen.press('P');
        assert_eq!(asked.methods(), [Method::Permanent; 300]);
    }
}

#[test]
fn keys_that_were_held_pasted_or_early_never_delete_a_selection() {
    for key in ['t', 'P'] {
        let (mut screen, asked, ..) = all_selected(2);
        let keys = [KeyCode::Char('d'), KeyCode::Char(key), KeyCode::Char(key)];
        screen.stream(&keys, 40);
        answer(&asked, vec![]);
        screen.draw();
        screen.stream(&[KeyCode::Char(key); 20], 90);
        assert_eq!(asked.methods(), []);
        screen.press(key);
        assert_eq!(asked.methods().len(), 2);
    }
}

#[test]
fn progress_shows_the_number_done_and_the_current_item() {
    let (mut screen, _asked, reporter) = deleting(3, 'P');
    screen.assert_shows(&[
        "Deleting permanently",
        "0 of 3 items done, 0 B of 6.0 GB",
        "Starting",
    ]);

    reporter.started(0);
    reporter.removed(1_000_000_000);
    screen.assert_shows(&["0 of 3 items done, 1.0 GB of 6.0 GB", "Now       /files/c"]);

    reporter.ended(0, Outcome::Refused(Refusal::Changed));
    reporter.started(1);
    screen.assert_shows(&[
        "1 of 3 items done",
        "Now       /files/b",
        "1 item not deleted",
    ]);
    for key in [ESC, ENTER, KeyCode::Char('d'), KeyCode::Char(' '), TAB] {
        screen.press(key);
        screen.assert_shows(&["1 of 3 items done"]);
    }
    assert!(!reporter.is_stopped());
}

#[test]
fn stopping_reports_what_was_left_untouched() {
    for (key, quits) in [('s', false), ('q', true)] {
        let (mut screen, _asked, reporter) = deleting(3, 't');
        screen.assert_shows(&["s     Stop after this", "q     Stop, then quit"]);
        reporter.started(0);

        screen.press(key);

        assert!(reporter.is_stopped());
        screen.assert_shows(&["Stopping after this item", "Now       /files/c"]);
        reporter.ended(0, Outcome::Trashed);
        reporter.finish(Some(0));
        screen.assert_shows(&[
            "1 item moved to the Trash",
            "2 items not started on",
            "Not started on, as the deletion was stopped:",
            "2.0 GB  /files/b",
            "1.0 GB  /files/a",
            "Moved to the Trash:",
            "3.0 GB  /files/c",
        ]);
        assert!(!screen.app.should_quit());
        screen.press(if quits { KeyCode::Char('q') } else { ESC });
        assert_eq!(screen.app.should_quit(), quits);
        if !quits {
            screen.assert_shows(&["2 selected, 3.0 GB"]);
        }
    }
}

#[test]
fn paths_in_a_list_are_never_cut_and_can_not_pass_for_something_else() {
    let long = format!("start-{}-end", "x".repeat(200));
    let fake = format!("x{}Left out, so it stays:", " ".repeat(43));
    let bad = "a\u{1b}[31m\u{202e}b".to_owned();
    let (scan, _reporter, _) = safe_folders(&[long.clone(), fake, bad]);
    let asked = Asked::default();
    let mut screen = Screen::new(App::new(scan, asked.clone()));
    for _ in 0..3 {
        screen.press(' ');
        screen.press('j');
    }
    screen.press('d');
    answer(&asked, vec![]);
    let text = screen.text();
    let rows = text.lines().map(|row| row.trim_matches('"').trim());
    assert!(rows.collect::<String>().contains(&long), "{text}");
    assert!(!text.contains("\"Left out"), "{text}");
    screen.assert_shows(&["a�[31m�b"]);
}

#[test]
fn no_step_of_a_selection_fails_in_any_window() {
    for width in [0, 1, 5, 12, 13, 25, 26, 27, 40] {
        for height in 0..14 {
            let (mut screen, asked, reporter, ids) = all_selected(4);
            resize(&mut screen, width, height);
            screen.press('d');
            reporter.detected(ids[0], Detection::careful(Category::new("Rust"), None));
            screen.draw();
            answer(&asked, vec![("b", allowed(Level::Safe, vec![no_remote()]))]);
            for _ in 0..60 {
                screen.press(KeyCode::PageDown);
            }
            screen.press('t');
            let offers = width >= 26 && height >= 7;
            assert_eq!(
                asked.methods().len(),
                if offers { 2 } else { 0 },
                "{width}x{height}"
            );
            if offers {
                let deletion = asked.deletion();
                deletion.started(0);
                screen.draw();
                screen.press('s');
                screen.draw();
                drop(deletion);
                screen.draw();
                screen.press(KeyCode::PageUp);
                screen.draw();
            }
        }
    }
}

#[test]
fn what_the_check_finds_gone_or_changed_does_not_stay_selected_once_shown() {
    for refusal in [Refusal::Missing, Refusal::Replaced, Refusal::Changed] {
        let (mut screen, asked, ..) = all_selected(2);
        screen.press('d');
        answer(&asked, vec![("a", Err(refusal.clone()))]);
        screen.press(ESC);
        screen.assert_shows(&["1 selected, 2.0 GB"]);

        // Also after deleting the rest.
        let (mut screen, asked, ..) = all_selected(2);
        screen.press('d');
        answer(&asked, vec![("a", Err(refusal))]);
        screen.press('t');
        let reporter = asked.deletion();
        reporter.ended(0, Outcome::Trashed);
        reporter.finish(Some(0));
        screen.assert_shows(&[
            "1 item left out before",
            "Left out, so it stays:",
            "/files/a",
        ]);
        screen.press(ESC);
        screen.assert_lacks(&["selected"]);
    }
}

#[test]
fn an_item_inside_one_that_is_deleted_is_not_said_to_stay() {
    let (scan, reporter) = Scan::channel(Path::new("/files"), 0);
    let outer = reporter.entries(EntryId::ROOT, vec![entry("outer", EntryKind::Folder, 0)])[0];
    let inner = reporter.entries(outer, vec![entry("inner", EntryKind::Folder, 0)])[0];
    reporter.detected(inner, safe());
    reporter.folder_done(inner);
    let asked = Asked::default();
    let mut screen = Screen::new(App::new(scan, asked.clone()));
    select(&mut screen, &["outer/inner"]);
    reporter.detected(outer, safe());
    reporter.folder_done(outer);
    select(&mut screen, &["outer"]);

    screen.press('d');
    answer(&asked, vec![]);

    screen.assert_shows(&["Delete 1 selected item,", "/files/outer"]);
    screen.assert_lacks(&["Left out", "inner"]);
}

#[test]
fn what_was_dropped_is_told_until_it_was_shown_and_then_no_more() {
    // Closed before the panel got to say it.
    let (mut screen, asked, reporter, ids) = all_selected(2);
    reporter.detected(ids[0], Detection::careful(Category::new("Rust"), None));
    screen.press('d');
    screen.assert_shows(&["Checking"]);
    screen.press(ESC);
    screen.assert_shows(&["1 item isn't Safe any more"]);
    screen.press('d');
    answer(&asked, vec![]);
    screen.assert_shows(&["It is Careful now"]);
    screen.press(ESC);
    screen.assert_lacks(&["Safe any more"]);

    // Dropped while the panel is open, which says so itself.
    let (mut screen, asked, reporter, ids) = all_selected(2);
    screen.press('d');
    reporter.detected(ids[0], Detection::careful(Category::new("Rust"), None));
    screen.draw();
    answer(&asked, vec![]);
    screen.assert_shows(&["It is Careful now"]);
    screen.press(ESC);
    screen.assert_lacks(&["Safe any more"]);
}

#[test]
fn a_note_never_cuts_the_number_or_size_in_a_single_row() {
    let (mut screen, _asked, reporter, ids) = all_selected(3);
    reporter.detected(ids[0], Detection::careful(Category::new("Rust"), None));
    for width in 9..70 {
        resize(&mut screen, width, 1);
        let text = screen.text();
        assert!(text.contains("5.0 GB"), "{width}\n{text}");
        assert!(
            text.contains("2 selected") || text.contains("2: "),
            "{width}\n{text}"
        );
    }
}
