//! The `core` seam: scan real temporary folders and check what is reclaimable,
//! at which level and how old. What is Protected is tested in
//! `src/protected.rs`, on a pretend Mac.

use std::fs::{self, File, Permissions};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Once;
use std::time::{Duration, SystemTime};

use kspace_core::{Level, Scan, ScanState};

const DAY: u64 = 24 * 60 * 60;

/// A temporary folder to build projects in.
struct Folder {
    _temp: tempfile::TempDir,
    root: PathBuf,
}

/// What is known about one reclaimable item.
#[derive(Debug, PartialEq)]
struct Found {
    path: String,
    category: &'static str,
    level: Level,
    evidence: Option<String>,
}

fn found(path: &str, category: &'static str, level: Level, evidence: Option<&str>) -> Found {
    Found {
        path: path.into(),
        category,
        level,
        evidence: evidence.map(Into::into),
    }
}

/// A time that many days after a fixed one.
fn day(number: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs((10_000 + number) * DAY)
}

fn set_time(path: &Path, time: SystemTime) {
    File::open(path).unwrap().set_modified(time).unwrap();
}

impl Folder {
    fn new() -> Self {
        // No test may depend on the home folder of whoever runs it.
        static PRETEND_HOME: Once = Once::new();
        // SAFETY: nothing here reads the environment other than through the
        // standard library, which guards it with a lock.
        PRETEND_HOME.call_once(|| unsafe { std::env::set_var("HOME", "/nowhere") });
        let temp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        Self { _temp: temp, root }
    }

    /// Creates empty files, with the folders around them.
    fn with(files: &[&str]) -> Self {
        let folder = Self::new();
        for file in files {
            folder.write(file);
        }
        folder
    }

    fn write(&self, file: &str) -> PathBuf {
        let path = self.root.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "").unwrap();
        path
    }

    fn write_at(&self, file: &str, time: SystemTime) {
        set_time(&self.write(file), time);
    }

    fn scan(&self, path: &str) -> Scan {
        let mut scan = kspace_core::scan(&self.root.join(path)).unwrap();
        scan.wait();
        assert_eq!(scan.state(), ScanState::Finished);
        scan
    }

    /// All reclaimable items, sorted by path.
    fn items(&self) -> Vec<Found> {
        let scan = self.scan("");
        let mut items: Vec<_> = scan
            .reclaimable()
            .map(|item| Found {
                path: self.relative(&item.path()),
                category: item.category.name(),
                level: item.level,
                evidence: item.evidence.map(ToString::to_string),
            })
            .collect();
        items.sort_by(|a, b| a.path.cmp(&b.path));
        items
    }

    fn relative(&self, path: &Path) -> String {
        let path = path.strip_prefix(&self.root).unwrap();
        path.to_str().unwrap().into()
    }

    /// The level of one reclaimable item.
    fn level(&self, item: &str) -> Level {
        let items = self.items();
        let found = items.iter().find(|found| found.path == item);
        found
            .unwrap_or_else(|| panic!("{item} not in {items:?}"))
            .level
    }

    /// When an item or its project was modified, scanning the folder `from`.
    fn modified(&self, from: &str, item: &str) -> Option<SystemTime> {
        let scan = self.scan(from);
        let path = self.root.join(item);
        let item = scan.reclaimable().find(|found| found.path() == path);
        item.expect("reclaimable").modified
    }

    /// Runs git without the settings of whoever runs the tests.
    fn git(&self, folder: &str, arguments: &[&str]) {
        let output = Command::new("git")
            .current_dir(self.root.join(folder))
            .env_clear()
            .envs(std::env::var_os("PATH").map(|path| ("PATH", path)))
            .env("HOME", &self.root)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["-c", "user.name=Sam", "-c", "user.email=sam@example.com"])
            .args(["-c", "protocol.file.allow=always"])
            .args(arguments)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {arguments:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

const JAVASCRIPT: &str = "JavaScript dependencies";
const NEXT: &str = "Next.js build output";
const RUST: &str = "Rust build output";

#[test]
fn node_modules_is_safe_only_with_a_package_json_beside_it() {
    let folder = Folder::with(&[
        "app/package.json",
        "app/node_modules/left-pad/index.js",
        "copy/node_modules/left-pad/index.js",
        // Evidence has to be a file.
        "folder/package.json/file",
        "folder/node_modules/left-pad/index.js",
        "link/node_modules/left-pad/index.js",
        // The package.json of a dependency is not beside it.
        "inside/node_modules/package.json",
    ]);
    symlink("../app/package.json", folder.root.join("link/package.json")).unwrap();

    assert_eq!(
        folder.items(),
        [
            found(
                "app/node_modules",
                JAVASCRIPT,
                Level::Safe,
                Some("package.json")
            ),
            found("copy/node_modules", JAVASCRIPT, Level::Careful, None),
            found("folder/node_modules", JAVASCRIPT, Level::Careful, None),
            found("inside/node_modules", JAVASCRIPT, Level::Careful, None),
            found("link/node_modules", JAVASCRIPT, Level::Careful, None),
        ]
    );
}

#[test]
fn target_is_safe_only_with_a_cargo_toml_beside_it() {
    let folder = Folder::with(&[
        "crate/Cargo.toml",
        "crate/target/CACHEDIR.TAG",
        "lookalike/target/CACHEDIR.TAG",
        // Someone's own folder, though in a Rust project.
        "own/Cargo.toml",
        "own/target/archery.rs",
    ]);

    assert_eq!(
        folder.items(),
        [
            found("crate/target", RUST, Level::Safe, Some("Cargo.toml")),
            found("lookalike/target", RUST, Level::Careful, None),
            found("own/target", RUST, Level::Careful, None),
        ]
    );
}

#[test]
fn next_output_is_safe_only_with_project_evidence() {
    let folder = Folder::with(&[
        "configured/next.config.mjs",
        "configured/package.json",
        "configured/.next/BUILD_ID",
        "plain/package.json",
        "plain/.next/BUILD_ID",
        "lookalike/.next/BUILD_ID",
    ]);

    assert_eq!(
        folder.items(),
        [
            found(
                "configured/.next",
                NEXT,
                Level::Safe,
                Some("next.config.mjs")
            ),
            found("lookalike/.next", NEXT, Level::Careful, None),
            found("plain/.next", NEXT, Level::Safe, Some("package.json")),
        ]
    );
}

#[test]
fn ordinary_folders_and_bin_are_careful_and_never_reclaimable() {
    let folder = Folder::with(&[
        "app/package.json",
        "app/Cargo.toml",
        "app/bin/deploy.sh",
        "app/src/main.rs",
        "app/node_modules.old/index.js",
        "files/node_modules",
        "files/package.json",
    ]);
    fs::create_dir(folder.root.join("links")).unwrap();
    folder.write("links/package.json");
    symlink("../app", folder.root.join("links/node_modules")).unwrap();

    assert_eq!(folder.items(), []);
    let scan = folder.scan("app");
    let children: Vec<_> = scan.tree().children(scan.tree().root().id).collect();
    assert_eq!(children.len(), 5);
    for entry in children {
        assert_eq!(scan.level(entry.id), Level::Careful, "{:?}", entry.name);
    }
}

#[test]
fn nested_items_are_part_of_the_outermost_and_counted_once() {
    let folder = Folder::with(&["app/package.json", "app/node_modules/pad/package.json"]);
    let nested = folder.write("app/node_modules/pad/node_modules/dep/index.js");
    fs::write(nested, [1; 100_000]).unwrap();

    assert_eq!(
        folder.items(),
        [found(
            "app/node_modules",
            JAVASCRIPT,
            Level::Safe,
            Some("package.json")
        )]
    );
    let scan = folder.scan("");
    let total: u64 = scan.reclaimable().map(|item| item.entry.size).sum();
    assert!((100_000..200_000).contains(&total), "{total}");
}

#[test]
fn an_item_with_tracked_files_is_careful_whatever_the_index_looks_like() {
    // Each is git's own way to write one of the forms the index can have.
    let forms: [(&str, u8, &[&str], &[&str]); 6] = [
        ("plain", 2, &["init", "-q"], &["status"]),
        (
            "version 4",
            4,
            &["init", "-q"],
            &["update-index", "--index-version", "4"],
        ),
        (
            "sha256",
            2,
            &["init", "-q", "--object-format=sha256"],
            &["status"],
        ),
        (
            "sha256, version 4",
            4,
            &["init", "-q", "--object-format=sha256"],
            &["update-index", "--index-version", "4"],
        ),
        // Makes git write version 3.
        ("version 3", 3, &["init", "-q"], &["add", "-N", "note"]),
        (
            "with a cache of untracked files",
            2,
            &["init", "-q"],
            &["update-index", "--force-untracked-cache"],
        ),
    ];
    for (form, version, init, last) in forms {
        let folder = Folder::with(&[
            "repo/clean/package.json",
            "repo/clean/node_modules/pad/index.js",
            "repo/clean/node_modules-old/index.js",
            "repo/patched/package.json",
            "repo/patched/node_modules/pad/index.js",
            "repo/crate/Cargo.toml",
            "repo/crate/target/CACHEDIR.TAG",
        ]);
        folder.git("repo", init);
        folder.git(
            "repo",
            &["add", "*.json", "*.toml", "clean/node_modules-old"],
        );
        folder.git("repo", &["add", "patched/node_modules/pad/index.js"]);
        folder.write("repo/note");
        folder.git("repo", last);
        let index = fs::read(folder.root.join("repo/.git/index")).unwrap();
        assert_eq!(index[7], version, "{form}");

        assert_eq!(
            folder.items(),
            [
                found(
                    "repo/clean/node_modules",
                    JAVASCRIPT,
                    Level::Safe,
                    Some("package.json")
                ),
                found("repo/crate/target", RUST, Level::Safe, Some("Cargo.toml")),
                found(
                    "repo/patched/node_modules",
                    JAVASCRIPT,
                    Level::Careful,
                    Some("package.json")
                ),
            ],
            "{form}"
        );
    }
}

/// A project in a repo, with nothing in `node_modules` tracked.
fn repo() -> Folder {
    let folder = Folder::with(&[
        "repo/app/package.json",
        "repo/app/node_modules/pad/index.js",
        "repo/docs/a",
    ]);
    folder.git("repo", &["init", "-q"]);
    folder.git("repo", &["add", "app/package.json", "docs"]);
    folder.git("repo", &["commit", "-qm", "Start"]);
    folder
}

const MODULES: &str = "repo/app/node_modules";

#[test]
fn an_index_that_is_not_understood_makes_items_careful() {
    let folder = repo();
    let index = folder.root.join("repo/.git/index");
    assert_eq!(folder.level(MODULES), Level::Safe);
    let good = fs::read(&index).unwrap();

    let mut version = good.clone();
    version[7] = 5;
    let mut count = good.clone();
    count[11] += 1;
    for (what, bytes) in [
        ("empty", &[][..]),
        ("cut short", &good[..good.len() / 2]),
        ("unknown version", &version),
        ("wrong count", &count),
        ("garbage", &[b'x'; 500]),
    ] {
        fs::write(&index, bytes).unwrap();
        assert_eq!(folder.level(MODULES), Level::Careful, "{what}");
    }

    fs::write(&index, &good).unwrap();
    folder.git("repo", &["update-index", "--split-index"]);
    assert_eq!(folder.level(MODULES), Level::Careful, "split");

    fs::write(&index, &good).unwrap();
    fs::set_permissions(&index, Permissions::from_mode(0o000)).unwrap();
    assert_eq!(folder.level(MODULES), Level::Careful, "unreadable");

    fs::remove_file(&index).unwrap();
    let pipe = Command::new("/usr/bin/mkfifo").arg(&index).status();
    assert!(pipe.unwrap().success());
    assert_eq!(folder.level(MODULES), Level::Careful, "a pipe");

    fs::remove_file(&index).unwrap();
    symlink("elsewhere", &index).unwrap();
    assert_eq!(folder.level(MODULES), Level::Careful, "a link");
}

#[test]
fn a_new_repo_tracks_nothing_but_a_damaged_one_might() {
    let folder = Folder::with(&["app/package.json", "app/node_modules/pad/index.js"]);
    folder.git("app", &["init", "-q"]);
    assert_eq!(folder.level("app/node_modules"), Level::Safe);

    fs::remove_file(folder.root.join("app/.git/HEAD")).unwrap();
    assert_eq!(folder.level("app/node_modules"), Level::Careful);
}

#[test]
fn losing_the_index_does_not_make_tracked_files_safe() {
    for pack in [false, true] {
        let folder = repo();
        folder.git("repo", &["add", "-f", "app/node_modules"]);
        folder.git("repo", &["commit", "-qm", "Patch"]);
        folder.git("repo", &["worktree", "add", "-q", "../tree"]);
        if pack {
            folder.git("repo", &["pack-refs", "--all"]);
        }
        fs::remove_file(folder.root.join("repo/.git/index")).unwrap();
        fs::remove_file(folder.root.join("repo/.git/worktrees/tree/index")).unwrap();

        assert_eq!(folder.level(MODULES), Level::Careful);
        assert_eq!(folder.level("tree/app/node_modules"), Level::Careful);
    }
}

#[test]
fn folders_a_sparse_index_leaves_closed_may_hold_tracked_files() {
    let folder = repo();
    folder.git(
        "repo",
        &["sparse-checkout", "set", "--cone", "--sparse-index", "docs"],
    );
    let index = fs::read(folder.root.join("repo/.git/index")).unwrap();
    assert!(index.windows(4).any(|bytes| bytes == b"sdir"));
    folder.write("repo/app/package.json");
    folder.write("repo/app/node_modules/pad/index.js");
    folder.write("repo/docs/package.json");
    folder.write("repo/docs/node_modules/pad/index.js");

    assert_eq!(folder.level(MODULES), Level::Careful);
    assert_eq!(folder.level("repo/docs/node_modules"), Level::Safe);
}

#[test]
fn every_repo_around_an_item_counts_even_above_the_scanned_folder() {
    let folder = repo();
    folder.git("repo", &["add", "-f", "app/node_modules"]);
    // A repo nearer to the item knows nothing about it.
    folder.git("repo/app", &["init", "-q"]);

    assert_eq!(folder.level(MODULES), Level::Careful);
    let scan = folder.scan("repo/app");
    let levels: Vec<_> = scan.reclaimable().map(|item| item.level).collect();
    assert_eq!(levels, [Level::Careful]);
}

#[test]
fn a_repo_that_starts_far_above_an_item_counts() {
    const FAR: &str = "repo/apps/web/shop/client/node_modules";
    let folder = Folder::with(&[
        "repo/apps/web/shop/client/package.json",
        "repo/apps/web/shop/client/node_modules/pad/index.js",
    ]);
    folder.git("repo", &["init", "-q"]);
    assert_eq!(folder.level(FAR), Level::Safe);

    folder.git("repo", &["add", "-f", "."]);

    assert_eq!(folder.level(FAR), Level::Careful);
}

#[test]
fn worktrees_and_submodules_have_their_own_index() {
    let folder = repo();
    folder.git("repo", &["worktree", "add", "-q", "../tree"]);
    folder.git(
        "repo",
        &["submodule", "--quiet", "add", "../repo", "module"],
    );
    for place in ["tree", "repo/module"] {
        let modules = format!("{place}/app/node_modules");
        folder.write(&format!("{modules}/pad/index.js"));
        assert_eq!(folder.level(&modules), Level::Safe, "{place}");

        folder.git(place, &["add", "-f", "app/node_modules"]);
        assert_eq!(folder.level(&modules), Level::Careful, "{place}");
    }
    assert_eq!(folder.level(MODULES), Level::Safe);

    fs::write(folder.root.join("tree/.git"), "gitdir: nowhere").unwrap();
    folder.git(
        "repo/module",
        &["rm", "-rqf", "--cached", "app/node_modules"],
    );
    assert_eq!(folder.level("tree/app/node_modules"), Level::Careful);
    assert_eq!(folder.level("repo/module/app/node_modules"), Level::Safe);
}

#[test]
fn letter_case_and_accents_do_not_hide_tracked_files() {
    // The names of the project's folder in the index and on the disk.
    for (tracked, found) in [
        ("App", "app"),
        ("caf\u{e9}", "cafe\u{301}"),
        ("Kit", "\u{212a}it"),
    ] {
        let folder = Folder::with(&[&format!("{tracked}/node_modules/pad/index.js")]);
        folder.git("", &["init", "-q"]);
        folder.git("", &["config", "core.precomposeUnicode", "false"]);
        folder.git("", &["add", "."]);
        fs::rename(folder.root.join(tracked), folder.root.join("moved")).unwrap();
        fs::rename(folder.root.join("moved"), folder.root.join(found)).unwrap();
        folder.write(&format!("{found}/package.json"));

        let item = format!("{found}/node_modules");
        assert_eq!(folder.level(&item), Level::Careful, "{found}");
    }
}

#[test]
fn a_repo_inside_an_item_makes_it_careful() {
    for git in [
        "app/node_modules/fork/.git/HEAD",
        "app/node_modules/fork/.git",
    ] {
        let folder = Folder::with(&["app/package.json", git]);
        assert_eq!(folder.level("app/node_modules"), Level::Careful, "{git}");
    }

    let folder = Folder::with(&["app/package.json", "app/node_modules/pad/HEAD"]);
    assert_eq!(folder.level("app/node_modules"), Level::Safe);
    folder.git("app/node_modules", &["init", "-q", "--bare", "work"]);
    assert_eq!(folder.level("app/node_modules"), Level::Careful);
}

#[test]
fn checking_a_repo_changes_nothing_and_runs_nothing() {
    let folder = repo();
    let ran = folder.root.join("ran");
    let hook = folder.write("hook");
    fs::write(&hook, format!("#!/bin/sh\ntouch '{}'\n", ran.display())).unwrap();
    fs::set_permissions(&hook, Permissions::from_mode(0o700)).unwrap();
    let config = folder.root.join("repo/.git/config");
    let hook = hook.to_str().unwrap();
    let settings =
        format!("[core]\n\tfsmonitor = {hook}\n\tsshCommand = {hook}\n\tpager = {hook}\n");
    fs::write(&config, settings).unwrap();
    // Newer than the index knows, which git would write down.
    folder.write_at("repo/docs/a", day(1));
    let state = || {
        let mut files = vec![folder.root.join("repo/.git")];
        let mut state = Vec::new();
        while let Some(path) = files.pop() {
            let metadata = path.symlink_metadata().unwrap();
            if metadata.is_dir() {
                files.extend(fs::read_dir(&path).unwrap().map(|e| e.unwrap().path()));
            } else {
                state.push((path.clone(), fs::read(&path).unwrap()));
            }
            state.push((path, format!("{:?}", metadata.modified()).into()));
        }
        state.sort();
        state
    };
    let before = state();

    assert_eq!(folder.level(MODULES), Level::Safe);

    assert_eq!(state(), before);
    assert!(!ran.exists());
}

#[test]
fn branches_named_like_items_are_not_listed() {
    let folder = repo();
    folder.git("repo", &["branch", "target/release"]);
    folder.git("repo", &["branch", "node_modules/fix"]);

    let items: Vec<_> = folder.items().into_iter().map(|item| item.path).collect();
    assert_eq!(items, [MODULES]);
}

#[test]
fn an_item_that_cannot_be_read_completely_is_careful() {
    let folder = Folder::with(&["app/package.json", "app/node_modules/pad/lib/index.js"]);
    let locked = folder.root.join("app/node_modules/pad/lib");
    fs::set_permissions(&locked, Permissions::from_mode(0o000)).unwrap();
    let level = folder.level("app/node_modules");
    fs::set_permissions(&locked, Permissions::from_mode(0o700)).unwrap();

    assert_eq!(level, Level::Careful);
    assert_eq!(folder.level("app/node_modules"), Level::Safe);
}

#[test]
fn an_item_is_as_old_as_its_project_without_what_is_in_the_item() {
    let folder = Folder::new();
    folder.write_at("app/package.json", day(1));
    folder.write_at("app/src/deep/index.js", day(5));
    folder.write_at("app/src/old.js", day(2));
    folder.write_at("app/node_modules/pad/index.js", day(20));
    folder.write_at("app/.next/BUILD_ID", day(30));
    // Not a sign of work on the project.
    folder.write_at("app/.git/index", day(40));
    folder.write_at("app/.DS_Store", day(50));
    set_time(&folder.root.join("app"), day(60));

    for item in ["app/node_modules", "app/.next"] {
        assert_eq!(folder.modified("", item), Some(day(5)), "{item}");
    }
}

#[test]
fn each_package_of_a_monorepo_has_its_own_age() {
    let folder = Folder::new();
    folder.write_at("package.json", day(1));
    folder.write_at("node_modules/pad/index.js", day(90));
    folder.write_at("packages/web/package.json", day(7));
    folder.write_at("packages/web/node_modules/pad/index.js", day(90));
    folder.write_at("packages/api/package.json", day(3));
    folder.write_at("packages/api/src/index.js", day(9));
    folder.write_at("packages/api/node_modules/pad/index.js", day(90));
    // Has no items, so it is part of the project around it.
    folder.write_at("packages/shared/index.js", day(2));

    for (item, age) in [
        ("node_modules", 2),
        ("packages/web/node_modules", 7),
        ("packages/api/node_modules", 9),
    ] {
        assert_eq!(folder.modified("", item), Some(day(age)), "{item}");
    }
}

#[test]
fn an_item_without_a_project_shows_when_it_last_changed() {
    let folder = Folder::new();
    folder.write_at("copy/notes", day(50));
    folder.write_at("copy/node_modules/pad/index.js", day(4));
    folder.write_at("copy/node_modules/pad/old.js", day(2));
    // Downloaded files can be older than the download.
    set_time(&folder.root.join("copy/node_modules/pad"), day(6));
    set_time(&folder.root.join("copy/node_modules"), day(5));

    assert_eq!(folder.modified("", "copy/node_modules"), Some(day(6)));
}

#[test]
fn a_lookalike_in_a_project_counts_towards_its_age() {
    let folder = Folder::new();
    folder.write_at("crate/Cargo.toml", day(1));
    folder.write_at("crate/target/CACHEDIR.TAG", day(30));
    folder.write_at("crate/src/target/x86/registers.rs", day(9));
    set_time(&folder.root.join("crate/src/target/x86"), day(40));

    for from in ["", "crate/target"] {
        let age = folder.modified(from, "crate/target");
        assert_eq!(age, Some(day(9)), "{from}");
    }
}

#[test]
fn a_scan_can_start_at_or_inside_a_project() {
    let folder = Folder::new();
    folder.write_at("app/package.json", day(3));
    folder.write_at("app/src/index.js", day(8));
    folder.write_at("app/node_modules/pad/package.json", day(20));
    folder.write_at("app/node_modules/pad/node_modules/dep/index.js", day(20));
    folder.write_at("app/tool/Cargo.toml", day(9));
    folder.write_at("app/tool/target/CACHEDIR.TAG", day(20));

    for from in ["app", "app/node_modules"] {
        let age = folder.modified(from, "app/node_modules");
        assert_eq!(age, Some(day(8)), "{from}");
        let scan = folder.scan(from);
        let mut items = scan.reclaimable();
        let item = items.find(|item| item.path() == folder.root.join("app/node_modules"));
        let item = item.unwrap();
        assert_eq!(item.level, Level::Safe);
        assert_eq!(item.evidence.unwrap().to_string(), "package.json");
        assert_eq!(item.project, Some(&*folder.root.join("app")));
    }
    // Only a part of an item, which is no item itself.
    let scan = folder.scan("app/node_modules/pad");
    assert_eq!(scan.reclaimable().count(), 0);
}

#[test]
fn a_lookalike_above_the_scanned_folder_hides_nothing() {
    let folder = Folder::with(&["target/app/package.json", "target/app/node_modules/a/b"]);

    assert_eq!(folder.scan("target/app").reclaimable().count(), 1);
}
