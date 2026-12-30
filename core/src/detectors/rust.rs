use super::contents::Contents;
use crate::detector::{CACHE_TAG, Candidate, Category, Detection, Detector, Evidence};

const MANIFEST: &str = "Cargo.toml";

/// Cargo leaves at least one of these at the top of what it builds.
const MARKS: [&str; 2] = ["CACHEDIR.TAG", ".rustc_info.json"];

/// Cargo's `target` folder.
pub(super) struct BuildOutput;

impl Detector for BuildOutput {
    fn detect(&self, candidate: &Candidate) -> Option<Detection> {
        const CATEGORY: Category = Category::new("Rust build output");
        if !candidate.is_folder_named("target") {
            return None;
        }
        // "target" is an ordinary word, so even in a Rust project it may be a
        // folder of the user's own.
        let by_cargo = MARKS.iter().any(|mark| candidate.has_file_inside(mark));
        Some(if by_cargo && candidate.has_file_beside(MANIFEST) {
            Detection::safe(CATEGORY, Evidence::new(MANIFEST)).in_project(candidate.folder())
        } else {
            Detection::careful(CATEGORY, None)
        })
    }
}

/// What Cargo downloaded for all projects. Its installed commands are
/// elsewhere, and never listed.
pub(super) struct Downloads;

impl Detector for Downloads {
    fn detect(&self, candidate: &Candidate) -> Option<Detection> {
        const CATEGORY: Category = Category::new("Cargo cache");
        let has = |name| candidate.has_folder_inside(name);
        if candidate.is_folder_named("registry") {
            let contents = Contents::of(
                candidate.path(),
                |entry| entry.name == CACHE_TAG,
                |entry| entry.is_folder && ["cache", "index", "src"].contains(&&*entry.name),
            );
            let by_cargo = has("index") && candidate.is_tagged_by("cargo");
            return by_cargo.then(|| contents.cache(CATEGORY, CACHE_TAG));
        }
        // Whole repos, which someone may have worked in.
        let by_cargo = candidate.is_folder_named("git")
            && (has("db") || has("checkouts"))
            && candidate.is_tagged_by("cargo");
        by_cargo.then(|| Detection::careful(CATEGORY, Some(Evidence::new(CACHE_TAG))))
    }
}
