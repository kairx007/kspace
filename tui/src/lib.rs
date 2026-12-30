//! The terminal interface. It shows whatever [`Scan`] it is given, so sample
//! data and real scans need no different code.

use std::io;
use std::time::Duration;

use kspace_core::Scan;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind};
use ratatui::text::Line;
use ratatui::widgets::{Block, List};
use ratatui::{DefaultTerminal, Frame};

/// How long to wait for a key before looking for new results.
const TICK: Duration = Duration::from_millis(50);

pub struct App {
    scan: Scan,
    should_quit: bool,
}

impl App {
    pub fn new(scan: Scan) -> Self {
        Self {
            scan,
            should_quit: false,
        }
    }

    /// Takes in new results and tells whether there were any.
    pub fn update(&mut self) -> bool {
        self.scan.update()
    }

    pub fn press(&mut self, key: KeyEvent) {
        if key.code == KeyCode::Char('q') {
            self.should_quit = true;
        }
    }

    pub fn should_quit(&self) -> bool {
        self.should_quit
    }

    pub fn draw(&self, frame: &mut Frame) {
        let tree = self.scan.tree();
        let root = tree.root();
        let names = tree
            .children(root.id)
            .map(|entry| Line::from(entry.name.to_string_lossy()));
        let block = Block::bordered().title(root.name.to_string_lossy());
        frame.render_widget(List::new(names).block(block), frame.area());
    }
}

/// Shows the app until the user quits.
pub fn run(terminal: &mut DefaultTerminal, mut app: App) -> io::Result<()> {
    while !app.should_quit() {
        let changed = app.update();
        terminal.draw(|frame| app.draw(frame))?;
        // More results may already be waiting after an update that found some.
        let wait = if changed { Duration::ZERO } else { TICK };
        if event::poll(wait)?
            && let Event::Key(key) = event::read()?
            && key.kind == KeyEventKind::Press
        {
            app.press(key);
        }
    }
    Ok(())
}
