//! Moving through a scanned tree, one folder at a time.

use std::cmp::Reverse;

use kspace_core::{Entry, EntryId, EntryKind, Scan, ScanState, Tree, Unreadable};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Stylize;
use ratatui::text::{Line, Text};

use crate::footer;
use crate::pace::Pace;
use crate::status;
use crate::text::{self, keep_end, keep_start, printable};

const KEYS: &str = "↑↓ move  → open  ← up  s summary  q quit";

/// Narrower windows leave out the size, to keep room for the name.
const SIZE_MIN_WIDTH: u16 = 18;
/// Narrower windows leave out the bar too.
const BAR_MIN_WIDTH: u16 = 30;
/// Fits any size with a mark for being too low.
const TOTAL_MIN_WIDTH: u16 = 9;
/// Lower windows leave out the line about the whole scan.
const PROGRESS_MIN_HEIGHT: u16 = 4;
/// How much of the list a message about the folder has to leave.
const LIST_MIN_HEIGHT: u16 = 4;
/// A note about an entry is left out if it leaves less than this for the name.
const NAME_MIN_WIDTH: u16 = 10;

/// Sorting this many entries takes about a millisecond at most.
const QUICK_TO_SORT: usize = 10_000;

pub(crate) struct Browser {
    folder: EntryId,
    /// What is directly inside `folder`, biggest first.
    rows: Vec<EntryId>,
    /// `None` only while there are no rows.
    selected: Option<EntryId>,
    /// The first row on screen.
    top: usize,
    /// Whether `rows` can still change.
    finished: bool,
    sorting: Pace,
}

impl Browser {
    pub(crate) fn new(tree: &Tree) -> Self {
        let mut browser = Self {
            folder: EntryId::ROOT,
            rows: Vec::new(),
            selected: None,
            top: 0,
            finished: false,
            sorting: Pace::new(),
        };
        browser.reload(tree);
        browser
    }

    /// Takes in new results. Call this after every update, with whether it
    /// changed anything: a big folder is sorted now and then while its scan
    /// runs, so the last results may be sorted in later.
    ///
    /// A change deep inside counts too, because it changes the size of a row.
    pub(crate) fn refresh(&mut self, scan: &Scan, changed: bool) {
        if self.finished {
            return;
        }
        let tree = scan.tree();
        let ended = tree.entry(self.folder).finished || scan.state() != ScanState::Running;
        let quick = self.rows.len() <= QUICK_TO_SORT;
        if self.sorting.is_due(changed, ended || quick) {
            self.reload(tree);
        }
    }

    pub(crate) fn select_next(&mut self) {
        self.move_to(|index| index + 1);
    }

    pub(crate) fn select_previous(&mut self) {
        self.move_to(|index| index.saturating_sub(1));
    }

    /// Opens the selected entry if it is a folder.
    pub(crate) fn open(&mut self, tree: &Tree) {
        if let Some(id) = self.selected
            && tree.entry(id).kind == EntryKind::Folder
        {
            self.go_to(tree, id, None);
        }
    }

    /// Goes back up with the folder just left selected.
    pub(crate) fn go_up(&mut self, tree: &Tree) {
        if let Some(parent) = tree.parent(self.folder) {
            self.go_to(tree, parent, Some(self.folder));
        }
    }

    /// Draws the path at the top, the total at the bottom and the entries in
    /// between. A single row holds both the path and the total.
    pub(crate) fn draw(&mut self, scan: &Scan, frame: &mut Frame) {
        let area = frame.area();
        if area.is_empty() {
            return;
        }
        let folder = scan.tree().entry(self.folder);
        if area.height == 1 {
            // Where both don't fit, the total matters more.
            let max = (area.width / 3).max(TOTAL_MIN_WIDTH).min(area.width);
            let total = status::total(&folder, scan.state(), max);
            let [path, right] = Layout::horizontal([
                Constraint::Fill(1),
                Constraint::Length(text::width(&total) as u16),
            ])
            .areas(area);
            let path = Rect {
                width: path.width.saturating_sub(1),
                ..path
            };
            self.draw_path(scan.tree(), frame, path);
            frame.render_widget(Line::from(total), right);
            return;
        }
        let [path, list, progress, bottom] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Fill(1),
            Constraint::Length(u16::from(area.height >= PROGRESS_MIN_HEIGHT)),
            Constraint::Length(1),
        ])
        .areas(area);
        self.draw_path(scan.tree(), frame, path);
        self.draw_list(scan, frame, list);
        let line = keep_start(&status::scan(scan), progress.width);
        frame.render_widget(Line::from(line), progress);
        let total = status::total(&folder, scan.state(), bottom.width);
        footer::draw(&total, KEYS, frame, bottom);
    }

    fn draw_path(&self, tree: &Tree, frame: &mut Frame, area: Rect) {
        let path = printable(tree.path(self.folder).as_os_str());
        frame.render_widget(keep_end(&path, area.width).bold(), area);
    }

    /// Draws the rows that fit. A folder can hold hundreds of thousands of
    /// entries, so nothing here formats the others.
    fn draw_list(&mut self, scan: &Scan, frame: &mut Frame, area: Rect) {
        if area.is_empty() {
            return;
        }
        let tree = scan.tree();
        let folder = tree.entry(self.folder);
        let mut area = area;
        // A folder can also be blocked after some of its entries were read.
        let blocked = folder.unreadable == Some(Unreadable::PrivacyProtection);
        if self.rows.is_empty() || blocked {
            let message = status::nothing_to_list(&folder, scan.state());
            let lines = message.iter().flat_map(|line| text::wrap(line, area.width));
            let lines: Vec<_> = lines.map(Line::from).collect();
            let height = lines.len() as u16;
            if self.rows.is_empty() {
                frame.render_widget(Text::from(lines), area);
                return;
            }
            // The entries matter more when there isn't room for both.
            if height + LIST_MIN_HEIGHT <= area.height {
                let [list, message] =
                    Layout::vertical([Constraint::Fill(1), Constraint::Length(height)]).areas(area);
                frame.render_widget(Text::from(lines), message);
                area = list;
            }
        }
        let Some(selected) = self.selected_index() else {
            return;
        };
        let height = usize::from(area.height);
        let first_full = self.rows.len().saturating_sub(height);
        let lowest = (selected + 1).saturating_sub(height);
        self.top = self.top.clamp(lowest, selected).min(first_full);

        for (area, &id) in area.rows().zip(&self.rows[self.top..]) {
            let line = row(&tree.entry(id), folder.size, scan.state(), area.width);
            let selected = self.selected == Some(id);
            let line = if selected { line.reversed() } else { line };
            frame.render_widget(line, area);
            if selected {
                frame.render_widget(">".reversed(), area);
            }
        }
    }

    fn go_to(&mut self, tree: &Tree, folder: EntryId, selected: Option<EntryId>) {
        self.folder = folder;
        self.selected = selected;
        self.top = 0;
        self.reload(tree);
    }

    fn reload(&mut self, tree: &Tree) {
        // Looking entries up while sorting would be much slower.
        let mut entries: Vec<Entry> = tree.children(self.folder).collect();
        entries.sort_unstable_by_key(|entry| (Reverse(entry.size), entry.name, entry.id));
        self.rows.clear();
        self.rows.extend(entries.iter().map(|entry| entry.id));
        self.selected = self.selected.or(self.rows.first().copied());
        self.finished = tree.entry(self.folder).finished;
        // Counts from the end of the sort, and covers sorts nobody asked for.
        self.sorting.done();
    }

    fn selected_index(&self) -> Option<usize> {
        self.rows.iter().position(|&id| self.selected == Some(id))
    }

    fn move_to(&mut self, target: impl Fn(usize) -> usize) {
        if let Some(index) = self.selected_index() {
            let last = self.rows.len() - 1;
            self.selected = Some(self.rows[target(index).min(last)]);
        }
    }
}

/// One entry as a line, with its first column free. The name comes after
/// everything that lines up, so that a terminal which draws some character
/// wider than expected can't push that out of place.
fn row(entry: &Entry, total: u64, state: ScanState, width: u16) -> Line<'static> {
    let mut start = format!(" {}", status::mark(entry, state));
    if width >= SIZE_MIN_WIDTH {
        start += &format!("{:>8} ", text::size(entry.size));
    }
    if width >= BAR_MIN_WIDTH {
        start += &text::bar(entry.size, total);
        start.push(' ');
    }
    let slash = if entry.kind == EntryKind::Folder {
        "/"
    } else {
        ""
    };
    let mut left = width.saturating_sub((text::width(&start) + slash.len()) as u16);
    let mut note = status::note(entry, state);
    if !note.is_empty() {
        note.insert_str(0, "  ");
        let without_note = left.saturating_sub(text::width(&note) as u16);
        let name_width = text::width(&printable(entry.name)).min(NAME_MIN_WIDTH.into());
        if usize::from(without_note) >= name_width {
            left = without_note;
        } else {
            note.clear();
        }
    }
    let name = keep_start(&printable(entry.name), left);
    Line::from(start + &name + slash + &note)
}
