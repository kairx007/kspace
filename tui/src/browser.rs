//! Moving through a scanned tree, one folder at a time.

use std::cmp::Reverse;

use kspace_core::{Entry, EntryId, EntryKind, Tree};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Stylize;
use ratatui::text::Line;

use crate::text::{self, keep_end, keep_start, printable};

const KEYS: &str = "↑↓ move  → open  ← up  q quit";

/// Narrower windows leave out the size, to keep room for the name.
const SIZE_MIN_WIDTH: u16 = 18;
/// Narrower windows leave out the bar too.
const BAR_MIN_WIDTH: u16 = 30;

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
}

impl Browser {
    pub(crate) fn new(tree: &Tree) -> Self {
        let mut browser = Self {
            folder: EntryId::ROOT,
            rows: Vec::new(),
            selected: None,
            top: 0,
            finished: false,
        };
        browser.reload(tree);
        browser
    }

    /// Takes in a changed tree. Sorting a big folder is slow, so call this
    /// only when something did change. A change deep inside counts too, because
    /// it changes the size of a row here.
    pub(crate) fn refresh(&mut self, tree: &Tree) {
        if !self.finished {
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
    pub(crate) fn draw(&mut self, tree: &Tree, frame: &mut Frame) {
        let area = frame.area();
        if area.is_empty() {
            return;
        }
        let [path, list, total] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Fill(1),
            Constraint::Length(u16::from(area.height > 1)),
        ])
        .areas(area);
        if total.is_empty() {
            let size = keep_start(&text::size(tree.entry(self.folder).size), path.width);
            let [path, _, total] = Layout::horizontal([
                Constraint::Fill(1),
                Constraint::Length(1),
                Constraint::Length(text::width(&size) as u16),
            ])
            .areas(path);
            self.draw_path(tree, frame, path);
            frame.render_widget(size, total);
        } else {
            self.draw_path(tree, frame, path);
            self.draw_list(tree, frame, list);
            self.draw_footer(tree, frame, total);
        }
    }

    fn draw_path(&self, tree: &Tree, frame: &mut Frame, area: Rect) {
        let path = printable(tree.path(self.folder).as_os_str());
        frame.render_widget(keep_end(&path, area.width).bold(), area);
    }

    fn draw_footer(&self, tree: &Tree, frame: &mut Frame, area: Rect) {
        let size = text::size(tree.entry(self.folder).size);
        let label = "Total ";
        let total = if label.len() + size.len() <= area.width.into() {
            format!("{label}{size}")
        } else {
            size
        };
        frame.render_widget(total.as_str().bold(), area);
        if text::width(&total) + 2 + text::width(KEYS) <= area.width.into() {
            frame.render_widget(Line::from(KEYS).right_aligned().dim(), area);
        }
    }

    /// Draws the rows that fit. A folder can hold hundreds of thousands of
    /// entries, so nothing here formats the others.
    fn draw_list(&mut self, tree: &Tree, frame: &mut Frame, area: Rect) {
        if area.is_empty() {
            return;
        }
        let Some(selected) = self.selected_index() else {
            let message = nothing_to_list(&tree.entry(self.folder));
            frame.render_widget(keep_start(message, area.width).dim(), area);
            return;
        };
        let height = usize::from(area.height);
        let first_full = self.rows.len().saturating_sub(height);
        let lowest = (selected + 1).saturating_sub(height);
        self.top = self.top.clamp(lowest, selected).min(first_full);

        let total = tree.entry(self.folder).size;
        for (area, &id) in area.rows().zip(&self.rows[self.top..]) {
            let line = row(
                &tree.entry(id),
                total,
                self.selected == Some(id),
                area.width,
            );
            frame.render_widget(line, area);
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

/// One entry as a line. The name comes last, so that a terminal which draws
/// some character wider than expected can't push anything else out of place.
fn row(entry: &Entry, total: u64, selected: bool, width: u16) -> Line<'static> {
    let mut start = if selected { "> " } else { "  " }.to_owned();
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
    let used = text::width(&start) + slash.len();
    let left = width.saturating_sub(used as u16);
    let name = keep_start(&printable(entry.name), left);
    let line = Line::from(start + &name + slash);
    if selected { line.reversed() } else { line }
}

fn nothing_to_list(folder: &Entry) -> &'static str {
    if folder.unreadable.is_some() {
        "This folder couldn't be read"
    } else if !folder.finished {
        "Nothing found yet"
    } else if folder.cloud_only {
        "This folder is only in the cloud"
    } else {
        "This folder is empty"
    }
}
