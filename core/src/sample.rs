//! Made-up scans for building and testing an interface without a real disk.
//! They behave like real ones: nothing shows until the caller takes in results.

mod deletion;

use std::path::Path;
use std::time::{Duration, SystemTime};

use crate::{
    Category, Cause, Detection, DiskKind, EntryId, EntryKind, Evidence, MacUsage, NewEntry,
    Protection, Reporter, Scan, Unreadable,
};

pub use deletion::deleter;

const KB: u64 = 1_000;
const MB: u64 = 1_000 * KB;
const GB: u64 = 1_000 * MB;

const HOUR: Duration = Duration::from_secs(60 * 60);
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

const JAVASCRIPT: Category = Category::new("JavaScript dependencies");
const NEXT: Category = Category::new("Next.js build output");
const RUST: Category = Category::new("Rust build output");
const PYTHON: Category = Category::new("Python environments");
const HOMEBREW: Category = Category::new("Homebrew downloads");
const APP_CACHES: Category = Category::new("App caches");

/// A finished scan of an ordinary folder, holding every kind of entry but
/// skipped disks.
pub fn folder() -> Scan {
    let (scan, reporter) = Scan::channel(Path::new("/sample/projects"), 0);
    report(&reporter, EntryId::ROOT, projects(End::Done));
    reporter.folder_done(EntryId::ROOT);
    reporter.finish(None);
    scan
}

/// A scan that has read `shop` but is still inside `engine`. Use the reporter
/// to make more results arrive. The scan fails if the reporter is dropped.
pub fn unfinished() -> (Scan, Reporter) {
    let (scan, reporter) = Scan::channel(Path::new("/sample/projects"), 0);
    report(&reporter, EntryId::ROOT, projects(End::StillScanning));
    (scan, reporter)
}

/// A finished scan of a whole Mac, with 40 GB unaccounted for.
pub fn whole_mac() -> Scan {
    let (scan, reporter) = Scan::channel(Path::new("/"), 0);
    report(
        &reporter,
        EntryId::ROOT,
        vec![
            folder_of(
                "Applications",
                vec![folder_of("Xcode.app", vec![file("Xcode", 30 * GB)])],
            ),
            folder_of("Library", vec![file("Caches.db", 10 * GB)]),
            folder_of(
                "System",
                vec![
                    file("Library.dylib", 15 * GB),
                    folder_of(
                        "Volumes",
                        ["Hardware", "Preboot", "VM"]
                            .map(|name| {
                                entry(name, EntryKind::SkippedDisk(DiskKind::SystemVolume), 0)
                            })
                            .into(),
                    ),
                ],
            ),
            folder_of(
                "Users",
                vec![folder_of(
                    "sam",
                    vec![
                        folder_of(
                            "Library",
                            vec![
                                unreadable("Mail", Unreadable::PrivacyProtection),
                                unreadable("Messages", Unreadable::PrivacyProtection),
                            ],
                        ),
                        folder_of("projects", vec![file("disk.img", 105 * GB)]),
                    ],
                )],
            ),
            folder_of(
                "Volumes",
                vec![
                    entry("Backup", EntryKind::SkippedDisk(DiskKind::External), 0),
                    entry("Team Share", EntryKind::SkippedDisk(DiskKind::Network), 0),
                    entry("Installer", EntryKind::SkippedDisk(DiskKind::DiskImage), 0),
                ],
            ),
            folder_of(
                "private",
                vec![unreadable("secrets", Unreadable::Permission)],
            ),
        ],
    );
    reporter.folder_done(EntryId::ROOT);
    reporter.finish(Some(MacUsage {
        used: 200 * GB,
        causes: vec![
            Cause::Snapshots { count: 3 },
            Cause::SystemVolume {
                name: "Preboot".into(),
                size: 8 * GB,
                path: Some("/System/Volumes/Preboot".into()),
            },
            Cause::SystemVolume {
                name: "VM".into(),
                size: 4 * GB,
                path: Some("/System/Volumes/VM".into()),
            },
        ],
    }));
    scan
}

/// The time that ages in the reclaimable samples are relative to. It never
/// changes, so neither do the ages.
pub fn now() -> SystemTime {
    SystemTime::UNIX_EPOCH + 20_000 * DAY
}

/// A finished scan of a home folder with reclaimable items of several
/// categories, last modified between two hours and 900 days before [`now`].
/// Some have no project, some have no evidence, and one has no known age.
pub fn reclaimable() -> Scan {
    let (scan, reporter) = Scan::channel(Path::new("/sample/sam"), 0);
    reporter.protected(EntryId::ROOT, Protection::Itself);
    report(&reporter, EntryId::ROOT, home(End::Done));
    reporter.folder_done(EntryId::ROOT);
    reporter.finish(None);
    scan
}

/// Like [`reclaimable`], but still inside `projects/engine/target`, whose age
/// isn't known yet. Use the reporter to make more results arrive. The scan
/// fails if the reporter is dropped.
pub fn reclaimable_unfinished() -> (Scan, Reporter) {
    let (scan, reporter) = Scan::channel(Path::new("/sample/sam"), 0);
    reporter.protected(EntryId::ROOT, Protection::Itself);
    report(&reporter, EntryId::ROOT, home(End::StillScanning));
    (scan, reporter)
}

/// An entry with what is inside it and, for a folder, how its scan ended.
struct Item {
    entry: NewEntry,
    inside: Vec<Item>,
    end: End,
    protection: Option<Protection>,
    detection: Option<Detection>,
    modified: Option<SystemTime>,
}

impl Item {
    fn detected(self, detection: Detection) -> Self {
        Self {
            detection: Some(detection),
            ..self
        }
    }

    /// Sets how long before [`now`] the item or its project was modified.
    fn modified(self, age: Duration) -> Self {
        Self {
            modified: Some(now() - age),
            ..self
        }
    }
}

enum End {
    Done,
    Unreadable(Unreadable),
    StillScanning,
}

fn projects(engine: End) -> Vec<Item> {
    vec![
        folder_of(
            "shop",
            vec![
                file("package.json", 4 * KB),
                folder_of(
                    "node_modules",
                    vec![
                        folder_of("react", vec![file("index.js", 300 * MB)]),
                        folder_of("typescript", vec![file("tsc.js", 900 * MB)]),
                    ],
                ),
            ],
        ),
        Item {
            end: engine,
            ..folder_of(
                "engine",
                vec![
                    file("Cargo.toml", 4 * KB),
                    folder_of("target", vec![file("engine", 5 * GB)]),
                ],
            )
        },
        folder_of(
            "client-work",
            vec![
                file("brief.pdf", 12 * MB),
                unreadable("locked", Unreadable::Permission),
            ],
        ),
        folder_of("empty", vec![]),
        Item {
            entry: NewEntry {
                name: "demo.mov".into(),
                kind: EntryKind::File,
                size: 0,
                cloud_only: true,
                identity: None,
            },
            ..file("demo.mov", 0)
        },
        entry("current", EntryKind::SymbolicLink, 0),
        entry("dev.sock", EntryKind::Other, 0),
        file("notes.txt", 8 * KB),
    ]
}

/// The contents of a home folder. `target` says how the scan of the engine
/// project's build output ended.
fn home(target: End) -> Vec<Item> {
    let mut engine_target = folder_of("target", vec![file("engine", 5 * GB)]).detected(in_project(
        "engine",
        RUST,
        "Cargo.toml",
    ));
    if matches!(target, End::Done) {
        engine_target = engine_target.modified(3 * DAY);
    }
    engine_target.end = target;
    vec![
        Item {
            protection: Some(Protection::Itself),
            ..folder_of(
                "Library",
                vec![
                    folder_of(
                        "Caches",
                        vec![
                            folder_of(
                                "Homebrew",
                                vec![folder_of("downloads", vec![file("git.tar.gz", 2_100 * MB)])],
                            )
                            .detected(Detection::safe(HOMEBREW, Evidence::new("downloads")))
                            .modified(45 * DAY),
                            folder_of("com.example.player", vec![file("songs.db", 700 * MB)])
                                .detected(Detection::careful(APP_CACHES, None)),
                        ],
                    ),
                    Item {
                        protection: Some(Protection::WithContents),
                        ..folder_of("Keychains", vec![file("login.keychain-db", MB)])
                    },
                ],
            )
        },
        folder_of(
            "projects",
            vec![
                folder_of(
                    "shop",
                    vec![
                        file("package.json", 4 * KB),
                        folder_of("node_modules", vec![file("react.js", 1_200 * MB)])
                            .detected(in_project("shop", JAVASCRIPT, "package.json"))
                            .modified(2 * HOUR),
                        folder_of(".next", vec![file("cache", 400 * MB)])
                            .detected(in_project("shop", NEXT, "package.json"))
                            .modified(2 * HOUR),
                    ],
                ),
                folder_of("engine", vec![file("Cargo.toml", 4 * KB), engine_target]),
                folder_of(
                    "old-blog",
                    vec![
                        file("package.json", 4 * KB),
                        folder_of("node_modules", vec![file("gatsby.js", 800 * MB)])
                            .detected(in_project("old-blog", JAVASCRIPT, "package.json"))
                            .modified(400 * DAY),
                    ],
                ),
                folder_of(
                    "notebooks",
                    vec![
                        file("pyproject.toml", 4 * KB),
                        folder_of(".venv", vec![file("numpy.so", 600 * MB)])
                            .detected(
                                in_project("notebooks", PYTHON, "pyproject.toml").into_careful(),
                            )
                            .modified(30 * DAY),
                    ],
                ),
                folder_of(
                    "archive",
                    vec![
                        folder_of("target", vec![file("photos.zip", 3 * GB)])
                            .detected(Detection::careful(RUST, None))
                            .modified(900 * DAY),
                    ],
                ),
            ],
        ),
        folder_of("Movies", vec![file("holiday.mov", 8 * GB)]),
    ]
}

/// A safe item directly inside a folder of `projects`.
fn in_project(project: &str, category: Category, evidence: &'static str) -> Detection {
    Detection::safe(category, Evidence::new(evidence))
        .in_project(Path::new("/sample/sam/projects").join(project))
}

fn entry(name: &str, kind: EntryKind, size: u64) -> Item {
    Item {
        entry: NewEntry {
            name: name.into(),
            kind,
            size,
            cloud_only: false,
            identity: None,
        },
        inside: vec![],
        end: End::Done,
        protection: None,
        detection: None,
        modified: None,
    }
}

fn file(name: &str, size: u64) -> Item {
    entry(name, EntryKind::File, size)
}

fn folder_of(name: &str, inside: Vec<Item>) -> Item {
    Item {
        inside,
        ..entry(name, EntryKind::Folder, 0)
    }
}

fn unreadable(name: &str, reason: Unreadable) -> Item {
    Item {
        end: End::Unreadable(reason),
        ..folder_of(name, vec![])
    }
}

fn report(reporter: &Reporter, folder: EntryId, items: Vec<Item>) {
    let entries = items.iter().map(|item| item.entry.clone()).collect();
    let ids = reporter.entries(folder, entries);
    for (id, item) in ids.into_iter().zip(items) {
        if let Some(protection) = item.protection {
            reporter.protected(id, protection);
        }
        if let Some(detection) = item.detection {
            reporter.detected(id, detection);
        }
        if let Some(time) = item.modified {
            reporter.modified(id, time);
        }
        if item.entry.kind != EntryKind::Folder {
            continue;
        }
        report(reporter, id, item.inside);
        match item.end {
            End::Done => reporter.folder_done(id),
            End::Unreadable(reason) => reporter.folder_unreadable(id, reason),
            End::StillScanning => {}
        }
    }
}
