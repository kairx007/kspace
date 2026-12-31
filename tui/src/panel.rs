//! The panel that `d` opens: what is about to be deleted, how, and what came
//! of it.
//!
//! `core` makes every check itself. The panel's part is that nothing happens
//! that the user hasn't read about and chosen on purpose.

mod body;
mod guard;

use std::cmp::Reverse;
use std::mem;
use std::time::Instant;

use kspace_core::{
    Allowed, Checked, Checking, Deleter, Deletion, EntryId, ItemResult, Level, Method, Outcome,
    Refusal, Request, Scan, ScanState, ScannedItem,
};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::Stylize;
use ratatui::text::Line;

use crate::selection::{is_outdated, obstacle};
use crate::status;
use crate::text::{self, count, keep_end, keep_start, printable, size};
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
    about: About,
    /// What there still is to delete. One item, unless this is about the
    /// selection.
    items: Vec<ScannedItem>,
    /// Selected items that aren't deleted with the others.
    left_out: Vec<LeftOut>,
    /// Whether all of those have been on screen.
    left_out_shown: bool,
    step: Step,
    guard: Guard,
    scroll: Scroll,
    /// Why the last key did nothing.
    hint: Option<&'static str>,
    /// Whether to end the deletion before its next item.
    stopping: bool,
    /// Whether to quit once the deletion has ended.
    quitting: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum About {
    /// The item at the cursor.
    Item,
    /// Everything that is selected, even if that is one item. Only what is Safe
    /// and needs no typed name goes along.
    Selection,
}

/// An item to delete, with what the user is shown about it.
struct Ready {
    item: ScannedItem,
    found: Allowed,
}

/// A selected item that stays, and why.
pub(crate) struct LeftOut {
    pub(crate) item: ScannedItem,
    /// Whether it is no longer as the scan knows it.
    pub(crate) outdated: bool,
    reason: String,
    /// What the check found, if it got that far.
    found: Option<Allowed>,
}

enum Step {
    /// Not everything in the item has been scanned.
    Scanning,
    Checking(Checking),
    /// Can't be deleted, for this reason.
    Refused(String),
    /// Nothing that was selected can be deleted.
    AllLeftOut,
    Choosing(Vec<Ready>, Choice),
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
    /// How many lines fit on screen.
    height: usize,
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
        let step = first_step(&item, deleter);
        Self::new(About::Item, vec![item], Vec::new(), step, key, now)
    }

    /// Asks about everything in the selection. Of `dropped`, which was selected
    /// before, it only says that it stays.
    pub(crate) fn open_selection(
        scan: &Scan,
        selected: impl IntoIterator<Item = EntryId>,
        dropped: impl IntoIterator<Item = EntryId>,
        deleter: &dyn Deleter,
        key: KeyCode,
        now: Instant,
    ) -> Self {
        let mut items: Vec<_> = selected.into_iter().map(|id| scan.item(id)).collect();
        items.sort_by_key(|item| Reverse(item.size()));
        let dropped = dropped.into_iter().map(|id| LeftOut::changed(scan, id));
        let left_out = dropped.collect();
        let step = check_selection(&items, deleter);
        Self::new(About::Selection, items, left_out, step, key, now)
    }

    fn new(
        about: About,
        items: Vec<ScannedItem>,
        left_out: Vec<LeftOut>,
        step: Step,
        key: KeyCode,
        now: Instant,
    ) -> Self {
        Self {
            about,
            items,
            left_out,
            left_out_shown: false,
            step,
            guard: Guard::new(key, now),
            scroll: Scroll::default(),
            hint: None,
            stopping: false,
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
        if self.take_in_scan(scan, deleter) {
            self.ask_anew();
            return true;
        }
        let Step::Checking(checking) = &mut self.step else {
            return false;
        };
        let changed = checking.update();
        if changed && checking.is_finished() {
            let results = checking.results().to_vec();
            match self.about {
                About::Item => self.checked(results.into_iter().next().flatten()),
                About::Selection => self.checked_selection(results),
            }
        }
        changed
    }

    /// Starts over if the scan knows more about an item than this does, and
    /// tells whether it did.
    fn take_in_scan(&mut self, scan: &Scan, deleter: &dyn Deleter) -> bool {
        match self.about {
            About::Item => {
                let item = &mut self.items[0];
                let id = item.id();
                if scan.tree().entry(id).finished == item.finished()
                    && scan.level(id) == item.level()
                {
                    return false;
                }
                *item = scan.item(id);
                self.step = first_step(item, deleter);
            }
            About::Selection => {
                let changed: Vec<_> = self
                    .items
                    .extract_if(.., |item| obstacle(scan, item.id()).is_some())
                    .collect();
                if changed.is_empty() {
                    return false;
                }
                let changed = changed.iter().map(|item| LeftOut::changed(scan, item.id()));
                self.left_out.extend(changed);
                self.left_out_shown = false;
                self.step = check_selection(&self.items, deleter);
            }
        }
        true
    }

    fn checked(&mut self, result: Option<Checked>) {
        self.step = match result {
            Some(Ok(found)) => {
                let item = self.items[0].clone();
                Step::Choosing(vec![Ready { item, found }], Choice::Cancel)
            }
            Some(Err(refusal)) => Step::Refused(refusal.to_string()),
            None => Step::Refused(UNCHECKED.into()),
        };
        self.ask_anew();
    }

    /// Leaves out what `core` would refuse to delete together with others.
    fn checked_selection(&mut self, results: Vec<Option<Checked>>) {
        let mut ready = Vec::new();
        let mut results = results.into_iter();
        for item in mem::take(&mut self.items) {
            let mut outdated = false;
            let (reason, allowed) = match results.next().flatten() {
                Some(Ok(allowed)) if !allowed.needs_name() => {
                    self.items.push(item.clone());
                    ready.push(Ready {
                        item,
                        found: allowed,
                    });
                    continue;
                }
                Some(Ok(allowed)) if allowed.level == Level::Safe => {
                    (NAME_NEEDED.into(), Some(allowed))
                }
                Some(Ok(allowed)) => (Refusal::OnlyAlone.to_string(), Some(allowed)),
                Some(Err(refusal)) => {
                    outdated = is_outdated(&refusal);
                    (refusal.to_string(), None)
                }
                None => (UNCHECKED.into(), None),
            };
            self.left_out.push(LeftOut {
                item,
                outdated,
                reason,
                found: allowed,
            });
        }
        self.step = if self.items.is_empty() {
            Step::AllLeftOut
        } else {
            Step::Choosing(ready, Choice::Cancel)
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
        use KeyCode::{Backspace, Char, Down, Enter, Esc, PageDown, PageUp, Up};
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
        if matches!(key.code, PageDown | PageUp) {
            // Like an arrow key, but never on to the choices.
            let height = self.scroll.height;
            self.scroll.top = match key.code {
                PageDown => self.scroll.top + height,
                _ => self.scroll.top.saturating_sub(height),
            };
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
                Enter if !self.items[0].is_named(typed) => self.hint = Some("That isn't its name"),
                Enter => {
                    let item = self.items[0].clone();
                    let request = Request::new(item, Method::Permanent, allowed.clone());
                    let request = request.typed(typed.as_str());
                    self.delete(vec![request], deleter);
                }
                _ if up => self.scroll.up(),
                _ => {}
            },
            Step::Deleting(deletion) => match key.code {
                Char('q') => {
                    deletion.stop();
                    self.stopping = true;
                    self.quitting = true;
                }
                Char('s') if self.about == About::Selection => {
                    deletion.stop();
                    self.stopping = true;
                }
                _ if up => self.scroll.up(),
                _ => {}
            },
            // The results must not go away before anyone has read them.
            Step::Done(_) if matches!(key.code, Esc | Enter | Char('q')) && !on_purpose => {
                self.hint = Some(TOO_EARLY);
            }
            Step::Scanning
            | Step::Checking(_)
            | Step::Refused(_)
            | Step::AllLeftOut
            | Step::Done(_) => match key.code {
                Char('q') => return Next::Quit,
                Esc | Enter => return Next::Close,
                _ if up => self.scroll.up(),
                _ => {}
            },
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
        let Step::Choosing(ready, choice) = &mut self.step else {
            return Next::Stay;
        };
        let methods = methods(ready);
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
        if method == Method::Permanent
            && let [Ready { found, .. }] = &ready[..]
            && found.needs_name()
        {
            self.step = Step::Naming(found.clone(), String::new());
            self.guard.ask_more();
            // The name is asked for at the end.
            self.scroll.top = usize::MAX;
        } else {
            let requests = ready.iter().map(|Ready { item, found }| {
                // What was found is what is on screen.
                Request::new(item.clone(), method, found.clone())
            });
            let requests = requests.collect();
            self.delete(requests, deleter);
        }
        Next::Stay
    }

    /// Notes that something was pasted, which never counts as keys.
    pub(crate) fn paste(&mut self) {
        if matches!(self.step, Step::Naming(..)) {
            self.hint = Some("Type it, don't paste it");
        }
    }

    fn delete(&mut self, requests: Vec<Request>, deleter: &dyn Deleter) {
        self.step = Step::Deleting(deleter.delete(requests));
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

    /// What came of the deletion, once it has ended.
    pub(crate) fn results(&self) -> Option<impl Iterator<Item = ItemResult<'_>>> {
        match &self.step {
            Step::Done(deletion) => Some(deletion.results()),
            _ => None,
        }
    }

    /// What was left out, once the user has seen all of it.
    pub(crate) fn left_out_shown(&self) -> &[LeftOut] {
        if self.left_out_shown {
            &self.left_out
        } else {
            &[]
        }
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
        frame.render_widget(keep_start(&self.title(), title.width).bold(), title);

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
        if self.scroll.all_shown && matches!(self.step, Step::Choosing(..) | Step::AllLeftOut) {
            self.left_out_shown = true;
        }
        if self.scroll.all_shown || !asks {
            self.guard.drawn(now);
        }
        let [hint, choices] =
            Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(bottom);
        let more = (self.scroll.top < self.scroll.last_top)
            .then_some("↓ scroll to see the rest, PgDn for a page");
        let text = self.hint.or(more).unwrap_or_default();
        frame.render_widget(keep_start(text, hint.width).bold(), hint);
        if fits {
            self.draw_choices(frame, choices);
        }
    }

    fn title(&self) -> String {
        let (kept, all) = (self.items.len(), self.items.len() + self.left_out.len());
        match self.step {
            Step::Deleting(_) => "Deleting".into(),
            Step::Done(_) => "Result".into(),
            _ if self.about == About::Item => "Delete".into(),
            _ if kept == all => {
                let items = count(all as u64, "selected item", "selected items");
                format!("Delete {items}, {}", size(total(&self.items)))
            }
            _ => {
                let all = count(all as u64, "selected item", "selected items");
                format!("Delete {kept} of {all}, {}", size(total(&self.items)))
            }
        }
    }

    fn body(&self, scan: &Scan, width: u16) -> Body {
        let mut body = Body::new(width);
        // The first is the only one wherever this is used.
        let item = self.items.first();
        match (&self.step, item) {
            (Step::Scanning, Some(item)) => {
                body.item(item, item.level(), scan);
                body.gap();
                body.say(if scan.state() == ScanState::Running {
                    "Still being scanned. It can be deleted once everything in it has been scanned."
                } else {
                    "It wasn't fully scanned, so it can't be deleted. Scan it again first."
                });
            }
            (Step::Checking(checking), _) if self.about == About::Selection => {
                body.checking(checking);
            }
            (Step::Checking(_), Some(item)) => {
                body.item(item, item.level(), scan);
                body.gap();
                body.say("Checking for unsaved work and running programs…");
            }
            (Step::Refused(reason), Some(item)) => {
                body.item(item, item.level(), scan);
                body.refusal(reason);
            }
            (Step::AllLeftOut, _) => {
                body.say("Nothing that was selected can be deleted together.");
                body.left_out(&self.left_out);
            }
            (Step::Choosing(ready, _), _) if self.about == About::Selection => {
                body.selection(ready, &self.left_out);
            }
            (Step::Choosing(ready, _), _) => {
                let trash_only = !methods(ready).contains(&Method::Permanent);
                if let [Ready { item, found }] = &ready[..] {
                    body.item(item, found.level, scan);
                    body.warnings(found);
                    if trash_only {
                        body.gap();
                        body.say(
                            "It can only go to the Trash. Deleting it permanently takes typing \
                             its name, which has characters that can't be shown or typed.",
                        );
                    } else if found.needs_name() {
                        body.gap();
                        body.say("Deleting it permanently takes typing its name.");
                    }
                }
            }
            (Step::Naming(allowed, _), Some(item)) => {
                body.item(item, allowed.level, scan);
                body.warnings(allowed);
                body.ask_for_name(&item.name());
            }
            (Step::Deleting(deletion), _) if self.about == About::Selection => {
                body.selection_progress(deletion, self.stopping, self.quitting);
            }
            (Step::Deleting(deletion), _) => body.progress(deletion, self.quitting),
            (Step::Done(deletion), _) if self.about == About::Selection => {
                body.selection_results(deletion, &self.left_out);
            }
            (Step::Done(deletion), _) => body.results(deletion),
            // A selection never gets to the other steps.
            (_, None) => {}
        }
        body
    }

    /// What a choice does to the selection, with the number if it fits.
    fn label(&self, method: Method, width: u16) -> String {
        let items = count(self.items.len() as u64, "item", "items");
        let (long, short) = match method {
            Method::Trash => (format!("Move {items} to Trash"), "Move to Trash"),
            Method::Permanent => (format!("Delete {items} permanently"), PERMANENTLY),
        };
        // The mark and the key come first.
        if text::width(&long) + 8 <= width.into() {
            long
        } else {
            short.into()
        }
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
            Step::Choosing(ready, choice) => {
                draw(0, "Esc", "Cancel", *choice == Choice::Cancel);
                // Until everything has been on screen, there is no choice.
                if !self.scroll.all_shown {
                    return;
                }
                for (index, &method) in methods(ready).iter().enumerate() {
                    let (key, label) = match method {
                        Method::Trash => ("t", "Move to Trash"),
                        Method::Permanent => ("P", PERMANENTLY),
                    };
                    let label = match self.about {
                        About::Item => label.into(),
                        About::Selection => self.label(method, area.width),
                    };
                    draw(index + 1, key, &label, *choice == Choice::Delete(method));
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
            Step::Deleting(_) if self.about == About::Selection => {
                if !self.stopping {
                    draw(0, "s", "Stop after this", false);
                }
                if !self.quitting {
                    draw(1, "q", "Stop, then quit", false);
                }
            }
            Step::Deleting(_) => draw(0, "q", "Quit when done", false),
            Step::Done(_) | Step::Refused(_) | Step::AllLeftOut => draw(0, "Esc", "Close", false),
            Step::Scanning | Step::Checking(_) => draw(0, "Esc", "Cancel", false),
        }
    }
}

impl LeftOut {
    /// An item that the scan found out more about since it was selected.
    fn changed(scan: &Scan, id: EntryId) -> Self {
        let item = scan.item(id);
        let reason = match item.level() {
            Level::Safe => "The scan found out more about it since you selected it".into(),
            level => {
                let level = status::level(level);
                format!("It is {level} now, and only Safe items are deleted together")
            }
        };
        Self {
            reason,
            outdated: false,
            item,
            found: None,
        }
    }
}

const UNCHECKED: &str = "It couldn't be checked";
const NAME_NEEDED: &str = "It has unsaved work, so it can only be deleted one at a time";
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

fn check_selection(items: &[ScannedItem], deleter: &dyn Deleter) -> Step {
    if items.is_empty() {
        Step::AllLeftOut
    } else {
        Step::Checking(deleter.check(items.to_vec()))
    }
}

fn total<'a>(items: impl IntoIterator<Item = &'a ScannedItem>) -> u64 {
    items.into_iter().map(ScannedItem::size).sum()
}

/// The ways the items can be deleted, in the order they are listed.
fn methods(ready: &[Ready]) -> &'static [Method] {
    let cant_be_typed =
        |Ready { item, found }: &Ready| found.needs_name() && !text::can_type(&item.name());
    if ready.iter().any(cant_be_typed) {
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
        self.height = height;
        self.last_top = lines.saturating_sub(height);
        // Nothing is skipped on the way to the end.
        self.top = self.top.min(self.last_top).min(self.seen);
        if counts {
            self.seen = self.seen.max(self.top + height);
        }
        self.all_shown = counts && self.seen >= lines;
    }
}
