//! The `tui` seam: press keys and check the text on an in-memory screen, with
//! sample data behind the `core` interface.

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use kspace_core::{EntryId, EntryKind, NewEntry, Scan, Unreadable, sample};
use kspace_tui::App;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent};

struct Screen {
    app: App,
    terminal: Terminal<TestBackend>,
}

impl Screen {
    fn new(scan: Scan) -> Self {
        Self::sized(scan, 60, 16)
    }

    fn sized(scan: Scan, width: u16, height: u16) -> Self {
        Self {
            app: App::new(scan),
            terminal: Terminal::new(TestBackend::new(width, height)).unwrap(),
        }
    }

    fn press(&mut self, key: char) {
        self.press_code(KeyCode::Char(key));
    }

    fn press_code(&mut self, code: KeyCode) {
        self.app.press(KeyEvent::from(code));
    }

    /// The row of the selected entry, without its marker.
    #[track_caller]
    fn selected(&mut self) -> String {
        let text = self.text();
        let mut rows = text.lines().filter_map(|row| row.strip_prefix("\"> "));
        let row = rows
            .next()
            .unwrap_or_else(|| panic!("no selection in\n{text}"));
        assert_eq!(rows.next(), None, "two selections in\n{text}");
        row.trim_end_matches('"').trim_end().to_owned()
    }

    /// Checks the names on screen from top to bottom.
    #[track_caller]
    fn assert_names(&mut self, expected: &[&str]) {
        let text = self.text();
        let rows = text.lines().map(|row| row.trim_matches('"').trim_end());
        let list = rows.skip(1).take_while(|row| !row.is_empty());
        let names: Vec<_> = list.filter_map(|row| row.rsplit(' ').next()).collect();
        assert_eq!(names, expected, "in\n{text}");
    }

    #[track_caller]
    fn assert_selected(&mut self, name: &str) {
        let row = self.selected();
        assert!(
            row.ends_with(&format!(" {name}")),
            "selected {row:?}, not {name}"
        );
    }

    /// Takes in new results and redraws.
    fn draw(&mut self) {
        self.app.update();
        self.terminal.draw(|frame| self.app.draw(frame)).unwrap();
    }

    /// Takes in new results, redraws and returns the text on screen.
    fn text(&mut self) -> String {
        self.draw();
        self.terminal.backend().to_string()
    }
}

fn new_entry(name: impl Into<OsString>, kind: EntryKind, size: u64) -> NewEntry {
    NewEntry {
        name: name.into(),
        kind,
        size,
        cloud_only: false,
    }
}

/// A finished scan of `/files` holding these files.
fn files(files: impl IntoIterator<Item = (OsString, u64)>) -> Scan {
    let (scan, reporter) = Scan::channel(Path::new("/files"), 0);
    let entries = files
        .into_iter()
        .map(|(name, size)| new_entry(name, EntryKind::File, size))
        .collect();
    reporter.entries(EntryId::ROOT, entries);
    reporter.folder_done(EntryId::ROOT);
    reporter.finish(None);
    scan
}

/// A finished scan of a folder inside a folder, and so on, by these names.
fn nested<'a>(names: impl IntoIterator<Item = &'a str>) -> Scan {
    let (scan, reporter) = Scan::channel(Path::new("/top"), 0);
    let mut folders = vec![EntryId::ROOT];
    for name in names {
        let inside = vec![new_entry(name, EntryKind::Folder, 0)];
        folders.extend(reporter.entries(folders[folders.len() - 1], inside));
    }
    for &folder in folders.iter().rev() {
        reporter.folder_done(folder);
    }
    reporter.finish(None);
    scan
}

#[test]
fn starting_shows_the_top_level_entries() {
    let mut screen = Screen::new(sample::folder());

    let text = screen.text();

    assert!(text.contains("/sample/projects"), "{text}");
    for name in ["shop", "engine", "client-work", "empty", "notes.txt"] {
        assert!(text.contains(name), "no {name} in\n{text}");
    }
    assert!(!text.contains("node_modules"), "{text}");
}

#[test]
fn new_results_appear_while_the_scan_runs() {
    let (scan, reporter) = sample::unfinished();
    let mut screen = Screen::new(scan);
    assert!(!screen.text().contains("just-found"));

    let new = new_entry("just-found", EntryKind::File, 1);
    reporter.entries(EntryId::ROOT, vec![new]);

    assert!(screen.text().contains("just-found"));
}

#[test]
fn new_results_are_sorted_in_and_the_selection_stays_on_its_entry() {
    let (scan, reporter) = Scan::channel(Path::new("/files"), 0);
    let first = vec![
        new_entry("folder", EntryKind::Folder, 0),
        new_entry("big", EntryKind::File, 300),
        new_entry("small", EntryKind::File, 100),
    ];
    let folder = reporter.entries(EntryId::ROOT, first)[0];
    let mut screen = Screen::new(scan);
    screen.assert_names(&["big", "small", "folder/"]);
    screen.press('j');
    screen.assert_selected("small");

    reporter.entries(EntryId::ROOT, vec![new_entry("new", EntryKind::File, 200)]);
    screen.assert_names(&["big", "new", "small", "folder/"]);
    screen.assert_selected("small");

    // Results deeper down move the folder that holds them.
    reporter.entries(folder, vec![new_entry("inside", EntryKind::File, 400)]);
    screen.assert_names(&["folder/", "big", "new", "small"]);
    screen.assert_selected("small");
}

#[test]
fn q_quits() {
    let mut screen = Screen::new(sample::folder());

    screen.press('x');
    assert!(!screen.app.should_quit());

    screen.press('q');
    assert!(screen.app.should_quit());
}

#[test]
fn arrow_keys_and_hjkl_move_open_and_go_back_up() {
    use KeyCode::{Char, Down, Left, Right, Up};
    for [left, down, up, right] in [
        [Left, Down, Up, Right],
        [Char('h'), Char('j'), Char('k'), Char('l')],
    ] {
        let mut screen = Screen::new(sample::folder());
        screen.assert_selected("engine/");

        screen.press_code(down);
        screen.assert_selected("shop/");
        screen.press_code(down);
        screen.assert_selected("client-work/");
        screen.press_code(up);
        screen.assert_selected("shop/");

        screen.press_code(right);
        assert!(screen.text().contains("/sample/projects/shop "));
        screen.assert_selected("node_modules/");

        screen.press_code(left);
        assert!(screen.text().contains("/sample/projects "));
        screen.assert_selected("shop/");
    }
}

#[test]
fn enter_opens_folders_and_nothing_else() {
    let mut screen = Screen::new(sample::folder());
    screen.text();

    screen.press_code(KeyCode::Enter);
    assert!(screen.text().contains("/sample/projects/engine "));

    screen.press('j');
    screen.assert_selected("Cargo.toml");
    let before = screen.text();
    screen.press_code(KeyCode::Enter);
    assert_eq!(screen.text(), before);
}

#[test]
fn moving_stops_at_both_ends_and_going_up_stops_at_the_scanned_folder() {
    let mut screen = Screen::new(sample::folder());
    let start = screen.text();

    screen.press('k');
    screen.press('h');
    assert_eq!(screen.text(), start);

    for _ in 0..20 {
        screen.press('j');
    }
    // Entries of the same size are in name order.
    screen.assert_selected("empty/");
}

#[test]
fn entries_are_sorted_by_size_with_readable_sizes_and_a_proportion_bar() {
    let mut screen = Screen::sized(sample::folder(), 60, 10);

    let expected = [
        "/sample/projects                                            ",
        ">   5.0 GB ████████   engine/                               ",
        "    1.2 GB █▉         shop/                                 ",
        "   12.0 MB            client-work/                          ",
        "    8.0 KB            notes.txt                             ",
        "       0 B            current                               ",
        "       0 B            demo.mov                              ",
        "       0 B            dev.sock                              ",
        "       0 B            empty/                                ",
        "Total 6.2 GB                   ↑↓ move  → open  ← up  q quit",
    ];
    let expected: String = expected.map(|row| format!("\"{row:<60}\"\n")).concat();
    assert_eq!(screen.text(), expected);
}

#[test]
fn sizes_use_the_largest_unit_that_keeps_them_short() {
    for (size, expected) in [
        (999, " 999 B "),
        (1_000, " 1.0 KB "),
        (999_949, " 999.9 KB "),
        // Not "1000.0 KB".
        (999_950, " 1.0 MB "),
        (1_500_000_000_000, " 1.5 TB "),
        (u64::MAX, " 18.4 EB "),
    ] {
        let mut screen = Screen::new(files([("file".into(), size)]));
        let row = format!(" {}", screen.selected());
        assert!(row.contains(expected), "{size} bytes shown as {row:?}");
    }
}

#[test]
fn the_list_scrolls_while_the_path_and_total_stay() {
    let many = (0..1_000).map(|n| (format!("file-{n}").into(), 1_000_000 - n));
    let mut screen = Screen::new(files(many));

    for n in 0..1_000 {
        screen.assert_selected(&format!("file-{n}"));
        let text = screen.text();
        assert!(text.contains("/files "), "{text}");
        assert!(text.contains("Total 999.5 MB "), "{text}");
        screen.press('j');
    }
    for n in (0..1_000).rev() {
        screen.assert_selected(&format!("file-{n}"));
        screen.press('k');
    }
}

#[test]
fn a_taller_window_leaves_no_gap_below_the_last_entry() {
    let many = (0..30).map(|n| (format!("file-{n}").into(), 100 - n));
    let mut screen = Screen::sized(files(many), 60, 10);
    for _ in 0..30 {
        screen.press('j');
        screen.text();
    }

    screen.terminal.backend_mut().resize(60, 22);

    let text = screen.text();
    assert!(text.contains("file-10 "), "{text}");
    assert!(text.contains("file-29 "), "{text}");
}

#[test]
fn a_folder_with_nothing_to_list_says_why() {
    let mut screen = Screen::new(sample::folder());
    screen.text();
    for _ in 0..20 {
        screen.press('j');
    }
    screen.press('l');
    let text = screen.text();
    assert!(text.contains("/sample/projects/empty "), "{text}");
    assert!(text.contains("This folder is empty"), "{text}");
    screen.press('j');
    screen.press('l');
    screen.press('h');
    screen.assert_selected("empty/");

    let (scan, reporter) = Scan::channel(Path::new("/files"), 0);
    let mut screen = Screen::new(scan);
    assert!(screen.text().contains("Nothing found yet"));
    reporter.folder_unreadable(EntryId::ROOT, Unreadable::Permission);
    let text = screen.text();
    assert!(text.contains("This folder couldn't be read"), "{text}");

    let (scan, reporter) = Scan::channel(Path::new("/files"), 0);
    let cloud = NewEntry {
        cloud_only: true,
        ..new_entry("cloud", EntryKind::Folder, 0)
    };
    let ids = reporter.entries(EntryId::ROOT, vec![cloud]);
    reporter.folder_done(ids[0]);
    let mut screen = Screen::new(scan);
    screen.text();
    screen.press('l');
    let text = screen.text();
    assert!(text.contains("This folder is only in the cloud"), "{text}");
}

#[test]
fn long_names_are_cut_at_the_end_and_long_paths_at_the_start() {
    let long = "a-very-long-name-".repeat(10);
    let mut screen = Screen::new(nested([long.as_str(), "inner"]));

    let row = screen.selected();
    assert!(
        row.ends_with("a-very-long-name-a-very-long-name-a-…/"),
        "{row:?}"
    );
    assert_eq!(row.chars().count(), 58, "{row:?}");

    screen.press('l');
    screen.press('l');
    let text = screen.text();
    assert!(text.starts_with("\"…"), "{text}");
    assert!(text.contains("-very-long-name-/inner\"\n"), "{text}");
}

#[test]
fn wide_names_are_cut_between_characters() {
    let mut screen = Screen::sized(files([("\u{65e5}\u{672c}".repeat(20).into(), 1)]), 30, 4);

    // 8 columns are left for the name: three wide characters and the mark.
    let row = screen.text().lines().nth(1).unwrap().to_owned();
    assert!(row.contains("日本日… "), "{row}");
}

#[test]
fn unprintable_characters_never_reach_the_terminal() {
    let names: [&[u8]; 6] = [
        b"red\x1b[31m\x07",
        b"two\nlines\tand\rmore",
        b"bad-utf8-\xff\xfe",
        // An 8-bit escape sequence.
        "c1\u{9b}31m".as_bytes(),
        // Text that reads in the other direction hides the real file type.
        "photo\u{202e}gpj.app".as_bytes(),
        "line\u{2028}break".as_bytes(),
    ];
    let files = files(names.map(|name| (OsStr::from_bytes(name).to_owned(), 1)));
    let mut screen = Screen::new(files);

    let text = screen.text();

    for name in [
        "red�[31m�",
        "two�lines�and�more",
        "bad-utf8-��",
        "c1�31m",
        "photo�gpj.app",
        "line�break",
    ] {
        assert!(
            text.contains(&format!(" {name} ")),
            "no {name:?} in\n{text}"
        );
    }

    let mut screen = Screen::new(nested(["esc\u{1b}]0;title\u{7}"]));
    screen.text();
    screen.press('l');
    let text = screen.text();
    assert!(text.contains("/top/esc�]0;title� "), "{text}");
}

#[test]
fn the_path_and_total_stay_visible_in_small_windows() {
    for (width, height) in [(16, 3), (20, 2), (30, 1), (60, 1)] {
        let mut screen = Screen::sized(sample::folder(), width, height);
        let text = screen.text();
        assert!(text.contains("/projects"), "{width}x{height}:\n{text}");
        assert!(text.contains("6.2 GB"), "{width}x{height}:\n{text}");
    }
}

#[test]
fn no_window_is_too_small() {
    let wide = "日本語".repeat(10);
    for width in 0..=45 {
        for height in 0..=6 {
            for scan in [
                sample::folder(),
                files([]),
                files([(OsString::from(&wide), u64::MAX)]),
                nested([wide.as_str(), "👩‍👩‍👧‍👦", wide.as_str()]),
            ] {
                let mut screen = Screen::sized(scan, width, height);
                for key in ['j', 'j', 'k', 'l', 'l', 'j', 'h', 'l'] {
                    screen.draw();
                    screen.press(key);
                }
                screen.draw();
            }
        }
    }
}
