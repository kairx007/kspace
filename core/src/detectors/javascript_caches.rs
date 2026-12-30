use std::collections::HashSet;
use std::path::Path;

use super::contents::{Contents, Inside, Signs, entries, may_be};
use crate::detector::{Candidate, Category, Detection, Detector, Evidence};
use crate::places::{Tool, is_version};

const NPM: Category = Category::new("npm cache");
const PNPM: Category = Category::new("pnpm cache");
const YARN: Category = Category::new("Yarn cache");
const BUN: Category = Category::new("Bun cache");

/// What npm downloaded, and what `npx` installed to run it.
pub(super) struct NpmCache;

impl Detector for NpmCache {
    fn detect(&self, candidate: &Candidate) -> Option<Detection> {
        const DOWNLOADS: &str = "_cacache";
        const INDEX: &str = "index-v5";
        if candidate.is_folder_named(DOWNLOADS) {
            if !candidate.has_folder_inside(INDEX) || !candidate.has_folder_inside("content-v2") {
                return Some(Detection::careful(NPM, None));
            }
            let contents = Contents::of(
                candidate.path(),
                |entry| entry.name.starts_with("index-v") || entry.name.starts_with("content-v"),
                |entry| entry.name == "tmp" || entry.name == "_lastverified",
            );
            return Some(contents.cache(NPM, INDEX));
        }
        // Careful because programs are run from here, and may keep files here.
        candidate.is_folder_named("_npx").then(|| {
            let downloads = candidate.path().with_file_name(DOWNLOADS);
            let is_there = entries(&downloads).is_some();
            let evidence = is_there.then(|| Evidence::new(DOWNLOADS));
            Detection::careful(NPM, evidence)
        })
    }
}

/// One version of pnpm's store, which holds the packages of all projects.
pub(super) struct PnpmStore;

impl Detector for PnpmStore {
    fn detect(&self, candidate: &Candidate) -> Option<Detection> {
        const FILES: &str = "files";
        if !is_version(candidate.name()) || !candidate.has_folder_inside(FILES) {
            return None;
        }
        // Many things have versions, and files in them. The store's are by hash.
        let is_hash = |entry: &Inside| entry.is_folder && is_hex(&entry.name, 2);
        if Contents::of(&candidate.path().join(FILES), is_hash, |_| false) != Contents::Own {
            return None;
        }
        // Projects have hard links to the files, or copies, and keep those. But
        // of the packages in "links" they only have symbolic links.
        let contents = Contents::of(
            candidate.path(),
            |entry| entry.name == "index" || entry.name.starts_with("index.db"),
            |entry| {
                entry.name.starts_with('.') || [FILES, "projects", "tmp"].contains(&&*entry.name)
            },
        );
        Some(contents.cache(PNPM, "files by hash"))
    }
}

/// What pnpm knows about packages, and what `pnpm dlx` installed to run it.
pub(super) struct PnpmMetadata;

impl Detector for PnpmMetadata {
    fn detect(&self, candidate: &Candidate) -> Option<Detection> {
        const PROGRAMS: &str = "dlx";
        if !may_be(candidate, Tool::Pnpm, "pnpm") {
            return None;
        }
        let has_only_metadata = |entry: &Inside| {
            is_version(entry.name.as_ref())
                && Contents::of(&candidate.path().join(&entry.name), is_metadata, |_| false)
                    == Contents::Own
        };
        let contents = Contents::of(
            candidate.path(),
            |entry| is_metadata(entry) || has_only_metadata(entry),
            |entry| ["lockfile-verified.jsonl", PROGRAMS].contains(&&*entry.name),
        );
        let detection =
            contents.likely_cache(PNPM, "metadata", Signs::of(candidate, Tool::Pnpm, "pnpm"));
        careful_with(candidate, PROGRAMS, detection)
    }
}

/// Such as `metadata-v1.3` and `metadata-full-filtered`. Not the private
/// metadata, which is kept even by pnpm's own cleaning.
fn is_metadata(entry: &Inside) -> bool {
    let mut parts = entry.name.split('-');
    entry.is_folder
        && parts.next() == Some("metadata")
        && parts.all(|part| {
            let version = part.strip_prefix('v');
            ["ff", "filtered", "full"].contains(&part)
                || version.is_some_and(|v| v.starts_with(|c: char| c.is_ascii_digit()))
        })
}

/// The same detection, but careful if the candidate holds a folder of this
/// name.
fn careful_with(
    candidate: &Candidate,
    folder: &str,
    detection: Option<Detection>,
) -> Option<Detection> {
    if candidate.has_folder_inside(folder) {
        detection.map(Detection::into_careful)
    } else {
        detection
    }
}

/// What Yarn 1 downloaded: a folder for each version of its format, or the
/// folder holding those.
pub(super) struct YarnCache;

impl Detector for YarnCache {
    fn detect(&self, candidate: &Candidate) -> Option<Detection> {
        const EVIDENCE: &str = "npm packages";
        if is_version(candidate.name()) && candidate.has_folder_inside(".tmp") {
            return yarn_packages(candidate.path()).likely_cache(
                YARN,
                EVIDENCE,
                Signs::of(candidate, Tool::Yarn, "Yarn"),
            );
        }
        if !candidate.is_folder_named("Yarn") && !candidate.is_folder_named("yarn") {
            return None;
        }
        let is_packages = |entry: &Inside| {
            is_version(entry.name.as_ref())
                && yarn_packages(&candidate.path().join(&entry.name)) == Contents::Own
        };
        let contents = Contents::of(candidate.path(), is_packages, |_| false);
        let signs = Signs {
            usual_name: true,
            ..Signs::of(candidate, Tool::Yarn, "Yarn")
        };
        contents.likely_cache(YARN, EVIDENCE, signs)
    }
}

/// Packages are in folders such as `npm-left-pad-1.3.0-5b8a3a7765-integrity`.
fn yarn_packages(folder: &Path) -> Contents {
    Contents::of(
        folder,
        |entry| {
            entry.is_folder && (entry.name.starts_with("npm-") || entry.name.starts_with("yarn-"))
        },
        |entry| entry.name.starts_with("unknown-") || entry.name == ".tmp",
    )
}

/// What later versions of Yarn downloaded, always careful: with Plug'n'Play,
/// projects run right from the archives in here.
pub(super) struct YarnArchives;

impl Detector for YarnArchives {
    fn detect(&self, candidate: &Candidate) -> Option<Detection> {
        let global = candidate.folder().file_name().unwrap_or_default();
        let is_usual = candidate.is_folder_named("cache") && (global == "berry" || global == "zpm");
        if !is_usual && !candidate.is_named_cache(Tool::Yarn) {
            return None;
        }
        let contents = Contents::of(
            candidate.path(),
            |entry| entry.name.ends_with(".zip"),
            // Yarn 1 can have been told to use the same folder.
            |entry| entry.name == ".gitignore" || is_version(entry.name.as_ref()),
        );
        let is_cache = contents == Contents::Own || (is_usual && contents == Contents::Mixed);
        is_cache.then(|| Detection::careful(YARN, Some(Evidence::new("package archives"))))
    }
}

/// What Bun downloaded.
pub(super) struct BunCache;

impl Detector for BunCache {
    fn detect(&self, candidate: &Candidate) -> Option<Detection> {
        const PACKAGES_IN_USE: &str = "links";
        let is_usual =
            candidate.is_folder_named("cache") && candidate.path().ends_with(".bun/install/cache");
        if !is_usual && !candidate.is_named_cache(Tool::Bun) {
            return None;
        }
        let contents = bun_packages(candidate.path(), |entry| {
            let repo = entry.name.strip_suffix(".git");
            let is_scope = || {
                let scope = candidate.path().join(&entry.name);
                entry.name.starts_with('@') && bun_packages(&scope, |_| false) == Contents::Own
            };
            entry.is_folder
                && ([".tmp", PACKAGES_IN_USE].contains(&&*entry.name)
                    || repo.is_some_and(|hash| is_hex(hash, 16))
                    || is_scope())
        });
        let signs = Signs {
            in_place: true,
            usual_name: is_usual,
        };
        let detection = contents.likely_cache(BUN, "downloaded packages", signs);
        // With the global store turned on, projects have symbolic links to it.
        careful_with(candidate, PACKAGES_IN_USE, detection)
    }
}

/// Packages are in folders such as `left-pad@1.3.0@@@1`, or start with a mark
/// if they aren't from a registry. For each there can be a folder with only its
/// name, which has links to all versions.
fn bun_packages(folder: &Path, is_other: impl Fn(&Inside) -> bool) -> Contents {
    let is_package = |entry: &Inside| {
        let marks = ["@G@", "@GH@", "@T@"];
        let version = entry.name.split_once("@@@").map(|(package, _)| package);
        entry.is_folder
            && (marks.iter().any(|mark| entry.name.starts_with(mark))
                || version.is_some_and(|package| package.contains('@')))
    };
    let all = entries(folder).unwrap_or_default();
    let packages: HashSet<_> = all
        .iter()
        .filter(|entry| is_package(entry))
        .filter_map(|entry| entry.name.split_once('@'))
        .map(|(package, _)| package)
        .collect();
    let has_links = |entry: &Inside| {
        packages.contains(&*entry.name)
            && entries(&folder.join(&entry.name))
                .is_some_and(|links| links.iter().all(|link| link.name.contains("@@@")))
    };
    Contents::of(
        folder,
        |entry| is_package(entry) || is_manifest(entry),
        |entry| has_links(entry) || is_other(entry),
    )
}

/// Whether this is what Bun keeps about one package, in a file such as
/// `0a4a581eaed68952.npm`.
fn is_manifest(entry: &Inside) -> bool {
    let hash = entry.name.strip_suffix(".npm");
    !entry.is_folder && hash.is_some_and(|hash| is_hex(hash, 16))
}

fn is_hex(text: &str, length: usize) -> bool {
    text.len() == length && text.bytes().all(|digit| digit.is_ascii_hexdigit())
}
