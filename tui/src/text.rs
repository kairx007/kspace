//! Turning names and sizes into text that is safe to print and fits.

use std::ffi::OsStr;

use ratatui::buffer::CellWidth;
use unicode_segmentation::UnicodeSegmentation;

/// Marks where text was cut.
const CUT: &str = "…";

/// How many columns [`bar`] takes up.
const BAR_WIDTH: u16 = 10;

/// A name or path without anything that could move the cursor, change colours
/// or reverse the text around it.
pub(crate) fn printable(name: &OsStr) -> String {
    let unprintable = |c: char| {
        c.is_control()
            // Line separators, and marks that change the reading direction.
            || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            || matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}')
    };
    name.to_string_lossy().replace(unprintable, "\u{fffd}")
}

pub(crate) fn width(text: &str) -> usize {
    graphemes(text).iter().map(|(_, width)| width).sum()
}

/// Cuts text to at most `max` columns, keeping its start.
pub(crate) fn keep_start(text: &str, max: u16) -> String {
    let graphemes = graphemes(text);
    match fitting(graphemes.iter(), max) {
        None => text.to_owned(),
        Some(count) => {
            let kept = graphemes[..count].iter().map(|(symbol, _)| *symbol);
            kept.chain([CUT]).collect()
        }
    }
}

/// Cuts text to at most `max` columns, keeping its end.
pub(crate) fn keep_end(text: &str, max: u16) -> String {
    let graphemes = graphemes(text);
    match fitting(graphemes.iter().rev(), max) {
        None => text.to_owned(),
        Some(count) => {
            let kept = graphemes[graphemes.len() - count..].iter();
            [CUT].into_iter().chain(kept.map(|(s, _)| *s)).collect()
        }
    }
}

/// How many characters fit in `max` columns beside the cut mark, or `None` if
/// they all fit without it.
fn fitting<'a>(graphemes: impl Iterator<Item = &'a (&'a str, usize)>, max: u16) -> Option<usize> {
    let max = usize::from(max);
    let mut used = 0;
    let mut count = 0;
    for (_, width) in graphemes {
        used += width;
        if used > max {
            return Some(count);
        }
        if used < max {
            count += 1;
        }
    }
    None
}

/// What a reader sees as single characters, with their widths in columns.
fn graphemes(text: &str) -> Vec<(&str, usize)> {
    text.graphemes(true)
        .map(|symbol| (symbol, usize::from(symbol.cell_width())))
        .collect()
}

/// A size in the units macOS uses, where 1 KB is 1000 bytes. Never wider than
/// 8 columns.
pub(crate) fn size(bytes: u64) -> String {
    if bytes < 1_000 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    for unit in ["KB", "MB", "GB", "TB", "PB"] {
        value /= 1_000.0;
        // Anything above rounds to 1000.0.
        if value < 999.95 {
            return format!("{value:.1} {unit}");
        }
    }
    format!("{:.1} EB", value / 1_000.0)
}

/// Draws `part` as a share of `whole`, in steps of an eighth of a column.
pub(crate) fn bar(part: u64, whole: u64) -> String {
    const EIGHTHS: [&str; 8] = ["", "▏", "▎", "▍", "▌", "▋", "▊", "▉"];
    let steps = u128::from(BAR_WIDTH) * 8;
    let filled = (u128::from(part) * steps / u128::from(whole.max(1))) as usize;
    let bar = "█".repeat(filled / 8) + EIGHTHS[filled % 8];
    format!("{bar:<0$}", usize::from(BAR_WIDTH))
}
