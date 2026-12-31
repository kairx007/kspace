//! The `tui` seam: press keys and check the text on an in-memory screen, with
//! sample data behind the `core` interface. The last test goes through both
//! crates, with a real temporary folder instead.

use std::ffi::{OsStr, OsString};
use std::fs::{self, File, Permissions};
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use kspace_core::{
    Category, Cause, Detection, DiskKind, EntryId, EntryKind, Evidence, MacUsage, NewEntry,
    Protection, Reporter, Scan, Unreadable, sample,
};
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
            app: App::new(scan, sample::deleter()),
            terminal: Terminal::new(TestBackend::new(width, height)).unwrap(),
        }
    }

    fn press(&mut self, key: char) {
        self.press_code(KeyCode::Char(key));
    }

    fn press_code(&mut self, code: KeyCode) {
        self.app.press(KeyEvent::from(code));
    }

    /// The row of the selected entry, without its first two columns.
    #[track_caller]
    fn selected(&mut self) -> String {
        let text = self.text();
        let mut rows = text.lines().filter_map(|row| row.strip_prefix("\">"));
        let row = rows
            .next()
            .unwrap_or_else(|| panic!("no selection in\n{text}"));
        assert_eq!(rows.next(), None, "two selections in\n{text}");
        let row = row.trim_end_matches('"').trim_end();
        row.chars().skip(1).collect()
    }

    /// The first entry on screen.
    fn top_row(&mut self) -> String {
        self.text().lines().nth(1).unwrap().to_owned()
    }

    /// Keeps looking for new results until the text appears.
    #[track_caller]
    fn wait_for(&mut self, expected: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !self.text().contains(expected) {
            let text = self.text();
            assert!(Instant::now() < deadline, "no {expected:?} in\n{text}");
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// Checks the whole screen.
    #[track_caller]
    fn assert_rows(&mut self, expected: &[&str]) {
        let expected: String = expected.iter().map(|row| format!("\"{row}\"\n")).collect();
        let text = self.text();
        assert!(text == expected, "expected\n{expected}\nbut got\n{text}");
    }

    /// Checks the names on screen from top to bottom.
    #[track_caller]
    fn assert_names(&mut self, expected: &[&str]) {
        let text = self.text();
        let rows = text.lines().map(|row| row.trim_matches('"').trim_end());
        let list = rows.skip(1).take_while(|row| !row.is_empty());
        // The name starts in column 22, and may have a note after it.
        let names: Vec<_> = list
            .filter(|row| row.chars().count() > 22 && !row.starts_with("Scan"))
            .map(|row| {
                row.chars()
                    .skip(22)
                    .take_while(|&c| c != ' ')
                    .collect::<String>()
            })
            .collect();
        assert_eq!(names, expected, "in\n{text}");
    }

    #[track_caller]
    fn assert_selected(&mut self, name: &str) {
        let row = self.selected();
        // The name comes after the size and the bar, before any note.
        let selected: String = row.chars().skip(20).collect();
        let selected = selected.split("  ").next().unwrap();
        assert_eq!(selected, name, "in {row:?}");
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
        identity: None,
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
fn the_first_selection_stays_on_its_entry_before_any_key_press() {
    let (scan, reporter) = Scan::channel(Path::new("/files"), 0);
    let mut screen = Screen::new(scan);
    reporter.entries(EntryId::ROOT, vec![new_entry("first", EntryKind::File, 1)]);
    screen.assert_selected("first");

    reporter.entries(EntryId::ROOT, vec![new_entry("bigger", EntryKind::File, 2)]);

    screen.assert_names(&["bigger", "first"]);
    screen.assert_selected("first");
}

#[test]
fn a_folder_still_being_scanned_shows_that_something_inside_is_unreadable() {
    let (scan, reporter) = Scan::channel(Path::new("/files"), 0);
    let folder = reporter.entries(
        EntryId::ROOT,
        vec![new_entry("folder", EntryKind::Folder, 0)],
    );
    let inside = reporter.entries(folder[0], vec![new_entry("no", EntryKind::Folder, 0)]);
    reporter.folder_unreadable(inside[0], Unreadable::Other);

    let text = Screen::new(scan).text();

    assert!(text.contains("\">!     0 B"), "{text}");
    assert!(
        text.contains("folder/  scanning, partly unreadable "),
        "{text}"
    );
}

#[test]
fn a_partly_read_folder_also_explains_full_disk_access() {
    let (scan, reporter) = half_scanned();
    let inside = vec![new_entry("seen", EntryKind::File, 1)];
    let folder = reporter.entries(
        EntryId::ROOT,
        vec![new_entry("part", EntryKind::Folder, 9_000)],
    );
    reporter.entries(folder[0], inside);
    reporter.folder_unreadable(folder[0], Unreadable::PrivacyProtection);
    let mut screen = Screen::new(scan);
    screen.assert_selected("part/");

    screen.press('l');

    screen.assert_selected("seen");
    assert!(
        screen
            .text()
            .contains("System Settings > Privacy & Security")
    );
}

#[test]
fn a_summary_in_a_low_window_never_looks_complete_when_it_is_not() {
    let (running, _reporter) = half_scanned();
    let (mut cancelled, _other) = half_scanned();
    while cancelled.update() {}
    cancelled.cancel();
    for (scan, state) in [
        (running, "Scanning…"),
        (cancelled, "Scan incomplete (cancelled)"),
    ] {
        let mut screen = Screen::sized(scan, 60, 1);
        screen.draw();
        screen.press('s');
        let text = screen.text();
        assert!(text.contains(state), "{text}");
        screen.press('j');
        let text = screen.text();
        assert!(text.contains("Found: at least 4.0 KB"), "{text}");
    }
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
    let mut screen = Screen::sized(sample::folder(), 60, 11);

    screen.assert_rows(&[
        "/sample/projects                                            ",
        ">   5.0 GB ████████   engine/                               ",
        "    1.2 GB █▉         shop/                                 ",
        " ! 12.0 MB            client-work/  partly unreadable       ",
        "    8.0 KB            notes.txt                             ",
        "       0 B            current                               ",
        "       0 B            demo.mov                              ",
        "       0 B            dev.sock                              ",
        "       0 B            empty/                                ",
        "Scan finished, partly unreadable: 19 items, 6.2 GB found    ",
        "At least 6.2 GB           Tab reclaimable  s summary  q quit",
    ]);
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
    let mut screen = Screen::sized(files(many), 60, 11);
    for _ in 0..30 {
        screen.press('j');
        screen.text();
    }

    screen.terminal.backend_mut().resize(60, 23);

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
    assert!(
        text.contains("You don't have permission to read this"),
        "{text}"
    );
    assert!(!text.contains("Full Disk Access"), "{text}");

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
fn a_low_window_leaves_out_the_line_about_the_scan() {
    let (scan, _reporter) = sample::unfinished();
    let mut screen = Screen::sized(scan, 40, 3);

    screen.assert_rows(&[
        "/sample/projects                        ",
        ">…  5.0 GB ████████   engine/  scanning ",
        "6.2 GB so far          s summary  q quit",
    ]);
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
                sample::whole_mac(),
                sample::reclaimable(),
                nested([wide.as_str(), "👩‍👩‍👧‍👦", wide.as_str()]),
            ] {
                let mut screen = Screen::sized(scan, width, height);
                for _ in 0..2 {
                    for key in ['j', 'j', 'k', 'l', 'l', 'j', 'h', 'l', 's', 'j', 'k'] {
                        screen.draw();
                        screen.press(key);
                    }
                    screen.draw();
                    screen.press_code(TAB);
                }
            }
        }
    }
}

#[test]
fn a_running_scan_shows_progress_and_marks_unfinished_and_unreadable_folders() {
    let (scan, reporter) = sample::unfinished();
    let mut screen = Screen::sized(scan, 60, 11);

    screen.assert_rows(&[
        "/sample/projects                                            ",
        ">…  5.0 GB ████████   engine/  scanning                     ",
        "    1.2 GB █▉         shop/                                 ",
        " ! 12.0 MB            client-work/  partly unreadable       ",
        "    8.0 KB            notes.txt                             ",
        "       0 B            current                               ",
        "       0 B            demo.mov                              ",
        "       0 B            dev.sock                              ",
        "       0 B            empty/                                ",
        "Scanning… 19 items, 6.2 GB found so far                     ",
        "6.2 GB so far   d delete  Tab reclaimable  s summary  q quit",
    ]);

    let more = vec![new_entry("more", EntryKind::File, 2_000_000_000); 1_500];
    reporter.entries(EntryId::ROOT, more);
    let text = screen.text();
    assert!(
        text.contains("Scanning… 1,519 items, 3.0 TB found"),
        "{text}"
    );
    screen.assert_selected("engine/");
}

/// A scan holding one folder still being scanned, and its reporter.
fn half_scanned() -> (Scan, Reporter) {
    let (scan, reporter) = Scan::channel(Path::new("/files"), 0);
    let entries = vec![new_entry("folder", EntryKind::Folder, 4_000)];
    reporter.entries(EntryId::ROOT, entries);
    (scan, reporter)
}

#[test]
fn a_stopped_scan_never_looks_complete() {
    let (mut cancelled, _reporter) = half_scanned();
    while cancelled.update() {}
    cancelled.cancel();
    let (failed, reporter) = half_scanned();
    drop(reporter);

    let mut low = Screen::sized(sample::folder(), 30, 1);
    assert!(low.text().contains(" 6.2 GB+"), "{}", low.text());

    for (scan, state) in [(cancelled, "cancelled"), (failed, "failed")] {
        let mut screen = Screen::new(scan);
        let text = screen.text();
        let status = format!("Scan incomplete ({state}): 1 item, 4.0 KB found");
        assert!(text.contains(&status), "{text}");
        assert!(text.contains(">!  4.0 KB"), "{text}");
        assert!(text.contains("folder/  not fully scanned"), "{text}");
        assert!(text.contains("At least 4.0 KB"), "{text}");
        screen.press('l');
        let text = screen.text();
        assert!(text.contains("This folder wasn't fully scanned"), "{text}");
    }
}

#[test]
fn a_complete_scan_says_so() {
    let mut screen = Screen::new(files([("file".into(), 4_000)]));

    let text = screen.text();

    assert!(
        text.contains("Scan finished: 1 item, 4.0 KB found "),
        "{text}"
    );
    assert!(text.contains("\"Total 4.0 KB "), "{text}");
    assert!(!text.contains('!'), "{text}");
}

#[test]
fn incomplete_totals_and_folders_stay_marked_in_small_windows() {
    for (width, height, expected) in [
        (12, 4, "6.2 GB…"),
        (30, 1, "6.2 GB…"),
        (7, 2, "6.2 GB…"),
        // Cutting off the mark would make the total look complete.
        (6, 2, "6.2 G…"),
        (6, 1, "6.2 G…"),
        (20, 4, "engine/"),
        (20, 4, ">…"),
    ] {
        let (scan, _reporter) = sample::unfinished();
        let text = Screen::sized(scan, width, height).text();
        assert!(text.contains(expected), "{width}x{height}:\n{text}");
    }
}

#[test]
fn unreadable_folders_say_why_and_only_privacy_protection_explains_full_disk_access() {
    for (reason, note, explains) in [
        (Unreadable::Permission, "no permission", false),
        (
            Unreadable::PrivacyProtection,
            "needs Full Disk Access",
            true,
        ),
        (Unreadable::Other, "couldn't be read", false),
    ] {
        let (scan, reporter) = half_scanned();
        let mut screen = Screen::new(scan);
        screen.text();
        let folder = reporter.entries(EntryId::ROOT, vec![new_entry("no", EntryKind::Folder, 0)]);
        reporter.folder_unreadable(folder[0], reason);

        let text = screen.text();
        assert!(text.contains(&format!(" no/  {note} ")), "{text}");
        assert!(text.contains(" !     0 B"), "{text}");

        screen.press('j');
        screen.press('l');
        let text = screen.text();
        assert!(text.contains("/files/no "), "{text}");
        assert_eq!(
            text.contains("System Settings > Privacy & Security"),
            explains,
            "{text}"
        );
        assert_eq!(text.contains("sudo"), explains, "{text}");
        assert!(text.contains("At least 0 B"), "{text}");

        screen.press('s');
        let text = screen.text();
        assert!(text.contains("  1 folder "), "{text}");
        assert_eq!(text.contains("System Settings"), explains, "{text}");
    }
}

#[test]
fn a_big_folder_catches_up_by_itself_and_at_once_when_the_scan_ends() {
    let (scan, reporter) = Scan::channel(Path::new("/files"), 0);
    let mut screen = Screen::new(scan);
    let many = (0..30_000).map(|n| new_entry(format!("file-{n}"), EntryKind::File, 1_000 + n));
    reporter.entries(EntryId::ROOT, many.collect());
    screen.text();

    reporter.entries(
        EntryId::ROOT,
        vec![new_entry("late", EntryKind::File, 50_000)],
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    // Sorting it in at once every time would hold up a long scan.
    assert!(!screen.top_row().contains(" late "));
    // No more results arrive, so nothing but time makes it appear.
    while !screen.top_row().contains(" late ") {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(20));
    }

    reporter.entries(
        EntryId::ROOT,
        vec![new_entry("last", EntryKind::File, 60_000)],
    );
    drop(reporter);
    let row = screen.top_row();
    assert!(row.contains(" last "), "{row}");
}

#[test]
fn the_summary_explains_unaccounted_space_and_names_skipped_disks() {
    let mut screen = Screen::sized(sample::whole_mac(), 90, 32);
    screen.press('k');
    let text = screen.text();
    let progress = "partly unreadable: 24 items, 160.0 GB found, 40.0 GB unaccounted ";
    assert!(text.contains(progress), "{text}");

    let mut screen = Screen::sized(sample::whole_mac(), 72, 32);

    let expected = [
        "Summary of /",
        "Scan finished, partly unreadable: 24 items, 160.0 GB found, 40.0 GB",
        "unaccounted",
        "Used: 200.0 GB, as reported by macOS",
        "Found: at least 160.0 GB",
        "Unaccounted for: 40.0 GB",
        "",
        "Likely causes",
        "  2 folders that need Full Disk Access",
        "  1 folder without permission to read",
        "  3 local snapshots, whose size macOS doesn't tell",
        "  macOS volume Preboot, 8.0 GB",
        "  macOS volume VM, 4.0 GB",
        "",
        "Skipped disks",
        "  /Volumes/Backup: external disk",
        "  /Volumes/Team Share: network disk",
        "  /Volumes/Installer: disk image",
        "",
        "Skipped macOS volumes",
        "  /System/Volumes/Hardware",
        "",
        "Full Disk Access",
        "  macOS keeps apps without Full Disk Access out of some folders. To",
        "  grant it:",
        "  1. Open System Settings > Privacy & Security > Full Disk Access.",
        "  2. Turn it on for your terminal app.",
        "  3. Quit and reopen the terminal app, then run kspace again.",
        "  Using sudo doesn't get around this.",
        "  Some folders may stay blocked, because macOS opens them only to",
        "  Apple's own programs.",
    ];
    let text = screen.text();
    for (row, expected) in text.lines().zip(expected) {
        assert_eq!(row.trim_matches('"').trim_end(), expected, "in\n{text}");
    }
}

#[test]
fn the_summary_closes_on_the_same_entry() {
    for close in [
        KeyCode::Char('s'),
        KeyCode::Esc,
        KeyCode::Left,
        KeyCode::Char('h'),
    ] {
        let mut screen = Screen::new(sample::whole_mac());
        screen.press('j');
        screen.text();
        screen.press('j');
        let before = screen.text();

        screen.press('s');
        screen.press('j');
        screen.press('l');
        assert!(screen.text().contains("Summary of /"));
        screen.press_code(close);

        assert_eq!(screen.text(), before);
    }

    let mut screen = Screen::new(sample::whole_mac());
    screen.draw();
    screen.press('q');
    assert!(screen.app.should_quit());
}

/// A finished scan of the whole Mac that found `found` bytes in one file.
fn mac(found: u64, used: u64, causes: Vec<Cause>, disks: usize) -> Scan {
    let (scan, reporter) = Scan::channel(Path::new("/"), 0);
    let disks = (0..disks).map(|n| {
        let kind = EntryKind::SkippedDisk(DiskKind::External);
        new_entry(format!("disk-{n}"), kind, 0)
    });
    let file = new_entry("file", EntryKind::File, found);
    reporter.entries(EntryId::ROOT, disks.chain([file]).collect());
    reporter.folder_done(EntryId::ROOT);
    reporter.finish(Some(MacUsage { used, causes }));
    scan
}

#[test]
fn finding_more_than_macos_reports_is_explained() {
    let causes = vec![Cause::Snapshots { count: 1 }];
    let mut screen = Screen::new(mac(9_000_000_000, 8_000_000_000, causes, 0));

    let text = screen.text();

    assert!(text.contains("Used: 8.0 GB"), "{text}");
    assert!(text.contains("Found: 9.0 GB"), "{text}");
    assert!(text.contains("Unaccounted for: 0 B"), "{text}");
    assert!(text.contains("because copied files can "), "{text}");
    assert!(!text.contains("Likely causes"), "{text}");
    assert!(text.contains("Not counted in this scan"), "{text}");
    assert!(text.contains("  1 local snapshot, whose size"), "{text}");
}

#[test]
fn unaccounted_space_without_a_known_cause_says_so() {
    let mut screen = Screen::new(mac(1_000, 3_000, vec![], 0));

    let text = screen.text();

    assert!(text.contains("Unaccounted for: 2.0 KB"), "{text}");
    assert!(text.contains("  None found"), "{text}");
    assert!(!text.contains("Skipped disks"), "{text}");
}

#[test]
fn a_long_summary_scrolls_in_any_window() {
    let causes = (0..40)
        .map(|n| Cause::SystemVolume {
            name: format!("volume-{n}\u{1b}[31m"),
            size: 1_000,
            path: None,
        })
        .collect::<Vec<_>>();
    for (width, height) in [(60, 16), (20, 5), (60, 1), (8, 2), (1, 1)] {
        let mut screen = Screen::sized(mac(1, 2, causes.clone(), 40), width, height);
        let first = screen.text();
        let mut seen = first.clone();
        for _ in 0..600 {
            screen.press('j');
            let text = screen.text();
            assert!(!text.contains('\u{1b}'));
            seen += &text;
        }
        let end = screen.text();
        if width >= 20 {
            for name in ["volume-0", "volume-39", "disk-0", "disk-39"] {
                assert!(seen.contains(name), "no {name} at {width}x{height}");
            }
            assert!(end.contains("disk-39:"), "{end}");
        }
        // One key press is enough to turn around.
        screen.press('k');
        assert!(screen.text() != end || width < 20);
        for _ in 0..600 {
            screen.press_code(KeyCode::Up);
        }
        assert_eq!(screen.text(), first);
    }
}

#[test]
fn the_summary_of_any_scan_lists_skipped_disks_and_unreadable_folders() {
    let (scan, reporter) = Scan::channel(Path::new("/files"), 0);
    let entries = vec![
        new_entry("folder", EntryKind::Folder, 0),
        new_entry("nas", EntryKind::SkippedDisk(DiskKind::Network), 0),
        new_entry("odd", EntryKind::SkippedDisk(DiskKind::Other), 0),
        new_entry("vm", EntryKind::SkippedDisk(DiskKind::SystemVolume), 0),
    ];
    let folder = reporter.entries(EntryId::ROOT, entries)[0];
    let mut screen = Screen::sized(scan, 72, 24);
    let text = screen.text();
    assert!(text.contains(" nas  network disk, skipped "), "{text}");
    assert!(text.contains(" vm  macOS volume, skipped "), "{text}");
    screen.press('s');
    let text = screen.text();
    assert!(text.contains("  /files/nas: network disk"), "{text}");
    assert!(text.contains("  /files/odd: another disk"), "{text}");
    assert!(text.contains("  /files/vm "), "{text}");
    assert!(
        text.contains("Scan the whole Mac with \"kspace /\""),
        "{text}"
    );
    assert!(!text.contains("Full Disk Access"), "{text}");

    // The open summary keeps up with the scan.
    let inside = vec![new_entry("private", EntryKind::Folder, 0); 2];
    for id in reporter.entries(folder, inside) {
        reporter.folder_unreadable(id, Unreadable::PrivacyProtection);
    }
    reporter.folder_done(folder);
    screen.wait_for("  2 folders that need Full Disk Access");
    screen.wait_for("System Settings > Privacy & Security");
    screen.wait_for("Scanning… 6 items");
}

#[test]
fn a_whole_mac_scan_says_when_unaccounted_space_is_known() {
    let (scan, reporter) = Scan::channel(Path::new("/"), 0);
    let mut screen = Screen::new(scan);
    screen.press('s');
    assert!(screen.text().contains("known once the scan finishes"));

    drop(reporter);
    let text = screen.text();
    assert!(text.contains("needs a scan that finished"), "{text}");
}

#[test]
fn the_summary_opens_by_itself_only_if_no_key_was_pressed() {
    let usage = || {
        Some(MacUsage {
            used: 1,
            causes: vec![],
        })
    };
    let (scan, reporter) = Scan::channel(Path::new("/"), 0);
    let mut screen = Screen::new(scan);
    assert!(!screen.text().contains("Summary of /"));
    reporter.folder_done(EntryId::ROOT);
    reporter.finish(usage());
    assert!(screen.text().contains("Summary of /"));
    // Once closed, it stays closed.
    screen.press('s');
    assert!(!screen.text().contains("Summary of /"));

    // Any key counts, even one that does nothing.
    for key in ['j', 'x'] {
        let (scan, reporter) = Scan::channel(Path::new("/"), 0);
        let mut screen = Screen::new(scan);
        screen.press(key);
        reporter.folder_done(EntryId::ROOT);
        reporter.finish(usage());
        assert!(!screen.text().contains("Summary of /"));
        screen.press('s');
        assert!(screen.text().contains("Summary of /"));
    }
}

#[test]
fn only_a_finished_scan_of_the_whole_mac_opens_the_summary() {
    let (failed, reporter) = Scan::channel(Path::new("/"), 0);
    drop(reporter);
    for scan in [failed, sample::folder()] {
        assert!(!Screen::new(scan).text().contains("Summary of /"));
    }
}

#[test]
fn keys_work_while_results_keep_arriving() {
    let (scan, reporter) = half_scanned();
    let mut screen = Screen::new(scan);
    // More than one update can take in, and it never runs out.
    let batch = || vec![new_entry("file", EntryKind::File, 1); 1_000];
    for _ in 0..300 {
        reporter.entries(EntryId::ROOT, batch());
    }
    let feeder = thread::spawn(move || {
        while !reporter.is_cancelled() {
            reporter.entries(EntryId::ROOT, batch());
        }
    });

    screen.assert_selected("folder/");
    screen.press('l');
    let text = screen.text();
    assert!(text.contains("/files/folder "), "{text}");
    screen.press('q');
    assert!(screen.app.should_quit());

    // Quitting drops the app, which stops the scan.
    drop(screen);
    feeder.join().unwrap();
}

#[test]
fn exploring_a_real_folder() {
    let temp = tempfile::tempdir().unwrap();
    let write = |path: &str, megabytes: usize| {
        let path = temp.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut file = File::create(path).unwrap();
        file.write_all(&vec![1; megabytes * 1_000_000]).unwrap();
        // So that macOS has settled how much space it takes.
        file.sync_all().unwrap();
    };
    write("shop/node_modules/react/index.js", 3);
    write("shop/node_modules/lodash.js", 2);
    write("shop/app.js", 1);
    write("movie.mov", 4);
    fs::create_dir(temp.path().join("locked")).unwrap();
    let lock = |mode| fs::set_permissions(temp.path().join("locked"), Permissions::from_mode(mode));
    lock(0o000).unwrap();

    let mut screen = Screen::sized(kspace_core::scan(temp.path()).unwrap(), 100, 12);
    screen.wait_for("Scan finished, partly unreadable: 8 items, 10.0 MB found ");
    // So that the temporary folder can be removed.
    lock(0o700).unwrap();
    // The cursor stays on whatever was found first.
    for _ in 0..3 {
        screen.press('k');
    }

    screen.assert_names(&["shop/", "movie.mov", "locked/"]);
    let text = screen.text();
    assert!(text.contains(">   6.0 MB "), "{text}");
    assert!(text.contains("locked/  no permission"), "{text}");
    assert!(text.contains("At least 10.0 MB"), "{text}");

    screen.press('l');
    screen.assert_names(&["node_modules/", "app.js"]);
    screen.press('l');
    screen.assert_names(&["react/", "lodash.js"]);
    screen.press('j');
    screen.assert_selected("lodash.js");
    let text = screen.text();
    assert!(text.contains("/shop/node_modules "), "{text}");
    assert!(text.contains("Total 5.0 MB"), "{text}");

    screen.press('h');
    screen.assert_selected("node_modules/");
    screen.press('h');
    screen.assert_selected("shop/");
    screen.press('s');
    let text = screen.text();
    assert!(text.contains("Found: at least 10.0 MB"), "{text}");
    assert!(
        text.contains("1 folder without permission to read"),
        "{text}"
    );
    screen.press('q');
    assert!(screen.app.should_quit());
}

const TAB: KeyCode = KeyCode::Tab;

/// The Reclaimable view, with ages relative to the time in the sample data.
fn reclaimable(scan: Scan, width: u16, height: u16) -> Screen {
    let mut screen = Screen {
        app: App::new(scan, sample::deleter()).with_clock(sample::now),
        ..Screen::sized(sample::folder(), width, height)
    };
    screen.draw();
    screen.press_code(TAB);
    screen
}

#[test]
fn tab_opens_reclaimable_with_the_biggest_category_first() {
    let mut screen = reclaimable(sample::reclaimable(), 80, 10);

    screen.assert_rows(&[
        "Reclaimable in /sample/sam                                                      ",
        ">   8.0 GB █████▊     Rust build output  2 items                                ",
        "    2.1 GB █▌         Homebrew downloads  1 item                                ",
        "    2.0 GB █▍         JavaScript dependencies  2 items                          ",
        "  700.0 MB ▌          App caches  1 item                                        ",
        "  600.0 MB ▍          Python environments  1 item                               ",
        "  400.0 MB ▎          Next.js build output  1 item                              ",
        "                                                                                ",
        "Scan finished: 33 items, 21.8 GB found                                          ",
        "Total 13.8 GB                    ↑↓ move  → open  Tab folders  s summary  q quit",
    ]);
}

#[test]
fn opening_a_category_lists_its_items_with_level_size_age_and_evidence() {
    let mut screen = reclaimable(sample::reclaimable(), 80, 10);

    screen.press('l');

    screen.assert_rows(&[
        "Rust build output, biggest first                                                ",
        ">   5.0 GB Safe        3 days  projects/engine/target/                          ",
        "    3.0 GB Careful    2 years  projects/archive/target/                         ",
        "                                                                                ",
        "                                                                                ",
        "                                                                                ",
        "projects/engine/target                                                          ",
        "Evidence: Cargo.toml                                                            ",
        "Scan finished: 33 items, 21.8 GB found                                          ",
        "Total 8.0 GB           Tab folders  Space select  d delete  o sort: size  q quit",
    ]);

    screen.press('j');
    let text = screen.text();
    assert!(text.contains("\"projects/archive/target "), "{text}");
    assert!(text.contains("\"Evidence: none "), "{text}");
}

#[test]
fn reclaimable_uses_the_same_movement_keys_as_the_browser() {
    use KeyCode::{Char, Down, Enter, Left, Right, Up};
    for [left, down, up, right] in [
        [Left, Down, Up, Right],
        [Char('h'), Char('j'), Char('k'), Char('l')],
        [Left, Down, Up, Enter],
    ] {
        let mut screen = reclaimable(sample::reclaimable(), 80, 10);
        screen.press_code(down);
        screen.press_code(down);
        assert!(screen.selected().contains("JavaScript dependencies"));
        screen.press_code(up);
        assert!(screen.selected().contains("Homebrew downloads"));
        screen.press_code(down);

        screen.press_code(right);
        assert!(screen.selected().contains("projects/shop/node_modules/"));
        screen.press_code(down);
        assert!(
            screen
                .selected()
                .contains("projects/old-blog/node_modules/")
        );
        let before = screen.text();
        // Items don't open.
        screen.press_code(right);
        assert_eq!(screen.text(), before);

        screen.press_code(left);
        assert!(screen.selected().contains("JavaScript dependencies"));
        screen.press_code(left);
        assert!(screen.selected().contains("JavaScript dependencies"));
    }
}

#[test]
fn tab_switches_views_and_each_keeps_its_place() {
    let mut screen = reclaimable(sample::reclaimable(), 80, 6);
    screen.press_code(TAB);
    // Into projects/engine, on the second entry.
    for key in ['l', 'l', 'j'] {
        screen.press(key);
        screen.draw();
    }
    let browser = screen.text();
    assert!(
        browser.contains("/sample/sam/projects/engine "),
        "{browser}"
    );

    screen.press_code(TAB);
    for key in ['j', 'j', 'l', 'o', 'j'] {
        screen.press(key);
        screen.draw();
    }
    let reclaimable = screen.text();
    assert!(
        reclaimable.contains("JavaScript dependencies, oldest first"),
        "{reclaimable}"
    );
    assert!(screen.selected().contains("shop/node_modules/"));

    for _ in 0..2 {
        screen.press_code(TAB);
        assert_eq!(screen.text(), browser);
        screen.press_code(TAB);
        assert_eq!(screen.text(), reclaimable);
    }
}

#[test]
fn the_summary_opens_over_either_view_and_tab_leaves_it_for_the_other() {
    let mut screen = reclaimable(sample::reclaimable(), 80, 10);
    screen.press('j');
    let before = screen.text();

    screen.press('s');
    assert!(screen.text().contains("Summary of /sample/sam"));
    screen.press('s');
    assert_eq!(screen.text(), before);

    screen.press('s');
    screen.press_code(TAB);
    assert!(screen.text().contains("\"/sample/sam "));
    screen.press('s');
    screen.press_code(TAB);
    assert_eq!(screen.text(), before);
}

/// The names of categories or the paths of items, from top to bottom.
fn listed(screen: &mut Screen, column: usize) -> Vec<String> {
    let text = screen.text();
    let rows = text.lines().skip(1).map(|row| row.trim_matches('"'));
    rows.take_while(|row| !row.trim().is_empty() && !row.starts_with("Scan"))
        .map(|row| row.chars().skip(column).collect::<String>())
        .map(|name| name.split("  ").next().unwrap().to_owned())
        .collect()
}

/// Where the path starts in a window wide enough for everything.
const ITEM_PATH: usize = 31;

const CATEGORY: Category = Category::new("Test output");

/// Reports items of one category, each with its size and age in days.
fn report_items(reporter: &Reporter, items: &[(&str, u64, Option<u64>)]) -> Vec<EntryId> {
    let entries = items
        .iter()
        .map(|&(name, size, _)| new_entry(name, EntryKind::File, size))
        .collect();
    let ids = reporter.entries(EntryId::ROOT, entries);
    for (&id, &(_, _, days)) in ids.iter().zip(items) {
        reporter.detected(id, Detection::safe(CATEGORY, Evidence::new("proof")));
        if let Some(days) = days {
            reporter.modified(id, sample::now() - Duration::from_secs(days * 86_400));
        }
    }
    ids
}

#[test]
fn o_sorts_by_age_with_the_oldest_first_and_unknown_ages_last() {
    let (scan, reporter) = Scan::channel(Path::new("/files"), 0);
    report_items(
        &reporter,
        &[
            ("unknown", 900, None),
            ("new", 800, Some(1)),
            ("old", 100, Some(500)),
            ("same-age-but-bigger", 200, Some(500)),
        ],
    );
    let mut screen = reclaimable(scan, 90, 12);
    screen.press('l');
    let by_size = ["unknown", "new", "same-age-but-bigger", "old"];
    assert_eq!(listed(&mut screen, ITEM_PATH), by_size);
    let text = screen.text();
    assert!(text.contains("Test output, biggest first"), "{text}");
    assert!(
        text.contains("900 B Safe       unknown  unknown "),
        "{text}"
    );
    assert!(text.contains("  o sort: size  "), "{text}");

    screen.press('o');
    let by_age = ["same-age-but-bigger", "old", "new", "unknown"];
    assert_eq!(listed(&mut screen, ITEM_PATH), by_age);
    let text = screen.text();
    assert!(text.contains("Test output, oldest first"), "{text}");
    assert!(text.contains("  o sort: age  "), "{text}");
    // The cursor stays on its item.
    assert!(screen.selected().ends_with("  unknown"));

    screen.press('o');
    assert_eq!(listed(&mut screen, ITEM_PATH), by_size);
}

#[test]
fn ages_use_the_largest_unit_that_says_enough() {
    const HOUR: u64 = 60 * 60;
    const DAY: u64 = 24 * HOUR;
    for (seconds, expected) in [
        (0, "just now"),
        (60, "1 minute"),
        (HOUR - 1, "59 minutes"),
        (HOUR, "1 hour"),
        (DAY - 1, "23 hours"),
        (DAY, "1 day"),
        (60 * DAY, "60 days"),
        (61 * DAY, "2 months"),
        (730 * DAY, "23 months"),
        (731 * DAY, "2 years"),
        (3_000 * DAY, "8 years"),
    ] {
        let (scan, reporter) = Scan::channel(Path::new("/files"), 0);
        let id = report_items(&reporter, &[("item", 1, None)])[0];
        reporter.modified(id, sample::now() - Duration::from_secs(seconds));
        let mut screen = reclaimable(scan, 80, 10);
        screen.press('l');
        let row = screen.selected();
        assert!(row.contains(&format!(" {expected}  item")), "{row:?}");
    }

    // A clock that was wrong can leave times in the future.
    let (scan, reporter) = Scan::channel(Path::new("/files"), 0);
    let id = report_items(&reporter, &[("item", 1, None)])[0];
    reporter.modified(id, sample::now() + Duration::from_secs(DAY));
    let mut screen = reclaimable(scan, 80, 10);
    screen.press('l');
    assert!(screen.selected().contains(" just now  item"));
}

#[test]
fn ages_are_relative_to_the_system_clock_by_default() {
    let (scan, reporter) = Scan::channel(Path::new("/files"), 0);
    let id = report_items(&reporter, &[("item", 1, None)])[0];
    let two_hours_ago = SystemTime::now() - Duration::from_secs(2 * 60 * 60 + 60);
    reporter.modified(id, two_hours_ago);
    let mut screen = Screen::sized(scan, 80, 10);
    screen.draw();
    screen.press_code(TAB);
    screen.press('l');
    assert!(screen.selected().contains(" 2 hours  item"));
}

#[test]
fn nothing_is_selected_automatically_or_looks_like_it() {
    let mut screen = reclaimable(sample::reclaimable(), 80, 12);
    let mut seen = Vec::new();
    for key in ['l', 'j', 'k', 'o', 'h', 'j', 's'] {
        seen.push(screen.text());
        // Only the row at the cursor is marked.
        screen.selected();
        screen.press(key);
    }
    for text in seen {
        // The keys are always listed.
        let lower = text.to_lowercase();
        let lower = lower.replace("space select", "").replace("d delete", "");
        for hint in ["select", "delete", "trash", "[", "✓", "✔", "●", "*"] {
            assert!(!lower.contains(hint), "{hint:?} in\n{text}");
        }
    }

    // Moving leaves nothing behind on the rows it passed.
    let mut screen = reclaimable(sample::reclaimable(), 80, 12);
    screen.press('l');
    let before = screen.text();
    screen.press('j');
    assert!(screen.text() != before);
    screen.press('k');
    assert_eq!(screen.text(), before);
}

#[test]
fn a_view_without_items_says_why() {
    let mut screen = reclaimable(files([("file".into(), 1)]), 80, 10);
    let text = screen.text();
    assert!(text.contains("\"Nothing reclaimable found   "), "{text}");
    assert!(text.contains("\"Total 0 B "), "{text}");
    // There is nothing to open or sort.
    for key in ['j', 'k', 'l', 'o', 'h'] {
        screen.press(key);
        assert_eq!(screen.text(), text);
    }

    let mut screen = reclaimable(sample::folder(), 80, 10);
    let text = screen.text();
    let message = "Nothing reclaimable found, but some folders couldn't be read ";
    assert!(text.contains(message), "{text}");
    assert!(text.contains("\"At least 0 B "), "{text}");

    let (scan, reporter) = sample::unfinished();
    let mut screen = reclaimable(scan, 80, 10);
    let text = screen.text();
    assert!(text.contains("Nothing reclaimable found yet "), "{text}");
    assert!(text.contains("\"0 B so far "), "{text}");

    drop(reporter);
    let text = screen.text();
    let message = "Nothing reclaimable found, but the scan is incomplete ";
    assert!(text.contains(message), "{text}");
}

#[test]
fn incomplete_reclaimable_sizes_never_look_complete() {
    let (scan, reporter) = sample::reclaimable_unfinished();
    let mut screen = reclaimable(scan, 80, 10);
    let text = screen.text();
    assert!(text.contains(">…  8.0 GB"), "{text}");
    // More of any category may still turn up.
    assert!(text.contains("\" …  2.1 GB"), "{text}");
    assert!(text.contains("\"13.8 GB so far "), "{text}");

    screen.press('l');
    let text = screen.text();
    let row = ">…  5.0 GB Safe       unknown  projects/engine/target/  scanning ";
    assert!(text.contains(row), "{text}");
    assert!(text.contains("\"8.0 GB so far "), "{text}");

    drop(reporter);
    let text = screen.text();
    assert!(text.contains(">!  5.0 GB"), "{text}");
    assert!(
        text.contains("engine/target/  not fully scanned "),
        "{text}"
    );
    assert!(text.contains("\"At least 8.0 GB "), "{text}");
    screen.press('h');
    let text = screen.text();
    assert!(text.contains(">!  8.0 GB"), "{text}");
    assert!(text.contains("\" !  2.1 GB"), "{text}");

    // Something unreadable inside an item.
    let (scan, reporter) = Scan::channel(Path::new("/files"), 0);
    let item = reporter.entries(EntryId::ROOT, vec![new_entry("item", EntryKind::Folder, 5)])[0];
    reporter.detected(item, Detection::careful(CATEGORY, None));
    let inside = reporter.entries(item, vec![new_entry("no", EntryKind::Folder, 0)])[0];
    reporter.folder_unreadable(inside, Unreadable::Permission);
    reporter.folder_done(item);
    reporter.folder_done(EntryId::ROOT);
    reporter.finish(None);
    let mut screen = reclaimable(scan, 80, 10);
    assert!(screen.text().contains(">!     5 B"));
    screen.press('l');
    let text = screen.text();
    assert!(text.contains(">!     5 B Careful"), "{text}");
    assert!(text.contains("item/  partly unreadable "), "{text}");
}

#[test]
fn reclaimable_keeps_up_with_the_scan_and_the_cursor_stays_on_its_row() {
    let (scan, reporter) = Scan::channel(Path::new("/files"), 0);
    let mut screen = reclaimable(scan, 80, 14);
    assert!(screen.text().contains("Nothing reclaimable found yet"));

    let ids = report_items(&reporter, &[("a", 300, None), ("b", 200, None)]);
    assert!(screen.selected().contains("Test output  2 items"));
    screen.press('l');
    screen.press('j');
    assert!(screen.selected().ends_with("  b"));

    report_items(&reporter, &[("c", 400, None), ("d", 250, None)]);
    assert_eq!(listed(&mut screen, ITEM_PATH), ["c", "a", "d", "b"]);
    assert!(screen.selected().ends_with("  b"));

    // A later check can make an item careful, or its age newer.
    reporter.detected(ids[1], Detection::careful(CATEGORY, None));
    reporter.modified(ids[1], sample::now());
    let row = screen.selected();
    assert!(row.contains("Careful   just now  b"), "{row:?}");

    // Another category doesn't get in the way.
    let other = reporter.entries(EntryId::ROOT, vec![new_entry("e", EntryKind::File, 9_000)]);
    let detection = Detection::careful(Category::new("Other output"), None);
    reporter.detected(other[0], detection);
    assert_eq!(listed(&mut screen, ITEM_PATH), ["c", "a", "d", "b"]);
    screen.press('h');
    assert_eq!(listed(&mut screen, 22), ["Other output", "Test output"]);
    assert!(screen.selected().contains("Test output"));
}

#[test]
fn items_that_turn_out_not_to_be_reclaimable_disappear() {
    let (scan, reporter) = Scan::channel(Path::new("/files"), 0);
    let ids = report_items(
        &reporter,
        &[("a", 300, None), ("b", 200, None), ("c", 100, None)],
    );
    let mut screen = reclaimable(scan, 80, 14);
    screen.press('l');
    screen.press('j');

    reporter.protected(ids[1], Protection::WithContents);
    assert_eq!(listed(&mut screen, ITEM_PATH), ["a", "c"]);
    assert!(screen.selected().ends_with("  c"));
    reporter.protected(ids[2], Protection::WithContents);
    assert!(screen.selected().ends_with("  a"));
    reporter.protected(ids[0], Protection::WithContents);
    let text = screen.text();
    assert!(text.contains("Reclaimable in /files"), "{text}");
    assert!(text.contains("Nothing reclaimable found yet"), "{text}");
}

#[test]
fn many_items_scroll_and_are_sorted_in_now_and_then() {
    let (scan, reporter) = Scan::channel(Path::new("/files"), 0);
    let names: Vec<_> = (0..30_000).map(|n| format!("item-{n}")).collect();
    let items: Vec<_> = names
        .iter()
        .zip(1_000..)
        .map(|(name, size)| (name.as_str(), size, Some(size)))
        .collect();
    report_items(&reporter, &items);
    let mut screen = Screen::sized(scan, 80, 14);
    while screen.app.update() {}
    screen.press_code(TAB);
    assert!(screen.selected().contains("Test output  30,000 items"));
    screen.press('l');
    for n in (29_900..30_000).rev() {
        assert!(screen.selected().ends_with(&format!("  item-{n}")));
        screen.press('j');
    }

    let screen_top = |screen: &mut Screen| {
        for _ in 0..200 {
            screen.press('k');
        }
        screen.top_row()
    };
    screen_top(&mut screen);
    // Sorting starts the wait for the next time.
    screen.press('o');
    screen.press('o');
    report_items(&reporter, &[("late", 50_000, None)]);
    // Sorting it in at once every time would hold up a long scan.
    assert!(!screen_top(&mut screen).contains(" late "));
    screen.wait_for(" late ");

    report_items(&reporter, &[("last", 60_000, None)]);
    drop(reporter);
    screen.wait_for(" last ");
}

#[test]
fn narrow_and_low_windows_keep_what_matters_most() {
    let mut screen = reclaimable(sample::reclaimable(), 45, 5);
    screen.press('l');
    screen.assert_rows(&[
        "Rust build output, biggest first             ",
        ">   5.0 GB Safe        3 days  …ngine/target/",
        "    3.0 GB Careful    2 years  …chive/target/",
        "Scan finished: 33 items, 21.8 GB found       ",
        "Total 8.0 GB   d delete  o sort: size  q quit",
    ]);

    let mut screen = reclaimable(sample::reclaimable(), 30, 3);
    screen.press('l');
    screen.assert_rows(&[
        "Rust build output, biggest fi…",
        ">   5.0 GB Safe    …ne/target/",
        "Total 8.0 GB            q quit",
    ]);

    let (scan, _reporter) = sample::reclaimable_unfinished();
    let mut screen = reclaimable(scan, 30, 1);
    screen.assert_rows(&["Reclaimable in /samp… 13.8 GB…"]);
}

#[test]
fn unprintable_text_in_reclaimable_never_reaches_the_terminal() {
    let (scan, reporter) = Scan::channel(Path::new("/fi\u{1b}les"), 0);
    let item = vec![new_entry("esc\u{1b}[31m\u{202e}", EntryKind::File, 1)];
    let item = reporter.entries(EntryId::ROOT, item)[0];
    let evidence = Evidence::new("pro\u{1b}of");
    reporter.detected(item, Detection::safe(CATEGORY, evidence));
    let mut screen = reclaimable(scan, 80, 12);
    let text = screen.text();
    assert!(text.contains("Reclaimable in /fi\u{fffd}les "), "{text}");

    screen.press('l');
    let text = screen.text();
    assert!(!text.contains(['\u{1b}', '\u{202e}']), "{text}");
    assert!(text.contains("  esc\u{fffd}[31m\u{fffd} "), "{text}");
    assert!(text.contains("Evidence: pro\u{fffd}of "), "{text}");
}

#[test]
fn paths_are_full_only_where_the_scanned_folder_says_nothing() {
    // Locations far apart, as in a Cache Check.
    let (scan, reporter) = Scan::channel(Path::new("/"), 0);
    report_items(
        &reporter,
        &[("/Users/sam/.cargo", 2, None), ("/opt/cache", 1, None)],
    );
    let mut screen = reclaimable(scan, 80, 12);
    screen.press('l');
    let paths = ["/Users/sam/.cargo", "/opt/cache"];
    assert_eq!(listed(&mut screen, ITEM_PATH), paths);

    // The scanned folder can be an item itself.
    let (scan, reporter) = Scan::channel(Path::new("/shop/node_modules"), 5);
    let detection = Detection::safe(CATEGORY, Evidence::new("package.json"));
    reporter.detected(EntryId::ROOT, detection);
    let mut screen = reclaimable(scan, 80, 12);
    screen.press('l');
    assert_eq!(listed(&mut screen, ITEM_PATH), ["/shop/node_modules/"]);
}

#[test]
fn categories_are_marked_when_unreadable_folders_could_hold_more() {
    let (scan, reporter) = Scan::channel(Path::new("/files"), 0);
    report_items(&reporter, &[("item", 5, None)]);
    let locked = reporter.entries(EntryId::ROOT, vec![new_entry("no", EntryKind::Folder, 0)]);
    reporter.folder_unreadable(locked[0], Unreadable::Permission);
    reporter.folder_done(EntryId::ROOT);
    reporter.finish(None);
    let mut screen = reclaimable(scan, 80, 10);

    assert!(screen.text().contains(">!     5 B"));
    screen.press('l');
    // The item itself was read completely.
    let text = screen.text();
    assert!(text.contains(">      5 B Safe"), "{text}");
    assert!(text.contains("\"At least 5 B "), "{text}");
}

#[test]
fn a_scrolled_list_stays_where_it_is_when_switching_and_when_results_arrive() {
    let (scan, reporter) = Scan::channel(Path::new("/files"), 0);
    let names: Vec<_> = (0..30).map(|n| format!("item-{n}")).collect();
    let items: Vec<_> = names
        .iter()
        .zip(0..)
        .map(|(name, n)| (name.as_str(), 900 - n, None))
        .collect();
    report_items(&reporter, &items);
    let mut screen = reclaimable(scan, 80, 14);
    screen.press('l');
    // Off the bottom row, so that the cursor alone doesn't decide what shows.
    for key in "j".repeat(20).chars().chain("kkk".chars()) {
        screen.press(key);
        screen.draw();
    }
    let before = listed(&mut screen, ITEM_PATH);
    assert!(screen.selected().ends_with("  item-17"));
    // Below the nine items is more about the one at the cursor.
    assert_eq!(before[..9], names[12..=20]);

    screen.press_code(TAB);
    screen.draw();
    screen.press_code(TAB);
    assert_eq!(listed(&mut screen, ITEM_PATH), before);

    report_items(&reporter, &[("small", 1, None)]);
    assert_eq!(listed(&mut screen, ITEM_PATH), before);
    assert!(screen.selected().ends_with("  item-17"));
}

/// What `kspace dev` shows, with ages relative to the time in the sample data.
fn cache_check(scan: Scan, width: u16, height: u16) -> Screen {
    Screen {
        app: App::cache_check(scan, sample::deleter()).with_clock(sample::now),
        ..Screen::sized(sample::folder(), width, height)
    }
}

/// A running Cache Check that found npm's cache and, in a general cache
/// folder, that of an app. Also returns the two locations.
fn two_locations() -> (Scan, Reporter, Vec<EntryId>) {
    let (scan, reporter) = Scan::channel(Path::new("/"), 0);
    reporter.protected(EntryId::ROOT, Protection::Itself);
    let locations = vec![
        new_entry("/Users/sam/.npm/_cacache", EntryKind::Folder, 3_000_000),
        new_entry("/Users/sam/Library/Caches", EntryKind::Folder, 0),
    ];
    let locations = reporter.entries(EntryId::ROOT, locations);
    reporter.folder_done(EntryId::ROOT);
    let npm = Detection::safe(Category::new("npm cache"), Evidence::new("index-v5"));
    reporter.detected(locations[0], npm);
    let app = vec![new_entry("Arc", EntryKind::File, 1_000_000)];
    let app = reporter.entries(locations[1], app)[0];
    let detection = Detection::careful(Category::new("App caches"), None);
    reporter.detected(app, detection);
    (scan, reporter, locations)
}

#[test]
fn a_cache_check_opens_straight_into_its_results() {
    let (scan, reporter, locations) = two_locations();
    for location in locations {
        reporter.folder_done(location);
    }
    reporter.finish(None);
    let mut screen = cache_check(scan, 80, 9);

    screen.assert_rows(&[
        "Developer caches on this Mac                                                    ",
        ">   3.0 MB ███████▌   npm cache  1 item                                         ",
        "    1.0 MB ██▌        App caches  1 item                                        ",
        "                                                                                ",
        "                                                                                ",
        "                                                                                ",
        "                                                                                ",
        "Cache Check finished: 3 items, 4.0 MB found                                     ",
        "Total 4.0 MB                     ↑↓ move  → open  Tab folders  s summary  q quit",
    ]);

    screen.press('j');
    screen.press('l');
    let paths = ["/Users/sam/Library/Caches/Arc"];
    assert_eq!(listed(&mut screen, ITEM_PATH), paths);
}

#[test]
fn a_running_cache_check_shows_results_and_never_looks_complete() {
    let (scan, reporter) = Scan::channel(Path::new("/"), 0);
    let mut screen = cache_check(scan, 80, 10);
    let text = screen.text();
    assert!(text.contains("No developer caches found yet "), "{text}");
    assert!(
        text.contains("\"Checking… 0 items, 0 B found so far "),
        "{text}"
    );
    assert!(text.contains("\"0 B so far "), "{text}");
    drop(reporter);
    let text = screen.text();
    let message = "No developer caches found, but the Cache Check is incomplete ";
    assert!(text.contains(message), "{text}");
    assert!(
        text.contains("\"Cache Check incomplete (failed): "),
        "{text}"
    );
    assert!(text.contains("\"At least 0 B "), "{text}");

    let (scan, reporter, _) = two_locations();
    let mut screen = cache_check(scan, 80, 10);
    let text = screen.text();
    assert!(text.contains(">…  3.0 MB"), "{text}");
    assert!(text.contains("\"4.0 MB so far "), "{text}");
    drop(reporter);
    let text = screen.text();
    assert!(text.contains(">!  3.0 MB"), "{text}");
    assert!(text.contains("\"At least 4.0 MB "), "{text}");
}

#[test]
fn a_cache_check_that_finds_nothing_says_whether_it_saw_everything() {
    let check = |entry: Option<NewEntry>| {
        let (scan, reporter) = Scan::channel(Path::new("/"), 0);
        for id in reporter.entries(EntryId::ROOT, entry.iter().cloned().collect()) {
            if entry.as_ref().unwrap().kind == EntryKind::Folder {
                reporter.folder_unreadable(id, Unreadable::Permission);
            }
        }
        reporter.folder_done(EntryId::ROOT);
        reporter.finish(None);
        cache_check(scan, 80, 10)
    };
    let mut screen = check(None);
    let text = screen.text();
    assert!(text.contains("\"No developer caches found   "), "{text}");
    screen.press_code(TAB);
    let text = screen.text();
    assert!(text.contains("\"No known cache folders exist "), "{text}");

    let text = check(Some(new_entry("/no", EntryKind::Folder, 0))).text();
    let message = "No developer caches found, but some folders couldn't be read ";
    assert!(text.contains(message), "{text}");

    // Whether there is a cache on it can't be told.
    let share = EntryKind::SkippedDisk(DiskKind::Network);
    let text = check(Some(new_entry("/Volumes/nas", share, 0))).text();
    let message = "No developer caches found, but a skipped disk may hold some ";
    assert!(text.contains(message), "{text}");
    let message = "Cache Check finished, 1 disk skipped: 1 item, 0 B found ";
    assert!(text.contains(message), "{text}");
    assert!(text.contains("\"At least 0 B "), "{text}");
}

#[test]
fn a_skipped_disk_makes_the_totals_of_a_cache_check_too_low() {
    let (scan, reporter) = Scan::channel(Path::new("/"), 0);
    report_items(&reporter, &[("/opt/cache", 5, None)]);
    let share = EntryKind::SkippedDisk(DiskKind::Network);
    reporter.entries(EntryId::ROOT, vec![new_entry("/Volumes/nas", share, 0)]);
    reporter.folder_done(EntryId::ROOT);
    reporter.finish(None);
    let mut screen = cache_check(scan, 80, 10);
    let text = screen.text();
    assert!(text.contains(">!     5 B"), "{text}");
    assert!(text.contains("\"At least 5 B "), "{text}");
    screen.press('l');
    assert!(screen.text().contains("\"At least 5 B "));
    screen.press_code(TAB);
    assert!(screen.text().contains("\"At least 5 B "));
    screen.press('s');
    assert!(screen.text().contains("\"Found: at least 5 B "));
}

#[test]
fn tab_in_a_cache_check_browses_the_folders_it_looked_at() {
    let (scan, _reporter, _) = two_locations();
    let mut screen = cache_check(scan, 80, 10);
    screen.press_code(TAB);

    let text = screen.text();
    assert!(
        text.contains("\"Folders checked for developer caches "),
        "{text}"
    );
    screen.assert_names(&["/Users/sam/.npm/_cacache/", "/Users/sam/Library/Caches/"]);
    screen.press('j');
    screen.press('l');
    let text = screen.text();
    assert!(text.contains("\"/Users/sam/Library/Caches "), "{text}");
    screen.assert_selected("Arc");
    screen.press('h');
    screen.assert_selected("/Users/sam/Library/Caches/");
    screen.press_code(TAB);
    assert!(screen.text().contains("Developer caches on this Mac"));

    // The end of a full path says more than its start.
    let (scan, _reporter, _) = two_locations();
    let mut screen = cache_check(scan, 40, 10);
    screen.press_code(TAB);
    assert!(screen.selected().contains("…"));
    assert!(screen.selected().contains("/_cacache/"));
}

#[test]
fn the_summary_of_a_cache_check_is_not_about_the_whole_mac() {
    let (scan, _reporter, _) = two_locations();
    let mut screen = cache_check(scan, 80, 12);
    screen.draw();
    screen.press('s');
    let text = screen.text();
    assert!(text.contains("\"Summary of the Cache Check "), "{text}");
    assert!(text.contains("Checking… 3 items"), "{text}");
    assert!(
        text.contains("Scan the whole Mac with \"kspace /\""),
        "{text}"
    );
}
