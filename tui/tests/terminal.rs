//! Runs kspace in a real pseudo-terminal and checks that the terminal is left
//! as it was, whichever way kspace ends.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use std::{env, thread};

use kspace_core::{EntryId, EntryKind, NewEntry, Scan, sample};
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
        write!(self.keyboard, "{key}").unwrap();
    }

    #[track_caller]
    fn wait_for(&self, text: &str) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !self.text().contains(text) {
            assert!(Instant::now() < deadline, "no {text:?} in\n{}", self.text());
            thread::sleep(Duration::from_millis(5));
        }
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

fn kspace() -> Command {
    Command::new(env!("CARGO_BIN_EXE_kspace"))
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
    explore(kspace().current_dir(photos().path()));
}

#[test]
fn kspace_with_a_path_scans_that_folder() {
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
fn a_terminal_without_a_keyboard_is_an_error() {
    let mut pty = Pty::new();
    let folder = tempfile::tempdir().unwrap();
    let child = pty.start_with(kspace().arg(folder.path()), Stdio::null());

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
    thread::spawn(move || {
        while !Path::new(&trigger).exists() {
            thread::sleep(Duration::from_millis(5));
        }
        fs::remove_file(&trigger).unwrap();
        if place != "interface" {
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
    run(App::new(scan)).unwrap();
}

fn unknown_id() -> EntryId {
    let (_scan, reporter) = Scan::channel(Path::new("/other"), 0);
    let entry = NewEntry {
        name: "file".into(),
        kind: EntryKind::File,
        size: 0,
        cloud_only: false,
    };
    reporter.entries(EntryId::ROOT, vec![entry; 1_000])[999]
}
