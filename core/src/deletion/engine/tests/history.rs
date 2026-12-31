//! What a deletion leaves in the history, read with Apple's own JSON parser.

use std::io::Write;
use std::os::unix::ffi::OsStrExt;

use plist::{Dictionary, Value};

use super::*;

const HISTORY: &str = "Library/Application Support/kspace/history.jsonl";

fn history(setup: &Setup) -> PathBuf {
    setup.pretend.root.join(HOME).join(HISTORY)
}

/// One line as another tool would read it. `None` if it isn't valid.
fn parse(setup: &Setup, line: &str) -> Option<Dictionary> {
    let file = tempfile::NamedTempFile::new_in(&setup.pretend.root).unwrap();
    fs::write(file.path(), line).unwrap();
    let mut plutil = Command::new("/usr/bin/plutil");
    plutil
        .args(["-convert", "binary1", "-o", "-"])
        .arg(file.path());
    let output = plutil.output().unwrap();
    let value = Value::from_reader(io::Cursor::new(output.stdout)).ok()?;
    value.into_dictionary()
}

#[track_caller]
fn records(setup: &Setup) -> Vec<Dictionary> {
    let text = fs::read_to_string(history(setup)).unwrap();
    assert!(text.ends_with('\n'), "{text}");
    let lines = text.lines().map(|line| parse(setup, line));
    lines.map(|record| record.expect(&text)).collect()
}

fn text<'a>(record: &'a Dictionary, key: &str) -> &'a str {
    let value = record.get(key).unwrap_or_else(|| panic!("no {key}"));
    value.as_string().unwrap()
}

fn number(record: &Dictionary, key: &str) -> u64 {
    record.get(key).unwrap().as_unsigned_integer().unwrap()
}

/// The file name and result in each record.
fn results(setup: &Setup) -> Vec<(String, String)> {
    let name = |path: &str| path.rsplit('/').next().unwrap().to_owned();
    let records = records(setup);
    let results = records.iter().map(|record| {
        let path = text(record, "path");
        (name(path), text(record, "result").to_owned())
    });
    results.collect()
}

#[test]
fn a_deletion_is_recorded_before_and_after() {
    let setup = Setup::new();
    fs::write(setup.path("letter"), "hello").unwrap();
    let item = setup.item("letter");
    let now = || plist::Date::from(std::time::SystemTime::now()).to_xml_format();
    let before = now();

    assert_eq!(delete_one(&setup.engine(), &item), Outcome::Deleted);

    let records = records(&setup);
    let [started, ended] = &records[..] else {
        panic!("{records:?}");
    };
    for record in [started, ended] {
        assert_eq!(number(record, "version"), 1);
        assert_eq!(text(record, "path"), setup.path("letter").to_str().unwrap());
        assert_eq!(number(record, "size"), 4096);
        assert_eq!(text(record, "method"), "permanent");
        assert_eq!(text(record, "id"), text(started, "id"));
        let time = text(record, "time");
        assert!(time.ends_with('Z'), "{time}");
        // Whole seconds, so it may be from just before.
        assert!(before[..19] <= time[..19] && time[..19] <= now()[..19]);
    }
    assert_eq!(text(started, "result"), "started");
    assert_eq!(text(ended, "result"), "deleted");
}

#[test]
fn every_item_is_recorded_whatever_comes_of_it() {
    let setup = Setup::new();
    // Folders are entered from the top, so `index.js` goes before `lib`.
    fs::create_dir(setup.path("site/node_modules/pad/lib")).unwrap();
    fs::write(setup.path("site/node_modules/pad/index.js"), "text").unwrap();
    let paths = ["shop/node_modules", "site/node_modules", "letter", "notes"];
    let safe = |path| Request::new(setup.item(path), Method::Permanent, allowed(Safe));
    let requests = paths.map(safe).into();
    fs::write(setup.path("shop/node_modules/new"), "").unwrap();
    let inner = setup.path("site/node_modules/pad/lib");
    let (reached, wait) = std::sync::mpsc::channel();
    let (go_on, stopped) = std::sync::mpsc::channel::<()>();
    let stopped = Mutex::new(stopped);
    let engine = setup.engine_at(move |moment, path| {
        if moment == Moment::Opening && path == inner {
            fs::write(current(&inner).join("new"), "").unwrap();
            reached.send(()).unwrap();
            stopped.lock().unwrap().recv().unwrap();
        }
    });

    let mut deletion = engine.delete(requests);
    wait.recv().unwrap();
    deletion.stop();
    go_on.send(()).unwrap();
    deletion.wait();

    assert_eq!(deletion.history_problem(), None);
    let results = results(&setup);
    let results: Vec<_> = results.iter().map(|(n, r)| (&**n, &**r)).collect();
    assert_eq!(
        results,
        [
            ("node_modules", "started"),
            ("node_modules", "refused"),
            ("node_modules", "started"),
            ("node_modules", "failed"),
            ("letter", "refused"),
            ("notes", "refused"),
        ]
    );
    let records = records(&setup);
    assert_eq!(text(&records[1], "reason"), "It has changed since the scan");
    assert!(text(&records[3], "reason").contains("lib\" was changed"));
    assert_eq!(text(&records[3], "gone"), "part");
    assert_eq!(number(&records[3], "gone_size"), 4096);
    let stopped = "The deletion was stopped before this item";
    assert_eq!(text(&records[4], "reason"), stopped);
    let mut ids: Vec<_> = records.iter().map(|record| text(record, "id")).collect();
    ids.dedup();
    assert_eq!(ids.len(), 4);
}

#[test]
fn the_method_is_recorded() {
    let setup = Setup::new();
    let trash = Request::new(setup.item("letter"), Method::Trash, allowed(Careful));
    delete(&setup.engine(), vec![trash]);
    for record in records(&setup) {
        assert_eq!(text(&record, "method"), "trash");
    }
}

#[test]
fn any_name_stays_on_one_line_and_can_be_read_back() {
    let setup = Setup::new();
    let names = [
        "two\nlines\r",
        "\"quotes\" and \\",
        "\u{1b}[2J\u{7}\u{7f}\u{9b}",
        "right \u{202e}to left",
        "für 日本 🎉",
    ];
    for name in names {
        fs::write(setup.path(name), "").unwrap();
        let item = setup.item(name);
        assert_eq!(delete_one(&setup.engine(), &item), Outcome::Deleted);
    }
    // No Apple disk takes such a name, but others do.
    let invalid = setup.path("").join(OsStr::from_bytes(b"bad\xff"));
    let made_up = claimed(&invalid, EntryKind::File, None);
    delete_one(&setup.engine(), &made_up);

    let raw = fs::read(history(&setup)).unwrap();
    let plain = |byte: &u8| matches!(byte, b' '..=b'~' | b'\n');
    assert!(raw.iter().all(plain));
    let records = records(&setup);
    let paths: Vec<_> = records.iter().map(|record| text(record, "path")).collect();
    for (index, name) in names.iter().enumerate() {
        let path = setup.path(name);
        assert_eq!(paths[index * 2..][..2], [path.to_str().unwrap(); 2]);
        assert!(!records[index * 2].contains_key("path_hex"));
    }
    let last = records.last().unwrap();
    assert!(text(last, "path").ends_with("bad\u{fffd}"));
    let hex = text(last, "path_hex");
    assert!(hex.starts_with("2f") && hex.ends_with("2f626164ff"));
}

#[track_caller]
fn assert_private(setup: &Setup) {
    let file = history(setup);
    for (path, expected) in [(file.parent().unwrap(), 0o700), (&file, 0o600)] {
        let mode = fs::symlink_metadata(path).unwrap().mode() & 0o7777;
        assert_eq!(mode, expected, "{}: {mode:o}", path.display());
        let listed = Command::new("/bin/ls").arg("-lde").arg(path).output();
        let listed = String::from_utf8(listed.unwrap().stdout).unwrap();
        // Each entry of an access list has a line of its own.
        assert_eq!(listed.lines().count(), 1, "{listed}");
    }
}

#[test]
fn only_the_user_can_read_it_whatever_the_permissions_were() {
    let setup = Setup::new();
    let file = history(&setup);
    let folder = file.parent().unwrap();
    let mut size = 0;
    for (folder_mode, file_mode) in [(0o755, 0o644), (0o1777, 0o4777), (0, 0)] {
        fs::create_dir_all(folder).unwrap();
        fs::write(setup.path("letter"), "").unwrap();
        if size > 0 {
            mode(&file, file_mode);
        }
        mode(folder, folder_mode);
        let deletion = delete_letter(&setup);
        assert_eq!(deletion.history_problem(), None);
        assert_private(&setup);
        let now = fs::metadata(&file).unwrap().len();
        assert!(now > size);
        size = now;
    }
    assert_eq!(records(&setup).len(), 6);
}

fn delete_letter(setup: &Setup) -> Deletion {
    let mut deletion = setup.engine().delete(vec![request(&setup.item("letter"))]);
    deletion.wait();
    deletion
}

#[test]
fn an_access_list_that_lets_others_in_is_removed() {
    let setup = Setup::new();
    let file = history(&setup);
    let support = file.parent().unwrap().parent().unwrap();
    fs::create_dir_all(support).unwrap();
    let list = "everyone allow read,search,file_inherit,directory_inherit";
    let mut chmod = Command::new("/bin/chmod");
    assert!(
        chmod
            .args(["+a", list])
            .arg(support)
            .status()
            .unwrap()
            .success()
    );

    assert_eq!(delete_letter(&setup).history_problem(), None);

    assert_private(&setup);
}

#[test]
fn a_file_mode_mask_makes_no_difference() {
    // The mask is that of a whole process, so each gets one of its own.
    for mask in ["0", "777"] {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.env("KSPACE_TEST_MASK", mask).args([
            "deletion::engine::tests::history::deleting_with_a_mask",
            "--exact",
            "--ignored",
        ]);
        let output = command.output().unwrap();
        let printed = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && printed.contains("1 passed"),
            "{printed}"
        );
    }
}

#[test]
#[ignore = "started by the test of masks"]
fn deleting_with_a_mask() {
    let mask = std::env::var("KSPACE_TEST_MASK").unwrap();
    let mask = u16::from_str_radix(&mask, 8).unwrap();
    let setup = Setup::new();
    let item = setup.item("letter");
    let old = rustix::process::umask(rustix::fs::Mode::from_bits_retain(mask));
    let outcome = delete_one(&setup.engine(), &item);
    rustix::process::umask(old);

    assert_eq!(outcome, Outcome::Deleted);
    assert_private(&setup);
    assert_eq!(records(&setup).len(), 2);
}

/// A file in the home folder that the history must leave alone.
fn precious(history: &Path) -> PathBuf {
    history.ancestors().nth(4).unwrap().join("precious")
}

/// Checks that nothing could be written for a reason with this in it, and that
/// the item is deleted all the same.
#[track_caller]
fn assert_problem(setup: &Setup, expected: &str) {
    let deletion = delete_letter(setup);
    let outcome = deletion.results().next().unwrap().outcome;
    assert_eq!(outcome, Some(&Outcome::Deleted));
    assert!(!setup.exists("letter"));
    let problem = deletion.history_problem().unwrap();
    assert!(problem.contains(expected), "{problem}");
}

#[test]
fn a_problem_is_reported_and_the_deletion_goes_on() {
    type Change = fn(&Path);
    let changes: [(Change, &str); 8] = [
        (
            |file| symlink(precious(file), file).unwrap(),
            "history.jsonl\" isn't a regular file",
        ),
        (
            |file| fs::hard_link(precious(file), file).unwrap(),
            "hard link",
        ),
        (
            |file| {
                let status = Command::new("/usr/bin/mkfifo").arg(file).status();
                assert!(status.unwrap().success());
            },
            "history.jsonl\" isn't a regular file",
        ),
        (
            |file| fs::create_dir(file).unwrap(),
            "history.jsonl\" isn't a regular file",
        ),
        (
            |file| {
                let folder = file.parent().unwrap();
                fs::rename(folder, folder.with_file_name("other")).unwrap();
                symlink("other", folder).unwrap();
            },
            "kspace\" isn't a folder",
        ),
        (
            |file| {
                let support = file.ancestors().nth(2).unwrap();
                fs::rename(support, support.with_file_name("other")).unwrap();
                symlink("other", support).unwrap();
            },
            "Application Support\" can't be written",
        ),
        (
            |file| {
                fs::remove_dir(file.parent().unwrap()).unwrap();
                mode(file.ancestors().nth(2).unwrap(), 0o500);
            },
            "kspace\" can't be written: Permission denied",
        ),
        (
            |file| {
                fs::write(file, "").unwrap();
                chflags("uchg", file);
            },
            "history.jsonl\" can't be written: Operation not permitted",
        ),
    ];
    for (change, problem) in changes {
        let setup = Setup::new();
        let file = history(&setup);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(precious(&file), "precious").unwrap();
        mode(&precious(&file), 0o644);
        change(&file);

        assert_problem(&setup, problem);

        assert_eq!(fs::read(precious(&file)).unwrap(), b"precious");
        assert_eq!(fs::metadata(precious(&file)).unwrap().mode() & 0o777, 0o644);
        let other = file.ancestors().nth(2).unwrap().join("other");
        assert!(!other.join("history.jsonl").exists());
        // Lets the temporary folder be removed.
        if problem.contains("not permitted") {
            chflags("nouchg", &file);
        }
        if problem.contains("denied") {
            mode(file.ancestors().nth(2).unwrap(), 0o700);
        }
    }
}

#[test]
fn without_a_known_home_there_is_no_history() {
    let setup = Setup::new();
    let mac = crate::mac::tests::bare(&setup.pretend.root);
    let engine = setup.engine_on(move || Ok(mac.clone()), |_, _| {});
    let mut deletion = engine.delete(vec![request(&setup.item("letter"))]);
    deletion.wait();
    assert_eq!(
        deletion.history_problem(),
        Some("your home folder isn't known")
    );
    assert_eq!(
        deletion.results().next().unwrap().outcome,
        Some(&Outcome::Deleted)
    );
}

/// Without an engine, so nothing can be deleted, and with a pretend home in
/// case this fails.
#[test]
fn no_test_can_reach_the_real_history() {
    let setup = Setup::new();
    let home = setup.pretend.root.join(HOME);
    let requests = [request(&setup.item("letter"))];
    for root in [Path::new("/"), &setup.path("shop")] {
        let mac = crate::mac::tests::bare(root).with_home(&home);
        let (mut deletion, reporter) = Deletion::channel(&requests);
        History::new(Ok(mac), &requests, &reporter).started(0);
        reporter.finish(None);
        deletion.wait();
        assert!(deletion.history_problem().is_some());
        assert!(!history(&setup).exists());
    }
}

#[test]
fn earlier_records_stay_even_after_one_that_was_cut_short() {
    let setup = Setup::new();
    delete_letter(&setup);
    let mut file = File::options().append(true).open(history(&setup)).unwrap();
    file.write_all(b"{\"version\":1,\"ti").unwrap();
    let before = fs::read_to_string(history(&setup)).unwrap();
    fs::write(setup.path("letter"), "").unwrap();

    delete_letter(&setup);

    let after = fs::read_to_string(history(&setup)).unwrap();
    assert!(after.starts_with(&before));
    let valid: Vec<_> = after
        .lines()
        .map(|line| parse(&setup, line).is_some())
        .collect();
    assert_eq!(valid, [true, true, false, true, true]);
}

#[test]
fn deletions_at_the_same_time_do_not_spoil_each_other() {
    let setup = Setup::new();
    let names: Vec<_> = (0..4).map(|i| format!("file {i}")).collect();
    for name in &names {
        fs::write(setup.path(name), "").unwrap();
    }
    // Refused, but recorded all the same.
    let requests = |name| vec![request(&setup.item(name)); 10];
    // Each opens the file itself, as another process would.
    let mut deletions: Vec<_> = names
        .iter()
        .map(|name| setup.engine().delete(requests(name)))
        .collect();
    for deletion in &mut deletions {
        deletion.wait();
        assert_eq!(deletion.history_problem(), None);
    }

    let results = results(&setup);
    assert_eq!(results.len(), 80);
    for name in names {
        let of_this = results.iter().filter(|(path, _)| *path == name);
        assert_eq!(of_this.count(), 20);
    }
}

#[test]
fn a_record_waits_until_another_program_has_written_its_own() {
    let setup = Setup::new();
    delete_letter(&setup);
    fs::write(setup.path("letter"), "").unwrap();
    let item = setup.item("letter");
    let mut file = File::options().append(true).open(history(&setup)).unwrap();
    file.lock().unwrap();
    file.write_all(b"{\"version\":").unwrap();

    let mut deletion = setup.engine().delete(vec![request(&item)]);
    std::thread::sleep(Duration::from_millis(300));
    file.write_all(b"1}\n").unwrap();
    drop(file);
    deletion.wait();

    assert_eq!(deletion.history_problem(), None);
    assert_eq!(records(&setup).len(), 5);
}

#[test]
fn a_program_that_keeps_the_file_locked_does_not_hold_up_every_item() {
    let setup = Setup::new();
    fs::create_dir_all(history(&setup).parent().unwrap()).unwrap();
    let file = File::create(history(&setup)).unwrap();
    file.lock().unwrap();
    assert_problem(&setup, "another program is using");

    let requests = vec![request(&setup.item("notes")); 100];
    let start = std::time::Instant::now();
    let mut deletion = setup.engine().delete(requests);
    deletion.stop();
    deletion.wait();
    assert!(deletion.history_problem().is_some());
    assert!(start.elapsed() < Duration::from_secs(6));
}

#[test]
fn a_crash_leaves_the_record_of_the_start() {
    let setup = Setup::new();
    let engine = setup.engine_at(|moment, _| {
        assert!(moment != Moment::Removing, "a crash made by a test");
    });
    let mut deletion = engine.delete(vec![request(&setup.item("letter"))]);
    deletion.wait();

    assert!(deletion.history_problem().is_some());
    assert_eq!(results(&setup), [("letter".into(), "started".into())]);
}

#[test]
fn an_item_left_under_another_name_is_recorded_with_it() {
    let setup = Setup::new();
    let letter = setup.path("letter");
    let engine = setup.engine_at(move |moment, _| {
        if moment == Moment::Renamed {
            fs::write(current(&letter), "changed").unwrap();
            fs::write(&letter, "new").unwrap();
        }
    });
    delete_one(&engine, &setup.item("letter"));

    fs::remove_file(setup.path("letter")).unwrap();
    let left = current(&setup.path("letter"));
    assert_eq!(fs::read(&left).unwrap(), b"changed");
    let records = records(&setup);
    let ended = records.last().unwrap();
    assert_eq!(
        (text(ended, "result"), text(ended, "gone")),
        ("failed", "nothing")
    );
    assert!(text(ended, "reason").contains(left.to_str().unwrap()));
}

#[test]
fn the_history_itself_is_never_deleted() {
    let setup = Setup::new();
    delete_letter(&setup);
    let file = history(&setup);
    let folder = file.parent().unwrap();
    let whole = Refusal::Protected(Protection::WithContents);
    assert_refused(&setup.engine(), &claimed_as_is(&file), &whole);
    assert_refused(&setup.engine(), &claimed_as_is(folder), &whole);
    assert_eq!(results(&setup).len(), 6);
}
