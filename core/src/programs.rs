//! The one place that starts outside programs and reaches the Trash, so that
//! tests can replace it.

use std::fmt::Debug;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::channel;
use std::thread;
use std::time::{Duration, Instant};

/// The most that a program may print, in bytes. More would fill the memory.
const PRINT_LIMIT: u64 = 256 << 20;

pub(crate) trait Programs: Debug + Send + Sync {
    /// Runs a program to its end, whether it succeeds or not. Only programs
    /// that can't be started, take too long or print too much are errors. The
    /// program can read no input, and what it prints as errors is dropped.
    fn finish(&self, command: Command) -> io::Result<Ended>;

    /// Moves what is at `path` to the user's Trash, and returns where it is
    /// now. If that fails, the item is still where it was.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "nothing moves items to the Trash yet")
    )]
    fn trash(&self, path: &Path) -> io::Result<PathBuf>;

    /// Runs a program to its end and returns what it printed. Anything but
    /// success is an error.
    fn run(&self, program: &str, arguments: &[&str]) -> io::Result<Vec<u8>> {
        let mut command = Command::new(program);
        command.args(arguments);
        let ended = self.finish(command)?;
        match ended.code {
            Some(0) => Ok(ended.printed),
            _ => Err(io::Error::other(format!("{program} failed"))),
        }
    }
}

/// How a program ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Ended {
    /// `None` if it was stopped by a signal.
    pub(crate) code: Option<i32>,
    pub(crate) printed: Vec<u8>,
}

#[derive(Debug)]
pub(crate) struct RealPrograms {
    /// How long a program may take before it is stopped.
    pub(crate) limit: Duration,
}

impl Programs for RealPrograms {
    fn finish(&self, mut command: Command) -> io::Result<Ended> {
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let stdout = child.stdout.take().expect("asked for above");
        let (sender, receiver) = channel();
        thread::spawn(move || {
            let mut printed = Vec::new();
            // Beyond this the program can't print, which normally ends it.
            let mut stdout = stdout.take(PRINT_LIMIT + 1);
            let result = match stdout.read_to_end(&mut printed) {
                Ok(size) if size as u64 > PRINT_LIMIT => Err(io::ErrorKind::FileTooLarge.into()),
                result => result.map(|_| printed),
            };
            // Fails if the time is already up.
            let _ = sender.send(result);
        });
        let deadline = Instant::now() + self.limit;
        let printed = receiver.recv_timeout(self.limit);
        // It normally ends as soon as it stops printing, but needn't.
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if Instant::now() >= deadline {
                child.kill()?;
                child.wait()?;
                return Err(io::ErrorKind::TimedOut.into());
            }
            thread::sleep(Duration::from_millis(1));
        };
        Ok(Ended {
            code: status.code(),
            printed: printed.map_err(io::Error::other)??,
        })
    }

    fn trash(&self, _path: &Path) -> io::Result<PathBuf> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::fs;
    use std::sync::{Arc, Mutex};

    use super::*;

    /// Answers with what real programs print and records what would run,
    /// without running anything. Clones share their records.
    #[derive(Clone, Debug, Default)]
    pub(crate) struct PretendPrograms(Arc<Mutex<State>>);

    #[derive(Debug, Default)]
    struct State {
        answers: Vec<(String, Ended)>,
        recorded: Vec<String>,
        /// The temporary folder that items may be moved in, and the Trash
        /// inside it.
        trash: Option<(PathBuf, PathBuf)>,
    }

    impl PretendPrograms {
        /// Makes a command, written with its arguments, end with this code.
        /// Commands without an answer aren't installed.
        pub(crate) fn answer(&self, command: &str, code: i32, printed: &str) {
            let ended = Ended {
                code: Some(code),
                printed: printed.into(),
            };
            let mut state = self.0.lock().unwrap();
            state.answers.push((command.into(), ended));
        }

        /// Provides a Trash, which there is none of before. Only what is in
        /// the temporary folder `within` can be moved there.
        pub(crate) fn set_trash(&self, within: &Path, trash: PathBuf) {
            assert!(trash.starts_with(within), "the Trash must be pretend too");
            self.0.lock().unwrap().trash = Some((within.into(), trash));
        }

        /// Every command that would have run, written as for `env` if it has a
        /// folder or variables of its own, and `trash` with the path of
        /// every item that would have gone there.
        pub(crate) fn recorded(&self) -> Vec<String> {
            self.0.lock().unwrap().recorded.clone()
        }
    }

    impl Programs for PretendPrograms {
        fn finish(&self, command: Command) -> io::Result<Ended> {
            let words = [command.get_program()].into_iter();
            let words = words.chain(command.get_args()).map(|w| w.to_string_lossy());
            let words = words.collect::<Vec<_>>().join(" ");
            let mut state = self.0.lock().unwrap();
            let answer = state.answers.iter().find(|(asked, _)| *asked == words);
            let answer = answer.map(|(_, ended)| ended.clone());
            let mut record = String::new();
            if let Some(folder) = command.get_current_dir() {
                record += &format!("-C {} ", folder.display());
            }
            for (name, value) in command.get_envs() {
                let name = name.display();
                record += &match value {
                    Some(value) => format!("{name}={} ", value.display()),
                    None => format!("-u {name} "),
                };
            }
            state.recorded.push(record + &words);
            answer.ok_or(io::ErrorKind::NotFound.into())
        }

        fn trash(&self, path: &Path) -> io::Result<PathBuf> {
            let mut state = self.0.lock().unwrap();
            state.recorded.push(format!("trash {}", path.display()));
            let (within, trash) = state.trash.clone().ok_or(io::ErrorKind::NotFound)?;
            // The folder itself, as a link could lead out of the temporary one.
            let folder = fs::canonicalize(path.parent().expect("not the root"))?;
            assert!(folder.starts_with(&within), "{path:?} isn't pretend");
            fs::create_dir_all(&trash)?;
            let name = path.file_name().expect("a name").to_string_lossy();
            // Like the real one, this keeps what already has the name.
            let names = (2..).map(|number| format!("{name} {number}"));
            let mut names = [name.to_string()].into_iter().chain(names);
            let free = |name: &String| trash.join(name).symlink_metadata().is_err();
            let moved = trash.join(names.find(free).expect("endless names"));
            fs::rename(path, &moved)?;
            Ok(moved)
        }
    }

    #[test]
    fn a_stand_in_records_what_would_run() {
        let programs = PretendPrograms::default();
        programs.answer("/usr/sbin/lsof +D /pretend", 1, "node");

        let mut command = Command::new("/usr/sbin/lsof");
        command.args(["+D", "/pretend"]).current_dir("/");
        command.env("LANG", "C").env_remove("HOME");
        let ended = programs.finish(command).unwrap();
        assert_eq!((ended.code, &*ended.printed), (Some(1), &b"node"[..]));
        // Failing is only an error for whoever expects success.
        assert!(programs.run("/usr/sbin/lsof", &["+D", "/pretend"]).is_err());
        let missing = programs.run("/usr/bin/touch", &["/pretend/file"]);
        assert_eq!(missing.unwrap_err().kind(), io::ErrorKind::NotFound);

        assert_eq!(
            programs.recorded(),
            [
                "-C / -u HOME LANG=C /usr/sbin/lsof +D /pretend",
                "/usr/sbin/lsof +D /pretend",
                "/usr/bin/touch /pretend/file",
            ]
        );
    }

    #[test]
    fn a_stand_in_moves_items_only_to_a_pretend_trash() {
        let temp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        let item = root.join("item");
        let programs = PretendPrograms::default();

        fs::write(&item, "one").unwrap();
        assert!(programs.trash(&item).is_err());
        assert!(item.exists(), "left alone without a Trash");

        programs.set_trash(&root, root.join(".Trash"));
        assert_eq!(programs.trash(&item).unwrap(), root.join(".Trash/item"));
        fs::write(&item, "two").unwrap();
        let second = programs.trash(&item).unwrap();
        assert!(!item.exists());
        assert_eq!(fs::read(root.join(".Trash/item")).unwrap(), b"one");
        assert_eq!(fs::read(second).unwrap(), b"two");
        let record = format!("trash {}", item.display());
        assert_eq!(programs.recorded(), [&*record; 3]);
    }

    #[test]
    #[should_panic(expected = "isn't pretend")]
    fn a_stand_in_never_touches_anything_outside_its_folder() {
        let temp = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        fs::write(elsewhere.path().join("file"), "").unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        let programs = PretendPrograms::default();
        programs.set_trash(&root, root.join(".Trash"));

        let _ = programs.trash(&elsewhere.path().join("file"));
    }

    #[test]
    fn a_program_that_fails_still_says_what_it_printed() {
        let programs = RealPrograms {
            limit: Duration::from_secs(30),
        };
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "echo $WORD; exit 3"]).env("WORD", "hi");

        let ended = programs.finish(command).unwrap();

        assert_eq!((ended.code, &*ended.printed), (Some(3), &b"hi\n"[..]));
    }

    #[test]
    fn a_program_that_never_ends_is_stopped() {
        let programs = RealPrograms {
            limit: Duration::from_millis(100),
        };
        let start = Instant::now();

        let error = programs.run("/bin/sleep", &["60"]).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(start.elapsed() < Duration::from_secs(30));
    }

    #[test]
    fn a_program_that_prints_without_end_is_stopped() {
        let programs = RealPrograms {
            limit: Duration::from_secs(30),
        };

        let error = programs.run("/usr/bin/yes", &[]).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::FileTooLarge);
    }

    #[test]
    fn a_program_that_only_stops_printing_is_stopped_too() {
        let programs = RealPrograms {
            limit: Duration::from_millis(100),
        };

        let error = programs
            .run("/bin/sh", &["-c", "exec >&-; exec sleep 60"])
            .unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn a_program_returns_what_it_printed_unless_it_fails() {
        let programs = RealPrograms {
            limit: Duration::from_secs(30),
        };

        assert_eq!(programs.run("/bin/echo", &["hello"]).unwrap(), b"hello\n");
        assert!(programs.run("/usr/bin/false", &[]).is_err());
    }
}
