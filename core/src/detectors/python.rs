use std::ffi::OsStr;
use std::fs::DirEntry;
use std::path::Path;

use crate::detector::{Candidate, Category, Detection, Detector, Evidence, is_file};

/// Any of these makes a folder a Python project.
const PROJECT_FILES: [&str; 5] = [
    "pyproject.toml",
    "setup.py",
    "setup.cfg",
    "requirements.txt",
    "Pipfile",
];

/// `__pycache__`, where Python keeps what it compiled.
pub(super) struct Bytecode;

impl Detector for Bytecode {
    fn detect(&self, candidate: &Candidate) -> Option<Detection> {
        const CATEGORY: Category = Category::new("Python bytecode");
        if !candidate.is_folder_named("__pycache__") || is_in_python(candidate.path()) {
            return None;
        }
        // Without a project it may belong to an installed program.
        let project = || {
            for folder in candidate.folder().ancestors() {
                let mut files = PROJECT_FILES.iter();
                if let Some(&file) = files.find(|file| is_file(&folder.join(file))) {
                    return Some((folder, file));
                }
                // A repo is not part of a project around it.
                if folder.join(".git").symlink_metadata().is_ok() {
                    break;
                }
            }
            None
        };
        let found = candidate
            .holds_only(|entry| has_source(entry, candidate.folder()))
            .then(project)
            .flatten();
        Some(match found {
            Some((folder, file)) => {
                Detection::safe(CATEGORY, Evidence::new(file)).in_project(folder)
            }
            None => Detection::careful(CATEGORY, None),
        })
    }
}

/// Whether `path` is part of an installed Python or of a virtual environment,
/// which keep their modules in a folder such as `lib/python3.12`.
fn is_in_python(path: &Path) -> bool {
    path.ancestors().any(|folder| {
        let name = folder.file_name().and_then(OsStr::to_str);
        let version = name.and_then(|name| name.strip_prefix("python"));
        version.is_some_and(|version| version.starts_with(|c: char| c.is_ascii_digit()))
            && folder
                .parent()
                .is_some_and(|around| around.ends_with("lib"))
    })
}

/// Whether this is a compiled file with its source beside the folder. If the
/// source is gone, the compiled file may be all that is left of someone's work.
fn has_source(compiled: &DirEntry, folder: &Path) -> bool {
    let name = compiled.file_name();
    let Some(module) = name.to_str().and_then(module) else {
        return false;
    };
    compiled.file_type().is_ok_and(|kind| kind.is_file())
        && is_file(&folder.join(format!("{module}.py")))
}

/// `a` for `a.cpython-312.opt-1.pyc`. Between the two is which Python compiled
/// it, and how.
fn module(compiled: &str) -> Option<&str> {
    let name = compiled.strip_suffix(".pyc")?;
    let mut tags = [".cpython-", ".pypy"].iter();
    tags.find_map(|tag| name.rfind(tag)).map(|end| &name[..end])
}

/// A folder with a Python of its own and the packages installed for it. Always
/// careful, as nothing tells whether all of them can be installed again.
pub(super) struct VirtualEnvironment;

impl Detector for VirtualEnvironment {
    fn detect(&self, candidate: &Candidate) -> Option<Detection> {
        const CATEGORY: Category = Category::new("Python virtual environments");
        const MARK: &str = "pyvenv.cfg";
        let by_name = candidate.is_folder_named(".venv");
        // Such as `.venv-3.12`.
        let similar = || {
            let name = candidate.name();
            name == "venv" || name == "env" || name.as_encoded_bytes().starts_with(b".venv")
        };
        if !by_name && !similar() {
            return None;
        }
        if candidate.has_file_inside(MARK) {
            let detection = Detection::careful(CATEGORY, Some(Evidence::new(MARK)));
            return Some(detection.in_project(candidate.folder()));
        }
        by_name.then(|| Detection::careful(CATEGORY, None))
    }
}
