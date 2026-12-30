//! A page about the whole scan: unaccounted space, what was left out and how
//! to let kspace read more.

use std::ffi::OsStr;
use std::path::Path;

use kspace_core::{Cause, DiskKind, Scan, ScanState, SkippedDisk, Unreadable};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout};
use ratatui::style::Stylize;
use ratatui::text::Line;

use crate::footer;
use crate::pace::Pace;
use crate::status::{self, Subject};
use crate::text::{self, count, keep_end, printable, size};

const KEYS: [&str; 3] = ["↑↓ scroll", "s back", "q quit"];

pub(crate) struct Summary {
    subject: Subject,
    lines: Vec<String>,
    /// The first line on screen, once wrapped.
    top: usize,
    writing: Pace,
}

impl Summary {
    pub(crate) fn new(scan: &Scan, subject: Subject) -> Self {
        Self {
            subject,
            lines: write(scan, subject),
            top: 0,
            writing: Pace::new(),
        }
    }

    /// Takes in new results. Call this after every update, with whether it
    /// changed anything.
    pub(crate) fn refresh(&mut self, scan: &Scan, changed: bool) {
        let ended = scan.state() != ScanState::Running;
        if self.writing.is_due(changed, ended) {
            self.lines = write(scan, self.subject);
        }
    }

    pub(crate) fn scroll_down(&mut self) {
        // Drawing stops this at the end.
        self.top += 1;
    }

    pub(crate) fn scroll_up(&mut self) {
        self.top = self.top.saturating_sub(1);
    }

    /// Draws as much of the page as fits. A window too low for everything
    /// shows only the text.
    pub(crate) fn draw(&mut self, scan: &Scan, frame: &mut Frame) {
        let area = frame.area();
        if area.is_empty() {
            return;
        }
        let row = Constraint::Length(u16::from(area.height >= 3));
        let [title, body, bottom] = Layout::vertical([row, Constraint::Fill(1), row]).areas(area);

        let lines: Vec<_> = self
            .lines
            .iter()
            .flat_map(|line| text::wrap(line, body.width))
            .collect();
        let last_top = lines.len().saturating_sub(body.height.into());
        self.top = self.top.min(last_top);
        for (area, line) in body.rows().zip(&lines[self.top..]) {
            frame.render_widget(Line::from(line.as_str()), area);
        }

        let heading = match self.subject {
            Subject::Scan => format!("Summary of {}", printable(scan.tree().root().name)),
            Subject::CacheCheck => "Summary of the Cache Check".into(),
        };
        frame.render_widget(keep_end(&heading, title.width).bold(), title);
        let more = if self.top < last_top { "↓ more" } else { "" };
        footer::draw(more, &KEYS, frame, bottom);
    }
}

fn write(scan: &Scan, subject: Subject) -> Vec<String> {
    let summary = scan.summary();
    let found = size(scan.progress().space);
    let found =
        if status::is_incomplete(&scan.tree().root()) || status::misses_a_disk(scan, subject) {
            format!("Found: at least {found}")
        } else {
            format!("Found: {found}")
        };
    // Low windows have no other place that tells how the scan ended.
    let mut lines = vec![status::scan(scan, subject)];
    let mut heading = match subject {
        Subject::Scan => "Not counted in this scan",
        Subject::CacheCheck => "Not counted in this Cache Check",
    };
    let (causes, disks) = if let Some(summary) = &summary {
        let unaccounted = summary.unaccounted();
        lines.push(format!(
            "Used: {}, as reported by macOS",
            size(summary.used)
        ));
        lines.push(found);
        lines.push(format!("Unaccounted for: {}", size(unaccounted)));
        if summary.found > summary.used {
            lines.push(
                "More was found than macOS reports, because copied files can share space.".into(),
            );
        }
        if unaccounted > 0 {
            heading = "Likely causes";
        }
        (summary.causes.clone(), summary.skipped_disks.clone())
    } else {
        lines.push(found);
        lines.push(why_no_comparison(scan, subject).into());
        (scan.unreadable_folders(), scan.skipped_disks())
    };

    if !causes.is_empty() {
        section(&mut lines, heading, causes.iter().map(cause));
    } else if summary.is_some_and(|summary| summary.unaccounted() > 0) {
        section(&mut lines, heading, ["None found".into()]);
    }

    let (volumes, disks): (Vec<_>, Vec<_>) = disks
        .iter()
        .partition(|disk| disk.kind == DiskKind::SystemVolume);
    let path = |disk: &SkippedDisk| printable(disk.path.as_os_str());
    if !disks.is_empty() {
        let disks = disks
            .iter()
            .map(|disk| format!("{}: {}", path(disk), status::disk(disk.kind)));
        section(&mut lines, "Skipped disks", disks);
    }
    if !volumes.is_empty() {
        let volumes = volumes.iter().map(|volume| path(volume));
        section(&mut lines, "Skipped macOS volumes", volumes);
    }

    let needs_full_disk_access = |cause: &Cause| {
        matches!(
            cause,
            Cause::UnreadableFolders {
                reason: Unreadable::PrivacyProtection,
                ..
            }
        )
    };
    if causes.iter().any(needs_full_disk_access) {
        let steps = status::FULL_DISK_ACCESS.map(String::from);
        section(&mut lines, "Full Disk Access", steps);
    }
    lines
}

fn section(lines: &mut Vec<String>, heading: &str, items: impl IntoIterator<Item = String>) {
    lines.push(String::new());
    lines.push(heading.into());
    lines.extend(items.into_iter().map(|item| format!("  {item}")));
}

fn why_no_comparison(scan: &Scan, subject: Subject) -> &'static str {
    if subject == Subject::CacheCheck || scan.tree().root().name != Path::new("/") {
        return "Scan the whole Mac with \"kspace /\" to see unaccounted space.";
    }
    match scan.state() {
        ScanState::Running => "Unaccounted space is known once the scan finishes.",
        ScanState::Finished => "macOS didn't report how much space is used.",
        ScanState::Cancelled | ScanState::Failed => "Unaccounted space needs a scan that finished.",
    }
}

fn cause(cause: &Cause) -> String {
    match cause {
        Cause::UnreadableFolders { reason, count } => {
            let folders = text::count(*count, "folder", "folders");
            match reason {
                Unreadable::Permission => format!("{folders} without permission to read"),
                Unreadable::PrivacyProtection if *count == 1 => {
                    format!("{folders} that needs Full Disk Access")
                }
                Unreadable::PrivacyProtection => format!("{folders} that need Full Disk Access"),
                Unreadable::Other => format!("{folders} that couldn't be read"),
            }
        }
        Cause::Snapshots { count: snapshots } => {
            let snapshots = count(*snapshots, "local snapshot", "local snapshots");
            format!("{snapshots}, whose size macOS doesn't tell")
        }
        Cause::SystemVolume {
            name, size: bytes, ..
        } => {
            let name = printable(OsStr::new(name));
            format!("macOS volume {name}, {}", size(*bytes))
        }
    }
}
