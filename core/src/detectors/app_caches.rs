use crate::detector::{Candidate, Category, Detection, Detector, Evidence};
use crate::tree::EntryKind;

/// Whatever is directly inside a general cache folder, such as
/// `~/Library/Caches`. Programs keep there what they like, and not all of it
/// can be made again.
pub(super) struct AppCache;

impl Detector for AppCache {
    fn detect(&self, candidate: &Candidate) -> Option<Detection> {
        const CATEGORY: Category = Category::new("App caches");
        // Left by the Finder, and by Bun and Homebrew, whose caches are deeper
        // inside. Homebrew also puts installed files there.
        const NOT_APPS: [&str; 3] = [".DS_Store", ".bun", "Homebrew"];
        let is_app = matches!(candidate.kind(), EntryKind::Folder | EntryKind::File)
            && candidate.is_app_cache()
            && !NOT_APPS.iter().any(|name| candidate.name() == *name);
        let evidence = Evidence::new("in a cache folder");
        is_app.then(|| Detection::careful(CATEGORY, Some(evidence)))
    }
}
