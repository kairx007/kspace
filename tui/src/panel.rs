//! The panel that `d` opens: what is about to be deleted, how, and what came
//! of it.
//!
//! `core` makes every check itself. The panel's part is that nothing happens
//! that the user hasn't read about and chosen on purpose.

mod body;
mod guard;

use std::mem;
use std::time::Instant;

use kspace_core::{
    Allowed, Checked, Checking, Deleter, Deletion, EntryId, Level, Method, Outcome, Request, Scan,
    ScanState, ScannedItem,
};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::Stylize;
use ratatui::text::Line;

use crate::text::{self, keep_end, keep_start, printable};
use body::Body;
use guard::Guard;

/// Smaller windows can't show the choices and what they are about, so they
/// offer none.
const MIN_WIDTH: u16 = 26;
const MIN_HEIGHT: u16 = 7;
/// A line for a hint, and up to three choices.
const BOTTOM_HEIGHT: u16 = 4;
/// Lower windows leave out the title.
const TITLE_MIN_HEIGHT: u16 = 9;

/// What a key leads to outside the panel.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Next {
    Stay,
    Close,
    Quit,
}

pub(crate) struct Panel {
    item: ScannedItem,
    step: Step,
    guard: Guard,
    scroll: Scroll,
    /// Why the last key did nothing.
    hint: Option<&'static str>,
    /// Whether to quit once the deletion has ended.
    quitting: bool,
}

enum Step {
    /// Not everything in the item has been scanned.
    Scanning,
    Checking(Checking),
    /// Can't be deleted, for this reason.
    Refused(String),
    Choosing(Allowed, Choice),
    Naming(Allowed, String),
    Deleting(Deletion),
    /// Showing the results.
    Done(Deletion),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Choice {
    Cancel,
    Delete(Method),
}

/// Which lines are on screen, and which have been.
#[derive(Default)]
struct Scroll {
    top: usize,
    last_top: usize,
    /// How many lines from the first have been on screen, at this width.
    seen: usize,
    width: u16,
    /// Whether all lines have been on screen, in a window that is big enough.
    all_shown: bool,
}

/// Whether a key is meant as itself, and not as Ctrl+T or the like.
pub(crate) fn is_plain(key: KeyEvent) -> bool {
    (key.modifiers - KeyModifiers::SHIFT).is_empty()
}

impl Panel {
    /// `id` is an entry of `scan`, and `key` the one that opened this.
    pub(crate) fn open(
        scan: &Scan,
        id: EntryId,
        deleter: &dyn Deleter,
        key: KeyCode,
        now: Instant,
    ) -> Self {
        let item = scan.item(id);
        Self {
            step: first_step(&item, deleter),
            item,
            guard: Guard::new(key, now),
            scroll: Scroll::default(),
            hint: None,
            quitting: false,
        }
    }

    /// Takes in new results and tells whether there were any. Call this after
    /// every update of the scan.
    pub(crate) fn update(&mut self, scan: &Scan, deleter: &dyn Deleter) -> bool {
        self.guard.update();
        if matches!(self.step, Step::Done(_)) {
            return false;
        }
        if let Step::Deleting(deletion) = &mut self.step {
            let changed = deletion.update();
            if deletion.is_finished()
                && let Step::Deleting(deletion) = mem::replace(&mut self.step, Step::Scanning)
            {
                self.step = Step::Done(deletion);
                self.ask_anew();
            }
            return changed;
        }
        // The scan may only now have finished the item, or found out more. That
        // comes before the results of a check that didn't know it yet.
        let id = self.item.id();
        if scan.tree().entry(id).finished != self.item.finished()
            || scan.level(id) != self.item.level()
        {
            self.item = scan.item(id);
            self.step = first_step(&self.item, deleter);
            self.ask_anew();
            return true;
        }
        if let Step::Checking(checking) = &mut self.step
            && checking.update()
            && checking.is_finished()
        {
            let result = checking.results().first().cloned().flatten();
            self.checked(result);
            return true;
        }
        false
    }

    fn checked(&mut self, result: Option<Checked>) {
        self.step = match result {
            Some(Ok(allowed)) => Step::Choosing(allowed, Choice::Cancel),
            Some(Err(refusal)) => Step::Refused(refusal.to_string()),
            None => Step::Refused("It couldn't be checked".into()),
        };
        self.ask_anew();
    }

    /// Something else is on screen now, which has to be read from its start.
    fn ask_anew(&mut self) {
        self.guard.ask();
        self.scroll = Scroll::default();
        self.hint = None;
    }

    pub(crate) fn press(&mut self, key: KeyEvent, deleter: &dyn Deleter, now: Instant) -> Next {
        use KeyCode::{Backspace, Char, Down, Enter, Esc, Up};
        let on_purpose = self.guard.press(key.code, now);
        self.hint = None;
        if !is_plain(key) {
            return Next::Stay;
        }
        // Not while a name is typed.
        let (down, up) = match key.code {
            Char(_) if matches!(self.step, Step::Naming(..)) => (false, false),
            code => (
                matches!(code, Down | Char('j')),
                matches!(code, Up | Char('k')),
            ),
        };
        if down && self.scroll.top < self.scroll.last_top {
            self.scroll.top += 1;
            return Next::Stay;
        }
        match &mut self.step {
            Step::Choosing(..) => {
                return self.press_choice(key.code, down, up, on_purpose, deleter);
            }
            Step::Naming(allowed, typed) => match key.code {
                Esc => return Next::Close,
                Char(letter) => typed.push(letter),
                Backspace => drop(typed.pop()),
                Enter if !self.scroll.all_shown => {}
                Enter if !on_purpose => self.hint = Some(TOO_EARLY),
                Enter if !self.item.is_named(typed) => self.hint = Some("That isn't its name"),
                Enter => {
                    let request =
                        Request::new(self.item.clone(), Method::Permanent, allowed.clone())
                            .typed(typed.as_str());
                    self.delete(request, deleter);
                }
                _ if up => self.scroll.up(),
                _ => {}
            },
            Step::Deleting(deletion) => match key.code {
                Char('q') => {
                    deletion.stop();
                    self.quitting = true;
                }
                _ if up => self.scroll.up(),
                _ => {}
            },
            // The results must not go away before anyone has read them.
            Step::Done(_) if matches!(key.code, Esc | Enter | Char('q')) && !on_purpose => {
                self.hint = Some(TOO_EARLY);
            }
            Step::Scanning | Step::Checking(_) | Step::Refused(_) | Step::Done(_) => {
                match key.code {
                    Char('q') => return Next::Quit,
                    Esc | Enter => return Next::Close,
                    _ if up => self.scroll.up(),
                    _ => {}
                }
            }
        }
        Next::Stay
    }

    fn press_choice(
        &mut self,
        key: KeyCode,
        down: bool,
        up: bool,
        on_purpose: bool,
        deleter: &dyn Deleter,
    ) -> Next {
        use KeyCode::{Char, Enter, Esc};
        let Step::Choosing(allowed, choice) = &mut self.step else {
            return Next::Stay;
        };
        let methods = methods(&self.item, allowed);
        let [first, last] = [methods[0], methods[methods.len() - 1]].map(Choice::Delete);
        let method = match (key, *choice) {
            (Char('q'), _) => return Next::Quit,
            (Esc, _) | (Enter, Choice::Cancel) => return Next::Close,
            (Char('t'), _) => Method::Trash,
            (Char('P'), _) => Method::Permanent,
            (Enter, Choice::Delete(method)) => method,
            _ => {
                match *choice {
                    // A key held to scroll must not go on to the choices.
                    Choice::Cancel if down && !on_purpose => self.hint = Some(TOO_EARLY),
                    Choice::Cancel if down => *choice = first,
                    Choice::Cancel if up => self.scroll.up(),
                    _ if down => *choice = last,
                    chosen if up => {
                        *choice = if chosen == first {
                            Choice::Cancel
                        } else {
                            first
                        }
                    }
                    _ => {}
                }
                return Next::Stay;
            }
        };
        if !self.scroll.all_shown || !methods.contains(&method) {
            return Next::Stay;
        }
        if !on_purpose {
            self.hint = Some(TOO_EARLY);
            return Next::Stay;
        }
        let allowed = allowed.clone();
        if method == Method::Permanent && allowed.needs_name() {
            self.step = Step::Naming(allowed, String::new());
            self.guard.ask_more();
            // The name is asked for at the end.
            self.scroll.top = usize::MAX;
        } else {
            self.delete(Request::new(self.item.clone(), method, allowed), deleter);
        }
        Next::Stay
    }

    /// Notes that something was pasted, which never counts as keys.
    pub(crate) fn paste(&mut self) {
        if matches!(self.step, Step::Naming(..)) {
            self.hint = Some("Type it, don't paste it");
        }
    }

    fn delete(&mut self, request: Request, deleter: &dyn Deleter) {
        self.step = Step::Deleting(deleter.delete(vec![request]));
        self.ask_anew();
    }

    /// Whether the user asked to quit and has nothing left to be told.
    pub(crate) fn can_quit(&self) -> bool {
        let Step::Done(deletion) = &self.step else {
            return false;
        };
        let went_well = |outcome: Option<&Outcome>| {
            matches!(outcome, Some(Outcome::Trashed | Outcome::Deleted))
        };
        self.quitting
            && deletion.history_problem().is_none()
            && deletion.results().all(|result| went_well(result.outcome))
    }

    /// Whether something is being deleted right now.
    pub(crate) fn is_deleting(&self) -> bool {
        matches!(self.step, Step::Deleting(_))
    }

    /// Blocks until nothing is left half deleted.
    pub(crate) fn finish_deleting(&mut self) {
        if let Step::Deleting(deletion) = &mut self.step {
            deletion.stop();
            deletion.wait();
        }
    }

    pub(crate) fn draw(&mut self, scan: &Scan, frame: &mut Frame, now: Instant) {
        let area = frame.area();
        if area.is_empty() {
            return;
        }
        let fits = area.width >= MIN_WIDTH && area.height >= MIN_HEIGHT;
        let title = u16::from(area.height >= TITLE_MIN_HEIGHT);
        let bottom = if fits {
            BOTTOM_HEIGHT
        } else {
            // Room to say that there is more.
            u16::from(area.height >= 2)
        };
        let [title, middle, bottom] = Layout::vertical([
            Constraint::Length(title),
            Constraint::Fill(1),
            Constraint::Length(bottom),
        ])
        .areas(area);
        frame.render_widget(keep_start(self.title(), title.width).bold(), title);

        let asks = matches!(self.step, Step::Choosing(..) | Step::Naming(..));
        let body = if asks && !fits {
            let mut body = Body::new(middle.width);
            body.say("Make the window bigger to delete this. Esc cancels.");
            body
        } else {
            self.body(scan, middle.width)
        };
        // Results are read in a window of any size.
        self.scroll.show(body.lines.len(), middle, fits || !asks);
        for (area, line) in middle.rows().zip(&body.lines[self.scroll.top..]) {
            frame.render_widget(Line::from(line.as_str()), area);
        }
        if let Step::Choosing(_, choice) = &mut self.step
            && !self.scroll.all_shown
        {
            // It was made for what was on screen before.
            *choice = Choice::Cancel;
        }
        if self.scroll.all_shown || !asks {
            self.guard.drawn(now);
        }
        let [hint, choices] =
            Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(bottom);
        let more = (self.scroll.top < self.scroll.last_top).then_some("↓ scroll to see the rest");
        let text = self.hint.or(more).unwrap_or_default();
        frame.render_widget(keep_start(text, hint.width).bold(), hint);
        if fits {
            self.draw_choices(frame, choices);
        }
    }

    fn title(&self) -> &'static str {
        match self.step {
            Step::Deleting(_) => "Deleting",
            Step::Done(_) => "Result",
            _ => "Delete",
        }
    }

    fn body(&self, scan: &Scan, width: u16) -> Body {
        let mut body = Body::new(width);
        match &self.step {
            Step::Scanning => {
                body.item(&self.item, self.item.level(), scan);
                body.gap();
                body.say(if scan.state() == ScanState::Running {
                    "Still being scanned. It can be deleted once everything in it has been scanned."
                } else {
                    "It wasn't fully scanned, so it can't be deleted. Scan it again first."
                });
            }
            Step::Checking(_) => {
                body.item(&self.item, self.item.level(), scan);
                body.gap();
                body.say("Checking for unsaved work and running programs…");
            }
            Step::Refused(reason) => {
                body.item(&self.item, self.item.level(), scan);
                body.refusal(reason);
            }
            Step::Choosing(allowed, _) | Step::Naming(allowed, _) => {
                body.item(&self.item, allowed.level, scan);
                body.warnings(allowed);
                if let Step::Naming(..) = self.step {
                    body.ask_for_name(&self.item.name());
                } else if !methods(&self.item, allowed).contains(&Method::Permanent) {
                    body.gap();
                    body.say(
                        "It can only go to the Trash. Deleting it permanently takes typing its \
                         name, which has characters that can't be shown or typed.",
                    );
                } else if allowed.needs_name() {
                    body.gap();
                    body.say("Deleting it permanently takes typing its name.");
                }
            }
            Step::Deleting(deletion) => body.progress(deletion, self.quitting),
            Step::Done(deletion) => body.results(deletion),
        }
        body
    }

    fn draw_choices(&self, frame: &mut Frame, area: Rect) {
        let rows = Layout::vertical([Constraint::Length(1); 3]).areas::<3>(area);
        let mut draw = |row: usize, key: &str, label: &str, selected: bool| {
            let mark = if selected { '>' } else { ' ' };
            let text = Line::from(format!("{mark} {key:<5} {label}"));
            let text = if selected { text.reversed() } else { text };
            frame.render_widget(text, rows[row]);
        };
        match &self.step {
            Step::Choosing(allowed, choice) => {
                draw(0, "Esc", "Cancel", *choice == Choice::Cancel);
                // Until everything has been on screen, there is no choice.
                if !self.scroll.all_shown {
                    return;
                }
                for (index, &method) in methods(&self.item, allowed).iter().enumerate() {
                    let (key, label) = match method {
                        Method::Trash => ("t", "Move to Trash"),
                        Method::Permanent => ("P", PERMANENTLY),
                    };
                    draw(index + 1, key, label, *choice == Choice::Delete(method));
                }
            }
            Step::Naming(_, typed) => {
                if self.scroll.all_shown {
                    draw(1, "Enter", PERMANENTLY, false);
                }
                draw(2, "Esc", "Cancel", false);
                let input = rows[0];
                let label = "Name: ";
                // A column stays free for the cursor.
                let room = input.width - label.len() as u16 - 1;
                let line = label.to_owned() + &keep_end(&printable(typed.as_ref()), room);
                let end = input.x + text::width(&line) as u16;
                frame.render_widget(line, input);
                frame.set_cursor_position(Position::new(end, input.y));
            }
            Step::Deleting(_) => draw(0, "q", "Quit when done", false),
            Step::Done(_) | Step::Refused(_) => draw(0, "Esc", "Close", false),
            Step::Scanning | Step::Checking(_) => draw(0, "Esc", "Cancel", false),
        }
    }
}

const TOO_EARLY: &str = "Wait, then press it again";
const PERMANENTLY: &str = "Delete permanently";

fn first_step(item: &ScannedItem, deleter: &dyn Deleter) -> Step {
    // Waiting is no use for something that is never deleted.
    if item.finished() || item.level() == Level::Protected {
        Step::Checking(deleter.check(vec![item.clone()]))
    } else {
        Step::Scanning
    }
}

/// The ways an item can be deleted, in the order they are listed.
fn methods(item: &ScannedItem, allowed: &Allowed) -> &'static [Method] {
    if allowed.needs_name() && !text::can_type(&item.name()) {
        &[Method::Trash]
    } else {
        &[Method::Trash, Method::Permanent]
    }
}

impl Scroll {
    fn up(&mut self) {
        self.top = self.top.saturating_sub(1);
    }

    /// Scrolls so that `area` is filled as far as there are lines, and keeps
    /// track of what has been on screen. `counts` is whether `lines` are
    /// what has to be read.
    fn show(&mut self, lines: usize, area: Rect, counts: bool) {
        if self.width != area.width {
            // The lines are broken in other places now.
            self.width = area.width;
            self.seen = 0;
        }
        let height = usize::from(area.height);
        self.last_top = lines.saturating_sub(height);
        // Nothing is skipped on the way to the end.
        self.top = self.top.min(self.last_top).min(self.seen);
        if counts {
            self.seen = self.seen.max(self.top + height);
        }
        self.all_shown = counts && self.seen >= lines;
    }
}
