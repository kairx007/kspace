//! Made-up scans for building and testing an interface without a real disk.
//! They behave like real ones: nothing shows until the caller takes in results.

use std::path::Path;

use crate::{Cause, DiskKind, EntryId, EntryKind, MacUsage, NewEntry, Reporter, Scan, Unreadable};

const KB: u64 = 1_000;
const MB: u64 = 1_000 * KB;
const GB: u64 = 1_000 * MB;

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

/// An entry with what is inside it and, for a folder, how its scan ended.
struct Item {
    entry: NewEntry,
    inside: Vec<Item>,
    end: End,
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
            },
            inside: vec![],
            end: End::Done,
        },
        entry("current", EntryKind::SymbolicLink, 0),
        entry("dev.sock", EntryKind::Other, 0),
        file("notes.txt", 8 * KB),
    ]
}

fn entry(name: &str, kind: EntryKind, size: u64) -> Item {
    Item {
        entry: NewEntry {
            name: name.into(),
            kind,
            size,
            cloud_only: false,
        },
        inside: vec![],
        end: End::Done,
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
