//! The one place that starts outside programs, so that tests can replace it.

use std::fmt::Debug;
use std::io::{self, Read};
use std::process::{Command, Stdio};
use std::sync::mpsc::channel;
use std::thread;
use std::time::{Duration, Instant};

pub(crate) trait Programs: Debug + Send + Sync {
    /// Runs a program to its end and returns what it printed. Anything but
    /// success is an error.
    fn run(&self, program: &str, arguments: &[&str]) -> io::Result<Vec<u8>>;
}

#[derive(Debug)]
pub(crate) struct RealPrograms {
    /// How long a program may take before it is stopped.
    pub(crate) limit: Duration,
}

impl Programs for RealPrograms {
    fn run(&self, program: &str, arguments: &[&str]) -> io::Result<Vec<u8>> {
        let mut child = Command::new(program)
            .args(arguments)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut stdout = child.stdout.take().expect("asked for above");
        let (sender, receiver) = channel();
        thread::spawn(move || {
            let mut printed = Vec::new();
            let result = stdout.read_to_end(&mut printed).map(|_| printed);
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
        if !status.success() {
            return Err(io::Error::other(format!("{program} failed")));
        }
        printed.map_err(io::Error::other)?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
