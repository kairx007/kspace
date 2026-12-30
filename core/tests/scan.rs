//! The `core` seam: scan a real temporary folder and check what comes back.

use std::collections::HashMap;
use std::fs::{self, File, Permissions};
use std::io::{Seek, SeekFrom, Write};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::process::Command;

use kspace_core::{
    Cause, Entry, EntryId, EntryKind, Scan, ScanState, StartError, Unreadable, scan,
};

fn child<'a>(scan: &'a Scan, folder: &Entry, name: &str) -> Entry<'a> {
    scan.tree()
        .children(folder.id)
        .find(|entry| entry.name == name)
        .unwrap_or_else(|| panic!("no entry called {name}"))
}

/// Writes a file and waits until macOS has settled how much space it takes.
fn write(path: &Path, bytes: usize) {
    let mut file = File::create(path).unwrap();
    file.write_all(&vec![1; bytes]).unwrap();
    file.sync_all().unwrap();
}

/// A file that claims to be 64 MiB long but has data only at its end.
fn write_sparse(path: &Path) {
    let mut file = File::create(path).unwrap();
    file.seek(SeekFrom::Start(64 << 20)).unwrap();
    file.write_all(&[1; 4096]).unwrap();
    file.sync_all().unwrap();
}

#[test]
fn scanning_a_folder_returns_its_tree() {
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir_all(temp.path().join("photos/2026")).unwrap();
    fs::write(temp.path().join("photos/2026/beach.jpg"), [1; 10_000]).unwrap();
    fs::write(temp.path().join("notes.txt"), [1; 100]).unwrap();

    let mut scan = scan(temp.path()).unwrap();
    scan.wait();

    assert_eq!(scan.state(), ScanState::Finished);
    let root = scan.tree().root();
    let photos = child(&scan, &root, "photos");
    let year = child(&scan, &photos, "2026");
    let beach = child(&scan, &year, "beach.jpg");
    let notes = child(&scan, &root, "notes.txt");
    assert_eq!(photos.kind, EntryKind::Folder);
    assert_eq!(beach.kind, EntryKind::File);
    assert!(beach.size >= 10_000);
    assert!(photos.size >= beach.size);
    assert!(root.size >= photos.size + notes.size);
    assert!(root.finished && photos.finished && year.finished);
    assert_eq!(scan.progress().items, 4);
    assert_eq!(scan.progress().space, root.size);
}

#[test]
fn an_entry_that_fails_does_not_hide_the_rest_of_its_folder() {
    let temp = tempfile::tempdir().unwrap();
    for name in ["a", "b", "c", "d"] {
        fs::write(temp.path().join(name), "hello").unwrap();
    }
    let chmod = Command::new("/bin/chmod")
        .args(["+a", "everyone deny readattr"])
        .arg(temp.path().join("b"))
        .status()
        .unwrap();
    assert!(chmod.success());

    let mut scan = scan(temp.path()).unwrap();
    scan.wait();

    let root = scan.tree().root();
    assert_eq!(root.unreadable, Some(Unreadable::Permission));
    let mut names: Vec<_> = scan.tree().children(root.id).map(|e| e.name).collect();
    names.sort();
    assert_eq!(names, ["a", "c", "d"]);
}

#[test]
fn a_sparse_file_counts_only_the_space_it_takes() {
    let temp = tempfile::tempdir().unwrap();
    write_sparse(&temp.path().join("disk.img"));

    let mut scan = scan(temp.path()).unwrap();
    scan.wait();

    let image = child(&scan, &scan.tree().root(), "disk.img");
    assert!(image.size >= 4096);
    assert!(image.size < 32 << 20, "{} bytes", image.size);
}

#[test]
fn hard_linked_files_are_counted_once() {
    const LEN: u64 = 1 << 20;
    let temp = tempfile::tempdir().unwrap();
    let original = temp.path().join("original");
    write(&original, LEN as usize);
    // Many folders, so that several threads meet the same file.
    for number in 0..50 {
        let folder = temp.path().join(format!("folder{number}"));
        fs::create_dir(&folder).unwrap();
        fs::hard_link(&original, folder.join("link")).unwrap();
    }

    let mut scan = scan(temp.path()).unwrap();
    scan.wait();

    let root = scan.tree().root();
    assert_eq!(scan.progress().items, 101);
    assert!(root.size >= LEN);
    assert!(root.size < 2 * LEN, "{} bytes", root.size);
}

#[test]
fn symbolic_links_are_listed_but_not_followed() {
    let temp = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    write(&elsewhere.path().join("big"), 1 << 20);
    symlink(elsewhere.path(), temp.path().join("folder link")).unwrap();
    symlink(elsewhere.path().join("big"), temp.path().join("file link")).unwrap();
    symlink(temp.path(), temp.path().join("loop")).unwrap();
    symlink("nowhere", temp.path().join("broken")).unwrap();

    let mut scan = scan(temp.path()).unwrap();
    scan.wait();

    let root = scan.tree().root();
    assert_eq!(scan.progress().items, 4);
    for name in ["folder link", "file link", "loop", "broken"] {
        assert_eq!(child(&scan, &root, name).kind, EntryKind::SymbolicLink);
    }
    assert!(root.size < 1 << 20);
    assert_eq!(root.unreadable, None);
}

#[test]
fn an_unreadable_folder_is_marked_and_the_scan_continues() {
    let temp = tempfile::tempdir().unwrap();
    let locked = temp.path().join("locked");
    fs::create_dir(&locked).unwrap();
    write(&locked.join("secret"), 10);
    for name in ["before", "zafter"] {
        fs::create_dir(temp.path().join(name)).unwrap();
        write(&temp.path().join(name).join("file"), 10);
    }
    fs::set_permissions(&locked, Permissions::from_mode(0o000)).unwrap();

    let mut scan = scan(temp.path()).unwrap();
    scan.wait();
    // So that the temporary folder can be removed.
    fs::set_permissions(&locked, Permissions::from_mode(0o700)).unwrap();

    assert_eq!(scan.state(), ScanState::Finished);
    let root = scan.tree().root();
    let locked = child(&scan, &root, "locked");
    assert_eq!(locked.unreadable, Some(Unreadable::Permission));
    let expected = Cause::UnreadableFolders {
        reason: Unreadable::Permission,
        count: 1,
    };
    assert_eq!(scan.unreadable_folders(), [expected]);
    assert!(locked.finished);
    assert!(root.unreadable_inside);
    for name in ["before", "zafter"] {
        child(&scan, &child(&scan, &root, name), "file");
    }
}

#[test]
fn a_folder_is_complete_once_it_says_it_has_finished() {
    let temp = tempfile::tempdir().unwrap();
    for outer in 0..20 {
        for inner in 0..10 {
            let folder = temp.path().join(format!("{outer}/{inner}"));
            fs::create_dir_all(&folder).unwrap();
            for file in 0..5 {
                fs::write(folder.join(file.to_string()), "hello").unwrap();
            }
        }
    }

    let mut scan = scan(temp.path()).unwrap();
    // What each folder looked like when it first said it had finished.
    let mut finished = HashMap::new();
    while scan.state() == ScanState::Running {
        scan.update();
        for folder in scan.tree().children(EntryId::ROOT) {
            if folder.finished {
                let inside = || scan.tree().children(folder.id);
                let files: usize = inside()
                    .map(|inner| scan.tree().children(inner.id).count())
                    .sum();
                finished
                    .entry(folder.id)
                    .or_insert((inside().count(), files, folder.size));
            }
        }
    }

    assert_eq!(finished.len(), 20);
    for (id, (folders, files, size)) in finished {
        assert_eq!((folders, files), (10, 50));
        assert_eq!(size, scan.tree().entry(id).size);
    }
    assert!(scan.tree().root().finished);
}

#[test]
fn a_running_scan_can_be_cancelled() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(temp.path().join("file"), "hello").unwrap();

    let mut scan = scan(temp.path()).unwrap();
    scan.cancel();

    assert_eq!(scan.state(), ScanState::Cancelled);
    assert!(!scan.update());
    assert!(!scan.tree().root().finished);
}

#[test]
fn every_entry_of_a_large_folder_is_listed_once() {
    let temp = tempfile::tempdir().unwrap();
    for number in 0..2_500 {
        File::create(temp.path().join(number.to_string())).unwrap();
    }

    let mut scan = scan(temp.path()).unwrap();
    scan.wait();

    let mut names: Vec<usize> = scan
        .tree()
        .children(EntryId::ROOT)
        .map(|entry| entry.name.to_str().unwrap().parse().unwrap())
        .collect();
    names.sort();
    assert!(names.into_iter().eq(0..2_500));
}

#[test]
fn the_total_matches_du() {
    let temp = tempfile::tempdir().unwrap();
    let nested = temp.path().join("one/two/three");
    fs::create_dir_all(&nested).unwrap();
    for (number, bytes) in [0, 1, 4_096, 4_097, 100_000, 3_000_000].iter().enumerate() {
        write(&temp.path().join(format!("one/{number}")), *bytes);
        write(&nested.join(number.to_string()), *bytes);
    }
    write_sparse(&nested.join("sparse"));
    fs::hard_link(nested.join("5"), temp.path().join("one/link")).unwrap();
    fs::hard_link(nested.join("sparse"), temp.path().join("sparse link")).unwrap();
    symlink("one", temp.path().join("symbolic link")).unwrap();

    let mut scan = scan(temp.path()).unwrap();
    scan.wait();
    let du = Command::new("/usr/bin/du")
        .env("BLOCKSIZE", "512")
        .arg("-s")
        .arg(temp.path())
        .output()
        .unwrap();

    assert!(du.status.success());
    let blocks: u64 = String::from_utf8(du.stdout)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(scan.tree().root().size, blocks * 512);
}

#[test]
fn a_missing_path_fails_to_start() {
    let temp = tempfile::tempdir().unwrap();
    let missing = temp.path().join("missing");

    let error = scan(&missing).unwrap_err();

    assert!(matches!(&error, StartError::NotFound(path) if *path == missing));
    assert!(error.to_string().contains("missing"));
}

#[test]
fn a_file_is_not_a_folder_to_scan() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("notes.txt");
    fs::write(&file, "hello").unwrap();

    assert!(matches!(scan(&file), Err(StartError::NotAFolder(path)) if path == file));
}
