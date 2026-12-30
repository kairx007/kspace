use crate::detector::{Candidate, Category, Detection, Detector, Evidence};

/// `node_modules`, whichever package manager filled it.
pub(super) struct Dependencies;

impl Detector for Dependencies {
    fn detect(&self, candidate: &Candidate) -> Option<Detection> {
        const CATEGORY: Category = Category::new("JavaScript dependencies");
        detect(candidate, "node_modules", CATEGORY, &["package.json"])
    }
}

/// What Next.js builds.
pub(super) struct NextOutput;

impl Detector for NextOutput {
    fn detect(&self, candidate: &Candidate) -> Option<Detection> {
        const CATEGORY: Category = Category::new("Next.js build output");
        // Having a configuration file is optional.
        const EVIDENCE: [&str; 5] = [
            "next.config.js",
            "next.config.mjs",
            "next.config.ts",
            "next.config.cjs",
            "package.json",
        ];
        detect(candidate, ".next", CATEGORY, &EVIDENCE)
    }
}

/// A folder called `name` is safe with any of the `evidence` beside it.
fn detect(
    candidate: &Candidate,
    name: &str,
    category: Category,
    evidence: &[&'static str],
) -> Option<Detection> {
    if !candidate.is_folder_named(name) {
        return None;
    }
    let found = evidence.iter().find(|file| candidate.has_file_beside(file));
    Some(match found {
        Some(&file) => {
            Detection::safe(category, Evidence::new(file)).in_project(candidate.folder())
        }
        None => Detection::careful(category, None),
    })
}
