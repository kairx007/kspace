//! The bottom of every page.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Stylize;
use ratatui::text::Line;

use crate::text;

/// Between two keys, and between `left` and the keys.
const GAP: &str = "  ";

/// Draws `left` in the bottom row, and as many of the last keys as there is
/// room for.
pub(crate) fn draw(left: &str, keys: &[&str], frame: &mut Frame, area: Rect) {
    frame.render_widget(left.bold(), area);
    let room = usize::from(area.width).saturating_sub(text::width(left) + GAP.len());
    let fitting = (0..keys.len())
        .map(|first| keys[first..].join(GAP))
        .find(|keys| text::width(keys) <= room);
    if let Some(keys) = fitting {
        frame.render_widget(Line::from(keys).right_aligned().dim(), area);
    }
}
