//! Turning names and sizes into text that is safe to print and fits.

use std::ffi::OsStr;
use std::time::SystemTime;

use ratatui::buffer::CellWidth;
use unicode_segmentation::UnicodeSegmentation;

/// Marks where text was cut.
const CUT: &str = "…";

/// How many columns [`bar`] takes up.
const BAR_WIDTH: u16 = 10;

/// A name or path without anything that could move the cursor, change colours,
/// reverse the text around it or go unnoticed.
pub fn printable(name: &OsStr) -> String {
    let unprintable = |c: char| {
        c.is_control()
            // Line separators, and marks that change the reading direction.
            || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            || matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}')
            // Characters that leave no trace on screen.
            || matches!(c, '\u{115f}' | '\u{1160}' | '\u{3164}' | '\u{ffa0}')
            || matches!(c, '\u{ad}' | '\u{200b}' | '\u{2060}'..='\u{2064}' | '\u{feff}')
    };
    name.to_string_lossy().replace(unprintable, "\u{fffd}")
}

/// Whether someone who sees a name can type it. Otherwise it holds something
/// that isn't visible, or that keyboards make in another way.
pub(crate) fn can_type(name: &str) -> bool {
    let shown = printable(name.as_ref());
    // That character also stands for whatever isn't valid text.
    !shown.contains('\u{fffd}')
        && graphemes(name).iter().all(|&(symbol, width)| {
            // Emoji may be joined, and come whole from the emoji picker.
            let joined = symbol.contains(['\u{200c}', '\u{200d}']);
            // Accents apart from their letter, and other spaces.
            let odd = |c: char| {
                matches!(c, '\u{300}'..='\u{36f}' | '\u{3099}' | '\u{309a}')
                    // Parts of Korean syllables.
                    || matches!(c, '\u{1100}'..='\u{11ff}')
                    || (c.is_whitespace() && c != ' ')
            };
            width > 0 && (width > 1 || !joined) && !symbol.contains(odd)
        })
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

/// Breaks text between words into lines of at most `max` columns, and inside
/// words that are longer than that. Lines keep the indent of the first.
pub(crate) fn wrap(text: &str, max: u16) -> Vec<String> {
    let max = usize::from(max);
    let words = text.trim_start_matches(' ');
    let indent = text.len() - words.len();
    // A narrow window needs its columns for the text.
    let indent = if indent * 8 <= max { indent } else { 0 };
    let start = " ".repeat(indent);
    let mut lines = vec![start.clone()];
    let mut used = indent;
    for (index, word) in words.split(' ').enumerate() {
        if index > 0 && used + 1 + width(word) <= max {
            used += 1;
            lines.last_mut().expect("never empty").push(' ');
        } else if index > 0 {
            lines.push(start.clone());
            used = indent;
        }
        for (symbol, width) in graphemes(word) {
            if used + width > max && used > indent {
                lines.push(start.clone());
                used = indent;
            }
            used += width;
            lines.last_mut().expect("never empty").push_str(symbol);
        }
    }
    lines
}

/// Breaks text into lines of at most `max` columns wherever they are full, so
/// that every space stays.
pub(crate) fn break_exact(text: &str, max: u16) -> Vec<String> {
    let mut lines = vec![String::new()];
    let mut used = 0;
    for (symbol, width) in graphemes(text) {
        if used + width > max.into() && used > 0 {
            lines.push(String::new());
            used = 0;
        }
        used += width;
        lines.last_mut().expect("never empty").push_str(symbol);
    }
    lines
}

/// A number with its thousands separated, and the word for what it counts.
pub(crate) fn count(number: u64, one: &str, many: &str) -> String {
    let digits = number.to_string();
    let mut text = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            text.push(',');
        }
        text.push(digit);
    }
    format!("{text} {}", if number == 1 { one } else { many })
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

/// How long ago something was, in the largest unit that isn't too rough. Never
/// wider than 10 columns below 1,000 years.
pub(crate) fn age(time: SystemTime, now: SystemTime) -> String {
    const MINUTE: u64 = 60;
    const HOUR: u64 = 60 * MINUTE;
    const DAY: u64 = 24 * HOUR;
    // On average.
    const MONTH: u64 = 2_629_746;
    const YEAR: u64 = 12 * MONTH;
    // A time in the future is as new as can be.
    let seconds = now.duration_since(time).unwrap_or_default().as_secs();
    if seconds < MINUTE {
        "just now".into()
    } else if seconds < HOUR {
        count(seconds / MINUTE, "minute", "minutes")
    } else if seconds < DAY {
        count(seconds / HOUR, "hour", "hours")
    } else if seconds < 2 * MONTH {
        count(seconds / DAY, "day", "days")
    } else if seconds < 2 * YEAR {
        count(seconds / MONTH, "month", "months")
    } else {
        count(seconds / YEAR, "year", "years")
    }
}

/// Draws `part` as a share of `whole`, in steps of an eighth of a column.
pub(crate) fn bar(part: u64, whole: u64) -> String {
    const EIGHTHS: [&str; 8] = ["", "▏", "▎", "▍", "▌", "▋", "▊", "▉"];
    let steps = u128::from(BAR_WIDTH) * 8;
    let filled = (u128::from(part) * steps / u128::from(whole.max(1))) as usize;
    let bar = "█".repeat(filled / 8) + EIGHTHS[filled % 8];
    format!("{bar:<0$}", usize::from(BAR_WIDTH))
}
