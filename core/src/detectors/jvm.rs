use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use crate::detector::{CACHE_TAG, Candidate, Category, Detection, Detector, Evidence, is_file};
use crate::places::Tool;

/// What Gradle downloaded and worked out for all projects. The settings and
/// scripts of the user are beside this folder, never in it.
pub(super) struct GradleCaches;

impl Detector for GradleCaches {
    fn detect(&self, candidate: &Candidate) -> Option<Detection> {
        const CATEGORY: Category = Category::new("Gradle caches");
        if !candidate.is_folder_named("caches") {
            return None;
        }
        if let Some(mark) = gradle_mark(candidate) {
            return Some(Detection::safe(CATEGORY, mark));
        }
        // Before version 8.1 there was no mark.
        let in_place = candidate.path().ends_with(".gradle/caches")
            || (candidate.is_named_cache(Tool::Gradle)
                && folders_in(candidate.path()).any(|folder| is_gradles(&folder)));
        in_place.then(|| Detection::careful(CATEGORY, None))
    }
}

/// The versions of Gradle that projects asked for. Careful, as these are
/// programs, and a company may have put its own scripts in them.
pub(super) struct GradleDistributions;

impl Detector for GradleDistributions {
    fn detect(&self, candidate: &Candidate) -> Option<Detection> {
        const CATEGORY: Category = Category::new("Gradle distributions");
        if !candidate.is_folder_named("dists") {
            return None;
        }
        let mark = gradle_mark(candidate);
        let known = mark.is_some()
            || candidate.path().ends_with(".gradle/wrapper/dists")
            || (candidate.is_named_cache(Tool::Gradle)
                && folders_in(candidate.path()).any(|folder| is_gradles(&folder)));
        known.then(|| Detection::careful(CATEGORY, mark))
    }
}

/// Since version 8.1, Gradle marks its caches with a file that many tools use,
/// but says in it that it was Gradle.
fn gradle_mark(candidate: &Candidate) -> Option<Evidence> {
    let by_gradle = candidate.is_tagged_by("Gradle");
    by_gradle.then(|| Evidence::new(CACHE_TAG))
}

/// Whether Gradle gave this folder its name: `modules-2` for downloads, or one
/// for a version, such as `7.6.1` and `gradle-7.6.1-bin`.
fn is_gradles(folder: &Path) -> bool {
    let name = folder.file_name().and_then(OsStr::to_str);
    name.is_some_and(|name| {
        let is_number = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
        name == "modules-2"
            || name.starts_with("gradle-")
            || (name.contains('.') && name.split('.').all(is_number))
    })
}

/// What Maven downloaded, together with what `mvn install` put there from
/// projects on this Mac. The latter may be the only copy, so all of it is
/// careful.
pub(super) struct MavenRepository;

impl Detector for MavenRepository {
    fn detect(&self, candidate: &Candidate) -> Option<Detection> {
        const CATEGORY: Category = Category::new("Maven repository");
        if !candidate.is_folder_named("repository") && !candidate.is_named_cache(Tool::Maven) {
            return None;
        }
        // Maven notes in this file where each download came from. It downloads
        // its own plugins for any build.
        const MARK: &str = "_remote.repositories";
        let mut versions = ["org", "apache", "maven", "plugins"]
            .iter()
            .try_fold(candidate.path().to_path_buf(), |folder, name| {
                folders_in(&folder).find(|path| path.ends_with(name))
            })
            .into_iter()
            .flat_map(|plugins| folders_in(&plugins))
            .flat_map(|plugin| folders_in(&plugin));
        let mark = versions
            .any(|version| is_file(&version.join(MARK)))
            .then(|| Evidence::new(MARK));
        let known = mark.is_some() || candidate.path().ends_with(".m2/repository");
        known.then(|| Detection::careful(CATEGORY, mark))
    }
}

/// The folders directly inside `folder`, without symbolic links. None if it
/// can't be read.
fn folders_in(folder: &Path) -> impl Iterator<Item = PathBuf> + use<> {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    entries
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
}
