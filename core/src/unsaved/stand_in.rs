use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs::DirBuilder;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::{fs, io, process};

use super::look::Look;
use super::{Result, Unclear};

/// Where git may be installed.
///
/// `/usr/bin/git` is left out: without Apple's Command Line Tools, it only asks
/// the user to install them. The user's `PATH` isn't searched, as it can lead
/// into the very folder that is being checked.
const PLACES: [&str; 6] = [
    "/Library/Developer/CommandLineTools/usr/bin/git",
    "/Applications/Xcode.app/Contents/Developer/usr/bin/git",
    "/var/db/xcode_select_link/usr/bin/git",
    "/opt/homebrew/bin/git",
    "/usr/local/bin/git",
    "/opt/local/bin/git",
];

/// The most bytes of paths for one command. macOS allows about a million, for
/// the variables too.
const PATHS_LIMIT: usize = 200_000;

/// The most bytes of files to read in one command, so that it ends in time.
const FILES_LIMIT: u64 = 512 << 20;

/// `None` if git isn't installed.
pub(super) fn find() -> Option<PathBuf> {
    let mut places = PLACES.iter().map(PathBuf::from);
    places.find(|path| path.metadata().is_ok_and(|file| file.is_file()))
}

/// How a repo stores things, as far as git has to know.
#[derive(Default)]
pub(super) struct Format {
    /// Instead of SHA-1.
    pub(super) sha256: bool,
    pub(super) ignore_case: bool,
}

/// A temporary folder that git takes for the repo's `.git`.
///
/// It has settings of its own, no hooks, and only made-up names for refs. All
/// that git gets to see of the real repo are its stored objects, and the files
/// it is asked about. So no setting, hook or attribute can start a program,
/// and there is no remote to fetch anything from. Git also writes nowhere else.
pub(super) struct StandIn<'a> {
    look: &'a Look<'a>,
    git: &'a Path,
    folder: PathBuf,
    objects: PathBuf,
}

impl<'a> StandIn<'a> {
    pub(super) fn new(look: &'a Look, objects: PathBuf) -> Result<Self> {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let git = look.git.ok_or(Unclear)?;
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let name = format!("kspace-git-{}-{count}", process::id());
        let folder = look.temp.join(name);
        // Fails if it exists, whoever made it.
        DirBuilder::new().mode(0o700).create(&folder)?;
        let stand_in = Self {
            look,
            git,
            folder,
            objects,
        };
        for folder in ["refs", "info", "links"] {
            fs::create_dir(stand_in.path(folder))?;
        }
        stand_in.write("HEAD", b"ref: refs/heads/none\n")?;
        stand_in.set_format(&Format::default())?;
        Ok(stand_in)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.folder.join(name)
    }

    /// Adds a file for git to find: `shallow`, `info/exclude` or `excludes`.
    pub(super) fn write(&self, name: &str, content: &[u8]) -> io::Result<()> {
        fs::write(self.path(name), content)
    }

    pub(super) fn set_format(&self, format: &Format) -> Result<()> {
        let excludes = self.path("excludes");
        let excludes = excludes.to_str().ok_or(Unclear)?;
        let excludes = excludes.replace('\\', "\\\\").replace('"', "\\\"");
        let (version, extension) = if format.sha256 {
            (1, "[extensions]\nobjectFormat = sha256\n")
        } else {
            (0, "")
        };
        let ignore_case = format.ignore_case;
        let settings = format!(
            "[core]\nrepositoryFormatVersion = {version}\nbare = false\n\
             ignoreCase = {ignore_case}\nprecomposeUnicode = true\nquotePath = false\n\
             fsmonitor = false\nhooksPath = /dev/null\nexcludesFile = \"{excludes}\"\n\
             [gc]\nauto = 0\n[maintenance]\nauto = false\n{extension}"
        );
        Ok(self.write("config", settings.as_bytes())?)
    }

    /// Replaces all refs by these names and hashes.
    pub(super) fn set_refs<'r>(
        &self,
        refs: impl Iterator<Item = (String, &'r str)>,
    ) -> io::Result<()> {
        let mut text = String::new();
        for (name, hash) in refs {
            text += &format!("{hash} {name}\n");
        }
        self.write("packed-refs", text.as_bytes())
    }

    /// The settings in the content of a settings file, without those in files
    /// that it includes. Names are in lowercase, apart from any part in quotes.
    pub(super) fn settings(&self, content: &[u8]) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
        self.write("settings", content)?;
        let file = self.path("settings");
        let file = file.as_os_str();
        let arguments = ["config", "--no-includes", "--list", "-z", "-f"].map(OsStr::new);
        let printed = self.run(arguments.into_iter().chain([file]))?;
        let settings = printed.split(|&byte| byte == 0).filter(|s| !s.is_empty());
        let settings = settings.map(|setting| {
            let mut parts = setting.splitn(2, |&byte| byte == b'\n');
            let name = parts.next().unwrap_or_default().to_vec();
            // A name alone means yes.
            (name, parts.next().unwrap_or(b"true").to_vec())
        });
        Ok(settings.collect())
    }

    /// Runs git, which has to succeed, and returns what it printed.
    pub(super) fn run<S: AsRef<OsStr>>(
        &self,
        arguments: impl IntoIterator<Item = S>,
    ) -> Result<Vec<u8>> {
        match self.start(None, arguments)? {
            (0, printed) => Ok(printed),
            _ => Err(Unclear),
        }
    }

    /// Runs git in a working folder, if it needs one, and returns its exit code
    /// and what it printed.
    fn start<S: AsRef<OsStr>>(
        &self,
        working: Option<&Path>,
        arguments: impl IntoIterator<Item = S>,
    ) -> Result<(i32, Vec<u8>)> {
        if self.look.is_late() {
            return Err(Unclear);
        }
        let working = working.unwrap_or(&self.folder);
        let mut command = Command::new(self.git);
        // Whatever the user set could change what git does.
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &self.folder)
            .env("GIT_DIR", &self.folder)
            .env("GIT_WORK_TREE", working)
            .env("GIT_OBJECT_DIRECTORY", &self.objects)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_ALLOW_PROTOCOL", "")
            .env("GIT_TERMINAL_PROMPT", "0")
            .current_dir(working)
            .arg("--no-pager")
            .args(arguments);
        let ended = self.look.programs.finish(command)?;
        Ok((ended.code.ok_or(Unclear)?, ended.printed))
    }

    /// How many commits these arguments of `git rev-list` select.
    pub(super) fn count(&self, commits: &[&str]) -> Result<u64> {
        let arguments = ["rev-list", "--count"].iter().chain(commits);
        let printed = self.run(arguments.chain(&["--"]))?;
        let printed = str::from_utf8(&printed).map_err(|_| Unclear)?;
        printed.trim().parse().map_err(|_| Unclear)
    }

    /// The hash that git would give to each of these files, given with their
    /// sizes, if it was added as it is.
    pub(super) fn hashes(&self, files: &[(PathBuf, u64)]) -> Result<Vec<Vec<u8>>> {
        let mut hashes = Vec::with_capacity(files.len());
        let mut rest = files;
        while !rest.is_empty() {
            let (mut paths, mut sizes) = (0, 0);
            let fitting = rest.iter().take_while(|(path, size)| {
                paths += path.as_os_str().len() + 1;
                sizes += size;
                paths <= PATHS_LIMIT && sizes <= FILES_LIMIT
            });
            let (batch, others) = rest.split_at(fitting.count().max(1));
            rest = others;
            let arguments = ["hash-object", "--no-filters", "--"].map(OsStr::new);
            let paths = batch.iter().map(|(path, _)| path.as_os_str());
            let printed = self.run(arguments.into_iter().chain(paths))?;
            let printed = printed.strip_suffix(b"\n").ok_or(Unclear)?;
            for hash in printed.split(|&byte| byte == b'\n') {
                hashes.push(from_hex(hash).ok_or(Unclear)?);
            }
        }
        if hashes.len() != files.len() {
            return Err(Unclear);
        }
        Ok(hashes)
    }

    /// Writes where a symbolic link leads into a file, to get its hash.
    pub(super) fn copy_link(&self, number: usize, target: &OsStr) -> Result<PathBuf> {
        let path = self.path("links").join(number.to_string());
        fs::write(&path, target.as_bytes())?;
        Ok(path)
    }

    /// Which of these paths, relative to the working folder, git leaves out.
    pub(super) fn ignored(&self, working: &Path, paths: &[PathBuf]) -> Result<HashSet<PathBuf>> {
        const COMMAND: [&str; 3] = ["check-ignore", "--no-index", "--"];
        // Otherwise one starting with a colon could have a special meaning.
        let plain = |path: &Path| Path::new(".").join(path).into_os_string();
        let check = |paths: &[OsString]| {
            let command = COMMAND.map(OsStr::new).into_iter();
            let arguments = command.chain(paths.iter().map(|path| path.as_os_str()));
            match self.start(Some(working), arguments)? {
                (0 | 1, printed) => Ok(printed),
                _ => Err(Unclear),
            }
        };
        let mut ignored = HashSet::new();
        // Git prints these in a form of its own, and some accents too.
        let is_odd = |path: &&PathBuf| {
            let mut bytes = path.as_os_str().as_bytes().iter();
            bytes.any(|byte| !(b' '..=b'~').contains(byte) || matches!(byte, b'"' | b'\\'))
        };
        let (odd, usual): (Vec<_>, Vec<_>) = paths.iter().partition(is_odd);
        for path in odd {
            if !check(&[plain(path)])?.is_empty() {
                ignored.insert(path.clone());
            }
        }
        let mut batch = Vec::new();
        let mut size = 0;
        let mut usual = usual.into_iter().peekable();
        while let Some(path) = usual.next() {
            size += path.as_os_str().len() + 3;
            batch.push(plain(path));
            if size < PATHS_LIMIT && usual.peek().is_some() {
                continue;
            }
            for line in check(&batch)?.split(|&byte| byte == b'\n') {
                if let Some(path) = line.strip_prefix(b"./") {
                    ignored.insert(OsString::from_vec(path.to_vec()).into());
                }
            }
            batch.clear();
            size = 0;
        }
        Ok(ignored)
    }
}

impl Drop for StandIn<'_> {
    fn drop(&mut self) {
        // Made in `new`, with nothing in it but what this wrote. If this fails,
        // macOS clears it away some day.
        let _ = fs::remove_dir_all(&self.folder);
    }
}

/// `None` for anything but pairs of hexadecimal digits.
pub(super) fn from_hex(text: &[u8]) -> Option<Vec<u8>> {
    let digit = |byte: u8| char::from(byte).to_digit(16);
    let pairs = text.chunks(2).map(|pair| match pair {
        &[high, low] => Some((digit(high)? * 16 + digit(low)?) as u8),
        _ => None,
    });
    pairs.collect()
}
