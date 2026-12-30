use std::ffi::OsString;
use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::{env, fmt};

use kspace_tui::{App, printable, run};

const HELP: &str = "\
Shows where the disk space in a folder went.

Usage: kspace [folder]

  kspace           scan the current folder
  kspace <folder>  scan another folder
  kspace /         scan the whole Mac and explain unaccounted space

Options:
  -h, --help       show this help
  -V, --version    show the version

Put -- before a folder whose name starts with a dash.";

enum Request {
    Scan(PathBuf),
    Print(&'static str),
}

fn main() -> ExitCode {
    let request = match parse(env::args_os().skip(1)) {
        Ok(request) => request,
        // The usual exit code for wrong arguments.
        Err(message) => return fail(2, format!("{message}. Try \"kspace --help\".")),
    };
    let folder = match request {
        Request::Scan(folder) => folder,
        Request::Print(text) => {
            // Unlike println, this doesn't crash if nobody reads it.
            return match writeln!(io::stdout(), "{text}") {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => ExitCode::FAILURE,
            };
        }
    };
    // Anything wrong is said before the terminal is taken over.
    let scan = match kspace_core::scan(&folder) {
        Ok(scan) => scan,
        Err(error) => return fail(1, error),
    };
    if !io::stdout().is_terminal() {
        return fail(
            1,
            "needs a terminal, so its output can't be piped or saved to a file",
        );
    }
    match run(App::new(scan)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => fail(1, format!("the terminal can't be used: {error}")),
    }
}

fn parse(arguments: impl Iterator<Item = OsString>) -> Result<Request, String> {
    let mut folder = None;
    let mut options = true;
    for argument in arguments {
        if options && argument.as_encoded_bytes().starts_with(b"-") {
            match argument.to_str() {
                Some("--") => options = false,
                Some("-h" | "--help") => return Ok(Request::Print(HELP)),
                Some("-V" | "--version") => {
                    return Ok(Request::Print(concat!(
                        "kspace ",
                        env!("CARGO_PKG_VERSION")
                    )));
                }
                _ => return Err(format!("unknown option \"{}\"", argument.display())),
            }
        } else if folder.replace(argument).is_some() {
            return Err("only one folder can be scanned at a time".into());
        }
    }
    Ok(Request::Scan(folder.unwrap_or_else(|| ".".into()).into()))
}

/// Prints why kspace ends, and returns its exit code.
fn fail(code: u8, message: impl fmt::Display) -> ExitCode {
    let message = printable(message.to_string().as_ref());
    // There is nowhere left to report a failure to.
    let _ = writeln!(io::stderr(), "kspace: {message}");
    code.into()
}
