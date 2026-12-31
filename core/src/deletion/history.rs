//! The history: what was asked to be deleted, when, how, and what came of it.
//!
//! It is `~/Library/Application Support/kspace/history.jsonl`, which only the
//! user can read. kspace only ever adds to it, and never deletes it.
//!
//! # Format
//!
//! Each line is a JSON object, in plain ASCII. Any other character, and any
//! that a terminal would act on, is written as `\uXXXX`.
//!
//! | Key | Value |
//! |---|---|
//! | `version` | 1, the version of this format |
//! | `time` | when this was written, such as `2026-01-31T12:00:00Z`, in UTC |
//! | `id` | the same in all lines about one item of one deletion |
//! | `path` | the full path. Bytes that aren't valid UTF-8 are replaced by U+FFFD |
//! | `path_hex` | every byte of the path, only if it isn't valid UTF-8 |
//! | `size` | disk space the item occupied when it was scanned, in bytes |
//! | `method` | `trash` or `permanent` |
//! | `result` | one of those below |
//! | `reason` | for the user, why it was refused or failed |
//! | `gone` | after a failure: `nothing`, `part` or `unknown` |
//! | `gone_size` | disk space that part occupied, in bytes |
//!
//! | Result | Meaning |
//! |---|---|
//! | `started` | kspace turned to the item, to check and then delete it |
//! | `trashed` | it is in the Trash |
//! | `deleted` | it is gone for good |
//! | `refused` | nothing was touched |
//! | `failed` | something went wrong on the way |
//!
//! So each item has one line with a result other than `started`. If it has
//! only `started`, kspace or the Mac stopped before the end, or the result
//! couldn't be written, and any of the item may be gone. The rest may be in the
//! same folder under a name with `.kspace-deleting-` in it, which an item has
//! while it is deleted permanently. An item that kspace never turned to, because the deletion was stopped, is `refused` without
//! having `started`.
//!
//! A line that isn't valid JSON was cut short, by a full disk or a crash. Skip
//! it: the next record starts on a line of its own. Records can also be missing
//! where they couldn't be written, which kspace said at the time.
//!
//! An item takes about 500 bytes and its path twice, in which each character
//! beyond ASCII takes 6 or 12. So ten thousand items take a few megabytes.
//! Nothing is ever removed.

use std::cell::Cell;
use std::ffi::{OsStr, c_int, c_void};
use std::fmt::Write as _;
use std::fs::{File, TryLockError};
use std::io::{self, Write as _};
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rustix::fs::{AtFlags, Mode, OFlags, Stat};
use rustix::io::Errno;

use super::recheck::{kind, look, said};
use super::{DeletionReporter, Failure, Gone, Method, Outcome, Refusal, Request};
use crate::mac::Mac;
use crate::tree::EntryKind;

const VERSION: u32 = 1;

/// Inside the home folder. Other programs use these too, so they are left as
/// they are.
const SHARED_FOLDERS: [&str; 2] = ["Library", "Application Support"];
/// Also named by a rule in [`protected`](crate::protected).
const FOLDER: &str = "kspace";
const FILE: &str = "history.jsonl";

/// How long to wait for another kspace to finish writing a record.
const PATIENCE: Duration = Duration::from_secs(2);

/// What came of a step in writing, or why it failed, for the user.
type Step<T> = Result<T, String>;

/// Writes what becomes of the items of one deletion.
///
/// Whatever goes wrong is only reported. The deletion goes on without it, as
/// the user has confirmed it, and a full disk is when kspace is needed most.
pub(super) struct History<'a> {
    home: Step<PathBuf>,
    requests: &'a [Request],
    reporter: &'a DeletionReporter,
    /// Unlike that of any other deletion.
    id: String,
    /// None is left after waiting in vain, until the file is free again. So a
    /// stuck program can't hold up every item.
    patience: Cell<Duration>,
}

impl<'a> History<'a> {
    /// A history in the home folder of this Mac. The current thread must have
    /// downloads forbidden.
    pub(super) fn new(
        mac: Result<Mac, Refusal>,
        requests: &'a [Request],
        reporter: &'a DeletionReporter,
    ) -> Self {
        let now = since_1970().as_nanos();
        Self {
            home: match mac {
                Ok(mac) => home(&mac),
                Err(Refusal::Uncertain { reason }) => Err(reason),
                Err(refusal) => Err(refusal.to_string()),
            },
            requests,
            reporter,
            id: format!("{now:x}-{:x}", process::id()),
            patience: Cell::new(PATIENCE),
        }
    }

    /// Records that the item at this position is next. Call it before the item
    /// is touched, so that even a crash leaves a trace.
    pub(super) fn started(&self, index: usize) {
        self.record(index, None);
    }

    /// Records what came of the item at this position, started or not.
    pub(super) fn ended(&self, index: usize, outcome: &Outcome) {
        self.record(index, Some(outcome));
    }

    fn record(&self, index: usize, outcome: Option<&Outcome>) {
        let line = self.line(index, outcome);
        let home = self.home.as_ref().map_err(String::clone);
        // Only what comes before a deletion has to outlast a power cut. The
        // next such record makes sure of those before it too.
        let written = home.and_then(|home| self.append(home, &line, outcome.is_none()));
        if let Err(problem) = written {
            self.reporter.history_problem(problem);
        }
    }

    fn line(&self, index: usize, outcome: Option<&Outcome>) -> String {
        let request = &self.requests[index];
        let item = request.item();
        let path = item.path().as_os_str();
        // A clock can be wrong, but whole seconds since 1970 always have a date.
        let time = UNIX_EPOCH + Duration::from_secs(since_1970().as_secs());
        let time = plist::Date::from(time).to_xml_format();

        let mut line = Line::new();
        line.number("version", VERSION.into());
        line.text("time", &time);
        line.text("id", &format!("{}-{index}", self.id));
        line.text("path", &path.to_string_lossy());
        if path.to_str().is_none() {
            let bytes = path.as_bytes().iter();
            line.text(
                "path_hex",
                &bytes.map(|b| format!("{b:02x}")).collect::<String>(),
            );
        }
        line.number("size", item.size());
        line.text(
            "method",
            match request.method() {
                Method::Trash => "trash",
                Method::Permanent => "permanent",
            },
        );
        let result = match outcome {
            None => "started",
            Some(Outcome::Trashed) => "trashed",
            Some(Outcome::Deleted) => "deleted",
            Some(Outcome::Refused(_)) => "refused",
            Some(Outcome::Failed(_)) => "failed",
        };
        line.text("result", result);
        match outcome {
            Some(Outcome::Refused(refusal)) => line.text("reason", &refusal.to_string()),
            Some(Outcome::Failed(Failure { reason, gone })) => {
                line.text("reason", reason);
                match gone {
                    Gone::Nothing => line.text("gone", "nothing"),
                    Gone::Part { size } => {
                        line.text("gone", "part");
                        line.number("gone_size", *size);
                    }
                    Gone::Unknown => line.text("gone", "unknown"),
                }
            }
            _ => {}
        }
        line.end()
    }

    /// Opens the file anew each time, as it may have been moved or deleted
    /// since the last record.
    fn append(&self, home: &Path, line: &str, outlast_power_cut: bool) -> Step<()> {
        let (mut file, path) = open(home)?;
        let failed = |error: io::Error| problem(&path, &error);
        self.lock(&file, &path)?;
        let metadata = file.metadata().map_err(failed)?;
        if metadata.nlink() == 0 {
            let path = path.display();
            return Err(format!("\"{path}\" was deleted meanwhile"));
        }
        let length = metadata.len();
        let mut last = *b"\n";
        if length > 0 {
            file.read_exact_at(&mut last, length - 1).map_err(failed)?;
        }
        // Whatever cut the last record short must not spoil this one.
        let start = if last == *b"\n" { "" } else { "\n" };
        file.write_all(format!("{start}{line}").as_bytes())
            .map_err(failed)?;
        if outlast_power_cut {
            file.sync_data().map_err(failed)?;
        }
        Ok(())
    }

    /// Keeps other kspace processes from writing until the file is closed.
    fn lock(&self, file: &File, path: &Path) -> Step<()> {
        let start = Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) => {
                    self.patience.set(PATIENCE);
                    return Ok(());
                }
                Err(TryLockError::Error(error)) => return Err(problem(path, &error)),
                Err(TryLockError::WouldBlock) if start.elapsed() < self.patience.get() => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(TryLockError::WouldBlock) => {
                    self.patience.set(Duration::ZERO);
                    let path = path.display();
                    return Err(format!("another program is using \"{path}\""));
                }
            }
        }
    }
}

fn since_1970() -> Duration {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.unwrap_or_default()
}

fn home(mac: &Mac) -> Step<PathBuf> {
    // No test may write to the real history, whatever Mac it passes in.
    if cfg!(test) && mac.root() == Path::new("/") {
        return Err("tests have no history on this Mac".into());
    }
    let home = mac.home().filter(|home| home.starts_with(mac.root()));
    let home = home.ok_or("your home folder isn't known")?;
    Ok(home.into())
}

/// Opens the file for adding to it, and creates what is missing. No part of
/// its path may be a link.
fn open(home: &Path) -> Step<(File, PathBuf)> {
    let mut path = home.to_path_buf();
    let folder = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let mut around = rustix::fs::open(home, folder | OFlags::NOFOLLOW_ANY, Mode::empty())
        .map_err(|errno| failed(&path, errno))?;
    // With `sudo`, the user couldn't write to what this creates.
    let stat = rustix::fs::fstat(&around).map_err(|errno| failed(&path, errno))?;
    check_owner(&path, &stat)?;

    for name in SHARED_FOLDERS {
        path.push(name);
        make_folder(&around, name).map_err(|errno| failed(&path, errno))?;
        around = rustix::fs::openat(&around, name, folder | OFlags::NOFOLLOW, Mode::empty())
            .map_err(|errno| failed(&path, errno))?;
    }
    path.push(FOLDER);
    make_folder(&around, FOLDER).map_err(|errno| failed(&path, errno))?;
    let around = open_private(&around, FOLDER, &path, EntryKind::Folder)?;
    path.push(FILE);
    make_file(&around, FILE).map_err(|errno| failed(&path, errno))?;
    let file = open_private(&around, FILE, &path, EntryKind::File)?;
    Ok((file.into(), path))
}

/// Creates a folder unless there is something of that name.
fn make_folder(around: &OwnedFd, name: &str) -> rustix::io::Result<()> {
    match rustix::fs::mkdirat(around, name, Mode::RWXU) {
        // The process may have been told to leave out some permissions.
        Ok(()) => rustix::fs::chmodat(around, name, Mode::RWXU, AtFlags::SYMLINK_NOFOLLOW),
        Err(Errno::EXIST) => Ok(()),
        Err(errno) => Err(errno),
    }
}

/// Creates an empty file unless there is something of that name.
fn make_file(around: &OwnedFd, name: &str) -> rustix::io::Result<()> {
    let new = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC;
    match rustix::fs::openat(around, name, new, Mode::RUSR | Mode::WUSR) {
        Ok(_) | Err(Errno::EXIST) => Ok(()),
        Err(errno) => Err(errno),
    }
}

/// Opens the folder or file, and makes sure that only the user can.
fn open_private(around: &OwnedFd, name: &str, path: &Path, expected: EntryKind) -> Step<OwnedFd> {
    let (flags, mode) = match expected {
        EntryKind::Folder => (OFlags::RDONLY | OFlags::DIRECTORY, Mode::RWXU),
        _ => (OFlags::RDWR | OFlags::APPEND, Mode::RUSR | Mode::WUSR),
    };
    let failed = |errno| failed(path, errno);
    // Looked at first, as opening a pipe or device can have effects, and
    // without permission it can't be opened.
    let stat = look(around, OsStr::new(name)).map_err(failed)?;
    check_kind(path, &stat, expected)?;
    if Mode::from_raw_mode(stat.st_mode) != mode {
        rustix::fs::chmodat(around, name, mode, AtFlags::SYMLINK_NOFOLLOW).map_err(failed)?;
    }
    let flags = flags | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let opened = rustix::fs::openat(around, name, flags, Mode::empty()).map_err(failed)?;
    // It may have been replaced in between.
    let stat = rustix::fs::fstat(&opened).map_err(failed)?;
    check_kind(path, &stat, expected)?;
    if Mode::from_raw_mode(stat.st_mode) != mode {
        rustix::fs::fchmod(&opened, mode).map_err(failed)?;
    }
    remove_access_list(&opened).map_err(|error| problem(path, &error))?;
    Ok(opened)
}

fn check_kind(path: &Path, stat: &Stat, expected: EntryKind) -> Step<()> {
    check_owner(path, stat)?;
    if kind(stat) != expected {
        let expected = match expected {
            EntryKind::Folder => "folder",
            _ => "regular file",
        };
        return Err(format!("\"{}\" isn't a {expected}", path.display()));
    }
    // Another name for it could be any file of the user's.
    if expected == EntryKind::File && stat.st_nlink != 1 {
        let path = path.display();
        return Err(format!("\"{path}\" was deleted or has a hard link"));
    }
    Ok(())
}

fn check_owner(path: &Path, stat: &Stat) -> Step<()> {
    if stat.st_uid != rustix::process::geteuid().as_raw() {
        let path = path.display();
        return Err(format!("\"{path}\" belongs to another user"));
    }
    Ok(())
}

fn failed(path: &Path, errno: Errno) -> String {
    format!("\"{}\" can't be written: {}", path.display(), said(errno))
}

fn problem(path: &Path, error: &io::Error) -> String {
    failed(path, Errno::from_io_error(error).unwrap_or(Errno::IO))
}

// From <sys/acl.h>.
const ACL_TYPE_EXTENDED: c_int = 0x100;

unsafe extern "C" {
    safe fn acl_get_fd_np(fd: c_int, kind: c_int) -> *mut c_void;
    safe fn acl_init(count: c_int) -> *mut c_void;
    fn acl_set_fd_np(fd: c_int, acl: *mut c_void, kind: c_int) -> c_int;
    fn acl_free(acl: *mut c_void) -> c_int;
}

/// Removes the list that can let others in whatever the permissions say. A new
/// file or folder can get one from the folder around it.
fn remove_access_list(opened: &impl AsFd) -> io::Result<()> {
    let fd = opened.as_fd().as_raw_fd();
    let list = acl_get_fd_np(fd, ACL_TYPE_EXTENDED);
    if list.is_null() {
        let error = io::Error::last_os_error();
        return match Errno::from_io_error(&error) {
            // It has none, or its disk doesn't know of any.
            Some(Errno::NOENT | Errno::NOTSUP | Errno::OPNOTSUPP) => Ok(()),
            _ => Err(error),
        };
    }
    // SAFETY: the list was just allocated and isn't used after this.
    unsafe { acl_free(list) };
    let empty = acl_init(0);
    if empty.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the list is valid until it is freed, right after its only use.
    unsafe {
        let result = match acl_set_fd_np(fd, empty, ACL_TYPE_EXTENDED) {
            0 => Ok(()),
            _ => Err(io::Error::last_os_error()),
        };
        acl_free(empty);
        result
    }
}

/// One JSON object on a line of its own.
struct Line(String);

impl Line {
    fn new() -> Self {
        Self("{".into())
    }

    fn key(&mut self, key: &str) {
        let comma = if self.0.len() > 1 { "," } else { "" };
        self.write(format_args!("{comma}\"{key}\":"));
    }

    fn number(&mut self, key: &str, value: u64) {
        self.key(key);
        self.write(format_args!("{value}"));
    }

    fn text(&mut self, key: &str, value: &str) {
        self.key(key);
        self.0.push('"');
        for unit in value.encode_utf16() {
            match u8::try_from(unit).map(char::from) {
                Ok(c @ ('"' | '\\')) => self.0.extend(['\\', c]),
                Ok(c @ ' '..='~') => self.0.push(c),
                _ => self.write(format_args!("\\u{unit:04x}")),
            }
        }
        self.0.push('"');
    }

    fn end(mut self) -> String {
        self.0.push_str("}\n");
        self.0
    }

    fn write(&mut self, text: std::fmt::Arguments) {
        self.0.write_fmt(text).expect("a string takes any text");
    }
}
