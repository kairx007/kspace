use std::path::Path;

use crate::detector::{Candidate, Category, Detection, Evidence};
use crate::places::Tool;

/// What is directly inside a folder that may be a tool's cache.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Contents {
    /// Nothing the tool would leave, or it can't be read.
    Foreign,
    /// Something the tool left, among other things.
    Mixed,
    /// Only what the tool leaves.
    Own,
}

impl Contents {
    /// `is_mark` tells what shows that the tool was here, `is_own` whatever
    /// else it may leave.
    pub(super) fn of(
        folder: &Path,
        is_mark: impl Fn(&Inside) -> bool,
        is_own: impl Fn(&Inside) -> bool,
    ) -> Self {
        let entries = entries(folder).unwrap_or_default();
        if !entries.iter().any(&is_mark) {
            return Self::Foreign;
        }
        let own = |entry: &Inside| entry.name == ".DS_Store" || is_mark(entry) || is_own(entry);
        if entries.iter().all(own) {
            Self::Own
        } else {
            Self::Mixed
        }
    }

    /// Safe with only what the tool leaves, for a folder known to be a cache.
    pub(super) fn cache(self, category: Category, evidence: &'static str) -> Detection {
        let evidence = Evidence::new(evidence);
        match self {
            Self::Own => Detection::safe(category, evidence),
            Self::Mixed | Self::Foreign => Detection::careful(category, Some(evidence)),
        }
    }

    /// The same for a folder that may be something else.
    pub(super) fn likely_cache(
        self,
        category: Category,
        evidence: &'static str,
        signs: Signs,
    ) -> Option<Detection> {
        match self {
            Self::Foreign => None,
            // It may be a folder of the user's own that a variable names.
            Self::Mixed if !signs.usual_name => None,
            Self::Own if !signs.in_place => Some(self.cache(category, evidence).into_careful()),
            Self::Own | Self::Mixed => Some(self.cache(category, evidence)),
        }
    }
}

/// What speaks for a folder being a cache, apart from its contents.
pub(super) struct Signs {
    /// It is where the tool's cache should be, and not a copy or a lookalike.
    pub(super) in_place: bool,
    /// It has the name that the tool gives it.
    pub(super) usual_name: bool,
}

impl Signs {
    pub(super) fn of(candidate: &Candidate, tool: Tool, usual_name: &str) -> Self {
        Self {
            in_place: candidate.is_app_cache() || candidate.is_named_cache(tool),
            usual_name: candidate.name() == usual_name,
        }
    }
}

/// Something directly inside a folder.
pub(super) struct Inside {
    /// With a stand-in for what isn't text.
    pub(super) name: String,
    /// Symbolic links don't count.
    pub(super) is_folder: bool,
}

/// What is directly inside a folder. `None` if it can't be read, or is a
/// symbolic link, which could lead to a server that doesn't answer.
pub(super) fn entries(folder: &Path) -> Option<Vec<Inside>> {
    if !folder.symlink_metadata().ok()?.is_dir() {
        return None;
    }
    let entries = folder.read_dir().ok()?.map(|entry| {
        let entry = entry.ok()?;
        Some(Inside {
            name: entry.file_name().to_string_lossy().into_owned(),
            is_folder: entry.file_type().ok()?.is_dir(),
        })
    });
    entries.collect()
}

/// Whether this is worth a look inside, because of its name or because a
/// variable or a link leads there.
pub(super) fn may_be(candidate: &Candidate, tool: Tool, name: &str) -> bool {
    candidate.is_folder_named(name) || candidate.is_named_cache(tool)
}
