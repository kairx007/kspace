//! The bottom of every page.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Stylize;
use ratatui::text::Line;

use crate::text;

/// Draws `left` in the bottom row, and the keys if there is room.
pub(crate) fn draw(left: &str, keys: &[&str], frame: &mut Frame, area: Rect) {
    let keys = keys.join("  ");
    frame.render_widget(left.bold(), area);
    if text::width(left) + 2 + text::width(&keys) <= area.width.into() {
        frame.render_widget(Line::from(keys).right_aligned().dim(), area);
    }
}
