//! What a caller of `core` sees while results arrive, using the sample data.

use std::path::Path;

use kspace_core::{
    Cause, DiskKind, Entry, EntryId, EntryKind, NewEntry, Reporter, Scan, ScanState, Unreadable,
    sample,
};

const GB: u64 = 1_000_000_000;

fn find<'a>(scan: &'a Scan, path: &str) -> Entry<'a> {
    let tree = scan.tree();
    Path::new(path).iter().fold(tree.root(), |folder, name| {
        tree.children(folder.id)
            .find(|entry| entry.name == name)
            .unwrap_or_else(|| panic!("nothing at {path}"))
    })
}

fn update_fully(scan: &mut Scan) {
    while scan.update() {}
}

fn file(name: &str, size: u64) -> NewEntry {
    NewEntry {
        name: name.into(),
        kind: EntryKind::File,
        size,
        cloud_only: false,
        identity: None,
    }
}

#[test]
fn sample_folder_has_nested_and_unreadable_folders() {
    let mut scan = sample::folder();
    scan.wait();

    assert_eq!(scan.state(), ScanState::Finished);
    let nested = find(&scan, "shop/node_modules/react/index.js");
    assert_eq!(
        scan.tree().path(nested.id),
        Path::new("/sample/projects/shop/node_modules/react/index.js")
    );
    let locked = find(&scan, "client-work/locked");
    assert_eq!(locked.unreadable, Some(Unreadable::Permission));
    assert!(find(&scan, "client-work").unreadable_inside);
    assert!(scan.tree().root().unreadable_inside);
    assert!(!find(&scan, "shop").unreadable_inside);
    assert_eq!(scan.summary(), None);
}

#[test]
fn sample_folder_has_every_ordinary_kind_of_entry() {
    let mut scan = sample::folder();
    scan.wait();

    assert_eq!(find(&scan, "current").kind, EntryKind::SymbolicLink);
    assert_eq!(find(&scan, "dev.sock").kind, EntryKind::Other);
    let movie = find(&scan, "demo.mov");
    assert!(movie.cloud_only);
    assert_eq!(movie.size, 0);
    let empty = find(&scan, "empty");
    assert!(empty.finished);
    assert_eq!(scan.tree().children(empty.id).count(), 0);
}

#[test]
fn unfinished_sample_keeps_growing_without_losing_the_selection() {
    let (mut scan, reporter) = sample::unfinished();
    update_fully(&mut scan);

    assert_eq!(scan.state(), ScanState::Running);
    assert!(find(&scan, "shop").finished);
    let engine = find(&scan, "engine");
    assert!(!engine.finished);
    assert!(!scan.tree().root().finished);
    let (selected, before) = (engine.id, engine.size);
    let progress = scan.progress();

    let new = reporter.entries(selected, vec![file("new.bin", GB)]);
    assert!(scan.update());

    let engine = scan.tree().entry(selected);
    assert_eq!(engine.name, "engine");
    assert_eq!(engine.size, before + GB);
    assert_eq!(new, [find(&scan, "engine/new.bin").id]);
    assert_eq!(scan.progress().items, progress.items + 1);
    assert_eq!(scan.progress().space, progress.space + GB);
    assert!(!scan.update());
}

#[test]
fn skipped_disks_are_named_without_a_whole_mac_summary() {
    let (mut scan, reporter) = Scan::channel(Path::new("/pretend"), 0);
    let disk = NewEntry {
        kind: EntryKind::SkippedDisk(DiskKind::External),
        ..file("Backup", 0)
    };
    reporter.entries(EntryId::ROOT, vec![disk]);
    update_fully(&mut scan);

    let disks = scan.skipped_disks();
    assert_eq!(disks.len(), 1);
    assert_eq!(disks[0].path, Path::new("/pretend/Backup"));
    assert_eq!(disks[0].kind, DiskKind::External);
}

#[test]
fn a_folder_finishes_once_everything_inside_it_has() {
    let (mut scan, reporter) = Scan::channel(Path::new("/pretend"), 0);
    let folder = |name: &str| NewEntry {
        kind: EntryKind::Folder,
        ..file(name, 0)
    };
    let outer = reporter.entries(EntryId::ROOT, vec![folder("outer")])[0];
    let inner = reporter.entries(outer, vec![folder("inner")])[0];
    reporter.folder_done(outer);
    update_fully(&mut scan);
    assert!(!find(&scan, "outer").finished);

    reporter.folder_unreadable(inner, Unreadable::Other);
    update_fully(&mut scan);

    assert!(find(&scan, "outer").finished);
    assert!(!scan.tree().root().finished);
}

#[test]
fn cancelling_stops_the_scan_and_keeps_what_was_found() {
    let (mut scan, reporter) = sample::unfinished();
    update_fully(&mut scan);
    let found = scan.progress();

    scan.cancel();
    reporter.entries(EntryId::ROOT, vec![file("late.bin", GB)]);

    assert!(reporter.is_cancelled());
    assert!(!scan.update());
    assert_eq!(scan.state(), ScanState::Cancelled);
    assert_eq!(scan.progress(), found);
    assert!(!find(&scan, "engine").finished);
}

#[test]
fn dropping_a_scan_cancels_it() {
    let (scan, reporter) = sample::unfinished();
    drop(scan);
    assert!(reporter.is_cancelled());
}

#[test]
fn a_scan_whose_reporter_vanishes_has_failed() {
    let (mut scan, reporter) = sample::unfinished();
    drop::<Reporter>(reporter);
    scan.wait();
    assert_eq!(scan.state(), ScanState::Failed);
}

#[test]
fn whole_mac_sample_explains_unaccounted_space() {
    let mut scan = sample::whole_mac();
    assert_eq!(scan.summary(), None);
    scan.wait();

    let summary = scan.summary().unwrap();
    assert_eq!(summary.used, 200 * GB);
    assert_eq!(summary.found, 160 * GB);
    assert_eq!(summary.unaccounted(), 40 * GB);
    assert!(summary.causes.contains(&Cause::UnreadableFolders {
        reason: Unreadable::PrivacyProtection,
        count: 2
    }));
    assert!(summary.causes.contains(&Cause::Snapshots { count: 3 }));
    let disks: Vec<_> = summary
        .skipped_disks
        .iter()
        .map(|disk| (disk.path.to_str().unwrap(), disk.kind))
        .collect();
    assert_eq!(
        disks,
        [
            ("/System/Volumes/Hardware", DiskKind::SystemVolume),
            ("/Volumes/Backup", DiskKind::External),
            ("/Volumes/Team Share", DiskKind::Network),
            ("/Volumes/Installer", DiskKind::DiskImage),
        ]
    );
}
