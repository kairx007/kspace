//! The terminal interface. It shows whatever [`Scan`] it is given, so sample
//! data and real scans need no different code.

mod browser;
mod footer;
mod list;
mod pace;
mod page;
mod panel;
mod reclaimable;
mod selection;
mod status;
mod summary;
mod text;

use std::io::{self, Write};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};
use std::{panic, thread};

use kspace_core::{Deleter, EntryId, Scan};
use ratatui::crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEvent, KeyEventKind,
};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::is_raw_mode_enabled;
use ratatui::{DefaultTerminal, Frame};

use crate::browser::Browser;
use crate::panel::{Next, Panel};
use crate::reclaimable::ReclaimableView;
use crate::selection::Selection;
use crate::status::Subject;
use crate::summary::Summary;
pub use crate::text::printable;

/// How long to wait for a key before looking for new results.
const TICK: Duration = Duration::from_millis(50);

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Browser,
    Reclaimable,
}

pub struct App {
    scan: Scan,
    deleter: Box<dyn Deleter>,
    subject: Subject,
    /// Tells the time that ages are relative to.
    clock: fn() -> SystemTime,
    /// Tells how much time is between keys.
    timer: fn() -> Instant,
    view: View,
    browser: Browser,
    reclaimable: ReclaimableView,
    /// The same in all views.
    selection: Selection,
    /// Shown instead of the view while it is open.
    summary: Option<Summary>,
    /// Shown instead of anything else while it is open.
    panel: Option<Panel>,
    /// Whether any key was pressed. Until then nobody is browsing, so the
    /// summary can open by itself.
    key_pressed: bool,
    should_quit: bool,
}

impl App {
    /// Shows a scan of a folder, starting with what is in it.
    ///
    /// Everything the user deletes goes through `deleter`. There is no default,
    /// so that only the `kspace` command itself ever has the real one.
    pub fn new(scan: Scan, deleter: impl Deleter + 'static) -> Self {
        Self::start(scan, Box::new(deleter), Subject::Scan, View::Browser)
    }

    /// Shows a Cache Check, starting with the caches it finds. For
    /// `deleter`, see [`new`](Self::new).
    pub fn cache_check(scan: Scan, deleter: impl Deleter + 'static) -> Self {
        Self::start(
            scan,
            Box::new(deleter),
            Subject::CacheCheck,
            View::Reclaimable,
        )
    }

    fn start(scan: Scan, deleter: Box<dyn Deleter>, subject: Subject, view: View) -> Self {
        Self {
            browser: Browser::new(scan.tree(), subject),
            reclaimable: ReclaimableView::new(&scan, subject),
            selection: Selection::default(),
            view,
            subject,
            clock: SystemTime::now,
            timer: Instant::now,
            scan,
            deleter,
            summary: None,
            panel: None,
            key_pressed: false,
            should_quit: false,
        }
    }

    /// Makes ages relative to another time than that of the system clock.
    pub fn with_clock(self, clock: fn() -> SystemTime) -> Self {
        Self { clock, ..self }
    }

    /// Uses another timer to tell keys pressed on purpose from those that were
    /// held down, pasted, or pressed before there was anything to answer.
    pub fn with_timer(self, timer: fn() -> Instant) -> Self {
        Self { timer, ..self }
    }

    /// Takes in new results and tells whether there were any.
    pub fn update(&mut self) -> bool {
        let changed = self.scan.update();
        if changed {
            self.selection.refresh(&self.scan);
        }
        self.browser.refresh(&self.scan, changed);
        // Otherwise it catches up when it is shown.
        if self.view == View::Reclaimable {
            self.reclaimable.refresh(&self.scan, changed);
        }
        if let Some(summary) = &mut self.summary {
            summary.refresh(&self.scan, changed);
        } else if changed && !self.key_pressed && self.scan.summary().is_some() {
            // Nothing changes after a scan has finished, so this happens once.
            self.summary = Some(Summary::new(&self.scan, self.subject));
        }
        let Some(panel) = &mut self.panel else {
            return changed;
        };
        let panel_changed = panel.update(&self.scan, &*self.deleter);
        if panel_changed && let Some(results) = panel.results() {
            self.selection.settle(&self.scan, results);
        }
        self.should_quit |= panel.can_quit();
        changed || panel_changed
    }

    pub fn press(&mut self, key: KeyEvent) {
        use KeyCode::{Char, Down, Enter, Esc, Left, Right, Tab, Up};
        self.key_pressed = true;
        self.selection.key_pressed();
        if let Some(panel) = &mut self.panel {
            match panel.press(key, &*self.deleter, (self.timer)()) {
                Next::Stay => {}
                Next::Close => {
                    self.selection
                        .acknowledge(&self.scan, panel.left_out_shown());
                    self.panel = None;
                }
                Next::Quit => self.should_quit = true,
            }
        } else if key.code == Char('q') {
            self.should_quit = true;
        } else if key.code == Tab {
            self.switch_view();
        } else if let Some(summary) = &mut self.summary {
            match key.code {
                Down | Char('j') => summary.scroll_down(),
                Up | Char('k') => summary.scroll_up(),
                Char('s') | Esc | Left | Char('h') => self.summary = None,
                _ => {}
            }
        } else if key.code == Char('s') {
            self.summary = Some(Summary::new(&self.scan, self.subject));
        } else if key.code == Char('d') {
            if panel::is_plain(key) {
                self.open_panel(key.code);
            }
        } else if key.code == Char(' ') {
            if panel::is_plain(key) {
                self.select();
            }
        } else {
            let scan = &self.scan;
            match (key.code, self.view) {
                (Down | Char('j'), View::Browser) => self.browser.move_down(),
                (Down | Char('j'), View::Reclaimable) => self.reclaimable.move_down(),
                (Up | Char('k'), View::Browser) => self.browser.move_up(),
                (Up | Char('k'), View::Reclaimable) => self.reclaimable.move_up(),
                (Right | Enter | Char('l'), View::Browser) => self.browser.open(scan.tree()),
                (Right | Enter | Char('l'), View::Reclaimable) => self.reclaimable.open(scan),
                (Left | Char('h'), View::Browser) => self.browser.go_up(scan.tree()),
                (Left | Char('h'), View::Reclaimable) => self.reclaimable.go_back(),
                (Char('o'), View::Reclaimable) => self.reclaimable.change_order(scan),
                _ => {}
            }
        }
    }

    /// Takes in pasted text, which never acts like pressed keys.
    pub fn paste(&mut self) {
        if let Some(panel) = &mut self.panel {
            panel.paste();
        }
    }

    /// Asks how to delete the selection, or else what is at the cursor, if that
    /// is anything on the disk.
    fn open_panel(&mut self, key: KeyCode) {
        let now = (self.timer)();
        if !self.selection.is_empty() {
            self.panel = Some(Panel::open_selection(
                &self.scan,
                self.selection.items(),
                self.selection.dropped(),
                &*self.deleter,
                key,
                now,
            ));
            return;
        }
        self.panel = self
            .at_cursor()
            .map(|id| Panel::open(&self.scan, id, &*self.deleter, key, now));
    }

    /// Selects the item at the cursor or clears it, and otherwise says why not.
    fn select(&mut self) {
        match self.at_cursor() {
            Some(id) => self.selection.toggle(&self.scan, id),
            None if self.view == View::Reclaimable
                && self.reclaimable.lists_categories()
                && self.scan.reclaimable().next().is_some() =>
            {
                self.selection
                    .explain("Open a category to select items in it");
            }
            None => self.selection.explain("Nothing here to select"),
        }
    }

    /// The entry at the cursor, if that is anything on the disk.
    fn at_cursor(&self) -> Option<EntryId> {
        match self.view {
            View::Browser => self.browser.entry(),
            View::Reclaimable => self.reclaimable.item(),
        }
    }

    /// Shows the other view as it was left. An open summary closes, so that
    /// Tab always leads to a view.
    fn switch_view(&mut self) {
        self.summary = None;
        self.view = match self.view {
            View::Browser => {
                self.reclaimable.reload(&self.scan);
                View::Reclaimable
            }
            View::Reclaimable => View::Browser,
        };
    }

    pub fn should_quit(&self) -> bool {
        self.should_quit
    }

    pub fn draw(&mut self, frame: &mut Frame) {
        if let Some(panel) = &mut self.panel {
            panel.draw(&self.scan, frame, (self.timer)());
            return;
        }
        if let Some(summary) = &mut self.summary {
            summary.draw(&self.scan, frame);
            return;
        }
        match self.view {
            View::Browser => self.browser.draw(&self.scan, &self.selection, frame),
            View::Reclaimable => {
                self.reclaimable
                    .draw(&self.scan, &self.selection, (self.clock)(), frame)
            }
        }
    }
}

/// Waits for a running deletion when kspace ends by an error or a crash, as that
/// could leave a folder half deleted. It can't when kspace is killed.
struct FinishDeleting(App);

impl Drop for FinishDeleting {
    fn drop(&mut self) {
        if let Some(panel) = &mut self.0.panel
            && panel.is_deleting()
        {
            // There may be nobody left to read it.
            let _ = writeln!(io::stderr(), "kspace: finishing what is being deleted…");
            panel.finish_deleting();
        }
    }
}

/// Takes over the terminal and shows the app until the user quits. The
/// terminal is left as it was, even after a panic.
pub fn run(app: App) -> io::Result<()> {
    let mut app = FinishDeleting(app);
    let crashes = Arc::default();
    let result = match ratatui::try_init() {
        Ok(mut terminal) => {
            hold_background_crashes(&crashes);
            // Pasted text then comes as such, and not as keys. Terminals that
            // don't know this ignore it.
            let result = execute!(io::stdout(), EnableBracketedPaste)
                .and_then(|()| show(&mut terminal, &mut app.0));
            let _ = execute!(io::stdout(), DisableBracketedPaste);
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
            let _ = execute!(io::stdout(), DisableBracketedPaste);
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

fn show(terminal: &mut DefaultTerminal, app: &mut App) -> io::Result<()> {
    while !app.should_quit() {
        let changed = app.update();
        terminal.draw(|frame| app.draw(frame))?;
        // More results may already be waiting after an update that found some.
        let wait = if changed { Duration::ZERO } else { TICK };
        if event::poll(wait)? {
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press => app.press(key),
                Event::Paste(_) => app.paste(),
                _ => {}
            }
        }
    }
    Ok(())
}
