//! Everything here happens on a pretend Mac in a temporary folder. The engine
//! refuses whatever isn't inside the root of its Mac, so no mistake in a test
//! can reach anything else. Only the test of a real firmlink looks at this Mac,
//! without an engine, so it can delete nothing.

mod history;

use std::ffi::OsStr;
use std::fs::{self, File, Permissions};
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use super::super::removal::name_aside;
use super::*;
use crate::NewEntry;
use crate::deletion::{Gone, UnsavedWork, Warning};
use crate::detector::Level::{self, Careful, Safe};
use crate::mac::tests::Pretend;
use crate::reclaimable::Protection;
use crate::scan::Scan;
use crate::tree::{EntryId, EntryKind};

const HOME: &str = "Users/sam";
const LSOF: &str = "/usr/sbin/lsof -nPw +c0 -F pcfDi";

/// A pretend Mac on which Sam has a few projects, and an engine for it.
struct Setup {
    pretend: Pretend,
    environment: Vec<(&'static str, &'static str)>,
    is_cloud_only: fn(&Stat) -> bool,
}

impl Setup {
    fn new() -> Self {
        let mut pretend = Pretend::new(vec![]);
        pretend.set_home(HOME);
        for file in [
            "shop/package.json",
            "shop/node_modules/pad/index.js",
            "shop/node_modules/pad/lib/deep/a.js",
            "site/package.json",
            "site/node_modules/pad/index.js",
            "notes/one",
            "notes/two",
            "notes/inner/three",
            "letter",
        ] {
            pretend.touch(&format!("{HOME}/projects/{file}"));
        }
        pretend
            .programs
            .answer(LSOF, 0, "p1\ncnode\nf3\nD0x1\ni1\n");
        Self {
            pretend,
            environment: vec![],
            is_cloud_only: cloud::is_cloud_only,
        }
    }

    fn path(&self, path: &str) -> PathBuf {
        let projects = self.pretend.root.join(HOME).join("projects");
        // Joining an empty path would add a slash.
        match path {
            "" => projects,
            path => projects.join(path),
        }
    }

    fn exists(&self, path: &str) -> bool {
        self.path(path).symlink_metadata().is_ok()
    }

    /// What was at a path in the projects when all of them were scanned.
    #[track_caller]
    fn item(&self, path: &str) -> ScannedItem {
        item_of(&self.pretend.scan(&format!("{HOME}/projects")), path)
    }

    fn environment(&self) -> Environment {
        let variables = self.environment.iter().map(|(name, path)| {
            let path = self.pretend.root.join(path);
            (name.into(), path.into_os_string())
        });
        Environment(variables.collect())
    }

    /// An engine for this Mac as it is now.
    fn engine(&self) -> Engine {
        self.engine_at(|_, _| {})
    }

    /// One that lets a test change something at any moment.
    fn engine_at(&self, at: impl Fn(Moment, &Path) + Send + Sync + 'static) -> Engine {
        let mac = self.pretend.mac.clone();
        self.engine_on(move || Ok(mac.clone()), at)
    }

    fn engine_on(
        &self,
        mac: impl Fn() -> io::Result<Mac> + Send + Sync + 'static,
        at: impl Fn(Moment, &Path) + Send + Sync + 'static,
    ) -> Engine {
        Engine(Arc::new(Parts {
            mac: Box::new(mac),
            environment: self.environment(),
            is_cloud_only: self.is_cloud_only,
            unlinked: Unlinked::default(),
            at: Box::new(at),
        }))
    }
}

#[track_caller]
fn item_of(scan: &Scan, path: &str) -> ScannedItem {
    let id = Path::new(path).iter().fold(EntryId::ROOT, |folder, name| {
        let mut inside = scan.tree().children(folder);
        let entry = inside.find(|entry| entry.name == name);
        entry.unwrap_or_else(|| panic!("nothing at {path}")).id
    });
    scan.item(id)
}

fn allowed(level: Level) -> Allowed {
    Allowed {
        level,
        warnings: vec![],
    }
}

/// A request in which all that the user has to do is right.
fn request(item: &ScannedItem) -> Request {
    let name = item.name().into_owned();
    Request::new(item.clone(), Method::Permanent, allowed(Careful)).typed(name)
}

fn delete(engine: &Engine, requests: Vec<Request>) -> Vec<Outcome> {
    let mut deletion = engine.delete(requests);
    deletion.wait();
    assert_eq!(deletion.space().freed, None);
    let outcomes = deletion.results().map(|result| result.outcome.cloned());
    outcomes.map(|outcome| outcome.unwrap()).collect()
}

fn delete_one(engine: &Engine, item: &ScannedItem) -> Outcome {
    delete(engine, vec![request(item)]).remove(0)
}

fn check(engine: &Engine, item: &ScannedItem) -> Checked {
    let mut checking = engine.check(vec![item.clone()]);
    checking.wait();
    checking.results()[0].clone().unwrap()
}

/// Checks that an item is refused for this reason both before the user chooses
/// and at the deletion.
#[track_caller]
fn assert_refused(engine: &Engine, item: &ScannedItem, refusal: &Refusal) {
    assert_eq!(check(engine, item).as_ref(), Err(refusal));
    assert_eq!(delete_one(engine, item), Outcome::Refused(refusal.clone()));
}

/// The same for an item that can't be judged, for a reason with this in it.
#[track_caller]
fn assert_uncertain(engine: &Engine, item: &ScannedItem, expected: &str) {
    let refused = check(engine, item).unwrap_err();
    assert_eq!(delete_one(engine, item), Outcome::Refused(refused.clone()));
    let Refusal::Uncertain { reason } = refused else {
        panic!("{refused:?}");
    };
    assert!(reason.contains(expected), "{reason}");
}

#[track_caller]
fn assert_failed(outcome: &Outcome, expected: &str, gone: Gone) {
    let Outcome::Failed(failure) = outcome else {
        panic!("{outcome:?}");
    };
    assert!(failure.reason.contains(expected), "{failure:?}");
    assert_eq!(failure.gone, gone);
}

/// Where something is now, as an item that is being deleted has
/// another name. Only a program that knows this can still interfere.
fn current(path: &Path) -> PathBuf {
    let mut real = PathBuf::new();
    for name in path {
        let next = real.join(name);
        if next.symlink_metadata().is_err() && real.is_dir() {
            let aside = format!("{}.kspace-deleting-", name.display());
            let mut entries = real.read_dir().unwrap().map(|entry| entry.unwrap());
            let is_it = |name: &OsStr| name.to_string_lossy().starts_with(&aside);
            let entry = entries.find(|entry| is_it(&entry.file_name()));
            real = entry.map_or(next, |entry| entry.path());
        } else {
            real = next;
        }
    }
    real
}

fn chflags(flag: &str, path: &Path) {
    let status = Command::new("/usr/bin/chflags")
        .arg(flag)
        .arg(path)
        .status();
    assert!(status.unwrap().success());
}

fn mode(path: &Path, mode: u32) {
    fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
}

#[test]
fn files_folders_and_links_are_deleted_and_nothing_else() {
    let setup = Setup::new();
    symlink(setup.path("shop"), setup.path("link")).unwrap();
    symlink(setup.path("shop"), setup.path("notes/link")).unwrap();
    Command::new("/usr/bin/mkfifo")
        .arg(setup.path("notes/pipe"))
        .status()
        .unwrap();

    for path in ["letter", "notes", "link"] {
        assert_eq!(
            delete_one(&setup.engine(), &setup.item(path)),
            Outcome::Deleted
        );
        assert!(!setup.exists(path), "{path}");
    }

    for path in [
        "shop/package.json",
        "shop/node_modules/pad/lib/deep/a.js",
        "site/node_modules/pad/index.js",
    ] {
        assert!(setup.exists(path), "{path}");
    }
}

#[test]
fn several_safe_items_are_deleted_without_a_name() {
    let setup = Setup::new();
    let requests = ["shop/node_modules", "site/node_modules"].map(|path| {
        let item = setup.item(path);
        let seen = check(&setup.engine(), &item).unwrap();
        assert_eq!(seen, allowed(Safe));
        Request::new(item, Method::Permanent, seen)
    });

    let outcomes = delete(&setup.engine(), requests.into());

    assert_eq!(outcomes, [Outcome::Deleted, Outcome::Deleted]);
    assert!(!setup.exists("shop/node_modules") && !setup.exists("site/node_modules"));
    assert!(setup.exists("shop/package.json"));
}

#[test]
fn a_careful_item_takes_its_name_and_goes_alone() {
    let setup = Setup::new();
    let item = setup.item("notes");
    let new = || Request::new(item.clone(), Method::Permanent, allowed(Careful));
    for request in [new(), new().typed("note"), new().typed("Notes")] {
        let outcome = delete(&setup.engine(), vec![request]);
        assert_eq!(outcome, [Outcome::Refused(Refusal::NameNeeded)]);
    }
    let both = vec![request(&item), request(&setup.item("letter"))];
    let refused = Outcome::Refused(Refusal::OnlyAlone);
    assert_eq!(delete(&setup.engine(), both), [refused.clone(), refused]);
    assert!(setup.exists("notes/one") && setup.exists("letter"));
}

#[test]
fn an_item_replaced_or_changed_since_the_scan_is_refused() {
    type Change = fn(&Setup);
    let changes: [(Change, Refusal); 7] = [
        (
            |setup| {
                fs::rename(setup.path("notes"), setup.path("old")).unwrap();
                fs::create_dir(setup.path("notes")).unwrap();
            },
            Refusal::Replaced,
        ),
        (
            |setup| {
                fs::rename(setup.path("notes"), setup.path("old")).unwrap();
                symlink(setup.path("old"), setup.path("notes")).unwrap();
            },
            Refusal::Replaced,
        ),
        (
            |setup| fs::rename(setup.path("notes"), setup.path("old")).unwrap(),
            Refusal::Missing,
        ),
        // Only the letter case, by which it is still found.
        (
            |setup| fs::rename(setup.path("notes"), setup.path("Notes")).unwrap(),
            Refusal::Missing,
        ),
        (
            |setup| fs::write(setup.path("notes/inner/new"), "").unwrap(),
            Refusal::Changed,
        ),
        (
            |setup| fs::write(setup.path("notes/inner/three"), "more").unwrap(),
            Refusal::Changed,
        ),
        (
            |setup| fs::remove_file(setup.path("notes/inner/three")).unwrap(),
            Refusal::Changed,
        ),
    ];
    for (change, refusal) in changes {
        let setup = Setup::new();
        let item = setup.item("notes");
        change(&setup);
        assert_refused(&setup.engine(), &item, &refusal);
        assert!(
            ["notes/one", "old/one", "Notes/one"]
                .iter()
                .any(|path| setup.exists(path))
        );
    }
}

#[test]
fn a_file_changed_or_replaced_since_the_scan_is_refused() {
    let setup = Setup::new();
    let item = setup.item("letter");
    fs::write(setup.path("letter"), "more").unwrap();
    assert_refused(&setup.engine(), &item, &Refusal::Changed);
    fs::write(setup.path("new"), "").unwrap();
    fs::rename(setup.path("new"), setup.path("letter")).unwrap();
    assert_refused(&setup.engine(), &item, &Refusal::Replaced);
    assert!(setup.exists("letter"));
}

#[test]
fn setting_back_the_time_of_a_folder_does_not_hide_a_change() {
    let setup = Setup::new();
    let item = setup.item("notes");
    let inner = setup.path("notes/inner");
    let modified = fs::metadata(&inner).unwrap().modified().unwrap();
    fs::rename(setup.path("notes/inner/three"), setup.path("notes/inner/3")).unwrap();
    File::open(&inner).unwrap().set_modified(modified).unwrap();
    assert_eq!(fs::metadata(&inner).unwrap().modified().unwrap(), modified);

    assert_refused(&setup.engine(), &item, &Refusal::Changed);
}

/// Something else that removes a link looks like a hidden change of the file.
#[test]
fn a_hard_link_removed_by_something_else_takes_a_new_scan() {
    let setup = Setup::new();
    fs::hard_link(setup.path("letter"), setup.path("notes/letter")).unwrap();
    let item = setup.item("notes");
    fs::remove_file(setup.path("letter")).unwrap();

    assert_refused(&setup.engine(), &item, &Refusal::Changed);
    let item = setup.item("notes");
    assert_eq!(delete_one(&setup.engine(), &item), Outcome::Deleted);
}

/// The way pnpm and others share files between projects.
#[test]
fn items_that_share_hard_links_are_deleted_one_after_another() {
    let setup = Setup::new();
    let shared = "node_modules/pad/shared";
    fs::write(setup.path("shop").join(shared), vec![1; 100_000]).unwrap();
    for other in ["site/node_modules/pad/shared", "site/node_modules/again"] {
        fs::hard_link(setup.path("shop").join(shared), setup.path(other)).unwrap();
    }
    let scan = setup.pretend.scan(&format!("{HOME}/projects"));
    let safe = |path| Request::new(item_of(&scan, path), Method::Permanent, allowed(Safe));

    let requests = vec![safe("shop/node_modules"), safe("site/node_modules")];
    let engine = setup.engine();
    assert_eq!(
        delete(&engine, requests),
        [Outcome::Deleted, Outcome::Deleted]
    );
}

/// Whether the first item is the file itself or a folder with a link to it.
/// The first deletion must not explain a change that came before it.
#[test]
fn deleting_a_hard_link_hides_only_what_the_deletion_did() {
    for first in ["letter", "folder"] {
        for rewritten in [false, true] {
            let setup = Setup::new();
            let path = setup.path("notes/letter");
            fs::write(setup.path("letter"), "old work").unwrap();
            fs::hard_link(setup.path("letter"), &path).unwrap();
            fs::create_dir(setup.path("folder")).unwrap();
            fs::hard_link(&path, setup.path("folder/letter")).unwrap();
            let notes = setup.item("notes");
            if rewritten {
                let modified = fs::metadata(&path).unwrap().modified().unwrap();
                fs::write(&path, "new work").unwrap();
                let file = File::options().write(true).open(&path).unwrap();
                file.set_modified(modified).unwrap();
            }
            let engine = setup.engine();
            // The user saw the first one as it is now, but not the notes.
            assert_eq!(delete_one(&engine, &setup.item(first)), Outcome::Deleted);

            let outcome = delete_one(&engine, &notes);

            let expected = if rewritten {
                Outcome::Refused(Refusal::Changed)
            } else {
                Outcome::Deleted
            };
            assert_eq!(outcome, expected, "{first}");
            assert_eq!(path.exists(), rewritten);
        }
    }
}

#[test]
fn deleting_a_hard_link_leaves_the_others() {
    let setup = Setup::new();
    let key = setup.pretend.root.join(HOME).join(".ssh/id");
    setup.pretend.touch(&format!("{HOME}/.ssh/id"));
    fs::write(&key, "secret").unwrap();
    fs::hard_link(&key, setup.path("notes/copy")).unwrap();

    assert_eq!(
        delete_one(&setup.engine(), &setup.item("notes")),
        Outcome::Deleted
    );
    assert_eq!(fs::read(&key).unwrap(), b"secret");
}

#[test]
fn an_unfinished_item_is_refused() {
    let setup = Setup::new();
    let (mut scan, reporter) = Scan::channel(&setup.path(""), 0);
    let entry = NewEntry {
        name: "notes".into(),
        kind: EntryKind::Folder,
        size: 0,
        cloud_only: false,
        identity: setup.item("notes").identity(),
    };
    reporter.entries(EntryId::ROOT, vec![entry]);
    scan.update();

    assert_refused(
        &setup.engine(),
        &item_of(&scan, "notes"),
        &Refusal::Unfinished,
    );
    assert!(setup.exists("notes/one"));
}

#[test]
fn an_item_the_scan_knows_too_little_about_is_refused() {
    let setup = Setup::new();
    mode(&setup.path("notes/inner"), 0o000);
    let item = setup.item("notes");
    assert_uncertain(&setup.engine(), &item, "notes/inner\" can't be read");
    // It can be read now, but nobody saw what was there.
    mode(&setup.path("notes/inner"), 0o700);
    assert_refused(&setup.engine(), &item, &Refusal::Changed);

    let made_up = claimed(&setup.path("letter"), EntryKind::File, None);
    assert_uncertain(&setup.engine(), &made_up, "couldn't tell what it is");
    assert!(setup.exists("notes/inner/three") && setup.exists("letter"));
}

/// An item that an interface made up, with any path and identity.
fn claimed(path: &Path, kind: EntryKind, identity: Option<crate::Identity>) -> ScannedItem {
    let (mut scan, reporter) = Scan::channel(Path::new("/"), 0);
    let entry = NewEntry {
        name: path.into(),
        kind,
        size: 0,
        cloud_only: false,
        identity,
    };
    let ids = reporter.entries(EntryId::ROOT, vec![entry]);
    if kind == EntryKind::Folder {
        reporter.folder_done(ids[0]);
    }
    scan.update();
    scan.item(ids[0])
}

/// Such an item with the identity of what is really there.
fn claimed_as_is(path: &Path) -> ScannedItem {
    let stat = rustix::fs::lstat(path).unwrap();
    let kind = super::super::recheck::kind(&stat);
    claimed(path, kind, Some(crate::Identity::of(&stat)))
}

#[test]
fn protected_items_are_refused_even_if_the_scan_did_not_know() {
    let setup = Setup::new();
    for file in [
        ".ssh/id",
        "Library/Keychains/login",
        "Library/Caches/player/song",
        "Documents/letter",
    ] {
        setup.pretend.touch(&format!("{HOME}/{file}"));
        setup
            .pretend
            .touch(&format!("System/Volumes/Data/{HOME}/{file}"));
    }
    setup.pretend.touch("Applications/Player.app/player");
    for (path, protection) in [
        ("", Protection::Itself),
        ("Applications", Protection::Itself),
        ("System/Volumes", Protection::Itself),
        ("Users", Protection::Itself),
        (HOME, Protection::Itself),
        ("Users/sam/.ssh", Protection::WithContents),
        ("Users/sam/.ssh/id", Protection::WithContents),
        ("Users/sam/Documents", Protection::Itself),
        ("Users/sam/Library/Caches", Protection::Itself),
        (
            "Users/sam/Library/Keychains/login",
            Protection::WithContents,
        ),
        ("System/Volumes/Data/Users/sam", Protection::Itself),
        (
            "System/Volumes/Data/Users/sam/.ssh/id",
            Protection::WithContents,
        ),
        ("usr", Protection::Itself),
        ("usr/bin/tool", Protection::WithContents),
    ] {
        let path = match path {
            "" => setup.pretend.root.clone(),
            path => setup.pretend.root.join(path),
        };
        assert_refused(
            &setup.engine(),
            &claimed_as_is(&path),
            &Refusal::Protected(protection),
        );
        assert!(path.exists(), "{path:?}");
    }
}

#[test]
fn no_other_way_to_write_a_path_gets_around_the_rules() {
    let setup = Setup::new();
    let root = &setup.pretend.root;
    setup.pretend.touch(&format!("{HOME}/.ssh/id"));
    setup.pretend.touch("Users/Zoe\u{301}/Documents/letter");
    symlink(root.join("Users"), root.join("private-link")).unwrap();
    for path in [
        "Users/sam/projects/..",
        "Users/sam/projects/../.ssh",
        "USERS/SAM",
        "users/sam/.SSH/ID",
        // Lowercase already, but the disk takes it for an S.
        "U\u{17f}ers/sam",
        "U\u{17f}ers/sam/.ssh/id",
        "Users/sam/projects/NOTES",
        "Users/Zo\u{e9}/Documents",
        "private-link/sam",
        "private-link/sam/projects/notes",
        "Users/sam/./projects/shop/../notes",
    ] {
        let path = root.join(path);
        // On a disk where letter case matters, some lead nowhere.
        if path.symlink_metadata().is_err() {
            continue;
        }
        let item = claimed_as_is(&path);
        assert!(check(&setup.engine(), &item).is_err(), "{path:?}");
        let outcome = delete_one(&setup.engine(), &item);
        assert!(
            matches!(outcome, Outcome::Refused(_)),
            "{path:?}: {outcome:?}"
        );
        assert!(path.symlink_metadata().is_ok(), "{path:?}");
    }
    for path in ["relative", "../notes"] {
        let identity = setup.item("notes").identity();
        let item = claimed(Path::new(path), EntryKind::Folder, identity);
        let outcome = delete_one(&setup.engine(), &item);
        assert!(matches!(outcome, Outcome::Refused(_)), "{outcome:?}");
    }
}

#[test]
fn nothing_outside_the_root_of_the_mac_is_deleted() {
    let setup = Setup::new();
    let elsewhere = tempfile::tempdir().unwrap();
    let elsewhere = fs::canonicalize(elsewhere.path()).unwrap();
    let file = elsewhere.join("file");
    fs::write(&file, "").unwrap();

    assert_uncertain(&setup.engine(), &claimed_as_is(&file), "on this Mac");
    assert!(file.exists());
}

#[test]
fn a_folder_that_holds_something_protected_is_refused() {
    let mut setup = Setup::new();
    setup.pretend.touch("opt/homes/kim/.ssh/id");
    setup.pretend.touch("opt/homes/letter");
    let scan = setup.pretend.scan("opt");
    // The home folder is known only now, so the scan can't have noticed.
    setup.pretend.set_home("opt/homes/kim");

    let refusal = Refusal::HoldsProtected {
        path: setup.pretend.root.join("opt/homes/kim"),
    };
    assert_refused(&setup.engine(), &item_of(&scan, "homes"), &refusal);
    assert!(setup.pretend.root.join("opt/homes/letter").exists());
}

#[test]
fn a_disk_attached_inside_or_at_an_item_is_refused() {
    for (attached, local) in [("notes/inner", true), ("notes", true), ("notes", false)] {
        let mut setup = Setup::new();
        let item = setup.item("notes");
        let path = format!("{HOME}/projects/{attached}");
        setup.pretend.attach(&path, "/dev/disk3s9", "apfs", local);

        let path = setup.path(attached);
        assert_refused(&setup.engine(), &item, &Refusal::HoldsDisk { path });
        assert!(setup.exists("notes/one"));
    }
}

#[test]
fn a_disk_attached_by_the_other_path_of_a_firmlink_is_refused() {
    let mut setup = Setup::new();
    let item = setup.item("notes");
    let path = format!("System/Volumes/Data/{HOME}/projects/notes/inner");
    setup.pretend.attach(&path, "/dev/disk7s1", "exfat", true);

    let path = setup.pretend.root.join(path);
    assert_refused(&setup.engine(), &item, &Refusal::HoldsDisk { path });
}

#[test]
fn a_disk_attached_after_the_recheck_is_noticed() {
    let mut setup = Setup::new();
    let item = setup.item("notes");
    let before = setup.pretend.mac.clone();
    let path = format!("{HOME}/projects/notes/inner");
    setup.pretend.attach(&path, "/dev/disk7s1", "exfat", true);
    let after = setup.pretend.mac.clone();
    let attached = Arc::new(AtomicBool::new(false));
    let now = Arc::clone(&attached);
    let mac = move || {
        Ok(if now.load(Ordering::Relaxed) {
            after.clone()
        } else {
            before.clone()
        })
    };
    let engine = setup.engine_on(mac, move |moment, _| {
        if moment == Moment::Rechecked {
            attached.store(true, Ordering::Relaxed);
        }
    });

    let path = setup.path("notes/inner");
    let refused = Outcome::Refused(Refusal::HoldsDisk { path });
    assert_eq!(delete_one(&engine, &item), refused);
    assert!(setup.exists("notes/one"));
}

/// A small disk image, which really is another disk. Detached at the end.
struct Image {
    file: PathBuf,
    /// The device, as the folder can get another name.
    attached: Mutex<Option<String>>,
    _temp: tempfile::TempDir,
}

fn hdiutil(arguments: &[&OsStr]) {
    let output = Command::new("/usr/bin/hdiutil")
        .args(arguments)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

impl Image {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("disk.dmg");
        let options = [
            "create", "-quiet", "-size", "4m", "-fs", "HFS+", "-volname", "kspace",
        ];
        let mut arguments: Vec<_> = options.iter().map(OsStr::new).collect();
        arguments.push(file.as_os_str());
        hdiutil(&arguments);
        Self {
            file,
            attached: Mutex::default(),
            _temp: temp,
        }
    }

    fn attach(&self, folder: &Path) {
        let options = ["attach", "-quiet", "-nobrowse", "-mountpoint"].map(OsStr::new);
        hdiutil(&[&options[..], &[folder.as_os_str(), self.file.as_os_str()]].concat());
        let disk = rustix::fs::statfs(folder).unwrap();
        let device = disk.f_mntfromname.iter().take_while(|&&byte| byte != 0);
        let device = device.map(|&byte| byte.cast_unsigned()).collect();
        *self.attached.lock().unwrap() = Some(String::from_utf8(device).unwrap());
        fs::write(folder.join("on the disk"), "").unwrap();
    }
}

impl Drop for Image {
    fn drop(&mut self) {
        if let Some(device) = self.attached.lock().unwrap().take() {
            // If a folder around it got another name, only the kernel knows at
            // first where it is, and `hdiutil` can't unmount it.
            let run = |program: &str, arguments: &[&str]| {
                Command::new(program).args(arguments).output().unwrap()
            };
            run("/sbin/umount", &["-f", &device]);
            let output = run("/usr/bin/hdiutil", &["detach", "-force", &device]);
            if !output.status.success() {
                eprintln!("{device} is still attached: {output:?}");
            }
        }
    }
}

#[test]
fn a_real_disk_is_never_entered() {
    // One that the list of disks doesn't have, attached before the recheck.
    let setup = Setup::new();
    let image = Image::new();
    let item = setup.item("notes");
    let inner = setup.path("notes/inner");
    image.attach(&inner);
    let holds = Refusal::HoldsDisk {
        path: inner.clone(),
    };
    assert_refused(&setup.engine(), &item, &holds);
    let at_itself = setup.item("notes/inner");
    assert_refused(&setup.engine(), &at_itself, &holds);
    // Even if someone claims that a scan went inside.
    assert_refused(&setup.engine(), &claimed_as_is(&inner), &holds);
    assert!(inner.join("on the disk").exists() && setup.exists("notes/one"));
    drop(image);

    // And one attached just before its folder is opened.
    let setup = Setup::new();
    let image = Arc::new(Image::new());
    let inner = setup.path("notes/inner");
    let (attaching, folder) = (Arc::clone(&image), inner.clone());
    let engine = setup.engine_at(move |moment, path| {
        if moment == Moment::Opening && path == folder {
            attaching.attach(&current(&folder));
        }
    });
    let outcome = delete_one(&engine, &setup.item("notes"));
    assert_failed(
        &outcome,
        "notes/inner\" was changed",
        Gone::Part { size: 0 },
    );
    assert!(inner.join("on the disk").exists());
    // Whoever has the image last detaches it, and only this thread is waited
    // for at the end.
    drop(engine);
    while Arc::strong_count(&image) > 1 {
        std::thread::yield_now();
    }
}

#[test]
fn an_item_partly_in_the_cloud_is_refused() {
    let mut setup = Setup::new();
    // Only macOS can mark an entry cloud-only, so a harmless flag stands in.
    setup.is_cloud_only = |stat| stat.st_flags & 1 != 0;
    for path in ["notes/inner/three", "notes/inner", "notes", "letter"] {
        let item = setup.item(path.split('/').next().unwrap());
        chflags("nodump", &setup.path(path));
        let path = setup.path(path);
        assert_refused(
            &setup.engine(),
            &item,
            &Refusal::CloudOnly { path: path.clone() },
        );
        chflags("dump", &path);
        assert!(path.exists());
    }
}

#[test]
fn an_item_that_became_careful_is_refused() {
    let setup = Setup::new();
    let item = setup.item("shop/node_modules");
    let seen = check(&setup.engine(), &item).unwrap();
    let request = Request::new(item.clone(), Method::Permanent, seen).typed("node_modules");
    fs::remove_file(setup.path("shop/package.json")).unwrap();

    let outcome = delete(&setup.engine(), vec![request]);

    assert_eq!(outcome, [Outcome::Refused(Refusal::Changed)]);
    assert_eq!(check(&setup.engine(), &item), Ok(allowed(Careful)));
    assert!(setup.exists("shop/node_modules/pad/index.js"));
}

#[test]
fn evidence_that_goes_away_after_the_recheck_counts_too() {
    let setup = Setup::new();
    let item = setup.item("shop/node_modules");
    let evidence = setup.path("shop/package.json");
    let engine = setup.engine_at(move |moment, _| {
        if moment == Moment::Rechecked {
            fs::remove_file(&evidence).unwrap();
        }
    });
    let request = Request::new(item, Method::Permanent, allowed(Safe));

    let outcome = delete(&engine, vec![request]);

    assert_eq!(outcome, [Outcome::Refused(Refusal::Changed)]);
    assert!(setup.exists("shop/node_modules/pad/index.js"));
}

#[test]
fn a_cache_that_a_variable_moved_is_still_safe() {
    let mut setup = Setup::new();
    for file in ["0a4a581eaed68952.npm", "pad@1.0.0@@@1/index.js"] {
        setup.pretend.touch(&format!("moved/bun/{file}"));
    }
    setup.environment = vec![("BUN_INSTALL_CACHE_DIR", "moved/bun")];
    let item = claimed_like_scan(&setup, "moved/bun");

    assert_eq!(check(&setup.engine(), &item).unwrap().level, Safe);
    setup.environment.clear();
    assert_eq!(check(&setup.engine(), &item).unwrap().level, Careful);
}

/// An item as a Cache Check finds it, where only a variable says what it is.
fn claimed_like_scan(setup: &Setup, path: &str) -> ScannedItem {
    let environment = setup.environment();
    let (mut scan, reporter) = Scan::channel(&setup.pretend.root, 0);
    crate::disk::walk_caches(&environment, &reporter, &setup.pretend.mac, |_| false);
    scan.wait();
    let path = setup.pretend.root.join(path);
    let mut found = scan.reclaimable();
    let id = found.find(|item| item.path() == path).unwrap().entry.id;
    scan.item(id)
}

/// The Unsaved Work of these repos, none of which can be checked.
fn unchecked(repos: &[PathBuf]) -> Vec<Warning> {
    let warning = |repo: &PathBuf| Warning::UnsavedWork {
        repo: repo.clone(),
        work: UnsavedWork::Unchecked,
    };
    repos.iter().map(warning).collect()
}

#[test]
fn a_repo_in_at_or_around_an_item_is_never_passed_over() {
    for (git, item, repo) in [
        ("notes/.git/HEAD", "notes", "notes"),
        ("notes/inner/.git", "notes", "notes/inner"),
        ("notes/inner/.GIT/HEAD", "notes", "notes/inner"),
        (".git/HEAD", "notes", ""),
        ("shop/.git", "shop/node_modules", "shop"),
        ("notes/.git/HEAD", "notes/one", "notes"),
        // As `git init --bare` leaves it.
        ("notes/bare/HEAD", "notes", "notes/bare"),
        ("notes/bare/HEAD", "notes/bare/refs", "notes/bare"),
    ] {
        let setup = Setup::new();
        setup.pretend.touch(&format!("{HOME}/projects/{git}"));
        if git.contains("bare") {
            for folder in ["objects", "refs"] {
                fs::create_dir(setup.path("notes/bare").join(folder)).unwrap();
            }
        }
        let repo = setup.path(repo);
        let item = setup.item(item);

        let found = check(&setup.engine(), &item).unwrap();
        // Nothing else about it may be known, but it is the only one.
        assert!(
            found
                .warnings
                .contains(&unchecked(std::slice::from_ref(&repo))[0]),
            "{git}"
        );
        let of_it = |warning: &Warning| matches!(warning, Warning::UnsavedWork { repo: found, .. } if *found == repo);
        assert!(
            found.warnings.iter().all(of_it),
            "{git}: {:?}",
            found.warnings
        );
        // Not without having seen it, and even a safe item takes its name.
        let unseen = Outcome::Refused(Refusal::UnseenWork);
        assert_eq!(delete_one(&setup.engine(), &item), unseen);
        let request = Request::new(item.clone(), Method::Permanent, found);
        let unnamed = delete(&setup.engine(), vec![request.clone()]);
        assert_eq!(unnamed, [Outcome::Refused(Refusal::NameNeeded)]);
        assert!(item.path().exists());
        let named = request.typed(item.name());
        assert_eq!(delete(&setup.engine(), vec![named]), [Outcome::Deleted]);
    }
}

#[test]
fn an_item_with_a_repo_inside_follows_the_stricter_rule() {
    let setup = Setup::new();
    setup
        .pretend
        .touch(&format!("{HOME}/projects/shop/node_modules/fork/.git/HEAD"));
    let item = setup.item("shop/node_modules");
    let found = check(&setup.engine(), &item).unwrap();
    assert_eq!(found.level, Careful);
    // The interface can't make it safe again.
    let seen = Allowed {
        level: Safe,
        ..found
    };
    let request = Request::new(item, Method::Permanent, seen).typed("node_modules");
    let outcome = delete(&setup.engine(), vec![request]);
    assert_eq!(outcome, [Outcome::Refused(Refusal::Changed)]);
    assert!(setup.exists("shop/node_modules/fork/.git/HEAD"));
}

#[test]
fn an_item_holding_files_that_git_tracks_is_careful() {
    let setup = Setup::new();
    let item = setup.item("shop/node_modules");
    assert_eq!(item.level(), Safe);
    // An index that can't be understood may list anything.
    setup
        .pretend
        .touch(&format!("{HOME}/projects/shop/.git/HEAD"));
    fs::write(setup.path("shop/.git/index"), "?").unwrap();

    let found = check(&setup.engine(), &item).unwrap();
    assert_eq!(found.level, Careful);
    let seen = Allowed {
        level: Safe,
        ..found
    };
    let request = Request::new(item, Method::Permanent, seen).typed("node_modules");
    let outcome = delete(&setup.engine(), vec![request]);
    assert_eq!(outcome, [Outcome::Refused(Refusal::Changed)]);
}

#[test]
fn a_bulk_deletion_goes_on_past_what_is_refused_or_fails() {
    let setup = Setup::new();
    setup
        .pretend
        .touch(&format!("{HOME}/projects/blog/package.json"));
    setup
        .pretend
        .touch(&format!("{HOME}/projects/blog/node_modules/pad/a.js"));
    let safe = |path| Request::new(setup.item(path), Method::Permanent, allowed(Safe));
    let requests = vec![
        safe("shop/node_modules"),
        safe("blog/node_modules"),
        safe("site/node_modules"),
    ];
    fs::write(setup.path("shop/node_modules/new"), "").unwrap();
    let file = setup.path("blog/node_modules/pad/a.js");
    let engine = setup.engine_at(move |moment, path| {
        if moment == Moment::Opening && path == file.parent().unwrap() {
            fs::write(current(&file), "more").unwrap();
        }
    });

    let outcomes = delete(&engine, requests);

    assert_eq!(outcomes[0], Outcome::Refused(Refusal::Changed));
    assert_failed(&outcomes[1], "a.js\" was changed", Gone::Nothing);
    assert_eq!(outcomes[2], Outcome::Deleted);
}

#[test]
fn repeated_and_overlapping_requests_are_safe() {
    let setup = Setup::new();
    let safe = |path| Request::new(setup.item(path), Method::Permanent, allowed(Safe));
    let requests = vec![safe("shop/node_modules"), safe("shop/node_modules")];
    assert_eq!(
        delete(&setup.engine(), requests),
        [Outcome::Deleted, Outcome::Refused(Refusal::Missing)]
    );

    // What was inside is gone, so the folder around has changed.
    let around = setup.item("site");
    let inside = setup.item("site/node_modules");
    assert_eq!(delete_one(&setup.engine(), &inside), Outcome::Deleted);
    assert_refused(&setup.engine(), &around, &Refusal::Changed);
    let (around, inside) = (setup.item("notes"), setup.item("notes/inner"));
    assert_eq!(delete_one(&setup.engine(), &around), Outcome::Deleted);
    assert_refused(&setup.engine(), &inside, &Refusal::Missing);
    assert!(setup.exists("site/package.json"));
}

#[test]
fn the_trash_is_refused_and_never_becomes_a_permanent_deletion() {
    let setup = Setup::new();
    let item = setup.item("notes");
    let trash = Request::new(item, Method::Trash, allowed(Careful));
    let outcome = delete(&setup.engine(), vec![trash.clone()]);
    assert_eq!(outcome, [Outcome::Refused(Refusal::TrashUnavailable)]);
    assert!(setup.exists("notes/one"));
    // The same checks come first.
    fs::write(setup.path("notes/new"), "").unwrap();
    let outcome = delete(&setup.engine(), vec![trash]);
    assert_eq!(outcome, [Outcome::Refused(Refusal::Changed)]);
}

#[test]
fn a_stopped_deletion_starts_on_nothing_more() {
    let setup = Setup::new();
    let safe = |path| Request::new(setup.item(path), Method::Permanent, allowed(Safe));
    let requests = vec![safe("shop/node_modules"), safe("site/node_modules")];
    let (reached, wait) = std::sync::mpsc::channel();
    let (go_on, stopped) = std::sync::mpsc::channel::<()>();
    let stopped = Mutex::new(stopped);
    let engine = setup.engine_at(move |moment, _| {
        if moment == Moment::Rechecked {
            reached.send(()).unwrap();
            stopped.lock().unwrap().recv().unwrap();
        }
    });

    let mut deletion = engine.delete(requests);
    wait.recv().unwrap();
    deletion.stop();
    go_on.send(()).unwrap();
    deletion.wait();

    let outcomes: Vec<_> = deletion.results().map(|r| r.outcome.unwrap()).collect();
    assert_eq!(
        outcomes,
        [&Outcome::Deleted, &Outcome::Refused(Refusal::Stopped)]
    );
    assert!(setup.exists("site/node_modules/pad/index.js"));
}

/// Deletes `notes` while something takes the place of `swapped`, once, at
/// this moment for the entry `at`. What was there is kept as `kept`.
fn swap(
    (moment, at): (Moment, &str),
    swapped: &str,
    replace: impl Fn(&Path, &Path) + Send + Sync + 'static,
) -> (Setup, Outcome) {
    let setup = Setup::new();
    setup.pretend.touch(&format!("{HOME}/precious/one"));
    setup.pretend.touch(&format!("{HOME}/precious/inner/three"));
    setup.pretend.touch(&format!("{HOME}/precious/notes/one"));
    let precious = setup.pretend.root.join(HOME).join("precious");
    let (at, swapped) = (setup.path(at), setup.path(swapped));
    let kept = setup.pretend.root.join(HOME).join("kept");
    let once = AtomicBool::new(true);
    let engine = setup.engine_at(move |now, path| {
        if now == moment && path == at && once.swap(false, Ordering::Relaxed) {
            let place = current(&swapped);
            fs::rename(&place, &kept).unwrap();
            replace(&place, &precious);
        }
    });
    let outcome = delete_one(&engine, &setup.item("notes"));
    for file in ["one", "inner/three", "notes/one"] {
        let file = setup.pretend.root.join(HOME).join("precious").join(file);
        assert!(file.exists(), "{file:?}");
    }
    (setup, outcome)
}

fn kept(setup: &Setup, path: &str) -> bool {
    setup
        .pretend
        .root
        .join(HOME)
        .join("kept")
        .join(path)
        .exists()
}

fn link(place: &Path, precious: &Path) {
    symlink(precious, place).unwrap();
}

#[test]
fn a_folder_around_the_item_swapped_for_a_link_is_not_followed() {
    // Before the last look nothing is touched.
    let (setup, outcome) = swap((Moment::Rechecked, "notes"), "", link);
    assert!(
        matches!(outcome, Outcome::Refused(Refusal::Uncertain { .. })),
        "{outcome:?}"
    );
    assert!(kept(&setup, "notes/one"));
    // Later it is noticed before the next removal.
    let (setup, outcome) = swap((Moment::Opening, "notes"), "", link);
    assert_failed(&outcome, "moved or replaced", Gone::Nothing);
    assert!(kept(&setup, "notes/one") && kept(&setup, "notes/inner/three"));
}

#[test]
fn a_folder_around_the_item_swapped_during_the_last_check_loses_only_what_was_checked() {
    let (setup, outcome) = swap((Moment::Removing, "notes/one"), "", link);
    assert_failed(&outcome, "moved or replaced", Gone::Part { size: 0 });
    assert!(!kept(&setup, "notes/one"));
    assert!(kept(&setup, "notes/two") || kept(&setup, "notes/inner/three"));
}

#[test]
fn the_item_swapped_for_a_link_or_folder_is_not_followed() {
    let folder = |place: &Path, _: &Path| {
        fs::create_dir(place).unwrap();
        fs::write(place.join("one"), "mine").unwrap();
    };
    for moment in [Moment::Rechecked, Moment::Opening] {
        for (linked, (setup, outcome)) in [
            (true, swap((moment, "notes"), "notes", link)),
            (false, swap((moment, "notes"), "notes", folder)),
        ] {
            if moment == Moment::Rechecked {
                assert_eq!(outcome, Outcome::Refused(Refusal::Replaced));
            } else {
                assert_failed(&outcome, "was changed, moved or replaced", Gone::Nothing);
            }
            assert!(kept(&setup, "one") && kept(&setup, "inner/three"));
            assert!(linked || setup.exists("notes/one"));
        }
    }
}

#[test]
fn a_folder_inside_swapped_for_a_link_or_folder_is_not_followed() {
    let folder = |place: &Path, _: &Path| {
        fs::create_dir(place).unwrap();
        fs::write(place.join("three"), "mine").unwrap();
    };
    for (setup, outcome) in [
        swap((Moment::Opening, "notes/inner"), "notes/inner", link),
        swap((Moment::Opening, "notes/inner"), "notes/inner", folder),
    ] {
        assert_failed(
            &outcome,
            "was changed, moved or replaced",
            Gone::Part { size: 0 },
        );
        assert!(kept(&setup, "three") && setup.exists("notes/inner"));
    }
    // While it is open and being emptied.
    let at = (Moment::Removing, "notes/inner/three");
    let (setup, outcome) = swap(at, "notes/inner", link);
    assert_failed(
        &outcome,
        "was changed, moved or replaced",
        Gone::Part { size: 0 },
    );
    assert!(setup.path("notes/inner").is_symlink());
}

/// macOS can't make a removal depend on what is removed, so this is as much
/// as can be lost to a swap at the very last moment: the new entry itself.
#[test]
fn a_swap_right_before_a_removal_costs_at_most_the_new_entry() {
    // A link in place of a file goes, and what it leads to stays.
    let at = (Moment::Removing, "notes/one");
    let (setup, outcome) = swap(at, "notes/one", link);
    // Nothing tells afterwards that it was another one.
    assert_eq!(outcome, Outcome::Deleted);
    assert!(setup.pretend.root.join(HOME).join("kept").exists());

    // A folder in place of a file stays, with what is inside.
    let (setup, outcome) = swap(at, "notes/one", |place, _| {
        fs::create_dir(place).unwrap();
        fs::write(place.join("mine"), "").unwrap();
    });
    let Outcome::Failed(_) = outcome else {
        panic!("{outcome:?}");
    };
    assert!(setup.exists("notes/one/mine"));

    // So does a link or a folder with something inside in place of a folder.
    let folder = |place: &Path, _: &Path| {
        fs::create_dir(place).unwrap();
        fs::write(place.join("mine"), "").unwrap();
    };
    for path in ["notes/inner", "notes"] {
        let (setup, outcome) = swap((Moment::Removing, path), path, folder);
        assert_failed(
            &outcome,
            "was changed, moved or replaced",
            Gone::Part { size: 0 },
        );
        assert!(setup.path(path).join("mine").exists());
        let (setup, outcome) = swap((Moment::Removing, path), path, link);
        assert_failed(
            &outcome,
            "was changed, moved or replaced",
            Gone::Part { size: 0 },
        );
        assert!(setup.path(path).is_symlink());
    }
}

#[test]
fn what_appears_or_changes_during_the_deletion_stops_it() {
    type Change = fn(&Path);
    let changes: [(Moment, &str, Change, &str); 5] = [
        // Not listed yet.
        (
            Moment::Opening,
            "notes/inner",
            |notes| fs::write(notes.join("inner/new"), "").unwrap(),
            "notes/inner/new",
        ),
        // Listed already, so only the folder itself can't go.
        (
            Moment::Removing,
            "notes/inner/three",
            |notes| fs::write(notes.join("inner/new"), "").unwrap(),
            "notes/inner/new",
        ),
        (
            Moment::Opening,
            "notes/inner",
            |notes| fs::write(notes.join("inner/three"), "more").unwrap(),
            "notes/inner/three",
        ),
        (
            Moment::Removing,
            "notes",
            |notes| fs::write(notes.join("new"), "").unwrap(),
            "notes/new",
        ),
        (
            Moment::Removing,
            "notes/inner",
            |notes| fs::write(notes.join("inner/new"), "").unwrap(),
            "notes/inner/new",
        ),
    ];
    for (moment, at, change, left) in changes {
        let setup = Setup::new();
        let (at, notes) = (setup.path(at), setup.path("notes"));
        let engine = setup.engine_at(move |now, path| {
            if now == moment && path == at {
                change(&current(&notes));
            }
        });
        let outcome = delete_one(&engine, &setup.item("notes"));
        assert_failed(&outcome, "was changed", Gone::Part { size: 0 });
        assert!(setup.exists(left), "{left}");
        assert!(!setup.exists("notes/one"));
    }
}

#[test]
fn a_failure_says_how_much_is_gone() {
    let setup = Setup::new();
    for file in ["notes/one", "notes/two"] {
        let file = File::create(setup.path(file)).unwrap();
        io::Write::write_all(&mut &file, &vec![1; 100_000]).unwrap();
        file.sync_all().unwrap();
    }
    let size = |file| fs::metadata(setup.path(file)).unwrap().blocks() * 512;
    let expected = size("notes/one") + size("notes/two");
    let locked = setup.path("notes/inner");
    let engine = setup.engine_at(move |moment, path| {
        // Seen before the checks, it would count as a change.
        if moment == Moment::Removing && path == locked.join("three") {
            mode(&current(&locked), 0o500);
        }
    });

    let mut deletion = engine.delete(vec![request(&setup.item("notes"))]);
    deletion.wait();
    mode(&setup.path("notes/inner"), 0o700);

    let outcome = deletion.results().next().unwrap().outcome.unwrap();
    assert_failed(outcome, "Permission denied", Gone::Part { size: expected });
    assert_eq!(deletion.space().deleted, expected);
    assert!(setup.exists("notes/inner/three"));
}

#[test]
fn whatever_cannot_be_changed_is_refused_and_left_as_it_is() {
    let setup = Setup::new();
    for folder in ["notes/inner", "notes", ""] {
        let folder = setup.path(folder);
        mode(&folder, 0o500);
        let item = setup.item("notes");
        assert_uncertain(
            &setup.engine(),
            &item,
            "can't be changed: Permission denied",
        );
        assert_eq!(fs::metadata(&folder).unwrap().mode() & 0o777, 0o500);
        mode(&folder, 0o700);
    }
    let item = setup.item("notes");
    mode(&setup.path(""), 0o300);
    assert_uncertain(&setup.engine(), &item, "can't be read: Permission denied");
    mode(&setup.path(""), 0o700);
    for (path, item) in [
        ("notes/inner/three", "notes"),
        ("notes/inner", "notes"),
        ("notes", "notes"),
        ("letter", "letter"),
    ] {
        let path = setup.path(path);
        chflags("uchg", &path);
        let flags = || rustix::fs::lstat(&path).unwrap().st_flags;
        let before = flags();
        let item = setup.item(item);
        assert_uncertain(&setup.engine(), &item, "has a flag that keeps it");
        assert_eq!(flags(), before);
        chflags("nouchg", &path);
    }
    assert!(setup.exists("notes/inner/three") && setup.exists("notes/one"));
}

/// Makes `depth` folders inside each other.
fn nest(folder: &Path, depth: usize) {
    let mut path = folder.to_path_buf();
    path.extend(std::iter::repeat_n("d", depth));
    fs::create_dir_all(&path).unwrap();
    fs::write(path.join("f"), "").unwrap();
}

#[test]
fn a_very_deep_folder_takes_few_open_files() {
    // The limits are those of a whole process, so it gets one of its own.
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.args([
        "deletion::engine::tests::deleting_a_deep_folder",
        "--exact",
        "--ignored",
    ]);
    // SAFETY: only makes system calls that are safe after a fork.
    unsafe {
        command.pre_exec(|| {
            let limit = libc::rlimit {
                rlim_cur: 64,
                rlim_max: 64,
            };
            match libc::setrlimit(libc::RLIMIT_NOFILE, &limit) {
                0 => Ok(()),
                _ => Err(io::Error::last_os_error()),
            }
        });
    }
    let output = command.output().unwrap();
    let printed = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && printed.contains("1 passed"),
        "{printed}"
    );
}

#[test]
#[ignore = "started by the test of deep folders"]
fn deleting_a_deep_folder() {
    let setup = Setup::new();
    let deep = setup.path("deep");
    // As deep as a path can get.
    let growth = name_aside(OsStr::new("deep")).len() - "deep".len();
    let depth = (1000 - growth - deep.as_os_str().len()) / 2;
    assert!(depth > 300);
    nest(&deep, depth);

    assert_eq!(
        delete_one(&setup.engine(), &setup.item("deep")),
        Outcome::Deleted
    );
    assert!(!setup.exists("deep"));
}

#[test]
fn a_folder_too_deep_for_a_path_is_refused() {
    let setup = Setup::new();
    let deep = setup.path("deep");
    nest(&deep, 300);
    // One folder made elsewhere and moved inside gets past the longest path.
    nest(&setup.path("more"), 300);
    let bottom: PathBuf = [deep.clone()]
        .into_iter()
        .chain(vec!["d".into(); 300])
        .collect();
    fs::rename(setup.path("more"), bottom.join("more")).unwrap();

    let item = setup.item("deep");

    assert_uncertain(&setup.engine(), &item, "can't be read");
    assert!(bottom.join("f").exists());
    fs::rename(bottom.join("more"), setup.path("more")).unwrap();
}

#[test]
fn programs_that_use_an_item_are_named_but_do_not_prevent_deleting_it() {
    let setup = Setup::new();
    let item = setup.item("notes");
    let stat = fs::metadata(setup.path("notes/inner/three")).unwrap();
    let (device, inode) = (stat.dev(), stat.ino());
    let own = std::process::id();
    let answers = [
        (
            0,
            format!("p7\ncnode\nfcwd\nD{device:#x}\ni{inode}\np8\ncvim\nf4\nD0x1\ni{inode}\n"),
            vec!["node"],
            false,
        ),
        // Failing may mean that some are missing.
        (
            1,
            format!("p7\nczsh\nf1\nD{device:#x}\ni{inode}\n"),
            vec!["zsh"],
            true,
        ),
        (
            0,
            format!("p{own}\nckspace\nf1\nD{device:#x}\ni{inode}\n"),
            vec![],
            false,
        ),
        (0, String::new(), vec![], true),
        (0, "p7\nczsh\nf1\nDwhat\ni?\n".into(), vec![], true),
    ];
    for (code, printed, programs, unknown) in answers {
        let programs: Vec<String> = programs.into_iter().map(Into::into).collect();
        let mut expected = Vec::new();
        if !programs.is_empty() {
            expected.push(Warning::InUse { programs });
        }
        if unknown {
            expected.push(Warning::UseUnknown);
        }
        let other = Setup::with_answer(&setup, code, &printed);
        assert_eq!(
            check(&other, &item).unwrap().warnings,
            expected,
            "{printed}"
        );
    }
    assert_eq!(delete_one(&setup.engine(), &item), Outcome::Deleted);
}

impl Setup {
    /// An engine for the same Mac on which `lsof` prints this.
    fn with_answer(&self, code: i32, printed: &str) -> Engine {
        let mac = self.pretend.mac.clone();
        let programs = crate::programs::tests::PretendPrograms::default();
        programs.answer(LSOF, code, printed);
        let mac = mac.with_programs(programs);
        self.engine_on(move || Ok(mac.clone()), |_, _| {})
    }
}

#[test]
fn without_an_answer_from_lsof_the_use_is_unknown() {
    let setup = Setup::new();
    let item = setup.item("notes");
    let programs = crate::programs::tests::PretendPrograms::default();
    let mac = setup.pretend.mac.clone().with_programs(programs);
    let engine = setup.engine_on(move || Ok(mac.clone()), |_, _| {});

    assert_eq!(
        check(&engine, &item).unwrap().warnings,
        [Warning::UseUnknown]
    );
}

#[test]
fn the_real_lsof_finds_a_program_in_a_folder() {
    let setup = Setup::new();
    let item = setup.item("notes");
    let mut sleep = Command::new("/bin/sleep");
    let mut sleep = sleep
        .arg("60")
        .current_dir(setup.path("notes/inner"))
        .spawn()
        .unwrap();
    let mac = setup.pretend.mac.clone();
    let mac = mac.with_programs(crate::programs::RealPrograms {
        limit: Duration::from_secs(60),
    });
    let engine = setup.engine_on(move || Ok(mac.clone()), |_, _| {});

    let found = check(&engine, &item);
    sleep.kill().unwrap();
    sleep.wait().unwrap();

    let warnings = found.unwrap().warnings;
    let programs = vec!["sleep".to_owned()];
    assert!(
        warnings.contains(&Warning::InUse { programs }),
        "{warnings:?}"
    );
}

#[test]
fn a_mac_that_cannot_be_read_refuses_everything() {
    let setup = Setup::new();
    let item = setup.item("notes");
    let engine = setup.engine_on(|| Err(io::Error::other("no list of disks")), |_, _| {});
    assert_uncertain(&engine, &item, "no list of disks");
    assert!(setup.exists("notes/one"));
}

/// No test can make a firmlink, so this looks at one of this Mac. It only makes
/// the recheck, which has no way to delete anything.
#[test]
fn a_real_firmlink_leads_to_the_same_item() {
    let temp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(temp.path()).unwrap();
    fs::create_dir(root.join("item")).unwrap();
    fs::write(root.join("item/file"), "").unwrap();
    let data = Path::new("/System/Volumes/Data").join(root.strip_prefix("/").unwrap());
    let environment = Environment::default();
    let context = Context {
        environment: &environment,
        is_cloud_only: cloud::is_cloud_only,
        unlinked: &Unlinked::default(),
    };
    let recheck = |item: &ScannedItem| {
        cloud::forbid_downloads().unwrap();
        Rechecked::new(item, &Mac::read().unwrap(), &context, Arc::default())
    };
    for path in [&root, &data] {
        let mut scan = crate::scan(path).unwrap();
        scan.wait();
        let found = recheck(&item_of(&scan, "item")).unwrap_or_else(|r| panic!("{path:?}: {r}"));
        assert_eq!(found.folder_path, root);
    }
    // Key folders are protected by either path.
    for path in [
        "/Users",
        "/System/Volumes/Data/Users",
        "/usr",
        "/System/Volumes/Data/private",
    ] {
        let refused = recheck(&claimed_as_is(Path::new(path))).err();
        assert!(
            matches!(refused, Some(Refusal::Protected(_))),
            "{path}: {refused:?}"
        );
    }
}

#[test]
fn a_lookalike_folder_made_of_the_same_files_is_left_alone() {
    let kept = |place: &Path| {
        let home = place.ancestors().find(|path| path.ends_with(HOME)).unwrap();
        home.join("kept")
    };
    let at = (Moment::Opening, "notes/inner");
    let (setup, outcome) = swap(at, "notes/inner", move |place, _| {
        fs::create_dir(place).unwrap();
        fs::hard_link(kept(place).join("three"), place.join("three")).unwrap();
    });
    assert_failed(&outcome, "was changed", Gone::Part { size: 0 });
    assert!(setup.exists("notes/inner/three"));

    // A link to the very folder, which was moved elsewhere to save it.
    let (setup, outcome) = swap(at, "notes/inner", move |place, _| {
        symlink(kept(place), place).unwrap();
    });
    assert_failed(&outcome, "was changed", Gone::Part { size: 0 });
    assert!(self::kept(&setup, "three"));
}

#[test]
fn a_new_file_is_noticed_even_if_the_time_of_its_folder_was_set_back() {
    let setup = Setup::new();
    let inner = setup.path("notes/inner");
    let engine = setup.engine_at(move |moment, path| {
        if moment == Moment::Opening && path == inner {
            let inner = current(&inner);
            let modified = fs::metadata(&inner).unwrap().modified().unwrap();
            fs::write(inner.join("new"), "").unwrap();
            File::open(&inner).unwrap().set_modified(modified).unwrap();
        }
    });

    let outcome = delete_one(&engine, &setup.item("notes"));

    assert_failed(&outcome, "was changed", Gone::Part { size: 0 });
    assert!(setup.exists("notes/inner/new") && setup.exists("notes/inner/three"));
}

#[test]
fn a_file_rewritten_with_its_time_set_back_is_refused() {
    let setup = Setup::new();
    for (path, item) in [("letter", "letter"), ("notes/inner/three", "notes")] {
        let item = setup.item(item);
        let path = setup.path(path);
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        fs::write(&path, "more").unwrap();
        let file = File::options().write(true).open(&path).unwrap();
        file.set_modified(modified).unwrap();
        assert_refused(&setup.engine(), &item, &Refusal::Changed);
        assert!(path.exists());
    }
}

#[test]
fn a_file_is_only_gone_with_its_last_link() {
    for (kept, whole) in [(true, false), (false, true)] {
        let setup = Setup::new();
        let file = File::create(setup.path("notes/one")).unwrap();
        io::Write::write_all(&mut &file, &vec![1; 100_000]).unwrap();
        file.sync_all().unwrap();
        let size = file.metadata().unwrap().blocks() * 512;
        fs::remove_file(setup.path("notes/two")).unwrap();
        // Either deleted with the first link, or left with the last folder.
        let other = if kept {
            "notes/inner/link"
        } else {
            "notes/link"
        };
        fs::hard_link(setup.path("notes/one"), setup.path(other)).unwrap();
        let inner = setup.path("notes/inner");
        let engine = setup.engine_at(move |moment, path| {
            if moment == Moment::Opening && path == inner {
                fs::write(current(&inner).join("new"), "").unwrap();
            }
        });
        let outcome = delete_one(&engine, &setup.item("notes"));
        let size = if whole { size } else { 0 };
        assert_failed(&outcome, "was changed", Gone::Part { size });
    }
}

#[test]
fn a_list_that_denies_deleting_is_a_refusal() {
    for path in ["notes/inner/three", "notes/inner", "notes", "letter"] {
        let setup = Setup::new();
        let chmod = |change: &str| {
            let mut chmod = Command::new("/bin/chmod");
            let status = chmod
                .args([change, "everyone deny delete"])
                .arg(setup.path(path));
            assert!(status.status().unwrap().success());
        };
        chmod("+a");
        let item = setup.item(path.split('/').next().unwrap());
        let refused = check(&setup.engine(), &item);
        let outcome = delete_one(&setup.engine(), &item);
        chmod("-a");
        let refused = refused.unwrap_err();
        assert!(
            refused.to_string().contains("can't be changed"),
            "{path}: {refused}"
        );
        assert_eq!(outcome, Outcome::Refused(refused));
        assert!(setup.exists(path) && setup.exists("notes/one"));
    }
}

#[test]
fn a_file_that_goes_to_the_cloud_during_the_deletion_stays() {
    let mut setup = Setup::new();
    // A harmless flag stands in, as above.
    setup.is_cloud_only = |stat| stat.st_flags & 1 != 0;
    let inner = setup.path("notes/inner");
    let engine = setup.engine_at(move |moment, path| {
        if moment == Moment::Opening && path == inner {
            chflags("nodump", &current(&inner).join("three"));
        }
    });

    let outcome = delete_one(&engine, &setup.item("notes"));

    assert_failed(&outcome, "only in the cloud now", Gone::Part { size: 0 });
    assert!(setup.exists("notes/inner/three"));
}

#[test]
fn a_swap_right_before_the_item_is_renamed_is_undone() {
    let folder = |place: &Path, _: &Path| {
        fs::create_dir(place).unwrap();
        fs::write(place.join("one"), "mine").unwrap();
    };
    let (setup, outcome) = swap((Moment::Renaming, "notes"), "notes", folder);
    assert_failed(&outcome, "was changed, moved or replaced", Gone::Nothing);
    assert_eq!(fs::read(setup.path("notes/one")).unwrap(), b"mine");
    assert!(kept(&setup, "one"));

    let (setup, outcome) = swap((Moment::Renaming, "notes"), "notes", link);
    assert_failed(&outcome, "was changed, moved or replaced", Gone::Nothing);
    assert!(setup.path("notes").is_symlink() && kept(&setup, "one"));
}

#[test]
fn something_new_with_the_name_of_the_item_stays() {
    // The deletion goes on, as it is about the item only.
    let setup = Setup::new();
    let notes = setup.path("notes");
    let engine = setup.engine_at(move |moment, _| {
        if moment == Moment::Renamed {
            fs::create_dir(&notes).unwrap();
            fs::write(notes.join("one"), "mine").unwrap();
        }
    });
    assert_eq!(delete_one(&engine, &setup.item("notes")), Outcome::Deleted);
    assert_eq!(fs::read(setup.path("notes/one")).unwrap(), b"mine");
    assert_eq!(fs::read_dir(setup.path("notes")).unwrap().count(), 1);

    // If it can't go on, the item isn't moved back over the new one, and the
    // user is told where it is.
    let setup = Setup::new();
    let notes = setup.path("notes");
    let engine = setup.engine_at(move |moment, _| {
        if moment == Moment::Renamed {
            fs::write(current(&notes).join("inner/new"), "").unwrap();
            fs::write(&notes, "mine").unwrap();
        }
    });
    let outcome = delete_one(&engine, &setup.item("notes"));
    assert_failed(&outcome, "What is left of it is now", Gone::Nothing);
    assert_eq!(fs::read(setup.path("notes")).unwrap(), b"mine");
    fs::remove_file(setup.path("notes")).unwrap();
    let left = current(&setup.path("notes"));
    assert_failed(&outcome, left.to_str().unwrap(), Gone::Nothing);
    assert!(left.join("inner/three").exists() && left.join("inner/new").exists());
}

#[test]
fn a_stranger_that_cannot_be_moved_back_is_not_called_the_item() {
    let setup = Setup::new();
    let (notes, kept) = (setup.path("notes"), setup.path("kept"));
    let engine = setup.engine_at(move |moment, _| match moment {
        Moment::Renaming => {
            fs::rename(&notes, &kept).unwrap();
            fs::write(&notes, "a stranger").unwrap();
        }
        Moment::Renamed => fs::write(&notes, "another").unwrap(),
        _ => {}
    });
    let outcome = delete_one(&engine, &setup.item("notes"));
    assert_failed(
        &outcome,
        "Something that took its place is now",
        Gone::Nothing,
    );
    assert_eq!(fs::read(setup.path("notes")).unwrap(), b"another");
    assert!(setup.exists("kept/inner/three"));
}

#[test]
fn a_name_for_the_removal_fits_and_tells_where_it_is_from() {
    for name in ["draft", &"n".repeat(255), &"\u{e9}".repeat(127)] {
        let setup = Setup::new();
        fs::write(setup.path(name), "").unwrap();
        let aside = name_aside(OsStr::new(name)).into_string().unwrap();
        assert!(aside.len() <= 255 && aside.contains(".kspace-deleting-"));
        assert!(aside.starts_with(&name[..4]));
        assert_ne!(aside, name_aside(OsStr::new(name)).into_string().unwrap());
        let outcome = delete_one(&setup.engine(), &setup.item(name));
        assert_eq!(outcome, Outcome::Deleted);
    }
}

#[test]
fn a_path_that_the_new_name_makes_too_long_is_refused_at_once() {
    let setup = Setup::new();
    let deep = setup.path("deep");
    nest(&deep, (1018 - deep.as_os_str().len()) / 2);
    let item = setup.item("deep");
    assert_uncertain(&setup.engine(), &item, "is too long");
    assert!(setup.exists("deep"));
}

/// Real repos on the pretend Mac, checked by the real git.
impl Setup {
    /// Git with only the settings of the pretend user.
    fn git(&self, folder: &str, arguments: &[&str]) {
        let output = Command::new("/usr/bin/git")
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.pretend.root.join(HOME))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["-c", "user.name=Sam", "-c", "user.email=sam@example.com"])
            .args(["-c", "init.defaultBranch=main"])
            .args(arguments)
            .current_dir(self.path(folder))
            .output()
            .unwrap();
        assert!(output.status.success(), "{arguments:?}: {output:?}");
    }

    /// Makes a project a repo in which everything is saved and pushed.
    fn clean_repo(&self, folder: &str) {
        fs::write(self.path(folder).join(".gitignore"), "node_modules\n").unwrap();
        let remote = self.pretend.root.join("remotes").join(folder);
        fs::create_dir_all(&remote).unwrap();
        let remote = remote.to_str().unwrap();
        self.git(folder, &["init", "-q", "--bare", remote]);
        self.git(folder, &["init", "-q"]);
        self.git(folder, &["remote", "add", "origin", remote]);
        self.commit(folder);
        self.git(folder, &["push", "-q", "-u", "origin", "main"]);
    }

    fn commit(&self, folder: &str) {
        self.git(folder, &["add", "-A"]);
        self.git(folder, &["commit", "-q", "--allow-empty", "-m", "Work"]);
    }

    /// An engine that can start the real programs.
    fn real_engine(&self, at: impl Fn(Moment, &Path) + Send + Sync + 'static) -> Engine {
        let mac = self.pretend.mac.clone();
        let mac = mac.with_programs(crate::programs::RealPrograms {
            limit: Duration::from_secs(60),
        });
        self.engine_on(move || Ok(mac.clone()), at)
    }
}

#[test]
fn safe_items_in_clean_repos_are_deleted_together() {
    let setup = Setup::new();
    let paths = ["shop/node_modules", "site/node_modules"];
    setup.clean_repo("shop");
    setup.clean_repo("site");
    let engine = setup.real_engine(|_, _| {});
    let requests = paths.map(|path| {
        let item = setup.item(path);
        let seen = check(&engine, &item).unwrap();
        assert_eq!((seen.level, seen.needs_name()), (Safe, false), "{seen:?}");
        Request::new(item, Method::Permanent, seen)
    });

    assert_eq!(
        delete(&engine, requests.into()),
        [Outcome::Deleted, Outcome::Deleted]
    );
    assert!(!paths.iter().any(|path| setup.exists(path)));
    assert!(setup.exists("shop/package.json") && setup.exists("site/.git/HEAD"));
}

#[test]
fn work_that_the_user_was_not_shown_is_a_refusal() {
    let unpushed = |setup: &Setup, commits| Warning::UnsavedWork {
        repo: setup.path("shop"),
        work: UnsavedWork::Unpushed {
            branch: Some("main".into()),
            commits,
        },
    };
    let setup = Arc::new(Setup::new());
    setup.clean_repo("shop");
    setup.commit("shop");
    let engine = setup.real_engine(|_, _| {});
    let item = setup.item("shop");
    let seen = check(&engine, &item).unwrap();
    assert!(seen.warnings.contains(&unpushed(&setup, 1)), "{seen:?}");

    // One more commit, which only a count tells, before the recheck.
    setup.commit("shop");
    let item = setup.item("shop");
    let request = Request::new(item, Method::Permanent, seen).typed("shop");
    let outcome = delete(&engine, vec![request]);
    assert_eq!(outcome, [Outcome::Refused(Refusal::UnseenWork)]);

    // And a repo that can't be checked any more after the recheck.
    let item = setup.item("shop/package.json");
    let seen = check(&engine, &item).unwrap();
    let editing = Arc::clone(&setup);
    let engine = setup.real_engine(move |moment, _| {
        if moment == Moment::Rechecked {
            fs::write(editing.path("shop/.git/HEAD"), "?").unwrap();
        }
    });
    let request = Request::new(item, Method::Permanent, seen).typed("package.json");
    let outcome = delete(&engine, vec![request]);
    assert_eq!(outcome, [Outcome::Refused(Refusal::UnseenWork)]);
    assert!(setup.exists("shop/package.json"));
}

/// Attempts to break the engine.
#[path = "attacks.rs"]
mod attacks;
