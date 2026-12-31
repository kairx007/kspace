//! Pressing keys in the app and reading its screen, with a pretend timer.
//! Nothing here ever touches the disk.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use kspace_core::{
    Allowed, CheckReporter, Checking, Deleter, Deletion, DeletionReporter, EntryKind, Level,
    Method, NewEntry, Request, ScannedItem, Warning, sample,
};
use kspace_tui::App;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent};

pub const ENTER: KeyCode = KeyCode::Enter;
pub const ESC: KeyCode = KeyCode::Esc;

static START: LazyLock<Instant> = LazyLock::new(Instant::now);

thread_local! {
    /// How much time has passed for the app. Every test has its own thread.
    static PASSED: Cell<Duration> = const { Cell::new(Duration::ZERO) };
}

pub fn timer() -> Instant {
    *START + PASSED.get()
}

pub fn pass(milliseconds: u64) {
    PASSED.set(PASSED.get() + Duration::from_millis(milliseconds));
}

pub struct Screen {
    pub app: App,
    pub terminal: Terminal<TestBackend>,
}

impl Screen {
    pub fn new(app: App) -> Self {
        Self::sized(app, 70, 24)
    }

    pub fn sized(app: App, width: u16, height: u16) -> Self {
        let mut screen = Self {
            app: app.with_timer(timer).with_clock(sample::now),
            terminal: Terminal::new(TestBackend::new(width, height)).unwrap(),
        };
        screen.draw();
        screen
    }

    /// Presses a key like someone who reads the screen first.
    pub fn press(&mut self, key: impl Into<Key>) {
        self.draw();
        pass(3_000);
        self.app.update();
        self.press_at_once(key);
    }

    /// Presses a key that was waiting while the screen was drawn.
    pub fn press_at_once(&mut self, key: impl Into<Key>) {
        self.app.press(KeyEvent::from(key.into().0));
    }

    /// Keys that come this many milliseconds apart. Without any, the real app
    /// looks for new results and draws every 50.
    pub fn stream(&mut self, keys: &[KeyCode], apart: u64) {
        for &key in keys {
            self.press_at_once(key);
            self.draw();
            self.idle(apart);
        }
    }

    pub fn idle(&mut self, milliseconds: u64) {
        for _ in 0..milliseconds / 50 {
            pass(50);
            self.draw();
        }
        pass(milliseconds % 50);
    }

    pub fn type_text(&mut self, text: &str) {
        for letter in text.chars() {
            self.press(letter);
        }
    }

    /// Goes to an entry of the folder browser.
    #[track_caller]
    pub fn go_to(&mut self, path: &str) {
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
    pub fn draw(&mut self) {
        while self.app.update() {}
        self.terminal.draw(|frame| self.app.draw(frame)).unwrap();
    }

    pub fn text(&mut self) -> String {
        self.draw();
        self.terminal.backend().to_string()
    }

    #[track_caller]
    pub fn assert_shows(&mut self, expected: &[&str]) {
        let text = self.text();
        for expected in expected {
            assert!(text.contains(expected), "no {expected:?} in\n{text}");
        }
    }

    #[track_caller]
    pub fn assert_lacks(&mut self, unexpected: &[&str]) {
        let text = self.text();
        for unexpected in unexpected {
            assert!(!text.contains(unexpected), "{unexpected:?} in\n{text}");
        }
    }

    /// Whether the panel has closed.
    #[track_caller]
    pub fn assert_closed(&mut self) {
        self.assert_shows(&["d delete"]);
    }

    #[track_caller]
    pub fn assert_whole(&mut self, expected: &[&str]) {
        let text = self.text();
        let rows: Vec<_> = text
            .lines()
            .map(|row| row.trim_matches('"').trim_end())
            .collect();
        assert_eq!(rows, expected, "in\n{text}");
    }
}

pub struct Key(pub KeyCode);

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

/// Notes what it is asked, and leaves the answers to the test.
#[derive(Clone, Default)]
pub struct Asked(pub Rc<RefCell<Notes>>);

#[derive(Default)]
pub struct Notes {
    pub checks: Vec<(Vec<ScannedItem>, CheckReporter)>,
    pub deletions: Vec<(Vec<Request>, DeletionReporter)>,
}

impl Deleter for Asked {
    fn check(&self, items: Vec<ScannedItem>) -> Checking {
        let (checking, reporter) = Checking::channel(items.len());
        self.0.borrow_mut().checks.push((items, reporter));
        checking
    }

    fn delete(&self, requests: Vec<Request>) -> Deletion {
        let (deletion, reporter) = Deletion::channel(&requests);
        self.0.borrow_mut().deletions.push((requests, reporter));
        deletion
    }
}

impl Asked {
    /// Ends the last check, of a single item.
    pub fn allow(&self, level: Level, warnings: Vec<Warning>) {
        let allowed = Allowed { level, warnings };
        self.0
            .borrow()
            .checks
            .last()
            .unwrap()
            .1
            .checked(0, Ok(allowed));
    }

    pub fn checks(&self) -> usize {
        self.0.borrow().checks.len()
    }

    /// How every item of every deletion was asked for.
    pub fn methods(&self) -> Vec<Method> {
        let notes = self.0.borrow();
        let requests = notes.deletions.iter().flat_map(|(requests, _)| requests);
        requests.map(Request::method).collect()
    }

    /// Takes the last deletion, to report about it.
    pub fn deletion(&self) -> DeletionReporter {
        self.0.borrow_mut().deletions.pop().unwrap().1
    }
}

pub fn entry(name: &str, kind: EntryKind, size: u64) -> NewEntry {
    NewEntry {
        name: name.into(),
        kind,
        size,
        cloud_only: false,
        identity: None,
    }
}
