//! The terminal interface. It shows whatever [`Scan`] it is given, so sample
//! data and real scans need no different code.

mod browser;
mod footer;
mod list;
mod pace;
mod page;
mod status;
mod summary;
mod text;

use std::sync::{Arc, Mutex};
use std::time::Duration;
use std::{io, panic, thread};

use kspace_core::Scan;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind};
use ratatui::crossterm::terminal::is_raw_mode_enabled;
use ratatui::{DefaultTerminal, Frame};

use crate::browser::Browser;
use crate::summary::Summary;
pub use crate::text::printable;

/// How long to wait for a key before looking for new results.
const TICK: Duration = Duration::from_millis(50);

pub struct App {
    scan: Scan,
    browser: Browser,
    /// Shown instead of the browser while it is open.
    summary: Option<Summary>,
    /// Whether any key was pressed. Until then nobody is browsing, so the
    /// summary can open by itself.
    key_pressed: bool,
    should_quit: bool,
}

impl App {
    pub fn new(scan: Scan) -> Self {
        Self {
            browser: Browser::new(scan.tree()),
            scan,
            summary: None,
            key_pressed: false,
            should_quit: false,
        }
    }

    /// Takes in new results and tells whether there were any.
    pub fn update(&mut self) -> bool {
        let changed = self.scan.update();
        self.browser.refresh(&self.scan, changed);
        if let Some(summary) = &mut self.summary {
            summary.refresh(&self.scan, changed);
        } else if changed && !self.key_pressed && self.scan.summary().is_some() {
            // Nothing changes after a scan has finished, so this happens once.
            self.summary = Some(Summary::new(&self.scan));
        }
        changed
    }

    pub fn press(&mut self, key: KeyEvent) {
        use KeyCode::{Char, Down, Enter, Esc, Left, Right, Up};
        self.key_pressed = true;
        if key.code == Char('q') {
            self.should_quit = true;
        } else if let Some(summary) = &mut self.summary {
            match key.code {
                Down | Char('j') => summary.scroll_down(),
                Up | Char('k') => summary.scroll_up(),
                Char('s') | Esc | Left | Char('h') => self.summary = None,
                _ => {}
            }
        } else {
            let tree = self.scan.tree();
            match key.code {
                Down | Char('j') => self.browser.move_down(),
                Up | Char('k') => self.browser.move_up(),
                Right | Enter | Char('l') => self.browser.open(tree),
                Left | Char('h') => self.browser.go_up(tree),
                Char('s') => self.summary = Some(Summary::new(&self.scan)),
                _ => {}
            }
        }
    }

    pub fn should_quit(&self) -> bool {
        self.should_quit
    }

    pub fn draw(&mut self, frame: &mut Frame) {
        match &mut self.summary {
            Some(summary) => summary.draw(&self.scan, frame),
            None => self.browser.draw(&self.scan, frame),
        }
    }
}

/// Takes over the terminal and shows the app until the user quits. The
/// terminal is left as it was, even after a panic.
pub fn run(app: App) -> io::Result<()> {
    let crashes = Arc::default();
    let result = match ratatui::try_init() {
        Ok(mut terminal) => {
            hold_background_crashes(&crashes);
            let result = show(&mut terminal, app);
            ratatui::restore();
            result
        }
        Err(error) => {
            // It may have been taken over in part. If not, restoring it would
            // move the cursor over earlier text.
            if is_raw_mode_enabled().unwrap_or(false) {
                ratatui::restore();
            }
            Err(error)
        }
    };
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
