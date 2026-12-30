//! The layout of a page with a list: a title, the list, a line about the whole
//! scan, and a total beside the keys.

use kspace_core::{Entry, Scan};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Stylize;
use ratatui::text::{Line, Text};

use crate::footer;
use crate::status::{self, Subject};
use crate::text::{self, keep_start};

/// Narrower windows leave out the size, to keep room for the name.
const SIZE_MIN_WIDTH: u16 = 18;
/// Narrower windows leave out the bar too.
const BAR_MIN_WIDTH: u16 = 30;
/// Fits any size with a mark for being too low.
const TOTAL_MIN_WIDTH: u16 = 9;
/// Lower windows leave out the line about the whole scan.
const PROGRESS_MIN_HEIGHT: u16 = 4;
/// How much of the list anything drawn below it has to leave.
const LIST_MIN_HEIGHT: u16 = 4;

pub(crate) struct Page<'a> {
    pub(crate) subject: Subject,
    pub(crate) title: String,
    /// Which part of the title to keep when it doesn't fit.
    pub(crate) cut_title: fn(&str, u16) -> String,
    pub(crate) total: u64,
    /// The folder that has to be completely scanned for the total to be right.
    pub(crate) scanned: Entry<'a>,
    pub(crate) keys: &'a [&'a str],
}

impl Page<'_> {
    /// Draws the page, using `list` for the space left in the middle. A single
    /// row holds only the title and the total.
    pub(crate) fn draw(self, scan: &Scan, frame: &mut Frame, list: impl FnOnce(&mut Frame, Rect)) {
        let area = frame.area();
        if area.is_empty() {
            return;
        }
        let total = |max| status::total(self.total, &self.scanned, scan, self.subject, max);
        if area.height == 1 {
            // Where both don't fit, the total matters more.
            let total = total((area.width / 3).max(TOTAL_MIN_WIDTH).min(area.width));
            let [title, right] = Layout::horizontal([
                Constraint::Fill(1),
                Constraint::Length(text::width(&total) as u16),
            ])
            .areas(area);
            let title = Rect {
                width: title.width.saturating_sub(1),
                ..title
            };
            self.draw_title(frame, title);
            frame.render_widget(Line::from(total), right);
            return;
        }
        let [title, middle, progress, bottom] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Fill(1),
            Constraint::Length(u16::from(area.height >= PROGRESS_MIN_HEIGHT)),
            Constraint::Length(1),
        ])
        .areas(area);
        self.draw_title(frame, title);
        if !middle.is_empty() {
            list(frame, middle);
        }
        let line = keep_start(&status::scan(scan, self.subject), progress.width);
        frame.render_widget(Line::from(line), progress);
        footer::draw(&total(bottom.width), self.keys, frame, bottom);
    }

    fn draw_title(&self, frame: &mut Frame, area: Rect) {
        frame.render_widget((self.cut_title)(&self.title, area.width).bold(), area);
    }
}

/// Draws lines at the bottom of a list's area if that leaves enough of the
/// list, and returns the area left.
pub(crate) fn draw_below(lines: Vec<Line>, frame: &mut Frame, area: Rect) -> Rect {
    let height = lines.len() as u16;
    if height + LIST_MIN_HEIGHT > area.height {
        return area;
    }
    let [list, below] =
        Layout::vertical([Constraint::Fill(1), Constraint::Length(height)]).areas(area);
    frame.render_widget(Text::from(lines), below);
    list
}

/// Like [`size_and_bar`], without the bar.
pub(crate) fn mark_and_size(mark: char, size: u64, width: u16) -> String {
    let mut start = format!(" {mark}");
    if width >= SIZE_MIN_WIDTH {
        start += &format!("{:>8} ", text::size(size));
    }
    start
}

/// How a row starts: a free column, the mark, the size and its share of the
/// total, as far as the window is wide enough.
pub(crate) fn size_and_bar(mark: char, size: u64, total: u64, width: u16) -> String {
    let mut start = mark_and_size(mark, size, width);
    if width >= BAR_MIN_WIDTH {
        start += &text::bar(size, total);
        start.push(' ');
    }
    start
}

/// Text to put in a row after everything that lines up, so that a terminal
/// which draws some character wider than expected can't push that out of place.
pub(crate) struct Name<'a> {
    pub(crate) text: &'a str,
    /// Which part to keep when it doesn't fit.
    pub(crate) cut: fn(&str, u16) -> String,
    /// Whether to end it with a slash.
    pub(crate) is_folder: bool,
    /// Left out if the text would be cut to less than `min_width` for it, or
    /// cut at all if that is `None`.
    pub(crate) note: &'a str,
    pub(crate) min_width: Option<u16>,
}

impl Name<'_> {
    pub(crate) fn after(self, start: String, width: u16) -> Line<'static> {
        let slash = if self.is_folder { "/" } else { "" };
        let mut left = width.saturating_sub((text::width(&start) + slash.len()) as u16);
        let mut note = String::new();
        if !self.note.is_empty() {
            let with_gap = format!("  {}", self.note);
            let without_note = left.saturating_sub(text::width(&with_gap) as u16);
            let full = text::width(self.text);
            let needed = self.min_width.map_or(full, |min| full.min(min.into()));
            if usize::from(without_note) >= needed {
                left = without_note;
                note = with_gap;
            }
        }
        let name = (self.cut)(self.text, left);
        Line::from(start + &name + slash + &note)
    }
}
