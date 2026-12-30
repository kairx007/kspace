//! Runs kspace in a real pseudo-terminal. Checks that the terminal is left as it
//! was, whichever way kspace ends, and what the whole program finds in temporary
//! folders.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use std::{env, thread};

use kspace_core::{
    Allowed, Checking, Deleter, Deletion, EntryId, EntryKind, Level, NewEntry, Outcome, Request,
    Scan, ScannedItem, sample,
};
use kspace_tui::{App, run};
use rustix::process::setsid;
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::termios::{Winsize, tcgetattr, tcsetwinsize};
use tempfile::TempDir;

const BEFORE: &str = "$ typed before kspace";

/// A terminal with a shell's text already on it.
struct Pty {
    /// The end a terminal app holds: keys go in and output comes out.
    keyboard: File,
    /// The end programs hold.
    device: File,
    screen: Arc<Mutex<vt100::Parser>>,
    settings: String,
}

impl Pty {
    fn new() -> Self {
        let controller = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
        grantpt(&controller).unwrap();
        unlockpt(&controller).unwrap();
        let name = ptsname(&controller, Vec::new()).unwrap();
        let device = File::options()
            .read(true)
            .write(true)
            .open(name.to_str().unwrap())
            .unwrap();
        let size = Winsize {
            ws_row: 24,
            ws_col: 100,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        tcsetwinsize(&device, size).unwrap();

        let [rows, columns] = [size.ws_row, size.ws_col].map(|n| n.try_into().unwrap());
        let screen = Arc::new(Mutex::new(vt100::Parser::new(rows, columns, 0)));
        let keyboard = File::from(controller);
        let mut output = keyboard.try_clone().unwrap();
        let parser = Arc::clone(&screen);
        thread::spawn(move || {
            let mut bytes = [0; 4096];
            while let Ok(count @ 1..) = output.read(&mut bytes) {
                parser.lock().unwrap().process(&bytes[..count]);
            }
        });
        let mut pty = Self {
            settings: settings(&device),
            keyboard,
            device,
            screen,
        };
        writeln!(pty.device, "{BEFORE}").unwrap();
        pty.wait_for(BEFORE);
        pty
    }

    fn start(&self, command: &mut Command) -> Child {
        self.start_with(command, self.device.try_clone().unwrap())
    }

    fn start_with(&self, command: &mut Command, stdin: impl Into<Stdio>) -> Child {
        let device = || self.device.try_clone().unwrap();
        command.stdin(stdin).stdout(device()).stderr(device());
        // Cuts the program off from the terminal the tests run in. It isn't
        // given this one as its own, because macOS would then close it when the
        // program ends.
        // SAFETY: only makes a system call that is safe after a fork.
        unsafe {
            command.pre_exec(|| Ok(setsid().map(drop)?));
        }
        command.spawn().unwrap()
    }

    fn press(&mut self, key: char) {
        self.send(&key.to_string());
    }

    /// Sends all of it at once, as a paste would.
    fn send(&mut self, keys: &str) {
        self.keyboard.write_all(keys.as_bytes()).unwrap();
    }

    #[track_caller]
    fn wait_for(&self, text: &str) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !self.text().contains(text) {
            assert!(Instant::now() < deadline, "no {text:?} in\n{}", self.text());
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// The only row that contains this text.
    #[track_caller]
    fn row(&self, text: &str) -> String {
        let screen = self.text();
        let rows: Vec<_> = screen.lines().filter(|row| row.contains(text)).collect();
        assert_eq!(rows.len(), 1, "rows with {text:?} in\n{screen}");
        rows[0].to_owned()
    }

    fn text(&self) -> String {
        self.screen.lock().unwrap().screen().contents()
    }

    /// Checks that kspace has the terminal to itself.
    #[track_caller]
    fn assert_taken_over(&self) {
        assert!(!self.text().contains(BEFORE), "{}", self.text());
        assert!(self.screen.lock().unwrap().screen().alternate_screen());
        assert_ne!(settings(&self.device), self.settings);
    }

    /// Checks that a shell could carry on as if kspace never ran, and returns
    /// what is on the screen.
    #[track_caller]
    fn assert_restored(&mut self) -> String {
        // All earlier output has been read once this has.
        write!(self.device, "$ typed after").unwrap();
        self.wait_for("$ typed after");
        assert_eq!(settings(&self.device), self.settings);
        let text = self.text();
        assert!(text.starts_with(BEFORE), "{text}");
        assert!(!text.contains("Scan"), "{text}");
        let parser = self.screen.lock().unwrap();
        let screen = parser.screen();
        assert!(!screen.alternate_screen());
        assert!(!screen.hide_cursor());
        assert!(!screen.bracketed_paste());
        assert_eq!(screen.mouse_protocol_mode(), vt100::MouseProtocolMode::None);
        text
    }
}

/// Everything that decides how the terminal handles keys and output.
fn settings(device: &File) -> String {
    format!("{:?}", tcgetattr(device).unwrap())
}

/// Waits for the program to end, and stops it if it doesn't.
#[track_caller]
fn wait(mut child: Child) -> ExitStatus {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if Instant::now() > deadline {
            child.kill().unwrap();
            panic!("still running after 20 seconds");
        }
        thread::sleep(Duration::from_millis(5));
    }
}

/// The whole program, for which `home` is the home folder.
fn kspace(home: &TempDir) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_kspace"));
    command.env_clear().env("HOME", home.path());
    command
}

/// A folder holding `photos/beach.jpg`, of 3 MB.
fn photos() -> TempDir {
    let folder = tempfile::tempdir().unwrap();
    fs::create_dir(folder.path().join("photos")).unwrap();
    let beach = File::create(folder.path().join("photos/beach.jpg")).unwrap();
    (&beach).write_all(&vec![1; 3_000_000]).unwrap();
    // So that macOS has settled how much space it takes.
    beach.sync_all().unwrap();
    folder
}

/// Browses [`photos`] and quits, checking the terminal before and after.
fn explore(command: &mut Command) {
    let mut pty = Pty::new();
    let child = pty.start(command);
    pty.wait_for("Scan finished: 2 items, 3.0 MB found");
    pty.wait_for("photos/");
    pty.assert_taken_over();

    pty.press('l');
    pty.wait_for("beach.jpg");
    pty.press('q');

    assert!(wait(child).success());
    let text = pty.assert_restored();
    assert_eq!(text, format!("{BEFORE}\n$ typed after"));
}

#[test]
fn kspace_scans_the_current_folder() {
    let home = tempfile::tempdir().unwrap();
    explore(kspace(&home).current_dir(photos().path()));
}

#[test]
fn kspace_with_a_path_scans_that_folder() {
    let home = tempfile::tempdir().unwrap();
    let kspace = || kspace(&home);
    let folder = photos();
    explore(kspace().arg(folder.path()));
    // Relative to the current folder, even if it looks like an option.
    fs::rename(folder.path().join("photos"), folder.path().join("-odd")).unwrap();
    fs::create_dir(folder.path().join("-odd/photos")).unwrap();
    fs::rename(
        folder.path().join("-odd/beach.jpg"),
        folder.path().join("-odd/photos/beach.jpg"),
    )
    .unwrap();
    explore(kspace().current_dir(folder.path()).args(["--", "-odd"]));
    // Even if it is named like the command for a Cache Check.
    fs::rename(folder.path().join("-odd"), folder.path().join("dev")).unwrap();
    explore(kspace().current_dir(folder.path()).arg("./dev"));
    explore(kspace().current_dir(folder.path()).args(["--", "dev"]));
}

/// A pretend home folder, for tests of what is reclaimable.
struct Home(TempDir);

impl Home {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    fn path(&self, path: &str) -> PathBuf {
        self.0.path().join(path)
    }

    fn write(&self, path: &str, bytes: usize) {
        let path = self.path(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut file = File::create(path).unwrap();
        file.write_all(&vec![1; bytes]).unwrap();
        // So that macOS has settled how much space it takes.
        file.sync_all().unwrap();
    }

    /// Fills the default npm cache with 6 MB.
    fn write_npm_cache(&self) {
        self.write(".npm/_cacache/index-v5/01/a", 1_000);
        self.write(".npm/_cacache/content-v2/sha512/01/a", 6_000_000);
    }

    /// A program for which this is the home folder. Nothing in the environment
    /// leads it to the real one, or to caches that a variable moved.
    fn command(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        command.env_clear().env("HOME", self.0.path());
        command
    }

    fn git(&self, folder: &str, arguments: &[&str]) {
        let mut git = self.command("git");
        git.envs(env::var_os("PATH").map(|path| ("PATH", path)))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .current_dir(self.path(folder));
        let output = git.args(arguments).output().unwrap();
        assert!(output.status.success(), "git {arguments:?}: {output:?}");
    }
}

#[test]
fn reclaimable_shows_what_is_in_the_scanned_folder_and_nothing_else() {
    let home = Home::new();
    home.write("projects/shop/package.json", 10);
    home.write("projects/shop/node_modules/react/index.js", 3_000_000);
    // Nothing says what this is, apart from its name.
    home.write("projects/copy/node_modules/react/index.js", 2_000_000);
    home.write("projects/site/package.json", 10);
    home.write("projects/site/node_modules/react/index.js", 4_000_000);
    home.git("projects/site", &["init", "--quiet"]);
    home.git("projects/site", &["add", "--force", "node_modules"]);
    home.write("projects/engine/Cargo.toml", 10);
    home.write("projects/engine/target/CACHEDIR.TAG", 10);
    home.write("projects/engine/target/debug/engine", 5_000_000);
    home.write("projects/bench/target/results.csv", 7_000_000);
    home.write("projects/api/pyproject.toml", 10);
    home.write("projects/api/main.py", 10);
    home.write("projects/api/__pycache__/main.cpython-312.pyc", 500_000);
    home.write("projects/api/.venv/pyvenv.cfg", 10);
    home.write("projects/api/.venv/lib/pad.py", 1_000_000);
    // Outside the scanned folder.
    home.write_npm_cache();
    home.write("Library/Caches/Arc/data", 1_000_000);

    let mut pty = Pty::new();
    let mut command = home.command(env!("CARGO_BIN_EXE_kspace"));
    let child = pty.start(command.arg(home.path("projects")));
    pty.wait_for("Scan finished");
    pty.press('\t');
    pty.wait_for("Reclaimable in ");

    pty.wait_for("JavaScript dependencies  3 items");
    let text = pty.text();
    let rows = text
        .lines()
        .skip(1)
        .take_while(|row| !row.trim().is_empty());
    // After the size and the bar.
    let categories: Vec<_> = rows
        .map(|row| {
            let name = row.chars().skip(22).collect::<String>();
            (row[2..11].trim().to_owned(), name.trim_end().to_owned())
        })
        .collect();
    let expected = [
        ("12.0 MB", "Rust build output  2 items"),
        ("9.0 MB", "JavaScript dependencies  3 items"),
        ("1.0 MB", "Python virtual environments  1 item"),
        // In whole blocks of the disk.
        ("503.8 KB", "Python bytecode  1 item"),
    ];
    assert_eq!(
        categories,
        expected.map(|(size, name)| (size.into(), name.into())),
        "in\n{text}"
    );
    assert!(text.contains("Total 22.5 MB "), "{text}");

    for (category, total, items) in [
        (
            "Rust build output",
            "12.0 MB",
            &[
                (" 7.0 MB Careful ", " bench/target/"),
                (" 5.0 MB Safe ", " engine/target/"),
            ][..],
        ),
        (
            "JavaScript dependencies",
            "9.0 MB",
            &[
                // Tracked by git.
                (" 4.0 MB Careful ", " site/node_modules/"),
                (" 3.0 MB Safe ", " shop/node_modules/"),
                (" 2.0 MB Careful ", " copy/node_modules/"),
            ],
        ),
        (
            "Python virtual environments",
            "1.0 MB",
            &[(" 1.0 MB Careful ", " api/.venv/")],
        ),
        (
            "Python bytecode",
            "503.8 KB",
            &[(" 503.8 KB Safe ", " api/__pycache__/")],
        ),
    ] {
        pty.press('l');
        pty.wait_for(&format!("{category}, biggest first"));
        pty.wait_for(&format!("Total {total}"));
        let text = pty.text();
        let rows = text.lines().skip(1);
        let rows: Vec<_> = rows.take_while(|row| !row.trim().is_empty()).collect();
        assert_eq!(rows.len(), items.len(), "{text}");
        for (row, (start, path)) in rows.iter().zip(items) {
            assert!(
                row.contains(start) && row.trim_end().ends_with(path),
                "{text}"
            );
        }
        pty.press('h');
        pty.wait_for("Reclaimable in ");
        pty.press('j');
    }
    pty.press('q');
    assert!(wait(child).success());
    pty.assert_restored();
}

#[test]
fn kspace_dev_shows_the_caches_of_the_home_folder() {
    let home = Home::new();
    home.write_npm_cache();
    home.write("Library/Caches/Arc/data", 1_000_000);
    home.write("projects/shop/package.json", 10);
    home.write("projects/shop/node_modules/react/index.js", 3_000_000);

    let mut pty = Pty::new();
    // A folder with the same name in the current one makes no difference.
    home.write("dev/movie.mov", 2_000_000);
    let mut command = home.command(env!("CARGO_BIN_EXE_kspace"));
    let child = pty.start(command.arg("dev").current_dir(home.path("")));
    // Nothing of the real home folder is in here, or it would be much more.
    pty.wait_for("Cache Check finished: 11 items, 7.0 MB found");
    pty.assert_taken_over();
    pty.wait_for("Developer caches on this Mac");
    pty.wait_for("Total 7.0 MB");
    assert!(pty.row("npm cache").contains("6.0 MB"));
    assert!(pty.row("App caches").contains("1.0 MB"));
    assert!(!pty.text().contains("JavaScript"), "{}", pty.text());

    pty.press('l');
    pty.wait_for("Evidence: index-v5");
    assert!(pty.row(" Safe ").contains("/.npm/_cacache/"));
    pty.press('h');
    pty.press('j');
    pty.press('l');
    pty.wait_for("Evidence: in a cache folder");
    assert!(pty.row(" Careful ").contains("/Library/Caches/Arc/"));

    pty.press('\t');
    pty.wait_for("Folders checked for developer caches");
    let text = pty.text();
    let folders = text.lines().skip(1).map(str::trim_end);
    let folders: Vec<_> = folders.take_while(|row| !row.is_empty()).collect();
    assert_eq!(folders.len(), 2, "{text}");
    assert!(folders[0].ends_with("/.npm/_cacache/"), "{text}");
    assert!(folders[1].ends_with("/Library/Caches/"), "{text}");

    pty.press('q');
    assert!(wait(child).success());
    pty.assert_restored();
}

#[test]
fn quitting_does_not_wait_for_a_running_scan() {
    let mut pty = Pty::new();
    // Never triggered, so the scan never ends by itself.
    let child = pty.start(&mut crash_example("interface", Path::new("/nowhere")));
    pty.wait_for("Scanning…");

    pty.press('q');

    assert!(wait(child).success());
    pty.assert_restored();
}

#[test]
fn a_crash_leaves_the_terminal_as_it_was_and_says_what_happened() {
    let mut pty = Pty::new();
    let folder = tempfile::tempdir().unwrap();
    let trigger = folder.path().join("crash");
    let child = pty.start(&mut crash_example("interface", &trigger));
    pty.wait_for("6.2 GB");
    pty.assert_taken_over();

    fs::write(&trigger, "").unwrap();

    assert!(!wait(child).success());
    let text = pty.assert_restored();
    assert!(text.contains("panicked at"), "{text}");
}

#[test]
fn a_crash_in_the_background_leaves_kspace_usable() {
    let mut pty = Pty::new();
    let folder = tempfile::tempdir().unwrap();
    let trigger = folder.path().join("crash");
    let child = pty.start(&mut crash_example("background", &trigger));
    pty.wait_for("6.2 GB");

    fs::write(&trigger, "").unwrap();
    // The example removes the file just before it crashes.
    let deadline = Instant::now() + Duration::from_secs(20);
    while trigger.exists() {
        assert!(Instant::now() < deadline, "the example isn't running");
        thread::sleep(Duration::from_millis(5));
    }
    thread::sleep(Duration::from_millis(200));

    pty.assert_taken_over();
    assert!(!pty.text().contains("panicked"), "{}", pty.text());
    pty.press('j');
    pty.wait_for(">   1.2 GB");
    pty.press('q');
    assert!(wait(child).success());
    let text = pty.assert_restored();
    assert!(text.contains("panicked at"), "{text}");
    assert!(text.contains("scanner crashed on purpose"), "{text}");
}

#[test]
fn a_crash_after_one_in_the_background_reports_both() {
    let mut pty = Pty::new();
    let folder = tempfile::tempdir().unwrap();
    let trigger = folder.path().join("crash");
    let child = pty.start(&mut crash_example("both", &trigger));
    pty.wait_for("6.2 GB");

    fs::write(&trigger, "").unwrap();

    assert!(!wait(child).success());
    let text = pty.assert_restored();
    assert!(text.contains("scanner crashed on purpose"), "{text}");
    assert!(text.contains("index out of bounds"), "{text}");
}

#[test]
fn keys_that_were_waiting_and_pasted_text_never_delete() {
    let mut pty = Pty::new();
    // Never triggered, so this is only the sample data.
    let child = pty.start(&mut crash_example("interface", Path::new("/nowhere")));
    pty.wait_for("6.2 GB");
    pty.press('j');
    pty.wait_for(">   1.2 GB");

    pty.send("dt");
    pty.wait_for("Wait, then press it again");
    pty.wait_for("> Esc   Cancel");
    // Long enough for the next key to count.
    thread::sleep(Duration::from_millis(2_300));

    pty.send("\x1b[200~t\x1b[201~");
    // Once this shows, the paste has been taken in too.
    pty.send("\x1b[B");
    pty.wait_for("> t     Move to Trash");
    assert!(!pty.text().contains("Result"), "{}", pty.text());
    thread::sleep(Duration::from_millis(400));

    pty.press('t');
    pty.wait_for("Moved to the Trash");
    thread::sleep(Duration::from_millis(2_300));
    pty.press('q');
    assert!(wait(child).success());
    pty.assert_restored();
}

#[test]
fn a_crash_while_deleting_leaves_nothing_half_deleted() {
    let mut pty = Pty::new();
    let folder = tempfile::tempdir().unwrap();
    let trigger = folder.path().join("crash");
    let child = pty.start(&mut crash_example("deleting", &trigger));
    pty.wait_for("6.2 GB");
    pty.press('j');
    pty.press('d');
    pty.wait_for("Move to Trash");
    thread::sleep(Duration::from_millis(500));
    pty.press('t');
    pty.wait_for("Moving to the Trash");

    fs::write(&trigger, "").unwrap();

    assert!(!wait(child).success());
    assert!(trigger.with_extension("deleted").exists());
    let text = pty.assert_restored();
    assert!(text.contains("panicked at"), "{text}");
    assert!(text.contains("finishing what is being deleted"), "{text}");
}

/// Pretends to delete something that takes until a while after the crash.
struct SlowDeleter(PathBuf);

impl Deleter for SlowDeleter {
    fn check(&self, _: Vec<ScannedItem>) -> Checking {
        let (checking, reporter) = Checking::channel(1);
        let allowed = Allowed {
            level: Level::Safe,
            warnings: vec![],
        };
        reporter.checked(0, Ok(allowed));
        checking
    }

    fn delete(&self, requests: Vec<Request>) -> Deletion {
        let (deletion, reporter) = Deletion::channel(&requests);
        let trigger = self.0.clone();
        thread::spawn(move || {
            reporter.started(0);
            for exists in [true, false] {
                while trigger.exists() != exists {
                    thread::sleep(Duration::from_millis(1));
                }
            }
            thread::sleep(Duration::from_millis(500));
            fs::write(trigger.with_extension("deleted"), "").unwrap();
            reporter.ended(0, Outcome::Trashed);
            reporter.finish(Some(0));
        });
        deletion
    }
}

#[test]
fn a_terminal_without_a_keyboard_is_an_error() {
    let mut pty = Pty::new();
    let home = tempfile::tempdir().unwrap();
    let folder = tempfile::tempdir().unwrap();
    let child = pty.start_with(kspace(&home).arg(folder.path()), Stdio::null());

    assert_eq!(wait(child).code(), Some(1));
    let text = pty.assert_restored();
    assert!(
        text.contains("kspace: the terminal can't be used"),
        "{text}"
    );
}

/// Runs [`crashing_kspace`] on its own, so that nothing in kspace itself has
/// to be able to crash on purpose.
fn crash_example(place: &str, trigger: &Path) -> Command {
    let mut command = Command::new(env::current_exe().unwrap());
    command
        .args(["crashing_kspace", "--exact", "--ignored", "--nocapture"])
        .env("KSPACE_TEST_CRASH", place)
        .env("KSPACE_TEST_TRIGGER", trigger)
        .env_remove("RUST_BACKTRACE");
    command
}

#[test]
#[ignore = "started by the crash tests"]
fn crashing_kspace() {
    let (Ok(place), Some(trigger)) = (
        env::var("KSPACE_TEST_CRASH"),
        env::var_os("KSPACE_TEST_TRIGGER"),
    ) else {
        return;
    };
    let (scan, reporter) = sample::unfinished();
    let app = if place == "deleting" {
        App::new(scan, SlowDeleter(PathBuf::from(&trigger)))
    } else {
        App::new(scan, sample::deleter())
    };
    thread::spawn(move || {
        while !Path::new(&trigger).exists() {
            thread::sleep(Duration::from_millis(5));
        }
        if place == "deleting" {
            // Long enough for the deleter to see the file.
            thread::sleep(Duration::from_millis(100));
        }
        fs::remove_file(&trigger).unwrap();
        if matches!(place.as_str(), "background" | "both") {
            let scanner = thread::spawn(|| panic!("scanner crashed on purpose"));
            assert!(scanner.join().is_err());
        }
        if place == "background" {
            return;
        }
        // This scan has no entry with that id, so taking in the result panics.
        reporter.folder_done(unknown_id());
        thread::park();
    });
    run(app).unwrap();
}

fn unknown_id() -> EntryId {
    let (_scan, reporter) = Scan::channel(Path::new("/other"), 0);
    let entry = NewEntry {
        name: "file".into(),
        kind: EntryKind::File,
        size: 0,
        cloud_only: false,
        identity: None,
    };
    reporter.entries(EntryId::ROOT, vec![entry; 1_000])[999]
}
