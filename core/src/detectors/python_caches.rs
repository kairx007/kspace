use super::contents::{Contents, Inside, Signs, may_be};
use crate::detector::{CACHE_TAG, Candidate, Category, Detection, Detector, Evidence};
use crate::places::{Tool, is_version};

/// What pip downloaded and built.
pub(super) struct PipCache;

impl Detector for PipCache {
    fn detect(&self, candidate: &Candidate) -> Option<Detection> {
        const CATEGORY: Category = Category::new("pip cache");
        if !may_be(candidate, Tool::Pip, "pip") {
            return None;
        }
        const MARK: &str = "http-v2";
        const OTHERS: [&str; 4] = ["http", "wheels", "selfcheck", "selfcheck.json"];
        let contents = Contents::of(
            candidate.path(),
            |entry| entry.is_folder && entry.name == MARK,
            |entry| OTHERS.contains(&&*entry.name),
        );
        contents.likely_cache(CATEGORY, MARK, Signs::of(candidate, Tool::Pip, "pip"))
    }
}

/// What uv downloaded and built, always careful: with some settings, the
/// environments of projects are in here, or have links to it.
pub(super) struct UvCache;

impl Detector for UvCache {
    fn detect(&self, candidate: &Candidate) -> Option<Detection> {
        const CATEGORY: Category = Category::new("uv cache");
        // Its place has often been changed, so any name will do.
        if !candidate.has_file_inside(CACHE_TAG) {
            return None;
        }
        // Installed Pythons and tools don't belong in here, but a variable can
        // name a folder that has them.
        let is_own = |entry: &Inside| entry.name.starts_with('.') || entry.name == CACHE_TAG;
        let contents = Contents::of(
            candidate.path(),
            |entry| entry.is_folder && is_bucket(&entry.name),
            is_own,
        );
        (contents == Contents::Own)
            .then(|| Detection::careful(CATEGORY, Some(Evidence::new(CACHE_TAG))))
    }
}

/// Whether this is one of uv's folders, such as `wheels-v6`.
fn is_bucket(name: &str) -> bool {
    const BUCKETS: [&str; 15] = [
        "archive",
        "archive-metadata",
        "binaries",
        "builds",
        "built-wheels",
        "environments",
        "files",
        "flat-index",
        "git",
        "interpreter",
        "osv",
        "python",
        "sdists",
        "simple",
        "wheels",
    ];
    let parts = name.rsplit_once('-');
    parts.is_some_and(|(bucket, version)| BUCKETS.contains(&bucket) && is_version(version.as_ref()))
}
