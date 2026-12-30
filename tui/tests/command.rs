//! What `kspace` prints when it doesn't get as far as taking over the terminal.
//! Its output is never a terminal here.

use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::process::{Command, Stdio};

/// Runs `kspace` and returns its exit code, output and errors.
fn kspace<S: AsRef<OsStr>>(arguments: impl IntoIterator<Item = S>) -> (i32, String, String) {
    // Keeps it away from the home folder of whoever runs this.
    let home = tempfile::tempdir().unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_kspace"));
    run(command.env_clear().env("HOME", home.path()).args(arguments))
}

fn run(command: &mut Command) -> (i32, String, String) {
    let ended = command.stdin(Stdio::null()).output().unwrap();
    let text = |bytes| String::from_utf8(bytes).unwrap();
    // No exit code would mean that it crashed or was stopped.
    let code = ended.status.code().unwrap();
    (code, text(ended.stdout), text(ended.stderr))
}

/// Checks for one line of plain text that says `expected`.
#[track_caller]
fn assert_fails<S: AsRef<OsStr>>(
    arguments: impl IntoIterator<Item = S>,
    code: i32,
    expected: &str,
) {
    let (actual, output, errors) = kspace(arguments);
    assert_eq!(actual, code, "{errors}");
    assert_eq!(output, "");
    assert!(errors.starts_with("kspace: "), "{errors}");
    assert!(errors.contains(expected), "{errors}");
    let line = errors.strip_suffix('\n').unwrap();
    assert!(!line.contains(char::is_control), "{errors:?}");
}

#[test]
fn a_path_that_cannot_be_scanned_is_an_error() {
    let temp = tempfile::tempdir().unwrap();
    let missing = temp.path().join("missing");
    let file = temp.path().join("notes.txt");
    fs::write(&file, "hello").unwrap();

    assert_fails([&missing], 1, "missing\" doesn't exist");
    assert_fails([&file], 1, "notes.txt\" is not a folder");
    assert_fails([file.join("inside")], 1, "inside\" ");
    assert_fails([""], 1, "\"\" doesn't exist");
}

#[test]
fn a_path_with_unprintable_characters_is_shown_safely() {
    let temp = tempfile::tempdir().unwrap();
    for (name, shown) in [
        (&b"bad-\xff"[..], "bad-�\" "),
        (b"red\x1b[31m\ntwo", "red�[31m�two\" doesn't exist"),
        // macOS often splits an accent from its letter, which is harmless.
        ("Cafe\u{301} 'x'".as_bytes(), "Cafe\u{301} 'x'\" doesn't"),
    ] {
        assert_fails([temp.path().join(OsStr::from_bytes(name))], 1, shown);
    }
    assert_fails(["-\x1b[31m"], 2, "unknown option \"-�[31m\"");
}

#[test]
fn wrong_arguments_are_an_error() {
    assert_fails(["one", "two"], 2, "only one folder");
    assert_fails(["--", "one", "two"], 2, "only one folder");
    assert_fails(["--fast"], 2, "unknown option \"--fast\"");
    assert_fails(["-x"], 2, "unknown option \"-x\"");
    assert_fails(["one", "--fast"], 2, "unknown option \"--fast\"");
    assert_fails(["dev", "extra"], 2, "\"kspace dev\" takes no folder");
    assert_fails(["dev", "--", "extra"], 2, "\"kspace dev\" takes no folder");
    assert_fails(["dev", "dev"], 2, "\"kspace dev\" takes no folder");
    assert_fails(["dev", "--fast"], 2, "unknown option \"--fast\"");
    assert_fails(["one", "dev"], 2, "only one folder");
}

#[test]
fn help_and_version_are_printed() {
    for option in ["--help", "-h"] {
        let (code, output, errors) = kspace([option]);
        assert_eq!((code, errors.as_str()), (0, ""));
        assert!(output.contains("kspace [folder]"), "{output}");
        assert!(output.contains("\n  kspace dev "), "{output}");
        assert!(output.contains("a folder named dev"), "{output}");
        assert!(output.contains("kspace ./dev"), "{output}");
    }
    assert!(kspace(["dev", "--help"]).1.contains("kspace dev"));
    for option in ["--version", "-V"] {
        let (code, output, errors) = kspace([option]);
        assert_eq!((code, errors.as_str()), (0, ""));
        assert_eq!(output, concat!("kspace ", env!("CARGO_PKG_VERSION"), "\n"));
    }
}

#[test]
fn dev_means_a_folder_only_when_written_as_one() {
    // There is no such folder here, so only a Cache Check gets any further.
    let empty = tempfile::tempdir().unwrap();
    let kspace = |arguments: &[&str]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_kspace"));
        // Keeps the Cache Check away from the home folder of whoever runs this.
        command.env_clear().env("HOME", empty.path());
        run(command.current_dir(empty.path()).args(arguments))
    };
    for arguments in [&["./dev"][..], &["--", "dev"], &["dev/"]] {
        let (code, _, errors) = kspace(arguments);
        assert_eq!(code, 1);
        assert!(errors.contains("\" doesn't exist"), "{errors}");
    }
    for arguments in [&["dev"][..], &["dev", "--"]] {
        let (code, _, errors) = kspace(arguments);
        assert_eq!(code, 1);
        assert!(errors.contains("needs a terminal"), "{errors}");
    }
}

#[test]
fn help_that_nobody_reads_is_no_crash() {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let home = tempfile::tempdir().unwrap();
    let ended = Command::new(env!("CARGO_BIN_EXE_kspace"))
        .env("HOME", home.path())
        .arg("--help")
        .stdout(writer)
        .output()
        .unwrap();

    assert_eq!(ended.status.code(), Some(1));
    assert_eq!(String::from_utf8(ended.stderr).unwrap(), "");
}

#[test]
fn output_that_is_not_a_terminal_is_an_error() {
    let temp = tempfile::tempdir().unwrap();
    assert_fails([temp.path()], 1, "needs a terminal");
}
