use std::ffi::OsString;
use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::{env, fmt};

use kspace_core::RealDeleter;
use kspace_tui::{App, printable, run};

const HELP: &str = r#"Shows where the disk space in a folder went, and which developer caches are on
this Mac.

Usage: kspace [folder]
       kspace dev

  kspace           scan the current folder
  kspace <folder>  scan another folder
  kspace /         scan the whole Mac and explain unaccounted space
  kspace dev       check this Mac for developer caches, without a full scan

Options:
  -h, --help       show this help
  -V, --version    show the version

Put -- before a folder whose name starts with a dash. For a folder named dev,
write "kspace ./dev" or "kspace -- dev"."#;

enum Request {
    Scan(PathBuf),
    CacheCheck,
    Print(&'static str),
}

fn main() -> ExitCode {
    let request = match parse(env::args_os().skip(1)) {
        Ok(request) => request,
        // The usual exit code for wrong arguments.
        Err(message) => return fail(2, format!("{message}. Try \"kspace --help\".")),
    };
    // Anything wrong is said before the terminal is taken over.
    let deleter = RealDeleter::for_this_mac();
    let app = match request {
        Request::Scan(folder) => kspace_core::scan(&folder).map(|scan| App::new(scan, deleter)),
        Request::CacheCheck => {
            kspace_core::check_caches().map(|scan| App::cache_check(scan, deleter))
        }
        Request::Print(text) => {
            // Unlike println, this doesn't crash if nobody reads it.
            return match writeln!(io::stdout(), "{text}") {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => ExitCode::FAILURE,
            };
        }
    };
    let app = match app {
        Ok(app) => app,
        Err(error) => return fail(1, error),
    };
    if !io::stdout().is_terminal() {
        return fail(
            1,
            "needs a terminal, so its output can't be piped or saved to a file",
        );
    }
    match run(app) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => fail(1, format!("the terminal can't be used: {error}")),
    }
}

fn parse(arguments: impl Iterator<Item = OsString>) -> Result<Request, String> {
    let mut folder = None;
    let mut cache_check = false;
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
        } else if cache_check {
            return Err("\"kspace dev\" takes no folder".into());
        } else if options && folder.is_none() && argument == "dev" {
            cache_check = true;
        } else if folder.replace(argument).is_some() {
            return Err("only one folder can be scanned at a time".into());
        }
    }
    if cache_check {
        return Ok(Request::CacheCheck);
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
