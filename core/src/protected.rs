//! What kspace never deletes: macOS's own files, and the key folders of the
//! Mac and of each home folder.
//!
//! Rules are followed name by name on the way down from the root, so that a
//! folder far from any rule costs nothing. Whatever a rule names is also
//! recognised by its identity on the disk, which stays the same whichever
//! path, link or letter case leads there. On a network share it is recognised
//! by its path alone, as a server that doesn't answer could hold everything up.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

use rustix::fs::{FileType, Stat};

use crate::git::index::comparable;
use crate::mac::Mac;
use crate::places::{Resolved, resolve};
use crate::reclaimable::Protection;

/// Folders of which only the folder itself is protected. `*` stands for any
/// name, unless another rule has the name itself.
const SYSTEM_FOLDERS: &[&str] = &[
    "",
    "Applications",
    "Applications/Utilities",
    "Library",
    "Library/*",
    "System",
    "System/Volumes",
    "Users",
    // Attached disks.
    "Volumes",
    "Volumes/*",
    "cores",
    "home",
    "opt",
    "pkg",
    "private",
    "private/tmp",
    "private/var",
    // Temporary files, in two folders for each user.
    "private/var/folders",
    "private/var/folders/*",
    "private/var/folders/*/*",
    "private/var/folders/*/*/*",
    "private/var/tmp",
    // Links into `private`, which has the rules for what is there.
    "etc",
    "tmp",
    "var",
    "usr",
    "usr/local",
];

/// Protected with everything inside.
const SYSTEM_FILES: &[&str] = &[
    ".DocumentRevisions-V100",
    ".PreviousSystemInformation",
    ".Spotlight-V100",
    ".TemporaryItems",
    ".VolumeIcon.icns",
    ".file",
    ".fseventsd",
    ".nofollow",
    ".resolve",
    ".vol",
    "AppleInternal",
    "Library/Apple",
    "Library/DriverExtensions",
    "Library/Extensions",
    "Library/Filesystems",
    "Library/KernelCollections",
    "Library/Keychains",
    "Library/LaunchAgents",
    "Library/LaunchDaemons",
    "Library/Managed Preferences",
    "Library/OpenDirectory",
    "Library/Preferences",
    "Library/PrivilegedHelperTools",
    "Library/Receipts",
    "Library/Sandbox",
    "Library/Security",
    "Library/StagedDriverExtensions",
    "Library/StagedExtensions",
    "Library/SystemExtensions",
    "Library/SystemMigration",
    "Library/Updates",
    "System/*",
    "System/Volumes/*",
    "bin",
    "dev",
    "private/*",
    "private/var/*",
    // The temporary files of macOS's own services.
    "private/var/folders/zz",
    "sbin",
    "usr/*",
];

/// Like [`SYSTEM_FOLDERS`], but inside each home folder.
const HOME_FOLDERS: &[&str] = &[
    "",
    ".Trash",
    ".aws",
    ".cache",
    ".config",
    ".kube",
    ".local",
    ".local/share",
    "Applications",
    "Desktop",
    "Documents",
    "Downloads",
    "Library",
    "Library/Application Support",
    "Library/Caches",
    "Library/Calendars",
    "Library/CloudStorage",
    // Each of these is a whole cloud drive.
    "Library/CloudStorage/*",
    "Library/Containers",
    "Library/Developer",
    "Library/Group Containers",
    "Library/Logs",
    "Library/Mail",
    "Library/Messages",
    "Library/Mobile Documents",
    "Library/Mobile Documents/*",
    "Library/Photos",
    "Library/Preferences",
    "Library/Safari",
    "Movies",
    "Music",
    "Pictures",
    "Public",
];

/// Like [`SYSTEM_FILES`], but inside each home folder.
const HOME_FILES: &[&str] = &[
    ".gnupg",
    ".ssh",
    "Library/Accounts",
    // The history of deletions, which kspace itself keeps there.
    "Library/Application Support/kspace",
    "Library/IdentityServices",
    "Library/Keychains",
];

/// Where installed software is, apart from what is protected.
const SOFTWARE: [&str; 5] = ["applications", "library", "nix", "opt", "usr"];

/// The rules, joined to what is on this Mac.
#[derive(Debug)]
pub(crate) struct Protected {
    rules: Vec<Rule>,
    /// Device and inode of what the rules name.
    known: HashMap<(i32, u64), Vec<RuleId>>,
}

type RuleId = usize;

/// The root of the Mac.
const ROOT: RuleId = 0;
/// Any home folder.
const HOME: RuleId = 1;

#[derive(Clone, Debug, Default)]
struct Rule {
    protection: Option<Protection>,
    /// By [`comparable`] name, as letter case makes no difference on most
    /// disks, nor do some letters. Names with letters it doesn't know count as
    /// the same, so a rule for one, which only a moved key folder can bring,
    /// protects the others too.
    inside: HashMap<Box<[u8]>, RuleId>,
    /// For every other name.
    any: Option<RuleId>,
    /// Others that hold for the same place, as a key folder was moved there.
    also: Vec<RuleId>,
}

/// Where an entry is, as far as the rules are concerned. Empty for most.
#[derive(Clone, Debug, Default)]
pub(crate) struct Place(Vec<RuleId>);

impl Protected {
    /// Looks up on the disk what the rules name, so the current thread must
    /// have downloads forbidden.
    pub(crate) fn read(mac: &Mac) -> Self {
        let mut protected = Self {
            rules: vec![Rule::default(), Rule::default()],
            known: HashMap::new(),
        };
        let users = protected.rule(ROOT, "Users");
        protected.rules[users].any = Some(HOME);
        for (start, paths, protection) in [
            (ROOT, SYSTEM_FOLDERS, Protection::Itself),
            (ROOT, SYSTEM_FILES, Protection::WithContents),
            (HOME, HOME_FOLDERS, Protection::Itself),
            (HOME, HOME_FILES, Protection::WithContents),
        ] {
            for path in paths {
                let rule = protected.rule(start, path);
                protected.rules[rule].protection = Some(protection);
            }
        }
        // The Data volume is laid out like the root.
        let volumes = protected.rule(ROOT, "System/Volumes");
        protected.rules[volumes]
            .inside
            .insert(comparable(b"data"), ROOT);

        let mut parents = HashMap::new();
        let root = mac.root().to_path_buf();
        protected.recognise(
            &root,
            ROOT,
            [SYSTEM_FOLDERS, SYSTEM_FILES],
            mac,
            &mut parents,
        );
        for home in homes(mac) {
            match resolve(&home, mac) {
                Some(Resolved::Local(real)) => {
                    let paths = [HOME_FOLDERS, HOME_FILES];
                    protected.recognise(&real, HOME, paths, mac, &mut parents);
                }
                Some(Resolved::OnShare { path, .. }) => protected.add(&path, HOME, mac),
                Some(Resolved::Hidden(_)) | None => {}
            }
        }
        protected
    }

    /// Finds what the rules for a folder name in the one at `folder`, wherever
    /// links lead. `parents` remembers where the folders around those are.
    fn recognise(
        &mut self,
        folder: &Path,
        start: RuleId,
        paths: [&[&str]; 2],
        mac: &Mac,
        parents: &mut HashMap<PathBuf, Option<Resolved>>,
    ) {
        for path in paths.into_iter().flatten().filter(|p| !p.contains('*')) {
            let rule = self.rule(start, path);
            // Joining an empty path would add a slash.
            let full = match *path {
                "" => folder.to_path_buf(),
                path => folder.join(path),
            };
            let (Some(around), Some(name)) = (full.parent(), full.file_name()) else {
                self.know(&full, rule);
                continue;
            };
            let around = parents
                .entry(around.into())
                .or_insert_with(|| resolve(around, mac));
            let itself = match around {
                Some(Resolved::Local(around)) => around.join(name),
                Some(Resolved::OnShare { path, .. }) => {
                    let path = path.join(name);
                    self.add(&path, rule, mac);
                    continue;
                }
                Some(Resolved::Hidden(_)) | None => continue,
            };
            if !mac.is_local(&itself) {
                self.add(&itself, rule, mac);
                continue;
            }
            // Someone may have moved a key folder and left a link.
            if self.know(&itself, rule) {
                match resolve(&itself, mac) {
                    Some(Resolved::Local(real)) => {
                        self.know(&real, rule);
                    }
                    Some(Resolved::OnShare { path, .. }) => self.add(&path, rule, mac),
                    Some(Resolved::Hidden(_)) | None => {}
                }
            }
        }
    }

    /// Remembers which file or folder is at `path`, and tells whether it is a
    /// link.
    fn know(&mut self, path: &Path, rule: RuleId) -> bool {
        let Ok(stat) = rustix::fs::lstat(path) else {
            return false;
        };
        let rules = self.known.entry((stat.st_dev, stat.st_ino)).or_default();
        if !rules.contains(&rule) {
            rules.push(rule);
        }
        FileType::from_raw_mode(stat.st_mode) == FileType::Symlink
    }

    /// Makes a rule hold at another path too, without looking there.
    fn add(&mut self, path: &Path, rule: RuleId, mac: &Mac) {
        let Ok(inside) = path.strip_prefix(mac.root()) else {
            return;
        };
        let mut at = ROOT;
        for name in inside.components() {
            let Component::Normal(name) = name else {
                continue;
            };
            let name = comparable(name.as_bytes());
            let current = &self.rules[at];
            at = match current.inside.get(&name) {
                Some(&next) => next,
                None => {
                    // What held for this name before still does.
                    let whole = current.protection == Some(Protection::WithContents);
                    let before = current.any.or(whole.then_some(at));
                    let new = before.map(|id| self.rules[id].clone());
                    let id = self.rules.len();
                    self.rules.push(new.unwrap_or_default());
                    self.rules[at].inside.insert(name, id);
                    id
                }
            };
        }
        if at != rule && !self.rules[at].also.contains(&rule) {
            self.rules[at].also.push(rule);
        }
    }

    /// The rule for `path`, seen from another rule. Creates it if need be.
    fn rule(&mut self, start: RuleId, path: &str) -> RuleId {
        path.split('/')
            .filter(|name| !name.is_empty())
            .fold(start, |rule, name| {
                let new = self.rules.len();
                let inside = &mut self.rules[rule];
                let next = match name {
                    "*" => *inside.any.get_or_insert(new),
                    name => *inside
                        .inside
                        .entry(comparable(name.as_bytes()))
                        .or_insert(new),
                };
                if next == new {
                    self.rules.push(Rule::default());
                }
                next
            })
    }

    /// The place of any path that exists and doesn't lead through symbolic
    /// links.
    pub(crate) fn locate(&self, path: &Path, mac: &Mac) -> Place {
        let mut folders: Vec<_> = path.ancestors().collect();
        folders.reverse();
        folders.into_iter().fold(Place::default(), |place, folder| {
            if folder == mac.root() {
                return Place(vec![ROOT]);
            }
            let stat = rustix::fs::lstat(folder).ok();
            self.enter(&place, folder.file_name().unwrap_or_default(), stat)
        })
    }

    /// The place of an entry in the folder at `folder`. Pass its metadata if
    /// it can be another path to something the rules name.
    pub(crate) fn enter(&self, folder: &Place, name: &OsStr, stat: Option<Stat>) -> Place {
        let mut place = Vec::new();
        if !folder.0.is_empty() {
            let name = comparable(name.as_bytes());
            for &id in &folder.0 {
                let rule = &self.rules[id];
                let whole = rule.protection == Some(Protection::WithContents);
                let inside = rule.inside.get(&name).copied().or(rule.any);
                if let Some(next) = inside.or(whole.then_some(id)) {
                    place.push(next);
                    place.extend(&self.rules[next].also);
                }
            }
        }
        if let Some(stat) = stat {
            let known = self.known.get(&(stat.st_dev, stat.st_ino));
            place.extend(known.into_iter().flatten());
        }
        Place(place)
    }

    /// Whether `path` is where programs keep themselves and their extensions: in
    /// an app, in a folder for software, or in a home folder's `Library` or
    /// hidden folders. A project there is part of a program, which nobody can
    /// build again.
    pub(crate) fn is_software(&self, path: &Path, mac: &Mac) -> bool {
        path.ancestors().any(|inside| {
            let (Some(name), Some(folder)) = (inside.file_name(), inside.parent()) else {
                return false;
            };
            let name = name.to_string_lossy().to_lowercase();
            if name.ends_with(".app") {
                // Unlike a project that only has such a name.
                let contents = inside.join("Contents").symlink_metadata();
                return contents.is_ok_and(|contents| contents.is_dir());
            }
            let hidden = name.starts_with('.');
            // Few names get this far, as this reads the disk.
            (hidden || SOFTWARE.contains(&&*name)) && {
                let Place(rules) = self.locate(folder, mac);
                (rules.contains(&HOME) && (hidden || name == "library"))
                    || (rules.contains(&ROOT) && !hidden)
            }
        })
    }

    pub(crate) fn protection(&self, place: &Place) -> Option<Protection> {
        let rules = place.0.iter();
        rules.filter_map(|&rule| self.rules[rule].protection).max()
    }
}

/// Every home folder there may be: those of all users, and the user's own,
/// which can be anywhere.
fn homes(mac: &Mac) -> impl Iterator<Item = PathBuf> {
    let users = mac.root().join("Users");
    let list = mac
        .is_local(&users)
        .then(|| fs::read_dir(users).ok())
        .flatten();
    let list = list.into_iter().flatten().flatten().map(|user| user.path());
    list.chain(mac.home().map(Path::to_path_buf))
}

/// Needs a pretend Mac, which only tests inside the crate can pass in.
#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;
    use crate::detector::Level;
    use crate::disk::scan_on;
    use crate::mac::tests::Pretend;
    use crate::scan::Scan;
    use crate::tree::EntryId;

    /// A Mac on which Sam has a project in Documents.
    fn sams_mac() -> Pretend {
        let mut pretend = Pretend::new(vec![]);
        pretend.set_home("Users/sam");
        for way in ["", "System/Volumes/Data/"] {
            for file in [
                "Users/sam/Documents/app/package.json",
                "Users/sam/Documents/app/node_modules/pad/index.js",
                "Users/sam/Documents/letter",
                "Users/sam/.ssh/id",
                "Users/sam/Library/Keychains/login",
                "Users/sam/Library/Caches/player/song",
                "Users/sam/Library/CloudStorage/Drive/letter",
                "Users/sam/Library/Mobile Documents/com~apple~CloudDocs/letter",
                "Users/alex/Documents/letter",
                "Library/Keychains/System",
                "Library/Developer/tools/clang",
                "Applications/Player.app/player",
                "private/etc/hosts",
                "private/var/db/log",
                "private/var/folders/ab/cd/T/build/output",
                "private/tmp/file",
                "opt/homebrew/brew",
            ] {
                pretend.touch(&format!("{way}{file}"));
            }
        }
        for file in ["bin/sh", "sbin/mount", "System/Library/Fonts/A"] {
            pretend.touch(file);
        }
        pretend
    }

    fn scan(pretend: Pretend, path: &str) -> Scan {
        let mac = pretend.mac;
        let mut scan = scan_on(&pretend.root.join(path), || Ok(mac)).unwrap();
        scan.wait();
        scan
    }

    fn find(scan: &Scan, path: &str) -> EntryId {
        Path::new(path).iter().fold(EntryId::ROOT, |folder, name| {
            let mut inside = scan.tree().children(folder);
            let entry = inside.find(|entry| entry.name == name);
            entry.unwrap_or_else(|| panic!("no {path}")).id
        })
    }

    fn level(scan: &Scan, path: &str) -> Level {
        scan.level(find(scan, path))
    }

    const PROTECTED: [&str; 36] = [
        "",
        "Applications",
        "Library",
        "Library/Developer",
        "Library/Keychains",
        "Library/Keychains/System",
        "System",
        "System/Library",
        "System/Library/Fonts/A",
        "System/Volumes",
        "System/Volumes/Data",
        "Users",
        "Users/alex",
        "Users/alex/Documents",
        "Users/sam",
        "Users/sam/.ssh",
        "Users/sam/.ssh/id",
        "Users/sam/Documents",
        "Users/sam/Library",
        "Users/sam/Library/Caches",
        "Users/sam/Library/CloudStorage/Drive",
        "Users/sam/Library/Keychains/login",
        "Users/sam/Library/Mobile Documents/com~apple~CloudDocs",
        "bin",
        "bin/sh",
        "private",
        "private/etc/hosts",
        "private/tmp",
        "private/var",
        "private/var/db/log",
        "private/var/folders/ab/cd/T",
        "sbin/mount",
        "usr",
        "usr/bin",
        "usr/bin/tool",
        "usr/local",
    ];

    const CAREFUL: [&str; 11] = [
        "Applications/Player.app",
        "Library/Developer/tools",
        "Users/alex/Documents/letter",
        "Users/sam/Documents/app",
        "Users/sam/Documents/letter",
        "Users/sam/Library/Caches/player",
        "Users/sam/Library/CloudStorage/Drive/letter",
        "opt/homebrew",
        "private/tmp/file",
        "private/var/folders/ab/cd/T/build",
        "usr/local/brew",
    ];

    #[test]
    fn system_files_and_key_folders_are_protected() {
        let scan = scan(sams_mac(), "");

        for path in PROTECTED {
            assert_eq!(level(&scan, path), Level::Protected, "{path}");
        }
        for path in CAREFUL {
            assert_eq!(level(&scan, path), Level::Careful, "{path}");
        }
    }

    #[test]
    fn items_in_a_key_folder_are_still_found() {
        let scan = scan(sams_mac(), "");

        let modules = find(&scan, "Users/sam/Documents/app/node_modules");
        assert_eq!(scan.level(modules), Level::Safe);
    }

    #[test]
    fn dependencies_of_installed_software_are_careful() {
        let pretend = sams_mac();
        let software = [
            "Applications/Player.app/Contents",
            "Users/sam/.editor/extensions/theme",
            "Users/sam/Documents/Portable.app/Contents",
            "Users/sam/Library/Application Support/Editor/languages",
            "opt/homebrew/lib/tool",
            "usr/local/lib/tool",
        ];
        let projects = [
            "Users/sam/Documents/app",
            "Users/sam/Documents/.old/app",
            "Users/sam/Documents/website.app",
        ];
        for folder in software.iter().chain(&projects) {
            pretend.touch(&format!("{folder}/package.json"));
            pretend.touch(&format!("{folder}/node_modules/pad/index.js"));
        }

        let scan = scan(pretend, "");

        for folder in software {
            let modules = find(&scan, &format!("{folder}/node_modules"));
            assert_eq!(scan.level(modules), Level::Careful, "{folder}");
            assert!(scan.reclaimable().any(|item| item.entry.id == modules));
        }
        for folder in projects {
            let modules = format!("{folder}/node_modules");
            assert_eq!(level(&scan, &modules), Level::Safe, "{folder}");
        }
    }

    #[test]
    fn a_project_around_installed_software_does_not_make_it_safe() {
        let pretend = sams_mac();
        pretend.touch("Users/sam/setup.py");
        let folders = [
            ("Applications/Tool.app/Contents", Level::Careful),
            ("Library/Application Support/Tool", Level::Careful),
            (".tool", Level::Careful),
            ("Documents/scripts", Level::Safe),
        ];
        for (folder, _) in folders {
            pretend.touch(&format!("Users/sam/{folder}/a.py"));
            let compiled = "__pycache__/a.cpython-312.pyc";
            pretend.touch(&format!("Users/sam/{folder}/{compiled}"));
        }

        let scan = scan(pretend, "");

        for (folder, expected) in folders {
            let path = format!("Users/sam/{folder}/__pycache__");
            assert_eq!(level(&scan, &path), expected, "{folder}");
        }
    }

    #[test]
    fn items_in_system_files_are_not_listed() {
        for folder in ["", "usr/lib", "usr/lib/node_modules"] {
            let pretend = sams_mac();
            for file in ["package.json", "node_modules/pad/index.js"] {
                pretend.touch(&format!("usr/lib/{file}"));
            }
            let system = pretend.root.join("usr");
            let scan = scan(pretend, folder);
            let mut listed = scan.reclaimable();
            assert!(
                !listed.any(|item| item.path().starts_with(&system)),
                "{folder}"
            );
        }
    }

    #[test]
    fn the_data_volume_is_no_way_around_the_rules() {
        let scan = scan(sams_mac(), "System/Volumes/Data");

        for path in PROTECTED.iter().filter(|path| {
            ["Users", "Library", "private", "Applications"]
                .iter()
                .any(|folder| path.starts_with(folder))
        }) {
            assert_eq!(level(&scan, path), Level::Protected, "{path}");
        }
        assert_eq!(level(&scan, ""), Level::Protected);
        assert_eq!(level(&scan, "Users/sam/Documents/letter"), Level::Careful);
    }

    /// Checks that scanning `path` finds the root protected.
    fn assert_protected(pretend: Pretend, path: &str) {
        assert_eq!(scan(pretend, path).level(EntryId::ROOT), Level::Protected);
    }

    #[test]
    fn a_symbolic_link_is_no_way_around_the_rules() {
        let links = ["Users/sam", "usr/bin", "Users/sam/.ssh"];
        for target in links {
            let pretend = sams_mac();
            let link = pretend.root.join("private/tmp/link");
            symlink(pretend.root.join(target), &link).unwrap();
            assert_protected(pretend, "private/tmp/link");
        }
        let pretend = sams_mac();
        symlink(
            pretend.root.join("Users"),
            pretend.root.join("private/tmp/link"),
        )
        .unwrap();
        assert_protected(pretend, "private/tmp/link/sam/Documents");
    }

    #[test]
    fn dot_dot_is_no_way_around_the_rules() {
        for path in [
            "Users/sam/Documents/..",
            "private/tmp/../../usr/bin",
            "Users/sam/Documents/app/../../../sam/.ssh",
        ] {
            assert_protected(sams_mac(), path);
        }
    }

    #[test]
    fn letter_case_is_no_way_around_the_rules() {
        for path in [
            "USERS/SAM",
            "Usr/BIN",
            "users/Sam/.SSH",
            "users/sam/documents",
        ] {
            let pretend = sams_mac();
            // On a disk where letter case matters, these lead nowhere.
            if pretend.root.join(path).exists() {
                assert_protected(pretend, path);
            }
        }
        // Folders can also really have another case than the rules.
        let pretend = sams_mac();
        for file in ["Users/kim/DOCUMENTS/letter", "Users/kim/.SSH/id"] {
            pretend.touch(file);
        }
        let scan = scan(pretend, "");
        assert_eq!(level(&scan, "Users/kim/DOCUMENTS"), Level::Protected);
        assert_eq!(level(&scan, "Users/kim/.SSH/id"), Level::Protected);
    }

    #[test]
    fn a_home_folder_elsewhere_is_protected_too() {
        let mut pretend = sams_mac();
        for file in ["opt/homes/Søren/Desktop/letter", "opt/homes/Søren/.ssh/id"] {
            pretend.touch(file);
        }
        pretend.set_home("opt/homes/Søren");

        let scan = scan(pretend, "opt");

        for path in ["", "Desktop", ".ssh/id"] {
            let path = format!("homes/Søren/{path}");
            assert_eq!(level(&scan, &path), Level::Protected, "{path}");
        }
        assert_eq!(level(&scan, "homes"), Level::Careful);
        assert_eq!(level(&scan, "homes/Søren/Desktop/letter"), Level::Careful);
    }

    #[test]
    fn a_key_folder_moved_behind_a_link_is_protected_where_it_is_now() {
        let pretend = sams_mac();
        pretend.touch("opt/moved/keys/id");
        pretend.touch("opt/moved/Music/song");
        let home = pretend.root.join("Users/sam");
        fs::rename(home.join(".ssh"), pretend.root.join("opt/old")).unwrap();
        symlink("../../opt/moved/keys", home.join(".ssh")).unwrap();
        symlink("../../opt/moved/Music", home.join("Music")).unwrap();

        let scan = scan(pretend, "opt");

        assert_eq!(level(&scan, "moved/keys/id"), Level::Protected);
        assert_eq!(level(&scan, "moved/Music"), Level::Protected);
        assert_eq!(level(&scan, "moved/Music/song"), Level::Careful);
    }

    #[test]
    fn everything_inside_protected_files_is_protected_from_wherever_a_scan_starts() {
        for path in ["System/Library/Fonts", "private/var/db", "Users/sam/.ssh"] {
            assert_protected(sams_mac(), path);
        }
        let pretend = sams_mac();
        pretend.touch("usr/lib/deep/down/file");
        let scan = scan(pretend, "usr/lib/deep/down");
        assert_eq!(level(&scan, "file"), Level::Protected);
    }
}
