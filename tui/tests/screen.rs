//! The `tui` seam: press keys and check the text on an in-memory screen, with
//! sample data behind the `core` interface.

use kspace_core::{EntryId, EntryKind, NewEntry, Scan, sample};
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
        Self {
            app: App::new(scan),
            terminal: Terminal::new(TestBackend::new(60, 16)).unwrap(),
        }
    }

    fn press(&mut self, key: char) {
        self.app.press(KeyEvent::from(KeyCode::Char(key)));
    }

    /// Takes in new results, redraws and returns the text on screen.
    fn text(&mut self) -> String {
        self.app.update();
        self.terminal.draw(|frame| self.app.draw(frame)).unwrap();
        self.terminal.backend().to_string()
    }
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

    let new = NewEntry {
        name: "just-found".into(),
        kind: EntryKind::File,
        size: 1,
        cloud_only: false,
    };
    reporter.entries(EntryId::ROOT, vec![new]);

    assert!(screen.text().contains("just-found"));
}

#[test]
fn q_quits() {
    let mut screen = Screen::new(sample::folder());

    screen.press('x');
    assert!(!screen.app.should_quit());

    screen.press('q');
    assert!(screen.app.should_quit());
}
