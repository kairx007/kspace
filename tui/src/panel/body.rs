//! The text of the panel. Nothing in it is ever cut: what is too long goes on
//! in the next line.
//!
//! Text at the start of a line is always kspace's own. Names and paths are
//! indented, even where they go on, so that none can pass for anything else.

use std::ffi::OsStr;
use std::path::Path;

use kspace_core::{
    Allowed, Deletion, EntryKind, Failure, Gone, ItemResult, Level, Method, Outcome, Request, Scan,
    ScannedItem, Space, UnsavedWork, Warning,
};

use crate::status;
use crate::text::{self, count, printable, size};

const INDENT: &str = "  ";
/// The width of the labels in front of facts, with a gap.
const LABEL: usize = 10;

pub(super) struct Body {
    width: u16,
    pub(super) lines: Vec<String>,
}

impl Body {
    pub(super) fn new(width: u16) -> Self {
        Self {
            width,
            lines: Vec::new(),
        }
    }

    pub(super) fn gap(&mut self) {
        self.lines.push(String::new());
    }

    /// A sentence of kspace's own.
    pub(super) fn say(&mut self, text: &str) {
        self.lines.extend(text::wrap(text, self.width));
    }

    /// Something that may hold a name or path, with every space in it.
    fn quote(&mut self, text: &str) {
        self.hang(INDENT, text);
    }

    fn fact(&mut self, label: &str, text: &str) {
        self.hang(&format!("{label:<LABEL$}"), text);
    }

    /// Puts `start` before the first line, and as much space before the rest.
    fn hang(&mut self, start: &str, text: &str) {
        let indent = text::width(start);
        let max = usize::from(self.width).saturating_sub(indent).max(1);
        for (index, line) in text::break_exact(text, max as u16).iter().enumerate() {
            let start = if index == 0 { start } else { "" };
            self.lines.push(format!("{start:<indent$}{line}"));
        }
    }

    /// The path, size and level. The level is that of the check, once it is
    /// known.
    pub(super) fn item(&mut self, item: &ScannedItem, level: Level, scan: &Scan) {
        self.path(item);
        let entry = scan.tree().entry(item.id());
        let at_least = if status::is_incomplete(&entry) {
            "at least "
        } else {
            ""
        };
        self.fact("Size", &format!("{at_least}{}", size(item.size())));
        self.fact("Level", status::level(level));
        if item.kind() == EntryKind::SymbolicLink {
            self.say("This is a link. What it leads to stays.");
        }
    }

    fn path(&mut self, item: &ScannedItem) {
        self.fact("Path", &printable(item.path().as_os_str()));
    }

    pub(super) fn warnings(&mut self, allowed: &Allowed) {
        let mut last_repo: Option<&Path> = None;
        for warning in &allowed.warnings {
            match warning {
                Warning::UnsavedWork { repo, work } => {
                    if last_repo != Some(repo) {
                        self.gap();
                        self.say("Warning: unsaved work in");
                        self.quote(&printable(repo.as_os_str()));
                        last_repo = Some(repo);
                    }
                    self.unsaved(work);
                }
                Warning::InUse { programs } => {
                    self.gap();
                    self.say("Warning: running programs seem to be using this");
                    for program in programs {
                        self.quote(&printable(program.as_ref()));
                    }
                    last_repo = None;
                }
                Warning::UseUnknown => {
                    self.gap();
                    self.say("Warning: a running program may be using this. kspace couldn't tell.");
                    last_repo = None;
                }
            }
        }
    }

    fn unsaved(&mut self, work: &UnsavedWork) {
        let text = match work {
            UnsavedWork::Uncommitted { files } => {
                count(*files, "uncommitted file", "uncommitted files")
            }
            UnsavedWork::Untracked { files } => count(*files, "untracked file", "untracked files"),
            UnsavedWork::Unpushed { branch, commits } => {
                let commits = count(*commits, "unpushed commit", "unpushed commits");
                match branch {
                    Some(branch) => format!("{commits} on \"{}\"", printable(branch.as_ref())),
                    None => format!("{commits} on no branch"),
                }
            }
            UnsavedWork::Stashes { count: stashes } => count(*stashes, "stash", "stashes"),
            UnsavedWork::NoRemote => "no remote, so nothing in it is anywhere else".into(),
            UnsavedWork::Ignored { names, more } => {
                for name in names {
                    let name = printable(name.as_os_str());
                    self.hang("  - ", &format!("ignored by git: \"{name}\""));
                }
                if *more == 0 {
                    return;
                }
                let more = count(*more, "file or folder", "files or folders");
                format!("{more} more that git ignores")
            }
            UnsavedWork::Unchecked => "couldn't be checked, so there may be any kind".into(),
        };
        self.hang("  - ", &text);
    }

    pub(super) fn ask_for_name(&mut self, name: &str) {
        self.gap();
        self.say("To delete it permanently, type its name:");
        self.quote(&printable(name.as_ref()));
        if name.trim() != name {
            self.say("Mind the space at its start or end.");
        }
    }

    pub(super) fn refusal(&mut self, reason: &str) {
        self.gap();
        self.say("This can't be deleted.");
        self.quote_sentence(reason);
    }

    /// Reasons may hold paths, and come without a full stop.
    fn quote_sentence(&mut self, reason: &str) {
        self.quote(&format!("{}.", printable(OsStr::new(reason))));
    }

    pub(super) fn progress(&mut self, deletion: &Deletion, quitting: bool) {
        let progress = deletion.progress();
        let total: u64 = deletion
            .results()
            .map(|result| result.request.item().size())
            .sum();
        let (done, all) = (progress.space.min(total), size(total));
        match progress.current.map(Request::method) {
            Some(Method::Trash) => self.say("Moving to the Trash…"),
            Some(Method::Permanent) => {
                self.say(&format!("Deleting: {} of {all} done", size(done)));
                self.say(&text::bar(done, total));
            }
            None if progress.done > 0 => self.say("Finishing…"),
            None => self.say("Starting…"),
        }
        self.gap();
        if quitting {
            self.say("kspace quits when this is done, so that nothing is left half deleted.");
        } else {
            self.say("This can't be cancelled. If you press q, kspace quits when it is done.");
        }
        self.gap();
        for result in deletion.results() {
            self.path(result.request.item());
        }
    }

    pub(super) fn results(&mut self, deletion: &Deletion) {
        for result in deletion.results() {
            self.outcome(result);
            self.gap();
        }
        let Space {
            in_trash, freed, ..
        } = deletion.space();
        self.fact("In Trash", &size(in_trash));
        let freed = freed.map_or("unknown".into(), size);
        self.fact("Freed", &freed);
        if in_trash > 0 {
            self.say("Space in the Trash is freed once you empty it.");
        }
        if let Some(problem) = deletion.history_problem() {
            self.gap();
            self.say("Some of this may be missing from the history:");
            self.quote_sentence(problem);
        }
    }

    fn outcome(&mut self, ItemResult { request, outcome }: ItemResult) {
        let reason = match outcome {
            Some(Outcome::Trashed) => {
                self.say("Moved to the Trash");
                None
            }
            Some(Outcome::Deleted) => {
                self.say("Deleted permanently");
                None
            }
            Some(Outcome::Refused(refusal)) => {
                self.say("Not deleted. Nothing was touched.");
                Some(refusal.to_string())
            }
            Some(Outcome::Failed(Failure { reason, gone })) => {
                match gone {
                    Gone::Nothing => self.say("Failed. Nothing is gone."),
                    Gone::Part { size: part } => {
                        let part = size(*part);
                        self.say(&format!("Failed. Part of it is already gone: {part}."));
                    }
                    Gone::Unknown => self.say("Failed. Some or all of it may be gone."),
                }
                Some(reason.clone())
            }
            // Only while there is more to come.
            None => return,
        };
        if let Some(reason) = reason {
            self.quote_sentence(&reason);
        }
        self.path(request.item());
        self.fact("Size", &size(request.item().size()));
    }
}
