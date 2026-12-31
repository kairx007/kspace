use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use rustix::fs::FileType;

use super::look::{Kind, Look};
use super::stand_in::{Format, StandIn, from_hex};
use super::{Result, Unclear, is_store};
use crate::detector::is_file;
use crate::git::{LINK_LIMIT, is_missing, linked_path, read_file};
use crate::places::{self, Resolved};

/// The largest file read of those that people or git write as text.
const TEXT_LIMIT: u64 = 64 << 20;

/// How many repos may lend each other objects in a row, as in git.
const LENDERS_LIMIT: usize = 5;

/// The repos met during a check. Each is opened only once, as all its worktrees
/// share it.
pub(super) struct Stores<'a> {
    pub(super) look: &'a Look<'a>,
    opened: RefCell<HashMap<PathBuf, Option<Rc<Store<'a>>>>>,
}

/// Where git keeps what it knows about one working folder.
pub(super) struct GitFolder {
    pub(super) path: PathBuf,
    /// The same, except for a linked worktree, which shares that of its repo.
    pub(super) store: PathBuf,
}

impl<'a> Stores<'a> {
    pub(super) fn new(look: &'a Look) -> Self {
        Self {
            look,
            opened: RefCell::default(),
        }
    }

    pub(super) fn open(&self, path: &Path) -> Result<Rc<Store<'a>>> {
        let mut opened = self.opened.borrow_mut();
        let store = opened
            .entry(path.into())
            .or_insert_with(|| Store::open(self.look, path).ok().map(Rc::new));
        store.clone().ok_or(Unclear)
    }

    /// Follows the `.git` of a working folder.
    pub(super) fn git_folder(&self, working: &Path) -> Result<GitFolder> {
        let git = working.join(".git");
        let stat = rustix::fs::lstat(&git)?;
        let path = match FileType::from_raw_mode(stat.st_mode) {
            FileType::Directory if !(self.look.is_cloud_only)(&stat) => git,
            FileType::RegularFile => {
                let link = linked_path(working, &read_file(&git, LINK_LIMIT)?);
                self.look.resolve(&link.ok_or(Unclear)?)?
            }
            _ => return Err(Unclear),
        };
        let store = match optional(&path.join("commondir"))? {
            Some(link) => self.look.resolve(&path.join(text(&link)))?,
            None => path.clone(),
        };
        Ok(GitFolder { path, store })
    }

    /// The working folder of a linked worktree, given where git keeps what it
    /// knows about it. `None` if it isn't there any more, or can't be told.
    pub(super) fn worktree_of(&self, git_folder: &Path) -> Option<PathBuf> {
        let link = read_file(&git_folder.join("gitdir"), LINK_LIMIT).ok()?;
        let link = self.look.resolve(&git_folder.join(text(&link))).ok()?;
        link.parent().map(Path::to_path_buf)
    }

    /// The commit that the repo in a folder is at, if there is one.
    pub(super) fn commit_of(&self, working: &Path) -> Result<Option<Vec<u8>>> {
        match working.join(".git").symlink_metadata() {
            Err(error) if is_missing(&error) => return Ok(None),
            _ => {}
        }
        let git = self.git_folder(working)?;
        let commit = self.open(&git.store)?.commit(&git.path)?;
        Ok(commit.and_then(|commit| from_hex(commit.as_bytes())))
    }
}

/// What git keeps about a repo, shared by all its working folders.
pub(super) struct Store<'a> {
    look: &'a Look<'a>,
    path: PathBuf,
    pub(super) git: StandIn<'a>,
    settings: Vec<(Vec<u8>, Vec<u8>)>,
    /// How many bytes a hash has.
    pub(super) hash: usize,
    /// The full name and hash of every ref, without those that only name
    /// another.
    refs: Vec<(Vec<u8>, String)>,
}

/// What a working folder is at.
enum Head {
    /// The full name of a branch, which may have no commits yet.
    Branch(Vec<u8>),
    Commit(String),
}

/// The remotes of a repo, when something is deleted.
pub(super) struct Remotes {
    has_any: bool,
    /// The names of those that will be gone, or already are.
    gone: Vec<Vec<u8>>,
}

impl Remotes {
    pub(super) fn is_empty(&self) -> bool {
        !self.has_any
    }
}

/// Refs by what they say about the commits they lead to.
pub(super) struct Refs {
    list: Vec<(RefKind, String)>,
    /// Whether all but those on a remote lead to commits.
    pub(super) only_commits: bool,
}

#[derive(Clone, Debug, PartialEq)]
enum RefKind {
    /// With its name.
    Branch(String),
    Remote,
    /// A tag, say, or what a working folder is at.
    Other,
}

impl RefKind {
    /// The name that git knows it by.
    fn stand_in(&self, number: usize) -> String {
        let folder = match self {
            Self::Branch(_) => "heads",
            Self::Remote => "remotes",
            Self::Other => "other",
        };
        format!("refs/{folder}/{number}")
    }
}

impl<'a> Store<'a> {
    /// Fails if there is anything about the repo that isn't understood, or
    /// that git couldn't read without leaving this Mac.
    pub(super) fn open(look: &'a Look, path: &Path) -> Result<Self> {
        let objects = look.resolve(&path.join("objects"))?;
        check_objects(look, &objects, LENDERS_LIMIT)?;
        let git = StandIn::new(look, objects)?;
        let settings = match optional(&path.join("config"))? {
            Some(content) => git.settings(&content)?,
            None => Vec::new(),
        };
        let mut store = Self {
            look,
            path: path.into(),
            git,
            settings,
            hash: 20,
            refs: Vec::new(),
        };
        let format = store.format()?;
        if format.sha256 {
            store.hash = 32;
        }
        store.git.set_format(&format)?;
        if let Some(shallow) = optional(&path.join("shallow"))? {
            store.git.write("shallow", &shallow)?;
        }
        store.refs = store.read_refs()?;
        store.copy_excludes()?;
        Ok(store)
    }

    /// The last one counts.
    fn setting(&self, name: &str) -> Option<&[u8]> {
        let mut settings = self.settings.iter().rev();
        let found = settings.find(|(known, _)| known == name.as_bytes());
        found.map(|(_, value)| value.as_slice())
    }

    fn is_set(&self, name: &str, otherwise: bool) -> bool {
        self.setting(name).map_or(otherwise, |value| {
            let no = ["false", "no", "off", "0", ""];
            !no.iter()
                .any(|no| value.eq_ignore_ascii_case(no.as_bytes()))
        })
    }

    pub(super) fn is_bare(&self) -> bool {
        self.is_set("core.bare", false)
    }

    /// Whether it matters if a file may be executed.
    pub(super) fn has_modes(&self) -> bool {
        self.is_set("core.filemode", true)
    }

    fn format(&self) -> Result<Format> {
        let version = self.setting("core.repositoryformatversion");
        if !matches!(version, None | Some(b"0" | b"1")) {
            return Err(Unclear);
        }
        let mut format = Format {
            ignore_case: self.is_set("core.ignorecase", false),
            ..Format::default()
        };
        for (name, value) in &self.settings {
            let Some(extension) = name.strip_prefix(b"extensions.") else {
                continue;
            };
            match (extension, value.as_slice()) {
                (b"objectformat", b"sha1") | (b"refstorage", b"files") => {}
                (b"objectformat", b"sha256") => format.sha256 = true,
                (
                    b"noop" | b"noop-v1" | b"partialclone" | b"preciousobjects"
                    | b"relativeworktrees" | b"worktreeconfig",
                    _,
                ) => {}
                _ => return Err(Unclear),
            }
        }
        Ok(format)
    }

    fn read_refs(&self) -> Result<Vec<(Vec<u8>, String)>> {
        let mut refs = self.loose_refs(&self.path)?;
        // The others were changed since, so they count.
        let known: HashSet<_> = refs.iter().map(|(name, _)| name.clone()).collect();
        let packed = optional(&self.path.join("packed-refs"))?.unwrap_or_default();
        for line in packed.split(|&byte| byte == b'\n') {
            if line.is_empty() || line.starts_with(b"#") || line.starts_with(b"^") {
                continue;
            }
            let (hash, name) = line.split_at_checked(self.hash * 2).ok_or(Unclear)?;
            let name = name.strip_prefix(b" ").ok_or(Unclear)?;
            let hash = self.hash(hash).ok_or(Unclear)?;
            if !known.contains(name) {
                refs.push((name.into(), hash));
            }
        }
        refs.sort_unstable();
        Ok(refs)
    }

    /// The refs in files of their own.
    fn loose_refs(&self, git_folder: &Path) -> Result<Vec<(Vec<u8>, String)>> {
        let mut refs = Vec::new();
        let boundaries = self.look.mac.boundaries(&self.path);
        let mut waiting = vec![(git_folder.join("refs"), b"refs".to_vec())];
        while let Some((folder, name)) = waiting.pop() {
            for entry in self.look.list(&boundaries, &folder, false)? {
                let path = folder.join(&entry.name);
                let part = entry.name.as_bytes();
                let name = [&name, &b"/"[..], part].concat();
                match entry.kind {
                    Kind::Folder => waiting.push((path, name)),
                    // One that git is writing, or was when it crashed.
                    Kind::File if part.ends_with(b".lock") || part == b".DS_Store" => {}
                    Kind::File => match self.head_at(&path)? {
                        Head::Commit(hash) => refs.push((name, hash)),
                        // Stands for another that is listed itself.
                        Head::Branch(_) => {}
                    },
                    Kind::Link | Kind::Closed | Kind::Other => return Err(Unclear),
                }
            }
        }
        Ok(refs)
    }

    fn hash(&self, text: &[u8]) -> Option<String> {
        let is_hash = from_hex(text).is_some_and(|bytes| bytes.len() == self.hash);
        is_hash.then(|| String::from_utf8_lossy(text).into_owned())
    }

    /// What a file such as `HEAD` says. A ref has the same form.
    fn head_at(&self, file: &Path) -> Result<Head> {
        let content = read_file(file, LINK_LIMIT)?;
        let content = content.trim_ascii_end();
        Ok(match content.strip_prefix(b"ref:") {
            Some(name) => Head::Branch(name.trim_ascii().into()),
            None => Head::Commit(self.hash(content).ok_or(Unclear)?),
        })
    }

    /// Gives git the lists of what to ignore that are outside the working
    /// folder: the repo's own, and the user's for all repos.
    fn copy_excludes(&self) -> Result<()> {
        if let Some(own) = optional(&self.path.join("info/exclude"))? {
            self.git.write("info/exclude", &own)?;
        }
        // Without it, more files count as untracked instead of ignored.
        if let Some(excludes) = self.users_excludes() {
            self.git.write("excludes", &excludes)?;
        }
        Ok(())
    }

    fn users_excludes(&self) -> Option<Vec<u8>> {
        let home = self.look.mac.home()?;
        let read = |path: &Path| {
            let path = self.look.resolve(path).ok()?;
            read_file(&path, TEXT_LIMIT).ok()
        };
        let mut named = self.setting("core.excludesfile").map(<[u8]>::to_vec);
        for file in [".gitconfig", ".config/git/config"] {
            if named.is_none()
                && let Some(content) = read(&home.join(file))
                && let Ok(settings) = self.git.settings(&content)
            {
                let mut settings = settings.into_iter().rev();
                let setting = settings.find(|(name, _)| name == b"core.excludesfile");
                named = setting.map(|(_, value)| value);
            }
        }
        let path = match &named {
            None => home.join(".config/git/ignore"),
            Some(path) => match path.strip_prefix(b"~/") {
                Some(path) => home.join(OsStr::from_bytes(path)),
                None => PathBuf::from(OsStr::from_bytes(path)),
            },
        };
        read(&path).filter(|_| path.is_absolute())
    }

    /// `base` is the folder that a remote's relative path starts from, and
    /// `goes_too` tells what is being deleted. A remote there is none, and nor
    /// is one on this Mac that can't be found.
    pub(super) fn remotes(&self, base: &Path, goes_too: &dyn Fn(&Path) -> bool) -> Remotes {
        let mut remotes = Remotes {
            has_any: false,
            gone: Vec::new(),
        };
        for (name, address) in &self.settings {
            let name = name.strip_prefix(b"remote.");
            let Some(name) = name.and_then(|name| name.strip_suffix(b".url")) else {
                continue;
            };
            if address.is_empty() || self.is_gone(address, base, goes_too) {
                remotes.gone.push(name.into());
            } else {
                remotes.has_any = true;
                // It may have several addresses.
                remotes.gone.retain(|gone| gone != name);
            }
        }
        remotes
    }

    fn is_gone(&self, address: &[u8], base: &Path, goes_too: &dyn Fn(&Path) -> bool) -> bool {
        let path = match address.strip_prefix(b"file://") {
            Some(path) => path,
            None => {
                // `https://host/repo` or `host:repo`, but not `./a:b`.
                let mut start = address.split(|&byte| byte == b'/');
                if start.next().is_some_and(|start| start.contains(&b':')) {
                    return false;
                }
                address
            }
        };
        let path = base.join(OsStr::from_bytes(path));
        let mut with_ending = path.clone().into_os_string();
        with_ending.push(".git");
        let mut found = [path, with_ending.into()].into_iter();
        let found = found.find_map(|path| places::resolve(&path, self.look.mac));
        match found {
            Some(Resolved::Local(path)) => {
                // A bundle is a file.
                let is_repo = is_store(&path) || is_store(&path.join(".git")) || is_file(&path);
                let is_linked = is_file(&path.join(".git"));
                goes_too(&path) || !(is_repo || is_linked)
            }
            Some(Resolved::OnShare { .. }) => false,
            Some(Resolved::Hidden(_)) | None => true,
        }
    }

    /// Sorts the refs out by whether their remote is still there.
    pub(super) fn refs(&self, remotes: &Remotes) -> Result<Refs> {
        let mut refs = Refs {
            list: Vec::new(),
            only_commits: true,
        };
        for (name, hash) in &self.refs {
            let kind = if let Some(name) = name.strip_prefix(b"refs/heads/") {
                RefKind::Branch(String::from_utf8_lossy(name).into_owned())
            } else if name == b"refs/stash" {
                continue;
            } else if let Some(name) = name.strip_prefix(b"refs/remotes/") {
                let is_gone = |gone: &Vec<u8>| {
                    let rest = name.strip_prefix(gone.as_slice());
                    rest.is_some_and(|rest| rest.starts_with(b"/"))
                };
                if remotes.gone.iter().any(is_gone) {
                    RefKind::Other
                } else {
                    RefKind::Remote
                }
            } else if name.starts_with(b"refs/prefetch/") {
                // What `git maintenance` fetched ahead of time.
                RefKind::Remote
            } else {
                RefKind::Other
            };
            refs.list.push((kind, hash.clone()));
        }
        let heads = self.git_folders()?.into_iter();
        for hash in heads.map(|folder| self.held(&folder)) {
            refs.list
                .extend(hash?.into_iter().map(|hash| (RefKind::Other, hash)));
        }
        self.show(&refs)?;
        // This fails if anything is missing.
        let format = "--format=%(refname) %(objecttype) %(*objecttype)";
        let printed = self.git.run(["for-each-ref", format])?;
        let printed = String::from_utf8_lossy(&printed);
        if printed.lines().count() != refs.list.len() {
            return Err(Unclear);
        }
        refs.only_commits = printed.lines().all(|line| {
            let mut words = line.split(' ');
            let name = words.next().unwrap_or_default();
            name.starts_with("refs/remotes/") || words.any(|kind| kind == "commit")
        });
        Ok(refs)
    }

    /// Makes these the refs that git knows, instead of any before.
    fn show(&self, refs: &Refs) -> Result<()> {
        let named = refs.list.iter().enumerate();
        let named = named.map(|(number, (kind, hash))| (kind.stand_in(number), hash.as_str()));
        Ok(self.git.set_refs(named)?)
    }

    /// The commits that one working folder keeps from being lost, other than
    /// by a branch.
    fn held(&self, git_folder: &Path) -> Result<Vec<String>> {
        let mut held = Vec::new();
        if let Head::Commit(hash) = self.head_at(&git_folder.join("HEAD"))? {
            held.push(hash);
        }
        // Refs of its own, as while looking for the commit with a mistake.
        if git_folder != self.path && git_folder.join("refs").symlink_metadata().is_ok() {
            let refs = self.loose_refs(git_folder)?.into_iter();
            held.extend(refs.map(|(_, hash)| hash));
        }
        // Changes that git put away while it rebases or merges.
        for file in [
            "rebase-merge/autostash",
            "rebase-apply/autostash",
            "MERGE_AUTOSTASH",
        ] {
            if let Some(hash) = optional(&git_folder.join(file))? {
                held.push(self.hash(text(&hash).as_bytes()).ok_or(Unclear)?);
            }
        }
        Ok(held)
    }

    /// Where git keeps what it knows about each working folder.
    fn git_folders(&self) -> Result<Vec<PathBuf>> {
        let mut folders = vec![self.path.clone()];
        let worktrees = self.path.join("worktrees");
        let boundaries = self.look.mac.boundaries(&self.path);
        match self.look.list(&boundaries, &worktrees, false) {
            Ok(entries) => {
                for entry in entries {
                    match entry.kind {
                        Kind::Folder => folders.push(worktrees.join(entry.name)),
                        Kind::File => {}
                        _ => return Err(Unclear),
                    }
                }
            }
            Err(errno) if is_missing(&errno.into()) => {}
            Err(errno) => return Err(errno.into()),
        }
        folders.sort_unstable();
        Ok(folders)
    }

    /// Where git keeps what it knows about each linked worktree.
    pub(super) fn worktrees(&self) -> Result<Vec<PathBuf>> {
        let mut folders = self.git_folders()?;
        folders.retain(|folder| *folder != self.path);
        Ok(folders)
    }

    /// How many commits of each branch, and of anything else for `None`, are
    /// on no remote. Those of a branch count only for the branch.
    pub(super) fn unpushed(&self, refs: &Refs) -> Result<Vec<(Option<String>, u64)>> {
        self.show(refs)?;
        let mut unpushed = Vec::new();
        if self.git.count(&["--branches", "--not", "--remotes"])? > 0 {
            for (number, (kind, _)) in refs.list.iter().enumerate() {
                if let RefKind::Branch(name) = kind {
                    let tip = kind.stand_in(number);
                    let commits = self.git.count(&[&tip, "--not", "--remotes"])?;
                    unpushed.push((Some(name.clone()), commits));
                }
            }
        }
        let others = ["--glob=refs/other", "--not", "--remotes", "--branches"];
        unpushed.push((None, self.git.count(&others)?));
        Ok(unpushed)
    }

    /// How many commits only the linked worktree with this git folder is at.
    pub(super) fn only_at(&self, git_folder: &Path) -> Result<u64> {
        let own = self.held(git_folder)?;
        let others = self.refs.iter().enumerate();
        let others = others.map(|(number, (_, hash))| {
            let name = RefKind::Other.stand_in(number);
            (name, hash.as_str())
        });
        let own = own.iter().enumerate();
        let own = own.map(|(number, hash)| (format!("refs/own/{number}"), hash.as_str()));
        self.git.set_refs(others.chain(own))?;
        let arguments = ["--glob=refs/own", "--not", "--glob=refs/other"];
        self.git.count(&arguments)
    }

    pub(super) fn stashes(&self) -> Result<u64> {
        // Each has a line. Only the last one is also a ref.
        let log = optional(&self.path.join("logs/refs/stash"))?.unwrap_or_default();
        let lines = log.split(|&byte| byte == b'\n');
        let count = lines.filter(|line| !line.is_empty()).count() as u64;
        let has_ref = self.refs.iter().any(|(name, _)| name == b"refs/stash");
        Ok(count.max(has_ref.into()))
    }

    /// The commit that a working folder is at, if there is any yet.
    pub(super) fn commit(&self, git_folder: &Path) -> Result<Option<String>> {
        Ok(match self.head_at(&git_folder.join("HEAD"))? {
            Head::Commit(hash) => Some(hash),
            Head::Branch(branch) => {
                let mut refs = self.refs.iter();
                let found = refs.find(|(name, _)| *name == branch);
                found.map(|(_, hash)| hash.clone())
            }
        })
    }
}

/// The content of a file that needn't exist.
fn optional(file: &Path) -> Result<Option<Vec<u8>>> {
    match read_file(file, TEXT_LIMIT) {
        Ok(content) => Ok(Some(content)),
        Err(error) if is_missing(&error) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// A line that git wrote into a file of its own.
pub(super) fn text(line: &[u8]) -> &OsStr {
    OsStr::from_bytes(line.strip_suffix(b"\n").unwrap_or(line))
}

/// Makes sure that git can read all objects without following links, waiting
/// for a server or making macOS download anything.
fn check_objects(look: &Look, objects: &Path, lenders: usize) -> Result<()> {
    let boundaries = look.mac.boundaries(objects);
    let mut waiting = vec![objects.to_path_buf()];
    while let Some(folder) = waiting.pop() {
        for entry in look.list(&boundaries, &folder, true)? {
            let stat = entry.stat.ok_or(Unclear)?;
            match entry.kind {
                Kind::Folder => waiting.push(folder.join(entry.name)),
                Kind::File if !(look.is_cloud_only)(&stat) => {}
                _ => return Err(Unclear),
            }
        }
    }
    let list = optional(&objects.join("info/alternates"))?.unwrap_or_default();
    for line in list.split(|&byte| byte == b'\n') {
        if line.is_empty() || line.starts_with(b"#") {
            continue;
        }
        // In quotes, it has a form of its own.
        if line.starts_with(b"\"") || lenders == 0 {
            return Err(Unclear);
        }
        let lender = look.resolve(&objects.join(OsStr::from_bytes(line)))?;
        check_objects(look, &lender, lenders - 1)?;
    }
    Ok(())
}
