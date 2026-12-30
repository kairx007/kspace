//! The `core` seam: scan a real temporary folder and check what comes back.

use std::fs;
use std::process::Command;

use kspace_core::{Entry, EntryKind, Scan, ScanState, StartError, Unreadable, scan};

fn child<'a>(scan: &'a Scan, folder: &Entry, name: &str) -> Entry<'a> {
    scan.tree()
        .children(folder.id)
        .find(|entry| entry.name == name)
        .unwrap_or_else(|| panic!("no entry called {name}"))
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
