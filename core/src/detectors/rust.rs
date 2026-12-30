use crate::detector::{Candidate, Category, Detection, Detector, Evidence};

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
