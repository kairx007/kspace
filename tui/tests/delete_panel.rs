//! The `tui` seam for deleting: press keys and check the text on an in-memory
//! screen. Nothing here ever touches the disk: items come from made-up scans,
//! and go to the sample deleter or to one that only notes what it is asked.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use kspace_core::{
    Allowed, Category, CheckReporter, Checking, Deleter, Deletion, DeletionReporter, Detection,
    EntryId, EntryKind, Evidence, Failure, Gone, Level, Method, NewEntry, Outcome, Refusal,
    Reporter, Request, Scan, ScannedItem, UnsavedWork, Warning, sample,
};
use kspace_tui::App;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

const ENTER: KeyCode = KeyCode::Enter;
const ESC: KeyCode = KeyCode::Esc;

static START: LazyLock<Instant> = LazyLock::new(Instant::now);

thread_local! {
    /// How much time has passed for the app. Every test has its own thread.
    static PASSED: Cell<Duration> = const { Cell::new(Duration::ZERO) };
}

fn timer() -> Instant {
    *START + PASSED.get()
}

fn pass(milliseconds: u64) {
    PASSED.set(PASSED.get() + Duration::from_millis(milliseconds));
}

struct Screen {
    app: App,
    terminal: Terminal<TestBackend>,
}

impl Screen {
    fn new(app: App) -> Self {
        Self::sized(app, 70, 24)
    }

    fn sized(app: App, width: u16, height: u16) -> Self {
        let mut screen = Self {
            app: app.with_timer(timer).with_clock(sample::now),
            terminal: Terminal::new(TestBackend::new(width, height)).unwrap(),
        };
        screen.draw();
        screen
    }

    /// Presses a key like someone who reads the screen first.
    fn press(&mut self, key: impl Into<Key>) {
        self.draw();
        pass(3_000);
        self.app.update();
        self.press_at_once(key);
    }

    /// Presses a key that was waiting while the screen was drawn.
    fn press_at_once(&mut self, key: impl Into<Key>) {
        self.app.press(KeyEvent::from(key.into().0));
    }

    /// Keys that come this many milliseconds apart. Without any, the real app
    /// looks for new results and draws every 50.
    fn stream(&mut self, keys: &[KeyCode], apart: u64) {
        for &key in keys {
            self.press_at_once(key);
            self.draw();
            self.idle(apart);
        }
    }

    fn idle(&mut self, milliseconds: u64) {
        for _ in 0..milliseconds / 50 {
            pass(50);
            self.draw();
        }
        pass(milliseconds % 50);
    }

    fn type_text(&mut self, text: &str) {
        for letter in text.chars() {
            self.press(letter);
        }
    }

    /// Goes to an entry of the folder browser.
    #[track_caller]
    fn go_to(&mut self, path: &str) {
        let names: Vec<_> = path.split('/').collect();
        for (index, name) in names.iter().enumerate() {
            let at_name = |text: &str| {
                let row = text.lines().find(|row| row.starts_with("\">"));
                row.is_some_and(|row| row.contains(&format!(" {name}")))
            };
            // The cursor starts on whatever was found first.
            for _ in 0..10 {
                self.press('k');
            }
            let mut tries = 0;
            while !at_name(&self.text()) {
                self.press('j');
                tries += 1;
                assert!(tries < 50, "no {name} in\n{}", self.text());
            }
            if index + 1 < names.len() {
                self.press('l');
            }
        }
    }

    /// Takes in all results that are waiting and redraws. On a busy Mac, one
    /// update may not get through them.
    fn draw(&mut self) {
        while self.app.update() {}
        self.terminal.draw(|frame| self.app.draw(frame)).unwrap();
    }

    fn text(&mut self) -> String {
        self.draw();
        self.terminal.backend().to_string()
    }

    #[track_caller]
    fn assert_shows(&mut self, expected: &[&str]) {
        let text = self.text();
        for expected in expected {
            assert!(text.contains(expected), "no {expected:?} in\n{text}");
        }
    }

    #[track_caller]
    fn assert_lacks(&mut self, unexpected: &[&str]) {
        let text = self.text();
        for unexpected in unexpected {
            assert!(!text.contains(unexpected), "{unexpected:?} in\n{text}");
        }
    }

    /// Whether the panel has closed.
    #[track_caller]
    fn assert_closed(&mut self) {
        self.assert_shows(&["d delete"]);
    }

    #[track_caller]
    fn assert_whole(&mut self, expected: &[&str]) {
        let text = self.text();
        let rows: Vec<_> = text
            .lines()
            .map(|row| row.trim_matches('"').trim_end())
            .collect();
        assert_eq!(rows, expected, "in\n{text}");
    }
}

struct Key(KeyCode);

impl From<char> for Key {
    fn from(key: char) -> Self {
        Self(KeyCode::Char(key))
    }
}

impl From<KeyCode> for Key {
    fn from(key: KeyCode) -> Self {
        Self(key)
    }
}

/// The panel for an entry of [`sample::reclaimable`], with the sample deleter.
#[track_caller]
fn sample_panel(path: &str) -> Screen {
    let mut screen = Screen::new(App::new(sample::reclaimable(), sample::deleter()));
    screen.go_to(path);
    screen.press('d');
    screen
}

/// Notes what it is asked, and leaves the answers to the test.
#[derive(Clone, Default)]
struct Asked(Rc<RefCell<Notes>>);

#[derive(Default)]
struct Notes {
    checks: Vec<(ScannedItem, CheckReporter)>,
    deletions: Vec<(Request, DeletionReporter)>,
}

impl Deleter for Asked {
    fn check(&self, mut items: Vec<ScannedItem>) -> Checking {
        let (checking, reporter) = Checking::channel(items.len());
        let item = items.pop().unwrap();
        self.0.borrow_mut().checks.push((item, reporter));
        checking
    }

    fn delete(&self, mut requests: Vec<Request>) -> Deletion {
        let (deletion, reporter) = Deletion::channel(&requests);
        let request = requests.pop().unwrap();
        self.0.borrow_mut().deletions.push((request, reporter));
        deletion
    }
}

impl Asked {
    /// Ends the last check.
    fn allow(&self, level: Level, warnings: Vec<Warning>) {
        let allowed = Allowed { level, warnings };
        self.0
            .borrow()
            .checks
            .last()
            .unwrap()
            .1
            .checked(0, Ok(allowed));
    }

    fn checks(&self) -> usize {
        self.0.borrow().checks.len()
    }

    /// How every deletion was asked for.
    fn methods(&self) -> Vec<Method> {
        let notes = self.0.borrow();
        notes.deletions.iter().map(|(r, _)| r.method()).collect()
    }

    /// Takes the last deletion, to report about it.
    fn deletion(&self) -> DeletionReporter {
        self.0.borrow_mut().deletions.pop().unwrap().1
    }
}

fn entry(name: &str, kind: EntryKind, size: u64) -> NewEntry {
    NewEntry {
        name: name.into(),
        kind,
        size,
        cloud_only: false,
        identity: None,
    }
}

/// The panel for a file of this name in `/files`.
fn file_panel(name: &str, width: u16, height: u16) -> (Screen, Asked) {
    let (scan, reporter) = Scan::channel(Path::new("/files"), 0);
    reporter.entries(
        EntryId::ROOT,
        vec![entry(name, EntryKind::File, 5_000_000_000)],
    );
    reporter.folder_done(EntryId::ROOT);
    reporter.finish(None);
    let asked = Asked::default();
    let mut screen = Screen::sized(App::new(scan, asked.clone()), width, height);
    screen.press('d');
    (screen, asked)
}

/// The same once the check is done.
fn checked_panel(name: &str, level: Level, warnings: Vec<Warning>) -> (Screen, Asked) {
    let (mut screen, asked) = file_panel(name, 70, 24);
    asked.allow(level, warnings);
    screen.draw();
    (screen, asked)
}

fn stashes(repo: &str) -> Warning {
    Warning::UnsavedWork {
        repo: repo.into(),
        work: UnsavedWork::Stashes { count: 1 },
    }
}

#[test]
fn d_shows_the_path_size_and_level_with_cancel_selected() {
    let mut screen = Screen::sized(App::new(sample::reclaimable(), sample::deleter()), 50, 12);
    screen.go_to("projects/shop/node_modules");

    screen.press('d');

    screen.assert_whole(&[
        "Delete",
        "Path      /sample/sam/projects/shop/node_modules",
        "Size      1.2 GB",
        "Level     Safe",
        "",
        "",
        "",
        "",
        "",
        "> Esc   Cancel",
        "  t     Move to Trash",
        "  P     Delete permanently",
    ]);
}

#[test]
fn all_unsaved_work_inside_a_folder_and_programs_using_it_are_shown() {
    let mut screen = Screen::sized(App::new(sample::reclaimable(), sample::deleter()), 70, 44);
    screen.go_to("projects");

    screen.press('d');

    screen.assert_shows(&[
        "Level     Careful",
        "  /sample/sam/projects/notebooks ",
        "  - 3 uncommitted files ",
        "  - 2 untracked files ",
        "  - 4 unpushed commits on \"main\" ",
        "  - 1 unpushed commit on no branch ",
        "  - 1 stash ",
        "  - ignored by git: \".env\" ",
        "  - ignored by git: \"data/local.db\" ",
        "  - 5 files or folders more that git ignores ",
        "  /sample/sam/projects/old-blog ",
        "  - no remote, so nothing in it is anywhere else ",
        "  /sample/sam/projects/archive ",
        "  - couldn't be checked, so there may be any kind ",
        "running programs seem to be using this ",
        "  cargo ",
        "  rust-analyzer ",
        "a running program may be using this",
        "takes typing its name",
        "Move to Trash",
    ]);
}

#[test]
fn t_moves_to_the_trash_and_the_space_is_not_called_freed() {
    let mut screen = sample_panel("projects/shop/node_modules");

    screen.press('t');

    screen.assert_shows(&[
        "\"Result ",
        "Moved to the Trash",
        "/sample/sam/projects/shop/node_modules",
        "In Trash  1.2 GB",
        "Freed     0 B",
        "freed once you empty it",
    ]);
    screen.press(ESC);
    screen.assert_closed();
}

#[test]
fn shift_p_deletes_permanently_and_freed_is_what_was_measured() {
    let mut screen = sample_panel("projects/shop/node_modules");

    screen.press('P');

    // Less than the size, as measured.
    screen.assert_shows(&["Deleted permanently", "In Trash  0 B", "Freed     1.1 GB"]);
    screen.assert_lacks(&["empty it"]);
}

#[test]
fn an_unknown_amount_freed_is_shown_as_unknown() {
    let mut screen = sample_panel("Library/Caches/Homebrew");

    screen.press('P');

    screen.assert_shows(&["Deleted permanently", "Freed     unknown"]);
}

#[test]
fn a_history_problem_is_shown() {
    let mut screen = sample_panel("projects/archive/target");

    screen.press('t');

    screen.assert_shows(&[
        "Moved to the Trash",
        "missing from the history",
        "the disk is full.",
    ]);
}

#[test]
fn lowercase_p_a_second_d_and_other_keys_do_nothing() {
    let (mut screen, asked) = checked_panel("a", Level::Safe, vec![]);
    let before = screen.text();

    for key in ['p', 'd', 'T', 'D', 's', 'o', ' ', 'y', '\t'] {
        screen.press(key);
        assert_eq!(screen.text(), before, "{key:?}");
    }
    screen.press(KeyCode::Tab);
    assert_eq!(screen.text(), before);
    // Ctrl+T, for one, isn't t.
    for key in ['t', 'P', 'q'] {
        for modifier in [KeyModifiers::CONTROL, KeyModifiers::ALT] {
            screen.draw();
            pass(1_000);
            screen.app.update();
            screen
                .app
                .press(KeyEvent::new(KeyCode::Char(key), modifier));
            assert_eq!(screen.text(), before, "{key:?}");
        }
    }
    assert_eq!(asked.methods(), []);
    assert!(!screen.app.should_quit());
}

#[test]
fn closing_the_panel_never_deletes() {
    for keys in [
        &[ESC][..],
        // Cancel is selected first.
        &[ENTER],
        &[KeyCode::Down, ESC],
        &[KeyCode::Down, KeyCode::Up, ENTER],
        &[
            KeyCode::Down,
            KeyCode::Down,
            KeyCode::Up,
            KeyCode::Up,
            ENTER,
        ],
    ] {
        let (mut screen, asked) = checked_panel("a", Level::Safe, vec![]);
        for &key in keys {
            screen.press(key);
        }
        screen.assert_closed();
        assert_eq!(asked.methods(), [], "{keys:?}");
    }
}

#[test]
fn arrows_and_enter_choose_too() {
    use KeyCode::{Char, Down, Up};
    for (keys, method) in [
        (&[Down][..], Method::Trash),
        (&[Down, Down], Method::Permanent),
        // It stops at the last.
        (&[Down, Down, Down, Down], Method::Permanent),
        (&[Down, Down, Up], Method::Trash),
        (&[Char('j'), Char('j'), Char('k')], Method::Trash),
    ] {
        let (mut screen, asked) = checked_panel("a", Level::Safe, vec![]);
        for &key in keys {
            screen.press(key);
        }
        assert_eq!(asked.methods(), []);
        screen.press(ENTER);
        assert_eq!(asked.methods(), [method], "{keys:?}");
    }
}

#[test]
fn deleting_something_careful_permanently_takes_its_name() {
    let mut screen = sample_panel("projects/notebooks/.venv");
    screen.assert_shows(&["Level     Careful", "takes typing its name"]);

    screen.press('P');
    screen.assert_shows(&[
        "type its name",
        "  .venv ",
        "Name: ",
        "Enter Delete permanently",
    ]);
    screen.press(ENTER);
    screen.assert_shows(&["That isn't its name"]);
    screen.type_text(".Venv");
    screen.press(ENTER);
    screen.assert_shows(&["That isn't its name", "Name: .Venv"]);

    for _ in 0..4 {
        screen.press(KeyCode::Backspace);
    }
    screen.type_text("venv");
    screen.press(ENTER);

    screen.assert_shows(&["Deleted permanently"]);
}

#[test]
fn unsaved_work_takes_the_name_too_and_is_passed_on_as_seen() {
    // The sample deleter refuses if it wasn't shown, or the name is missing.
    let mut screen = sample_panel("projects/notebooks");
    screen.press('P');
    screen.type_text("notebooks");
    screen.press(ENTER);
    screen.assert_shows(&["Deleted permanently"]);

    // Also for something safe.
    let (mut screen, asked) = checked_panel("a", Level::Safe, vec![stashes("/files")]);
    screen.press('P');
    screen.type_text("a");
    assert_eq!(asked.methods(), []);
    screen.press(ENTER);
    assert_eq!(asked.methods(), [Method::Permanent]);
    let request = format!("{:?}", asked.0.borrow().deletions[0].0);
    assert!(request.contains("Stashes { count: 1 }"), "{request}");
    assert!(request.contains("typed: Some(\"a\")"), "{request}");
}

#[test]
fn the_trash_never_takes_a_name() {
    let mut screen = sample_panel("projects/notebooks");

    screen.press('t');

    screen.assert_shows(&["Moved to the Trash"]);
}

#[test]
fn letters_are_text_while_a_name_is_typed_and_esc_still_cancels() {
    let (mut screen, asked) = checked_panel("a", Level::Careful, vec![]);
    screen.press('P');

    screen.type_text("qtPdjk p");

    screen.assert_shows(&["Name: qtPdjk p "]);
    assert!(!screen.app.should_quit());
    screen.press(ESC);
    screen.assert_closed();
    assert_eq!(asked.methods(), []);
}

#[test]
fn nothing_can_be_chosen_before_the_check_has_finished_or_acts_later() {
    let (mut screen, asked) = file_panel("a", 70, 24);
    screen.assert_shows(&["Checking for", "/files/a", "5.0 GB", "Esc   Cancel"]);
    screen.assert_lacks(&["Trash", "permanently"]);
    for key in ['t', 'P', 'j', 'j'] {
        screen.press(key);
    }

    asked.allow(Level::Safe, vec![]);

    screen.assert_shows(&["> Esc   Cancel", "Move to Trash"]);
    assert_eq!(asked.methods(), []);
}

#[test]
fn a_key_that_was_waiting_or_held_when_the_choice_appeared_does_nothing() {
    for key in ['t', 'P'].map(KeyCode::Char) {
        // Pressed before the check ended, and taken in right after.
        let (mut screen, asked) = file_panel("a", 70, 24);
        asked.allow(Level::Safe, vec![]);
        screen.draw();
        pass(5_000);
        screen.press_at_once(key);
        assert_eq!(asked.methods(), []);
        screen.assert_shows(&["Wait, then press"]);

        // Held down since before that: a first pause, and then many. These are
        // the usual and the slowest times that macOS can be set to.
        for (first, interval) in [(375, 90), (500, 450), (1_800, 1_800)] {
            let (mut screen, asked) = file_panel("a", 70, 24);
            screen.press(key);
            asked.allow(Level::Safe, vec![]);
            screen.draw();
            screen.idle(first);
            screen.stream(&[key; 30], interval);
            assert_eq!(asked.methods(), [], "every {interval} ms");

            // It works once pressed on purpose.
            screen.press(key);
            assert_eq!(asked.methods().len(), 1);
        }
    }
}

#[test]
fn a_choice_or_name_that_was_only_just_shown_can_not_be_confirmed() {
    let (mut screen, asked) = file_panel("a", 70, 24);
    asked.allow(Level::Careful, vec![]);
    screen.draw();
    pass(200);
    screen.draw();
    screen.press_at_once('t');
    assert_eq!(asked.methods(), []);
    screen.assert_shows(&["Wait, then press"]);

    screen.press('P');
    screen.press('a');
    screen.draw();
    pass(20);
    screen.draw();
    screen.press_at_once(ENTER);
    assert_eq!(asked.methods(), []);
    // Nobody has to wait long after typing.
    screen.draw();
    pass(1_100);
    screen.draw();
    screen.press_at_once(KeyCode::Backspace);
    screen.press_at_once('a');
    screen.draw();
    pass(60);
    screen.draw();
    screen.press_at_once(ENTER);
    assert_eq!(asked.methods(), [Method::Permanent]);
}

#[test]
fn a_typed_name_does_not_count_in_a_window_that_became_too_small() {
    let (mut screen, asked) = checked_panel("a", Level::Careful, vec![]);
    screen.press('P');
    screen.press('a');
    screen.draw();
    pass(1_000);
    screen.app.update();

    screen.terminal = Terminal::new(TestBackend::new(20, 5)).unwrap();
    screen.draw();
    screen.press_at_once(ENTER);

    assert_eq!(asked.methods(), []);
}

#[test]
fn keys_that_come_all_at_once_never_delete() {
    use KeyCode::{Char, Down};
    for keys in [
        &[Char('d'), Char('t')][..],
        &[Char('d'), Char('P')],
        &[Char('d'), Char('d'), Char('P'), Char('P'), Char('t')],
        &[Char('d'), Down, Down, ENTER, ENTER, ENTER],
        &[Char('d'), Char('P'), Char('a'), ENTER],
    ] {
        for (path, apart) in [
            ("projects/shop/node_modules", 0),
            ("projects/shop/node_modules", 40),
            ("projects/notebooks/.venv", 40),
        ] {
            let mut screen = Screen::new(App::new(sample::reclaimable(), sample::deleter()));
            screen.go_to(path);
            screen.stream(keys, apart);
            screen.assert_lacks(&["Result", "Name:"]);
        }
    }
}

#[test]
fn a_pasted_name_does_not_confirm() {
    let (mut screen, asked) = checked_panel("abc", Level::Careful, vec![]);
    screen.press('P');
    screen.draw();

    // By a terminal that says what is pasted.
    screen.app.paste();
    screen.assert_shows(&["Type it, don't paste it", "Name:  "]);

    // By one that doesn't.
    let keys = ['a', 'b', 'c', '\n'].map(|c| if c == '\n' { ENTER } else { KeyCode::Char(c) });
    screen.stream(&keys, 5);
    assert_eq!(asked.methods(), []);
    screen.assert_shows(&["Wait, then press", "Name: abc"]);
}

#[test]
fn a_held_key_does_not_close_the_result_unread() {
    let (mut screen, asked) = checked_panel("a", Level::Safe, vec![]);
    screen.press('j');
    screen.press(ENTER);
    let deletion = asked.deletion();
    deletion.started(0);
    deletion.ended(0, Outcome::Trashed);
    deletion.finish(Some(0));
    screen.draw();
    screen.idle(500);

    screen.stream(&[ENTER; 20], 90);
    screen.stream(&[ENTER; 5], 450);
    screen.assert_shows(&["Moved to the Trash"]);

    screen.press(ENTER);
    screen.assert_closed();
}

#[test]
fn a_waiting_or_held_arrow_key_stays_on_cancel() {
    // Waiting.
    let (mut screen, asked) = file_panel("a", 70, 24);
    asked.allow(Level::Safe, vec![]);
    screen.draw();
    screen.press_at_once(KeyCode::Down);
    screen.press_at_once(KeyCode::Down);
    screen.assert_shows(&["> Esc"]);

    // Held to scroll, and on past the end.
    for interval in [90, 450] {
        let (mut screen, _asked) = many_warnings(70, 20);
        screen.stream(&[KeyCode::Down; 150], interval);
        screen.assert_shows(&["> Esc", "Move to Trash"]);
    }
}

#[test]
fn a_choice_does_not_outlive_the_text_it_was_made_for() {
    let (mut screen, asked) = many_warnings(70, 200);
    screen.press('j');
    screen.press('j');
    screen.assert_shows(&["> P"]);

    screen.terminal = Terminal::new(TestBackend::new(40, 20)).unwrap();

    screen.assert_shows(&["> Esc"]);
    screen.press(ENTER);
    screen.assert_lacks(&["Name:"]);
    assert_eq!(asked.methods(), []);
}

/// A panel with more warnings than fit, still at its start.
fn many_warnings(width: u16, height: u16) -> (Screen, Asked) {
    let (mut screen, asked) = file_panel("a", width, height);
    let repos = (0..20).map(|n| stashes(&format!("/files/a/repo{n}")));
    asked.allow(Level::Careful, repos.collect());
    screen.draw();
    (screen, asked)
}

#[test]
fn nothing_can_be_chosen_until_every_warning_was_on_screen() {
    let (mut screen, asked) = many_warnings(70, 20);
    screen.assert_shows(&["repo0 ", "scroll to see the rest", "> Esc   Cancel"]);
    screen.assert_lacks(&["repo19", "Trash", "permanently"]);

    let mut steps = 0;
    while !screen.text().contains("Move to Trash") {
        screen.press('t');
        screen.press('P');
        assert_eq!(asked.methods(), []);
        screen.press(KeyCode::Down);
        steps += 1;
        assert!(steps < 200, "{}", screen.text());
    }
    screen.assert_shows(&["repo19", "> Esc   Cancel"]);

    // Down now goes to the choices, and up back to the warnings.
    screen.press(KeyCode::Down);
    screen.assert_shows(&["> t     Move to Trash"]);
    screen.press(KeyCode::Up);
    screen.press(KeyCode::Up);
    screen.assert_shows(&["> Esc   Cancel", "Move to Trash", "↓ scroll"]);
    screen.press('t');
    assert_eq!(asked.methods(), [Method::Trash]);
}

#[test]
fn a_window_that_got_narrower_has_to_be_read_again() {
    let (mut screen, asked) = many_warnings(70, 200);
    screen.assert_shows(&["Move to Trash"]);

    screen.terminal = Terminal::new(TestBackend::new(40, 20)).unwrap();

    screen.assert_lacks(&["Move to Trash"]);
    screen.press('t');
    assert_eq!(asked.methods(), []);
}

#[test]
fn a_window_too_small_to_show_everything_offers_nothing() {
    for (width, height) in [(25, 20), (70, 6), (10, 3), (1, 1)] {
        let (mut screen, asked) = file_panel("a", width, height);
        asked.allow(Level::Safe, vec![]);
        screen.assert_lacks(&["Move to Trash", "Delete perm"]);
        for key in ['t', 'P', 'j', 'j'] {
            screen.press(key);
        }
        screen.press(KeyCode::Enter);
        assert_eq!(asked.methods(), [], "{width}x{height}");
        screen.assert_lacks(&["Delete perm"]);
    }
    // The smallest that does.
    let (mut screen, asked) = file_panel("a", 26, 7);
    asked.allow(Level::Safe, vec![]);
    screen.assert_shows(&["/files/a", "5.0 GB", "Safe", "P     Delete permanently"]);
    screen.press('P');
    assert_eq!(asked.methods(), [Method::Permanent]);
}

#[test]
fn no_step_fails_in_any_window() {
    for width in 0..40 {
        for height in 0..14 {
            let (mut screen, asked) = file_panel("日本語", width, height);
            asked.allow(Level::Careful, vec![stashes("/files/日本語")]);
            for key in ['j', 'j', 'P', '日'] {
                screen.press(key);
                screen.draw();
            }
            screen.press(ESC);
            let mut results =
                Screen::sized(App::new(sample::reclaimable(), sample::deleter()), 70, 24);
            results.go_to("projects/old-blog/node_modules");
            results.press('d');
            results.press('P');
            results.terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            results.press('j');
            results.draw();
        }
    }
}

#[test]
fn results_can_be_read_and_closed_in_a_small_window() {
    let mut screen = sample_panel("projects/old-blog/node_modules");
    screen.press('P');
    screen.terminal = Terminal::new(TestBackend::new(30, 3)).unwrap();

    let mut all = screen.text();
    assert!(all.contains("↓ scroll to see the rest"), "{all}");
    for _ in 0..14 {
        screen.press('j');
        all += &screen.text();
    }
    for expected in [
        "Failed. Part of it",
        "gone: 400.0 MB",
        "Permission denied",
        "Freed ",
    ] {
        assert!(all.contains(expected), "no {expected:?} in\n{all}");
    }
    screen.press(ESC);
    screen.terminal = Terminal::new(TestBackend::new(70, 24)).unwrap();
    screen.assert_closed();
}

#[test]
fn a_long_path_is_shown_in_full() {
    let name = format!("start-{}-end", "x".repeat(200));
    let (mut screen, asked) = file_panel(&name, 40, 24);
    asked.allow(Level::Careful, vec![]);

    let shown = |text: String| -> String {
        let rows = text.lines().map(|row| row.trim_matches('"').trim());
        rows.collect()
    };
    let text = shown(screen.text());
    assert!(text.contains(&format!("/files/{name}")), "{text}");

    screen.press('P');
    let text = shown(screen.text());
    assert!(text.contains(&format!("type its name:{name}")), "{text}");
}

#[test]
fn a_name_can_not_pass_for_something_else() {
    // Without the indent, the end would look like a line of the panel.
    let name = format!("x{}Level     Safe", " ".repeat(52));
    let (mut screen, _asked) = checked_panel(&name, Level::Careful, vec![]);
    let text = screen.text();
    let levels: Vec<_> = text.lines().filter(|l| l.starts_with("\"Level")).collect();
    assert_eq!(levels.len(), 1, "{text}");
    assert!(levels[0].contains("Careful"), "{text}");
    assert!(text.contains("\"          Level     Safe"), "{text}");
}

#[test]
fn a_name_that_can_not_be_shown_is_never_typed() {
    for name in [
        "two\nlines",
        "photo\u{202e}gpj.app",
        "in\u{200b}visible",
        "bad\u{fffd}",
        "blank\u{3164}",
        // Typing them gives another form of the same letters.
        "re\u{301}sume\u{301}",
        "a\u{200d}b",
        "hard\u{a0}space",
    ] {
        let (mut screen, asked) = checked_panel(name, Level::Careful, vec![]);
        screen.assert_shows(&["It can only go to the Trash", "Move to Trash"]);
        screen.assert_lacks(&["Delete permanently"]);
        screen.press('P');
        screen.assert_lacks(&["Name:"]);
        screen.press('j');
        screen.press('j');
        screen.press(ENTER);
        assert_eq!(asked.methods(), [Method::Trash]);

        // Without a name to type, there is no problem.
        let (mut screen, asked) = checked_panel(name, Level::Safe, vec![]);
        screen.press('P');
        assert_eq!(asked.methods(), [Method::Permanent]);
    }
}

#[test]
fn a_name_that_takes_care_to_type_can_still_be_typed() {
    for name in ["ends with a space ", "日本語", "caf\u{e9}", "👩\u{200d}💻"] {
        let (mut screen, asked) = checked_panel(name, Level::Careful, vec![]);
        screen.press('P');
        let mentions_space = screen.text().contains("Mind the space");
        assert_eq!(mentions_space, name.ends_with(' '));
        screen.type_text(name);
        screen.press(ENTER);
        assert_eq!(asked.methods(), [Method::Permanent], "{name}");
    }
}

#[test]
fn text_from_elsewhere_is_made_printable() {
    let bad = "a\u{1b}[31m\u{202e}b";
    let (mut screen, asked) = checked_panel(
        "a",
        Level::Safe,
        vec![
            Warning::UnsavedWork {
                repo: format!("/repo{bad}").into(),
                work: UnsavedWork::Unpushed {
                    branch: Some(format!("branch{bad}")),
                    commits: 1,
                },
            },
            Warning::UnsavedWork {
                repo: format!("/repo{bad}").into(),
                work: UnsavedWork::Ignored {
                    names: vec![format!("ignored{bad}").into()],
                    more: 0,
                },
            },
            Warning::InUse {
                programs: vec![format!("program{bad}")],
            },
        ],
    );
    let clean = "a�[31m�b";
    for start in ["repo", "branch", "ignored", "program"] {
        screen.assert_shows(&[&format!("{start}{clean}")]);
    }

    screen.press('t');
    let deletion = asked.deletion();
    deletion.started(0);
    deletion.history_problem(format!("history{bad}"));
    deletion.ended(
        0,
        Outcome::Failed(Failure {
            reason: format!("reason{bad}"),
            gone: Gone::Nothing,
        }),
    );
    deletion.finish(None);
    for start in ["history", "reason"] {
        screen.assert_shows(&[&format!("{start}{clean}")]);
    }
}

#[test]
fn protected_items_say_why_they_can_not_be_deleted() {
    for (path, reason) in [
        (
            "Library",
            "This is a key folder of your Mac or your account",
        ),
        (
            "Library/Keychains",
            "Your Mac or your account depends on this",
        ),
    ] {
        let mut screen = sample_panel(path);
        screen.assert_shows(&[
            "Level     Protected",
            "can't be deleted",
            reason,
            "Esc   Close",
        ]);
        screen.assert_lacks(&["Move to Trash", "Delete permanently"]);
        for key in ['t', 'P', 'j'] {
            screen.press(key);
            screen.assert_shows(&["can't be deleted"]);
        }
        screen.press(ESC);
        screen.assert_closed();
    }
}

/// A running scan of a folder that holds the unfinished folder `target`.
fn scanning() -> (Scan, Reporter, EntryId) {
    let (scan, reporter) = Scan::channel(Path::new("/files"), 0);
    let target = vec![entry("target", EntryKind::Folder, 0)];
    let target = reporter.entries(EntryId::ROOT, target)[0];
    reporter.entries(target, vec![entry("old", EntryKind::File, 1_000)]);
    (scan, reporter, target)
}

#[test]
fn a_folder_can_be_deleted_once_its_own_scan_is_done() {
    let (scan, reporter, target) = scanning();
    let asked = Asked::default();
    let mut screen = Screen::new(App::new(scan, asked.clone()));
    screen.press('d');
    screen.assert_shows(&["Still being scanned", "at least 1.0 KB"]);
    for key in ['t', 'P'] {
        screen.press(key);
    }
    assert_eq!(asked.checks(), 0);

    // The scan as a whole goes on.
    reporter.entries(target, vec![entry("new", EntryKind::File, 4_000)]);
    let safe = Detection::safe(Category::new("Rust"), Evidence::new("Cargo.toml"));
    reporter.detected(target, safe);
    reporter.folder_done(target);
    screen.assert_shows(&["Checking for", "5.0 KB", "Safe"]);
    {
        let notes = asked.0.borrow();
        let item = &notes.checks[0].0;
        assert!(item.finished());
        assert_eq!((item.size(), item.level()), (5_000, Level::Safe));
    }
    asked.allow(Level::Safe, vec![]);
    screen.press('t');
    assert_eq!(asked.methods(), [Method::Trash]);
}

#[test]
fn a_folder_whose_scan_ended_early_says_that_it_can_not_be_deleted() {
    let (scan, reporter, _) = scanning();
    let mut screen = Screen::new(App::new(scan, Asked::default()));
    screen.press('d');

    drop(reporter);

    screen.assert_shows(&["wasn't fully scanned", "Scan it again"]);
}

#[test]
fn an_item_whose_level_changes_is_checked_again() {
    let (scan, reporter, target) = scanning();
    reporter.folder_done(target);
    let asked = Asked::default();
    let mut screen = Screen::new(App::new(scan, asked.clone()));
    screen.press('d');
    asked.allow(Level::Careful, vec![]);
    screen.press('P');
    screen.assert_shows(&["Name:"]);

    reporter.protected(target, kspace_core::Protection::Itself);

    screen.assert_shows(&["Checking for", "Protected"]);
    assert_eq!(asked.checks(), 2);
}

#[test]
fn a_change_that_arrives_together_with_the_check_is_not_lost() {
    let (scan, reporter, target) = scanning();
    reporter.folder_done(target);
    let asked = Asked::default();
    let mut screen = Screen::new(App::new(scan, asked.clone()));
    screen.press('d');

    asked.allow(Level::Careful, vec![]);
    reporter.protected(target, kspace_core::Protection::Itself);

    screen.assert_shows(&["Checking for", "Protected"]);
    screen.assert_lacks(&["Move to Trash"]);
    assert_eq!(asked.checks(), 2);
}

#[test]
fn refusals_and_failures_say_why_and_what_is_already_gone() {
    // After the choice.
    let mut screen = sample_panel("projects/shop/.next");
    screen.press('t');
    screen.assert_shows(&[
        "Not deleted. Nothing was touched.",
        "It has changed since the scan.",
        "In Trash  0 B",
    ]);
    let mut screen = sample_panel("Movies/holiday.mov");
    screen.press('t');
    screen.assert_shows(&["Not deleted", "The Trash isn't available for it."]);

    let mut screen = sample_panel("projects/old-blog/node_modules");
    screen.press('P');
    screen.assert_shows(&[
        "Failed. Part of it is already gone: 400.0 MB.",
        "Permission denied.",
        "Freed     360.0 MB",
    ]);

    let (mut screen, asked) = checked_panel("a", Level::Safe, vec![]);
    screen.press('P');
    // The deleter crashes.
    let deletion = asked.deletion();
    deletion.started(0);
    drop(deletion);
    screen.assert_shows(&[
        "Some or all of it may be gone",
        "unexpectedly",
        "Freed     unknown",
    ]);

    // Before it.
    let (mut screen, asked) = file_panel("a", 70, 24);
    let refusal = Refusal::HoldsDisk {
        path: "/files/a/usb".into(),
    };
    asked.0.borrow().checks[0].1.checked(0, Err(refusal));
    screen.assert_shows(&[
        "can't be deleted",
        "Another disk is attached at \"/files/a/usb\".",
    ]);
    screen.assert_lacks(&["Move to Trash"]);
}

/// A panel that is deleting `a`, of 5 GB.
fn deleting() -> (Screen, DeletionReporter) {
    let (mut screen, asked) = checked_panel("a", Level::Safe, vec![]);
    screen.press('P');
    let deletion = asked.deletion();
    deletion.started(0);
    (screen, deletion)
}

#[test]
fn progress_is_shown_and_the_panel_stays_until_the_end() {
    let (mut screen, deletion) = deleting();
    screen.assert_shows(&[
        "Deleting: 0 B of 5.0 GB done",
        "/files/a",
        "can't be cancelled",
    ]);

    deletion.removed(2_000_000_000);

    screen.assert_shows(&["Deleting: 2.0 GB of 5.0 GB done"]);
    for key in [
        ESC,
        ENTER,
        KeyCode::Char('d'),
        KeyCode::Char('t'),
        KeyCode::Tab,
    ] {
        screen.press(key);
        screen.assert_shows(&["Deleting: 2.0 GB of 5.0 GB done"]);
    }
    assert!(!deletion.is_stopped());

    deletion.ended(0, Outcome::Deleted);
    screen.assert_shows(&["Finishing"]);
    deletion.finish(Some(4_000_000_000));
    screen.assert_shows(&["Deleted permanently", "Freed     4.0 GB"]);
}

#[test]
fn q_while_deleting_quits_only_once_it_is_done() {
    let (mut screen, deletion) = deleting();

    screen.press('q');

    screen.assert_shows(&["kspace quits when this is done", "left half deleted"]);
    assert!(!screen.app.should_quit());
    assert!(deletion.is_stopped());
    deletion.ended(0, Outcome::Deleted);
    deletion.finish(Some(1));
    screen.draw();
    assert!(screen.app.should_quit());
}

#[test]
fn quitting_waits_for_the_user_to_see_that_something_went_wrong() {
    let failure = Outcome::Failed(Failure {
        reason: "Permission denied".into(),
        gone: Gone::Unknown,
    });
    for (outcome, history_problem) in [(failure, false), (Outcome::Deleted, true)] {
        let (mut screen, deletion) = deleting();
        screen.press('q');
        if history_problem {
            deletion.history_problem("the disk is full");
        }
        deletion.ended(0, outcome);
        deletion.finish(None);

        screen.assert_shows(&["Result"]);
        // The q that is still held down.
        screen.press_at_once('q');
        assert!(!screen.app.should_quit());
        screen.press('q');
        assert!(screen.app.should_quit());
    }
}

#[test]
fn q_quits_from_the_panel_while_nothing_is_being_deleted() {
    let (mut screen, asked) = checked_panel("a", Level::Safe, vec![]);
    screen.press('q');
    assert!(screen.app.should_quit());
    assert_eq!(asked.methods(), []);
}

#[test]
fn d_works_on_items_in_reclaimable_and_in_a_cache_check() {
    let apps = [
        (App::new(sample::reclaimable(), sample::deleter()), true),
        (
            App::cache_check(sample::reclaimable(), sample::deleter()),
            false,
        ),
    ];
    for (app, switch) in apps {
        let mut screen = Screen::new(app);
        if switch {
            screen.press(KeyCode::Tab);
        }
        // A category isn't one item on the disk.
        let categories = screen.text();
        screen.press('d');
        assert_eq!(screen.text(), categories);

        screen.press('l');
        screen.press('d');
        screen.assert_shows(&["/sample/sam/projects/engine/target", "using this", "cargo"]);
        screen.press('t');
        screen.assert_shows(&["In Trash  5.0 GB"]);
        // It closes to where it was opened.
        screen.press(ESC);
        screen.assert_shows(&["Rust build output, biggest first"]);
    }
}

#[test]
fn d_does_nothing_where_there_is_no_item() {
    let (scan, reporter) = Scan::channel(Path::new("/files"), 0);
    reporter.folder_done(EntryId::ROOT);
    reporter.finish(None);
    let asked = Asked::default();
    let mut screen = Screen::new(App::new(scan, asked.clone()));
    screen.assert_shows(&["This folder is empty"]);
    screen.press('d');
    screen.assert_shows(&["This folder is empty"]);
    // Nor for an empty Reclaimable.
    screen.press(KeyCode::Tab);
    screen.press('d');
    screen.assert_shows(&["Nothing reclaimable found"]);
    assert_eq!(asked.checks(), 0);

    let mut screen = Screen::new(App::new(sample::reclaimable(), sample::deleter()));
    screen.press('s');
    let summary = screen.text();
    screen.press('d');
    assert_eq!(screen.text(), summary);
}

#[test]
fn deleting_a_link_says_that_what_it_leads_to_stays() {
    let mut screen = Screen::new(App::new(sample::folder(), sample::deleter()));
    screen.go_to("current");
    screen.press('d');
    screen.assert_shows(&["What it leads to stays"]);
}
