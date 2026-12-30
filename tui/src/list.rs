//! A list with a cursor, of which only the rows on screen are drawn.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Stylize;
use ratatui::text::Line;

pub(crate) struct List<T> {
    rows: Vec<T>,
    /// The highlighted row. `None` only while there are no rows.
    cursor: Option<T>,
    /// The first row on screen.
    top: usize,
}

impl<T: Copy + PartialEq> List<T> {
    /// `cursor` must be among the rows once there are any. Without one, it
    /// starts at the first row.
    pub(crate) fn new(rows: Vec<T>, cursor: Option<T>) -> Self {
        Self {
            cursor: cursor.or(rows.first().copied()),
            rows,
            top: 0,
        }
    }

    /// Replaces the rows. The cursor stays on its row, wherever that is now. If
    /// it is gone, the cursor stays at the same height.
    pub(crate) fn set(&mut self, rows: Vec<T>) {
        if self.cursor.is_none_or(|cursor| !rows.contains(&cursor)) {
            let index = self.cursor_index().unwrap_or(0);
            self.cursor = rows.get(index).or(rows.last()).copied();
        }
        self.rows = rows;
    }

    pub(crate) fn cursor(&self) -> Option<T> {
        self.cursor
    }

    pub(crate) fn len(&self) -> usize {
        self.rows.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub(crate) fn move_down(&mut self) {
        self.move_to(|index| index + 1);
    }

    pub(crate) fn move_up(&mut self) {
        self.move_to(|index| index.saturating_sub(1));
    }

    /// Draws the rows that fit, scrolled to show the cursor. There can be
    /// hundreds of thousands, so `line` isn't called for the others. It gets
    /// the width, and has to leave the first column free.
    pub(crate) fn draw(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        line: impl Fn(T, u16) -> Line<'static>,
    ) {
        let Some(index) = self.cursor_index() else {
            return;
        };
        if area.is_empty() {
            return;
        }
        let height = usize::from(area.height);
        let first_full = self.rows.len().saturating_sub(height);
        let lowest = (index + 1).saturating_sub(height);
        self.top = self.top.clamp(lowest, index).min(first_full);

        for (area, &row) in area.rows().zip(&self.rows[self.top..]) {
            let line = line(row, area.width);
            if self.cursor == Some(row) {
                frame.render_widget(line.reversed(), area);
                frame.render_widget(">".reversed(), area);
            } else {
                frame.render_widget(line, area);
            }
        }
    }

    fn cursor_index(&self) -> Option<usize> {
        self.rows.iter().position(|&row| self.cursor == Some(row))
    }

    fn move_to(&mut self, target: impl Fn(usize) -> usize) {
        if let Some(index) = self.cursor_index() {
            let last = self.rows.len() - 1;
            self.cursor = Some(self.rows[target(index).min(last)]);
        }
    }
}
