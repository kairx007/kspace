//! The terminal interface. It shows whatever [`Scan`] it is given, so sample
//! data and real scans need no different code.

mod browser;
mod text;

use std::sync::{Arc, Mutex};
use std::time::Duration;
use std::{io, panic, thread};

use kspace_core::Scan;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind};
use ratatui::{DefaultTerminal, Frame};

use crate::browser::Browser;

/// How long to wait for a key before looking for new results.
const TICK: Duration = Duration::from_millis(50);

pub struct App {
    scan: Scan,
    browser: Browser,
    should_quit: bool,
}

impl App {
    pub fn new(scan: Scan) -> Self {
        Self {
            browser: Browser::new(scan.tree()),
            scan,
            should_quit: false,
        }
    }

    /// Takes in new results and tells whether there were any.
    pub fn update(&mut self) -> bool {
        let changed = self.scan.update();
        if changed {
            self.browser.refresh(self.scan.tree());
        }
        changed
    }

    pub fn press(&mut self, key: KeyEvent) {
        let tree = self.scan.tree();
        match key.code {
            KeyCode::Char('q') => self.should_quit = true,
            KeyCode::Down | KeyCode::Char('j') => self.browser.select_next(),
            KeyCode::Up | KeyCode::Char('k') => self.browser.select_previous(),
            KeyCode::Right | KeyCode::Enter | KeyCode::Char('l') => self.browser.open(tree),
            KeyCode::Left | KeyCode::Char('h') => self.browser.go_up(tree),
            _ => {}
        }
    }

    pub fn should_quit(&self) -> bool {
        self.should_quit
    }

    pub fn draw(&mut self, frame: &mut Frame) {
        self.browser.draw(self.scan.tree(), frame);
    }
}

/// Takes over the terminal and shows the app until the user quits. The
/// terminal is left as it was, even after a panic.
pub fn run(app: App) -> io::Result<()> {
    let crashes = Arc::default();
    let result = ratatui::run(|terminal| {
        hold_background_crashes(&crashes);
        show(terminal, app)
    });
    print_held(&crashes);
    result
}

/// Ratatui gives the terminal back when any thread panics. That is right for
/// this thread, but if a scanning thread panics, the interface is still
/// running and needs the terminal. Those messages are kept for later instead.
fn hold_background_crashes(crashes: &Arc<Mutex<Vec<String>>>) {
    let crashes = Arc::clone(crashes);
    let interface = thread::current().id();
    let restore_and_print = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        if thread::current().id() == interface {
            restore_and_print(info);
            print_held(&crashes);
        } else if let Ok(mut crashes) = crashes.lock() {
            crashes.push(info.to_string());
        }
    }));
}

fn print_held(crashes: &Mutex<Vec<String>>) {
    for crash in crashes.lock().iter().flat_map(|crashes| crashes.iter()) {
        eprintln!("{crash}");
    }
}

fn show(terminal: &mut DefaultTerminal, mut app: App) -> io::Result<()> {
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
