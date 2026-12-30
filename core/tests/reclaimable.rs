//! What a caller of `core` sees of Reclaimable items and levels, whoever
//! reports them.

use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};

use kspace_core::{
    Candidate, Category, Detection, Detector, EntryId, EntryKind, Evidence, Level, NewEntry,
    Protection, Reclaimable, Reporter, Scan, ScanState, sample,
};

const GB: u64 = 1_000_000_000;
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
const OUTPUT: Category = Category::new("Build output");

fn update_fully(scan: &mut Scan) {
    while scan.update() {}
}

fn pretend() -> (Scan, Reporter) {
    Scan::channel(Path::new("/pretend"), 0)
}

fn entry(name: &str, kind: EntryKind, size: u64) -> NewEntry {
    NewEntry {
        name: name.into(),
        kind,
        size,
        cloud_only: false,
        identity: None,
    }
}

fn add_folder(reporter: &Reporter, inside: EntryId, name: &str) -> EntryId {
    reporter.entries(inside, vec![entry(name, EntryKind::Folder, 0)])[0]
}

fn add_file(reporter: &Reporter, inside: EntryId, size: u64) {
    reporter.entries(inside, vec![entry("file", EntryKind::File, size)]);
}

fn safe() -> Detection {
    Detection::safe(OUTPUT, Evidence::new("build.toml"))
}

fn ids(scan: &Scan) -> Vec<EntryId> {
    scan.reclaimable().map(|item| item.entry.id).collect()
}

fn item<'a>(scan: &'a Scan, path: &str) -> Reclaimable<'a> {
    scan.reclaimable()
        .find(|item| item.path() == Path::new(path))
        .unwrap_or_else(|| panic!("{path} is not reclaimable"))
}

#[test]
fn protected_is_the_strictest_level_and_safe_the_least() {
    assert!(Level::Safe < Level::Careful);
    assert!(Level::Careful < Level::Protected);
}

/// Everything there is to a category that `core` has never heard of.
struct ZigOutput;

impl Detector for ZigOutput {
    fn detect(&self, candidate: &Candidate) -> Option<Detection> {
        const CATEGORY: Category = Category::new("Zig build output");
        if candidate.name() != "zig-out" || candidate.kind() != EntryKind::Folder {
            return None;
        }
        if !candidate.has_file_beside("build.zig") {
            return Some(Detection::careful(CATEGORY, None));
        }
        Some(Detection::safe(CATEGORY, Evidence::new("build.zig")).in_project(candidate.folder()))
    }
}

#[test]
fn a_new_category_needs_only_a_detector() {
    let temp = tempfile::tempdir().unwrap();
    for folder in ["game/zig-out", "lookalike/zig-out", "lookalike/build.zig"] {
        fs::create_dir_all(temp.path().join(folder)).unwrap();
    }
    fs::write(temp.path().join("game/build.zig"), "").unwrap();
    let (mut scan, reporter) = Scan::channel(temp.path(), 0);
    for project in ["game", "lookalike"] {
        let path = temp.path().join(project).join("zig-out");
        let folder = add_folder(&reporter, EntryId::ROOT, project);
        let output = add_folder(&reporter, folder, "zig-out");
        reporter.detected(
            output,
            ZigOutput
                .detect(&Candidate::new(&path, EntryKind::Folder))
                .unwrap(),
        );
    }
    update_fully(&mut scan);

    let found: Vec<_> = scan.reclaimable().collect();
    assert_eq!(found.len(), 2);
    assert_eq!(found[0].category.name(), "Zig build output");
    assert_eq!(found[0].level, Level::Safe);
    assert_eq!(found[0].evidence.unwrap().to_string(), "build.zig");
    assert_eq!(found[0].project, Some(&*temp.path().join("game")));
    // A folder of the right name is no evidence.
    assert_eq!(found[1].category, found[0].category);
    assert_eq!(found[1].level, Level::Careful);
    assert_eq!(found[1].evidence, None);
    assert_eq!(found[1].project, None);
    let output = temp.path().join("game/zig-out");
    let link = Candidate::new(&output, EntryKind::SymbolicLink);
    assert!(ZigOutput.detect(&link).is_none());
}

#[test]
fn an_item_grows_with_the_scan_and_its_age_can_come_later() {
    let (mut scan, reporter) = pretend();
    let output = add_folder(&reporter, EntryId::ROOT, "output");
    reporter.detected(output, safe());
    update_fully(&mut scan);
    let before = item(&scan, "/pretend/output");
    assert_eq!((before.entry.size, before.entry.finished), (0, false));
    assert_eq!(before.modified, None);

    let early = SystemTime::UNIX_EPOCH + DAY;
    add_file(&reporter, output, GB);
    reporter.folder_done(output);
    for time in [early, early + DAY, early] {
        reporter.modified(output, time);
    }
    update_fully(&mut scan);

    let after = item(&scan, "/pretend/output");
    assert_eq!((after.entry.size, after.entry.finished), (GB, true));
    assert_eq!(after.modified, Some(early + DAY), "the latest counts");
}

#[test]
fn an_item_reported_again_changes_level_but_keeps_its_age() {
    let (mut scan, reporter) = pretend();
    let output = add_folder(&reporter, EntryId::ROOT, "output");
    reporter.detected(output, safe());
    reporter.modified(output, SystemTime::UNIX_EPOCH);
    reporter.detected(output, safe().into_careful());
    update_fully(&mut scan);

    assert_eq!(ids(&scan), [output]);
    let output = item(&scan, "/pretend/output");
    assert_eq!(output.level, Level::Careful);
    assert!(output.evidence.is_some());
    assert_eq!(output.modified, Some(SystemTime::UNIX_EPOCH));
}

#[test]
fn only_the_outermost_of_nested_items_is_listed() {
    for outer_first in [true, false] {
        let (mut scan, reporter) = pretend();
        let outer = add_folder(&reporter, EntryId::ROOT, "outer");
        let between = add_folder(&reporter, outer, "between");
        let inner = add_folder(&reporter, between, "inner");
        let beside = add_folder(&reporter, EntryId::ROOT, "beside");
        add_file(&reporter, inner, GB);
        let order = if outer_first {
            [outer, inner, beside]
        } else {
            [beside, inner, outer]
        };
        for id in order {
            reporter.detected(id, safe());
        }
        // Too late to matter, as the item isn't listed.
        reporter.modified(inner, SystemTime::UNIX_EPOCH);
        update_fully(&mut scan);

        assert_eq!(ids(&scan), [outer, beside]);
        let total: u64 = scan.reclaimable().map(|item| item.entry.size).sum();
        assert_eq!(total, GB);
        assert_eq!(scan.level(inner), Level::Careful);
    }
}

#[test]
fn every_entry_has_a_level() {
    let (mut scan, reporter) = pretend();
    reporter.protected(EntryId::ROOT, Protection::Itself);
    let system = add_folder(&reporter, EntryId::ROOT, "System");
    reporter.protected(system, Protection::WithContents);
    let library = add_folder(&reporter, system, "Library");
    let ordinary = add_folder(&reporter, EntryId::ROOT, "ordinary");
    let output = add_folder(&reporter, ordinary, "output");
    reporter.detected(output, safe());
    update_fully(&mut scan);

    assert_eq!(scan.level(EntryId::ROOT), Level::Protected);
    assert_eq!(scan.level(system), Level::Protected);
    assert_eq!(scan.level(library), Level::Protected);
    assert_eq!(scan.level(ordinary), Level::Careful);
    assert_eq!(scan.level(output), Level::Safe);
}

#[test]
fn nothing_protected_is_reclaimable_whichever_is_reported_first() {
    for protected_first in [true, false] {
        let (mut scan, reporter) = pretend();
        let system = add_folder(&reporter, EntryId::ROOT, "System");
        let inside = add_folder(&reporter, system, "inside");
        let home = add_folder(&reporter, EntryId::ROOT, "home");
        let output = add_folder(&reporter, home, "output");
        let protect = || {
            reporter.protected(system, Protection::WithContents);
            reporter.protected(home, Protection::Itself);
        };
        if protected_first {
            protect();
        }
        for id in [inside, output] {
            reporter.detected(id, safe());
        }
        if !protected_first {
            protect();
        }
        reporter.detected(home, safe());
        update_fully(&mut scan);

        assert_eq!(ids(&scan), [output]);
        assert_eq!(scan.level(inside), Level::Protected);
        assert_eq!(scan.level(home), Level::Protected);
    }
}

#[test]
fn an_item_holding_something_protected_is_not_reclaimable() {
    for protected_first in [true, false] {
        let (mut scan, reporter) = pretend();
        let output = add_folder(&reporter, EntryId::ROOT, "output");
        let inside = add_folder(&reporter, output, "inside");
        if protected_first {
            reporter.protected(inside, Protection::Itself);
        }
        reporter.detected(output, safe());
        if !protected_first {
            reporter.protected(inside, Protection::Itself);
        }
        update_fully(&mut scan);

        assert_eq!(ids(&scan), []);
        assert_eq!(scan.level(output), Level::Careful);
    }
}

#[test]
fn the_wider_protection_wins() {
    let (mut scan, reporter) = pretend();
    let system = add_folder(&reporter, EntryId::ROOT, "System");
    let inside = add_folder(&reporter, system, "inside");
    reporter.protected(system, Protection::WithContents);
    reporter.protected(system, Protection::Itself);
    update_fully(&mut scan);

    assert_eq!(scan.level(inside), Level::Protected);
}

#[test]
fn a_scan_can_hold_locations_that_are_far_apart() {
    let (mut scan, reporter) = Scan::channel(Path::new("/"), 0);
    for path in ["/Users/sam/.npm", "/opt/cache"] {
        let cache = add_folder(&reporter, EntryId::ROOT, path);
        reporter.detected(cache, safe());
    }
    update_fully(&mut scan);

    assert_eq!(item(&scan, "/Users/sam/.npm").project, None);
    assert_eq!(item(&scan, "/opt/cache").project, None);
}

#[test]
fn sample_covers_categories_levels_and_ages() {
    let mut scan = sample::reclaimable();
    scan.wait();
    assert_eq!(scan.state(), ScanState::Finished);

    let list: Vec<_> = scan
        .reclaimable()
        .map(|item| {
            let days = item
                .modified
                .map(|time| sample::now().duration_since(time).unwrap().as_secs() / 86_400);
            (
                item.path().to_str().unwrap().to_owned(),
                item.category.name(),
                item.level,
                item.entry.size / 100_000_000,
                days,
            )
        })
        .collect();
    let expected = [
        (
            "Library/Caches/Homebrew",
            "Homebrew downloads",
            Level::Safe,
            21,
            Some(45),
        ),
        (
            "Library/Caches/com.example.player",
            "App caches",
            Level::Careful,
            7,
            None,
        ),
        (
            "projects/shop/node_modules",
            "JavaScript dependencies",
            Level::Safe,
            12,
            Some(0),
        ),
        (
            "projects/shop/.next",
            "Next.js build output",
            Level::Safe,
            4,
            Some(0),
        ),
        (
            "projects/engine/target",
            "Rust build output",
            Level::Safe,
            50,
            Some(3),
        ),
        (
            "projects/old-blog/node_modules",
            "JavaScript dependencies",
            Level::Safe,
            8,
            Some(400),
        ),
        (
            "projects/notebooks/.venv",
            "Python environments",
            Level::Careful,
            6,
            Some(30),
        ),
        (
            "projects/archive/target",
            "Rust build output",
            Level::Careful,
            30,
            Some(900),
        ),
    ];
    let expected = expected.map(|(path, category, level, size, days)| {
        (format!("/sample/sam/{path}"), category, level, size, days)
    });
    let mut sorted = list.clone();
    sorted.sort();
    let mut expected = expected.to_vec();
    expected.sort();
    assert_eq!(sorted, expected);

    let shop = item(&scan, "/sample/sam/projects/shop/node_modules");
    assert_eq!(shop.evidence.unwrap().to_string(), "package.json");
    assert_eq!(shop.project, Some(Path::new("/sample/sam/projects/shop")));
    let homebrew = item(&scan, "/sample/sam/Library/Caches/Homebrew");
    assert_eq!(homebrew.project, None);
    assert!(homebrew.evidence.is_some());
    let archive = item(&scan, "/sample/sam/projects/archive/target");
    assert_eq!(archive.evidence, None);

    // The home folder is Protected, but that says nothing about its contents.
    assert_eq!(scan.level(EntryId::ROOT), Level::Protected);
    let projects = scan
        .tree()
        .children(EntryId::ROOT)
        .find(|entry| entry.name == "projects")
        .unwrap();
    assert_eq!(scan.level(projects.id), Level::Careful);
}

#[test]
fn unfinished_sample_has_an_item_that_can_grow() {
    let (mut scan, reporter) = sample::reclaimable_unfinished();
    update_fully(&mut scan);
    assert_eq!(scan.state(), ScanState::Running);
    assert!(
        item(&scan, "/sample/sam/projects/shop/node_modules")
            .entry
            .finished
    );
    let target = item(&scan, "/sample/sam/projects/engine/target");
    assert!(!target.entry.finished);
    assert_eq!(target.modified, None);
    let (id, before) = (target.entry.id, target.entry.size);

    add_file(&reporter, id, GB);
    reporter.modified(id, sample::now());
    update_fully(&mut scan);

    let target = item(&scan, "/sample/sam/projects/engine/target");
    assert_eq!(target.entry.size, before + GB);
    assert_eq!(target.modified, Some(sample::now()));
}
