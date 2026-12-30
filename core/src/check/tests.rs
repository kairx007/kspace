use std::fs::Permissions;
use std::os::unix::fs::{PermissionsExt, symlink};

use super::*;
use crate::detector::Level::{self, Careful, Safe};
use crate::mac::tests::Pretend;
use crate::scan::ScanState;
use crate::tree::{DiskKind, EntryId, Unreadable};

/// What each tool leaves in its cache, seen from there.
const NPM: [&str; 3] = [
    "_cacache/index-v5/01/a",
    "_cacache/content-v2/sha512/01/a",
    "_npx/0ba4002b88dd17fc/node_modules/tool/index.js",
];
const PNPM_STORE: [&str; 2] = ["files/00/a", "index/00/a.json"];
const PNPM_METADATA: [&str; 2] = [
    "metadata-v1.3/registry.npmjs.org/pad.json",
    "v11/metadata/a",
];
const YARN: [&str; 2] = [
    ".tmp/a",
    "npm-pad-1.0.0-0a4a581eaed68952-integrity/node_modules/pad/index.js",
];
const YARN_ARCHIVES: [&str; 1] = ["pad-npm-1.0.0-0a4a581eae-10c0.zip"];
const BUN: [&str; 4] = [
    "0a4a581eaed68952.npm",
    "pad@1.0.0@@@1/index.js",
    "pad/1.0.0@@@1",
    "@scope/pad@1.0.0@@@1/index.js",
];
const CARGO: [&str; 5] = [
    "registry/CACHEDIR.TAG",
    "registry/index/crates/config.json",
    "registry/cache/crates/pad.crate",
    "git/CACHEDIR.TAG",
    "git/db/pad/config",
];
const PIP: [&str; 3] = ["http-v2/a/b", "wheels/a/pad.whl", "selfcheck/a"];
const UV: [&str; 4] = [
    "CACHEDIR.TAG",
    ".lock",
    "archive-v0/a/pad.py",
    "wheels-v6/a",
];

/// Someone's own files.
const WORK: [&str; 2] = ["thesis.txt", "photos/cat.jpg"];

/// A Mac whose user has nothing yet.
fn mac() -> Pretend {
    let mut pretend = Pretend::new(vec![]);
    pretend.set_home("Users/sam");
    pretend
}

fn fill(pretend: &Pretend, folder: &str, files: &[&str]) {
    for file in files {
        let path = format!("{folder}/{file}");
        pretend.touch(&path);
        // Several tools leave this file, and Cargo says that it was Cargo.
        if file.ends_with("CACHEDIR.TAG") {
            fs::write(pretend.root.join(path), "# created by cargo").unwrap();
        }
    }
}

/// Checks a Mac on which these variables are set. `/` in a value stands for the
/// root of the pretend Mac.
fn check(pretend: &Pretend, variables: &[(&str, &str)]) -> Checked {
    let environment = environment(pretend, variables);
    let (mut scan, reporter) = Scan::channel(&pretend.root, 0);
    walk_caches(&environment, &reporter, &pretend.mac, |_| false);
    scan.wait();
    Checked::new(scan, pretend)
}

fn environment(pretend: &Pretend, variables: &[(&str, &str)]) -> Environment {
    let variables = variables.iter().map(|(name, value)| {
        let value = match value.strip_prefix('/') {
            Some(path) => pretend.root.join(path).into_os_string(),
            None => value.into(),
        };
        (name.into(), value)
    });
    Environment(variables.collect())
}

struct Checked {
    scan: Scan,
    root: PathBuf,
}

type Item = (String, &'static str, Level);

fn item(path: &str, category: &'static str, level: Level) -> Item {
    (path.into(), category, level)
}

impl Checked {
    fn new(scan: Scan, pretend: &Pretend) -> Self {
        assert_eq!(scan.state(), ScanState::Finished);
        Self {
            scan,
            root: pretend.root.clone(),
        }
    }

    fn relative(&self, path: &Path) -> String {
        let path = path.strip_prefix(&self.root).unwrap();
        path.to_str().unwrap().into()
    }

    /// The places that were looked at, sorted.
    fn locations(&self) -> Vec<String> {
        let tree = self.scan.tree();
        let locations = tree.children(EntryId::ROOT);
        let mut paths: Vec<_> = locations
            .map(|entry| self.relative(Path::new(entry.name)))
            .collect();
        paths.sort();
        paths
    }

    /// Everything reclaimable, sorted by path.
    fn items(&self) -> Vec<Item> {
        let items = self.scan.reclaimable();
        let mut items: Vec<_> = items
            .map(|item| {
                let path = self.relative(&item.path());
                (path, item.category.name(), item.level)
            })
            .collect();
        items.sort_by(|a, b| a.0.cmp(&b.0));
        items
    }
}

/// Puts the caches of all tools into one folder for each.
fn fill_all(pretend: &Pretend, folders: [(&str, &[&str]); 9]) {
    for (folder, files) in folders {
        fill(pretend, folder, files);
    }
}

#[test]
fn caches_are_found_in_their_usual_places() {
    let pretend = mac();
    fill_all(
        &pretend,
        [
            ("Users/sam/.npm", &NPM),
            ("Users/sam/Library/pnpm/store/v10", &PNPM_STORE),
            ("Users/sam/Library/Caches/pnpm", &PNPM_METADATA),
            ("Users/sam/Library/Caches/Yarn/v6", &YARN),
            ("Users/sam/.yarn/berry/cache", &YARN_ARCHIVES),
            ("Users/sam/.bun/install/cache", &BUN),
            ("Users/sam/.cargo", &CARGO),
            ("Users/sam/Library/Caches/pip", &PIP),
            ("Users/sam/.cache/uv", &UV),
        ],
    );

    let checked = check(&pretend, &[]);

    assert_eq!(
        checked.items(),
        [
            item("Users/sam/.bun/install/cache", "Bun cache", Safe),
            item("Users/sam/.cache/uv", "uv cache", Careful),
            item("Users/sam/.cargo/git", "Cargo cache", Careful),
            item("Users/sam/.cargo/registry", "Cargo cache", Safe),
            item("Users/sam/.npm/_cacache", "npm cache", Safe),
            item("Users/sam/.npm/_npx", "npm cache", Careful),
            item("Users/sam/.yarn/berry/cache", "Yarn cache", Careful),
            item("Users/sam/Library/Caches/Yarn", "Yarn cache", Safe),
            item("Users/sam/Library/Caches/pip", "pip cache", Safe),
            item("Users/sam/Library/Caches/pnpm", "pnpm cache", Safe),
            item("Users/sam/Library/pnpm/store/v10", "pnpm cache", Safe),
        ]
    );
    let scan = &checked.scan;
    assert_eq!(scan.tree().root().name, checked.root.as_os_str());
    assert_eq!(scan.summary(), None);
    assert!(scan.reclaimable().all(|item| item.modified.is_some()));
}

/// Items in `/moved`, where a variable of each tool puts its cache.
fn moved_items() -> Vec<Item> {
    vec![
        item("moved/berry/cache", "Yarn cache", Careful),
        item("moved/bun", "Bun cache", Safe),
        item("moved/cargo/git", "Cargo cache", Careful),
        item("moved/cargo/registry", "Cargo cache", Safe),
        item("moved/metadata", "pnpm cache", Safe),
        item("moved/npm/_cacache", "npm cache", Safe),
        item("moved/npm/_npx", "npm cache", Careful),
        item("moved/python", "pip cache", Safe),
        item("moved/store/v10", "pnpm cache", Safe),
        item("moved/uv things", "uv cache", Careful),
        item("moved/yarn 1/v6", "Yarn cache", Safe),
    ]
}

fn moved() -> Pretend {
    let pretend = mac();
    fill_all(
        &pretend,
        [
            ("moved/npm", &NPM),
            ("moved/store/v10", &PNPM_STORE),
            ("moved/metadata", &PNPM_METADATA),
            ("moved/yarn 1/v6", &YARN),
            ("moved/berry/cache", &YARN_ARCHIVES),
            ("moved/bun", &BUN),
            ("moved/cargo", &CARGO),
            ("moved/python", &PIP),
            ("moved/uv things", &UV),
        ],
    );
    pretend
}

#[test]
fn variables_of_the_tools_move_their_caches() {
    let checked = check(
        &moved(),
        &[
            ("npm_config_cache", "/moved/npm"),
            ("PNPM_CONFIG_STORE_DIR", "/moved/store"),
            ("pnpm_config_cache_dir", "/moved/metadata"),
            ("YARN_CACHE_FOLDER", "/moved/yarn 1"),
            ("YARN_GLOBAL_FOLDER", "/moved/berry"),
            ("BUN_INSTALL_CACHE_DIR", "/moved/bun"),
            ("CARGO_HOME", "/moved/cargo"),
            ("PIP_CACHE_DIR", "/moved/python"),
            ("UV_CACHE_DIR", "/moved/uv things"),
        ],
    );

    assert_eq!(checked.items(), moved_items());
}

#[test]
fn every_way_to_write_a_variable_counts() {
    for (variables, found) in [
        (
            vec![("NPM_CONFIG_CACHE", "/moved/npm")],
            "moved/npm/_cacache",
        ),
        // npm goes through them in order, so the last one wins.
        (
            vec![
                ("NPM_CONFIG_CACHE", "/moved"),
                ("npm_config_cache", "/moved/npm"),
            ],
            "moved/npm/_cacache",
        ),
        (
            vec![("npm_config_store_dir", "/moved/store")],
            "moved/store/v10",
        ),
        (
            vec![("yarn_cache_folder", "/moved/yarn 1")],
            "moved/yarn 1/v6",
        ),
        // An empty variable is as good as none.
        (
            vec![
                ("pnpm_config_store_dir", ""),
                ("PNPM_CONFIG_STORE_DIR", "/moved/store"),
            ],
            "moved/store/v10",
        ),
        (
            vec![("PIP_CACHE_DIR", "/moved/none/../python")],
            "moved/python",
        ),
    ] {
        let pretend = moved();
        pretend.touch("moved/none/file");
        let items = check(&pretend, &variables).items();
        assert!(
            items.iter().any(|item| item.0 == found),
            "{variables:?}: {items:?}"
        );
    }
}

#[test]
fn a_tools_own_variable_comes_before_the_general_ones() {
    let fill_general = || {
        let pretend = mac();
        fill(&pretend, "data/pnpm/store/v10", &PNPM_STORE);
        fill(&pretend, "pnpm home/store/v10", &PNPM_STORE);
        fill(&pretend, "general/uv", &UV);
        fill(&pretend, "general/pip", &PIP);
        fill(&pretend, "general/.bun/install/cache", &BUN);
        fill(&pretend, "bun home/install/cache", &BUN);
        fill(&pretend, "own/bun", &BUN);
        pretend
    };
    let general = [("XDG_CACHE_HOME", "/general"), ("XDG_DATA_HOME", "/data")];

    let mut variables = general.to_vec();
    assert_eq!(
        check(&fill_general(), &variables).locations(),
        [
            "data/pnpm/store/v10",
            "general/.bun/install/cache",
            "general/pip",
            "general/uv"
        ]
    );
    variables.extend([("PNPM_HOME", "/pnpm home"), ("BUN_INSTALL", "/bun home")]);
    // Where nothing is any more. uv no longer looks at the general one.
    variables.push(("UV_CACHE_DIR", "/own/uv"));
    assert_eq!(
        check(&fill_general(), &variables).locations(),
        [
            "bun home/install/cache",
            "general/pip",
            "pnpm home/store/v10"
        ]
    );
    variables.push(("BUN_INSTALL_CACHE_DIR", "/own/bun"));
    variables.push(("PIP_CACHE_DIR", "not absolute"));
    assert_eq!(
        check(&fill_general(), &variables).locations(),
        ["own/bun", "pnpm home/store/v10"]
    );
}

#[test]
fn a_tilde_works_for_tools_that_replace_it() {
    let pretend = mac();
    fill(&pretend, "Users/sam/stuff/npm", &NPM);
    fill(&pretend, "Users/sam/stuff/python", &PIP);

    let checked = check(
        &pretend,
        &[
            ("npm_config_cache", "~/stuff/npm"),
            ("PIP_CACHE_DIR", "~/stuff/python"),
        ],
    );

    assert_eq!(
        checked.locations(),
        [
            "Users/sam/stuff/npm/_cacache",
            "Users/sam/stuff/npm/_npx",
            "Users/sam/stuff/python"
        ]
    );
}

/// Every variable that can move a cache, apart from Maven's, which hold more
/// than a path.
const VARIABLES: [&str; 17] = [
    "BUN_INSTALL",
    "BUN_INSTALL_CACHE_DIR",
    "CARGO_HOME",
    "GRADLE_USER_HOME",
    "HOMEBREW_CACHE",
    "PIP_CACHE_DIR",
    "PNPM_HOME",
    "UV_CACHE_DIR",
    "XDG_CACHE_HOME",
    "XDG_DATA_HOME",
    "YARN_CACHE_FOLDER",
    "YARN_GLOBAL_FOLDER",
    "npm_config_cache",
    "npm_config_cache_dir",
    "npm_config_store_dir",
    "pnpm_config_cache_dir",
    "pnpm_config_store_dir",
];

#[test]
fn a_folder_of_work_named_by_a_variable_is_not_listed() {
    for folder in [
        "/work",
        "/Users/sam",
        "/",
        "/Users/sam/Documents",
        "/usr",
        "work",
        "~",
        "",
    ] {
        let pretend = mac();
        for place in ["work", "Users/sam", "Users/sam/Documents", "usr"] {
            fill(&pretend, place, &WORK);
        }
        let checked = check(&pretend, &VARIABLES.map(|name| (name, folder)));
        assert_eq!(checked.items(), [], "{folder}");
        assert_eq!(checked.scan.progress().items, 0, "{folder}");
    }
}

#[test]
fn work_among_the_marks_of_a_tool_is_not_listed_or_careful() {
    let layouts: [(&str, &str, &[&str]); 6] = [
        ("PIP_CACHE_DIR", "work", &PIP),
        ("UV_CACHE_DIR", "work", &UV),
        ("BUN_INSTALL_CACHE_DIR", "work", &BUN),
        ("pnpm_config_cache_dir", "work", &PNPM_METADATA),
        ("YARN_CACHE_FOLDER", "work/v6", &YARN),
        ("pnpm_config_store_dir", "work/v10", &PNPM_STORE),
    ];
    for (variable, folder, files) in layouts {
        let pretend = mac();
        fill(&pretend, folder, files);
        fill(&pretend, folder, &WORK);
        let items = check(&pretend, &[(variable, "/work")]).items();
        // Only the store has a name of its own.
        if folder == "work/v10" {
            assert_eq!(items, [item(folder, "pnpm cache", Careful)]);
        } else {
            assert_eq!(items, [], "{variable}");
        }
    }
    // In their usual places too.
    let usual: [(&str, &str, &[&str]); 8] = [
        ("Users/sam/.npm/_cacache", "", &["content-v2/a"]),
        (
            "Users/sam/.npm/_cacache",
            "",
            &["index-v5/a", "content-v2/a"],
        ),
        ("Users/sam/.bun/install/cache", "", &BUN),
        (
            "Users/sam/.cargo/registry",
            "",
            &["CACHEDIR.TAG", "index/a"],
        ),
        ("Users/sam/Library/Caches/pip", "", &PIP),
        ("Users/sam/Library/Caches/pnpm", "", &PNPM_METADATA),
        ("Users/sam/Library/Caches/Yarn", "/v6", &YARN),
        ("Users/sam/Library/pnpm/store/v10", "", &PNPM_STORE),
    ];
    for (folder, inside, files) in usual {
        let pretend = mac();
        fill(&pretend, &format!("{folder}{inside}"), files);
        fill(&pretend, folder, &WORK);
        let items = check(&pretend, &[]).items();
        assert_eq!(items.len(), 1, "{folder}");
        assert_eq!((&*items[0].0, items[0].2), (folder, Careful));
    }
}

#[test]
fn caches_that_projects_need_are_careful() {
    let needed: [(&str, &[&str], &str); 5] = [
        // Projects have symbolic links into these.
        (
            "Users/sam/Library/pnpm/store/v10",
            &PNPM_STORE,
            "links/pad/index.js",
        ),
        ("Users/sam/.bun/install/cache", &BUN, "links/pad/index.js"),
        // Programs that may be running.
        (
            "Users/sam/Library/Caches/pnpm",
            &PNPM_METADATA,
            "dlx/tool/index.js",
        ),
        // Not even pnpm cleans this up.
        (
            "Users/sam/Library/Caches/pnpm",
            &PNPM_METADATA,
            "v11/metadata-private/a",
        ),
        // Someone may have worked in a repo.
        (
            "Users/sam/.npm/_cacache",
            &["index-v5/a", "content-v2/a"],
            "tmp/pad/.git/HEAD",
        ),
    ];
    for (folder, files, needed) in needed {
        for (extra, level) in [(None, Safe), (Some(needed), Careful)] {
            let pretend = mac();
            fill(&pretend, folder, files);
            fill(&pretend, folder, extra.as_slice());
            let items = check(&pretend, &[]).items();
            assert_eq!((&*items[0].0, items[0].2), (folder, level), "{extra:?}");
        }
    }
}

#[test]
fn a_cache_tracked_by_git_is_careful() {
    let pretend = mac();
    fill(&pretend, "Users/sam/.npm", &NPM);
    // A repo that can't be understood might track anything.
    pretend.touch("Users/sam/.git/HEAD");

    let items = check(&pretend, &[]).items();

    assert!(items.iter().all(|item| item.2 == Careful), "{items:?}");
}

#[test]
fn general_cache_folders_are_broken_down_by_app() {
    let pretend = mac();
    fill(&pretend, "Users/sam/Library/Caches/pip", &PIP);
    fill(&pretend, "Users/sam/.cache/uv", &UV);
    for file in [
        "Library/Caches/com.example.Player/songs/a",
        "Library/Caches/database.sqlite",
        "Library/Caches/.DS_Store",
        // A tool's name, but not what it leaves.
        "Library/Caches/Yarn/notes",
        // Part of the app's cache.
        "Library/Caches/Editor/plugin/package.json",
        "Library/Caches/Editor/plugin/node_modules/pad/index.js",
        ".cache/models/large",
    ] {
        pretend.touch(&format!("Users/sam/{file}"));
    }
    symlink("/nowhere", pretend.root.join("Users/sam/.cache/link")).unwrap();
    let expected = [
        item("Users/sam/.cache/models", "App caches", Careful),
        item("Users/sam/.cache/uv", "uv cache", Careful),
        item("Users/sam/Library/Caches/Editor", "App caches", Careful),
        item("Users/sam/Library/Caches/Yarn", "App caches", Careful),
        item(
            "Users/sam/Library/Caches/com.example.Player",
            "App caches",
            Careful,
        ),
        item(
            "Users/sam/Library/Caches/database.sqlite",
            "App caches",
            Careful,
        ),
        item("Users/sam/Library/Caches/pip", "pip cache", Safe),
    ];

    // An ordinary scan says the same.
    let scanned = Checked::new(pretend.scan("Users"), &pretend);
    assert_eq!(scanned.items(), expected);

    let checked = check(&pretend, &[]);
    assert_eq!(checked.items(), expected);
    assert_eq!(
        checked.locations(),
        ["Users/sam/.cache", "Users/sam/Library/Caches"]
    );
    for folder in checked.scan.tree().children(EntryId::ROOT) {
        assert_eq!(checked.scan.level(folder.id), Level::Protected);
    }
}

#[test]
fn a_moved_general_folder_is_broken_down_only_if_its_name_says_so() {
    for (folder, app) in [
        ("moved/Caches", true),
        ("work", false),
        ("memcached", false),
    ] {
        let pretend = mac();
        fill(&pretend, &format!("{folder}/uv"), &UV);
        fill(&pretend, &format!("{folder}/.bun/install/cache"), &BUN);
        pretend.touch(&format!("{folder}/thing/file"));
        let mut expected = vec![
            item(&format!("{folder}/.bun/install/cache"), "Bun cache", Safe),
            item(&format!("{folder}/uv"), "uv cache", Careful),
        ];
        if app {
            let thing = item(&format!("{folder}/thing"), "App caches", Careful);
            expected.insert(1, thing);
        }
        let checked = check(&pretend, &[("XDG_CACHE_HOME", &format!("/{folder}"))]);
        assert_eq!(checked.items(), expected);
    }
}

#[test]
fn installed_programs_are_never_listed() {
    let pretend = mac();
    fill(&pretend, "Users/sam/.cargo", &CARGO);
    fill(&pretend, "Users/sam/.bun/install/cache", &BUN);
    let installed = [
        ".cargo/bin/rg",
        ".rustup/toolchains/stable/bin/rustc",
        ".bun/bin/bun",
        ".bun/install/global/node_modules/tool/index.js",
        ".local/share/uv/python/cpython/bin/python",
        ".local/share/uv/tools/ruff/bin/ruff",
        "Library/pnpm/global/5/node_modules/tool/index.js",
        "Library/pnpm/nodejs/24/bin/node",
        ".nvm/versions/node/v24/bin/node",
        ".gradle/jdks/21/bin/java",
        "Library/Developer/Toolchains/swift/bin/swiftc",
    ];
    for file in installed {
        pretend.touch(&format!("Users/sam/{file}"));
    }
    // Even with the variables that say where to install.
    let variables = [
        ("CARGO_HOME", "/Users/sam/.cargo"),
        ("BUN_INSTALL", "/Users/sam/.bun"),
        ("PNPM_HOME", "/Users/sam/Library/pnpm"),
        ("XDG_DATA_HOME", "/Users/sam/.local/share"),
        ("UV_CACHE_DIR", "/Users/sam/.local/share/uv"),
    ];

    let checked = check(&pretend, &variables);

    assert_eq!(
        checked.locations(),
        [
            "Users/sam/.bun/install/cache",
            "Users/sam/.cargo/git",
            "Users/sam/.cargo/registry"
        ]
    );
}

#[test]
fn a_uv_cache_that_also_has_installed_tools_is_not_listed() {
    let pretend = mac();
    fill(&pretend, "uv", &UV);
    pretend.touch("uv/tools/ruff/bin/ruff");

    assert_eq!(check(&pretend, &[("UV_CACHE_DIR", "/uv")]).items(), []);
}

#[test]
fn nothing_is_counted_twice() {
    let pretend = mac();
    fill(&pretend, "Users/sam/.npm", &NPM);
    fill(&pretend, "Users/sam/Library/Caches/pip", &PIP);
    fill(&pretend, "Users/sam/.cache/uv", &UV);
    fill(&pretend, "Users/sam/.cache/pip", &PIP);
    let link = |target: &str, link: &str| {
        let root = &pretend.root;
        symlink(root.join(target), root.join(link)).unwrap();
    };
    link("Users/sam/.npm", "link");
    link("Users/sam/Library", "library");
    let usual = check(&pretend, &[]);
    let usual = (usual.locations(), usual.items());
    let mut variables = vec![
        ("npm_config_cache", "/link"),
        ("PIP_CACHE_DIR", "/library/Caches/../Caches/pip"),
        ("XDG_CACHE_HOME", "/Users/sam/.cache"),
        ("UV_CACHE_DIR", "/Users/sam/.cache/./uv"),
    ];
    // On a disk where letter case matters, this leads nowhere.
    if pretend.root.join("USERS/SAM").exists() {
        variables.push(("NPM_CONFIG_CACHE", "/USERS/SAM/.NPM"));
        variables.push(("BUN_INSTALL_CACHE_DIR", "/users/sam/.cache/UV"));
    }

    let checked = check(&pretend, &variables);

    assert_eq!((checked.locations(), checked.items()), usual);
    assert_eq!(checked.items().len(), 5);
}

#[test]
fn a_cache_behind_a_link_is_found_where_it_is() {
    let pretend = mac();
    fill(&pretend, "big/python", &PIP);
    fill(&pretend, "big/work", &WORK);
    fill(&pretend, "Users/sam/Library/Caches/app", &["a"]);
    let caches = pretend.root.join("Users/sam/Library/Caches");
    symlink("../../../../big/python", caches.join("pip")).unwrap();
    symlink("../../../../big/work", caches.join("Yarn")).unwrap();
    symlink("loop", caches.join("loop")).unwrap();
    // Everything in the home folder would look like the cache of an app.
    symlink("../sam", pretend.root.join("Users/sam/.cache")).unwrap();

    let checked = check(
        &pretend,
        &[("UV_CACHE_DIR", "/Users/sam/Library/Caches/loop")],
    );

    assert_eq!(
        checked.items(),
        [
            item("Users/sam/Library/Caches/app", "App caches", Careful),
            item("big/python", "pip cache", Safe),
        ]
    );
}

#[test]
fn a_mac_without_caches_gives_an_empty_result() {
    let checked = check(&mac(), &[]);
    assert_eq!(checked.locations(), [""; 0]);
    let root = checked.scan.tree().root();
    assert_eq!((root.size, root.finished), (0, true));

    // As the caller gets it, in the background.
    let pretend = mac();
    let environment = environment(&pretend, &[]);
    let mac = pretend.mac;
    let mut scan = check_on(environment, || Ok(mac)).unwrap();
    scan.wait();
    assert_eq!(scan.state(), ScanState::Finished);
    assert_eq!(scan.tree().root().name, pretend.root.as_os_str());
    assert_eq!(scan.progress().items, 0);

    // Nor is a home folder needed.
    let checked = check(&Pretend::new(vec![]), &[]);
    assert_eq!(checked.locations(), [""; 0]);
}

#[test]
fn a_location_that_cannot_be_read_is_shown() {
    let pretend = mac();
    let folders = ["Users/sam/.npm/_cacache", "secret", "store"];
    for folder in folders {
        pretend.touch(&format!("{folder}/file"));
        let path = pretend.root.join(folder);
        fs::set_permissions(path, Permissions::from_mode(0o000)).unwrap();
    }
    let paths = folders.map(|folder| pretend.root.join(folder));

    let variables = [
        ("PIP_CACHE_DIR", "/secret"),
        ("pnpm_config_store_dir", "/store"),
    ];
    let checked = check(&pretend, &variables);
    // So that the temporary folder can be removed.
    for path in paths {
        fs::set_permissions(path, Permissions::from_mode(0o700)).unwrap();
    }

    assert_eq!(checked.locations(), folders);
    let locations = checked.scan.tree().children(EntryId::ROOT);
    let unreadable = locations.map(|entry| entry.unreadable);
    assert!(unreadable.eq([Some(Unreadable::Permission); 3]));
}

#[test]
fn other_disks_are_named_and_shares_not_even_touched() {
    let mut pretend = mac();
    pretend.attach("Volumes/Stick", "/dev/disk8s1", "exfat", true);
    pretend.attach("Volumes/Share", "//sam@nas/share", "smbfs", false);
    fill(&pretend, "Volumes/Stick/python", &PIP);
    fill(&pretend, "Volumes/Share/uv", &UV);
    fill(&pretend, "Volumes/Share/npm", &NPM);
    let shared = pretend.root.join("Volumes/Share/uv");
    symlink(shared, pretend.root.join("link")).unwrap();
    // A share that anything looked into would show up as unreadable, or not.
    let share = pretend.root.join("Volumes/Share");
    fs::set_permissions(&share, Permissions::from_mode(0o000)).unwrap();

    let checked = check(
        &pretend,
        &[
            ("PIP_CACHE_DIR", "/Volumes/Stick/python"),
            ("UV_CACHE_DIR", "/link"),
            ("npm_config_cache", "/volumes/SHARE/npm"),
        ],
    );
    fs::set_permissions(&share, Permissions::from_mode(0o700)).unwrap();

    let disks = checked.scan.skipped_disks();
    let mut disks: Vec<_> = disks
        .iter()
        .map(|disk| (checked.relative(&disk.path), disk.kind))
        .collect();
    disks.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        disks,
        [
            ("Volumes/Share".into(), DiskKind::Network),
            ("Volumes/Stick".into(), DiskKind::Other),
        ]
    );
    assert_eq!(checked.items(), []);
    assert_eq!(checked.scan.progress().items, 2);
}

#[test]
fn an_ordinary_scan_knows_caches_by_what_is_in_them() {
    let pretend = moved();
    for file in [
        // A project with versions of its interface.
        "moved/api/v1/files/upload.rs",
        "moved/api/v1/index/search.rs",
        "moved/api/v2/files/ab/upload.rs",
        "moved/api/v2/files/download.rs",
        "moved/api/v2/index/search.rs",
        "moved/api/v6/npm-notes",
        // The source of pip, and folders with ordinary names.
        "moved/lib/pip/_internal/main.py",
        "moved/registry/index/a",
        "moved/git/db/a",
        "moved/other/registry/CACHEDIR.TAG",
        "moved/other/registry/index/a",
        "moved/yarn/wool",
        "moved/tagged/CACHEDIR.TAG",
        "moved/tagged/archive/a",
        // Only the right name.
        "moved/old/_cacache/a",
    ] {
        pretend.touch(file);
    }

    let scanned = Checked::new(pretend.scan("moved"), &pretend);

    // The others look like a cache only where one should be.
    assert_eq!(
        scanned.items(),
        [
            item("moved/berry/cache", "Yarn cache", Careful),
            item("moved/cargo/git", "Cargo cache", Careful),
            item("moved/cargo/registry", "Cargo cache", Safe),
            item("moved/npm/_cacache", "npm cache", Safe),
            item("moved/npm/_npx", "npm cache", Careful),
            item("moved/old/_cacache", "npm cache", Careful),
            item("moved/store/v10", "pnpm cache", Safe),
            item("moved/uv things", "uv cache", Careful),
            item("moved/yarn 1/v6", "Yarn cache", Careful),
        ]
    );
}

#[test]
fn a_protected_folder_is_no_cache_whatever_is_in_it() {
    let pretend = mac();
    fill(&pretend, "Users/sam/Documents", &PIP);
    pretend.touch("Library/Caches/system/a");
    let variables = [
        ("PIP_CACHE_DIR", "/Users/sam/Documents"),
        ("XDG_CACHE_HOME", "/Library/Caches"),
    ];

    assert_eq!(check(&pretend, &variables).locations(), [""; 0]);
}

#[test]
fn a_share_is_recognised_in_any_letter_case() {
    let mut pretend = mac();
    pretend.attach("Volumes/Share", "//sam@nas/share", "smbfs", false);

    let checked = check(&pretend, &[("UV_CACHE_DIR", "/volumes/SHARE/uv")]);

    assert_eq!(checked.locations(), ["Volumes/Share"]);
    assert_eq!(checked.scan.skipped_disks()[0].kind, DiskKind::Network);
}

#[test]
fn gradle_maven_homebrew_and_xcode_are_covered() {
    let download = format!("{}--tool--1.0.tar.gz", "0a".repeat(32));
    let project = "Library/Developer/Xcode/DerivedData/App-auhphbgexasooyejoigdrhjxwcis";
    let fill_tools = |gradle: &str, homebrew: &str| {
        let pretend = mac();
        let tag = format!("{gradle}/caches/CACHEDIR.TAG");
        pretend.touch(&tag);
        fs::write(pretend.root.join(tag), "# created by Gradle").unwrap();
        pretend.touch(&format!("{gradle}/gradle.properties"));
        pretend.touch(&format!("{homebrew}/downloads/{download}"));
        // An installed file that was in Homebrew's way.
        pretend.touch(&format!("{homebrew}/Backup/tool"));
        pretend
    };

    let pretend = fill_tools("Users/sam/.gradle", "Users/sam/Library/Caches/Homebrew");
    for file in [
        ".gradle/wrapper/dists/gradle-9/bin/gradle",
        ".gradle/jdks/21/bin/java",
        ".m2/repository/com/example/app.jar",
        ".m2/settings.xml",
        "Library/Developer/CoreSimulator/Devices/device_set.plist",
        "Library/Developer/XCTestDevices/device_set.plist",
        "Library/Developer/Xcode/UserData/keys",
        &format!("{project}/Build/app"),
    ] {
        pretend.touch(&format!("Users/sam/{file}"));
    }
    let home = |path: &str, category, level| item(&format!("Users/sam/{path}"), category, level);
    let expected = [
        home(".gradle/caches", "Gradle caches", Safe),
        home(".gradle/wrapper/dists", "Gradle distributions", Careful),
        home(".m2/repository", "Maven repository", Careful),
        home(
            "Library/Caches/Homebrew/downloads",
            "Homebrew downloads",
            Safe,
        ),
        home(
            "Library/Developer/CoreSimulator/Devices",
            "Xcode simulators",
            Careful,
        ),
        home(
            "Library/Developer/XCTestDevices",
            "Xcode simulators",
            Careful,
        ),
        home(project, "Xcode DerivedData", Careful),
    ];
    assert_eq!(check(&pretend, &[]).items(), expected);
    let scanned = Checked::new(pretend.scan("Users"), &pretend);
    assert_eq!(scanned.items(), expected);

    let pretend = fill_tools("moved/gradle", "moved/brew");
    let plugin = "org/apache/maven/plugins/maven-jar-plugin/3.4/_remote.repositories";
    pretend.touch(&format!("moved/repository/{plugin}"));
    let repository = pretend.root.join("moved/repository");
    let options = format!("-Xmx1g -Dmaven.repo.local={}", repository.display());
    let variables = [
        ("GRADLE_USER_HOME", "/moved/gradle"),
        ("HOMEBREW_CACHE", "/moved/brew"),
        ("MAVEN_OPTS", &options),
    ];
    assert_eq!(
        check(&pretend, &variables).items(),
        [
            item("moved/brew/downloads", "Homebrew downloads", Safe),
            item("moved/gradle/caches", "Gradle caches", Safe),
            item("moved/repository", "Maven repository", Careful),
        ]
    );
}

#[test]
fn derived_data_behind_a_link_is_still_looked_at() {
    let pretend = mac();
    let project = "big/DerivedData/App-auhphbgexasooyejoigdrhjxwcis";
    pretend.touch(&format!("{project}/Build/app"));
    pretend.touch("Users/sam/Library/Developer/Xcode/file");
    let xcode = pretend.root.join("Users/sam/Library/Developer/Xcode");
    symlink(
        pretend.root.join("big/DerivedData"),
        xcode.join("DerivedData"),
    )
    .unwrap();

    let items = check(&pretend, &[]).items();

    assert_eq!(items, [item(project, "Xcode DerivedData", Careful)]);
}

#[test]
fn work_that_only_resembles_what_a_tool_leaves_is_not_listed() {
    let lookalikes: [(&str, &[&str]); 7] = [
        ("UV_CACHE_DIR", &["metadata/a"]),
        ("pnpm_config_cache_dir", &["metadata.csv"]),
        ("pnpm_config_cache_dir", &["metadata"]),
        (
            "BUN_INSTALL_CACHE_DIR",
            &["0a4a581eaed68952.npm", "logo@2x.png", "logo/a"],
        ),
        ("BUN_INSTALL_CACHE_DIR", &["0a4a581eaed68952.npm", "@me/cv"]),
        // The folder beside a package holds only links to it.
        ("BUN_INSTALL_CACHE_DIR", &["pad@1.0.0@@@1/a", "pad/cv"]),
        ("BUN_INSTALL_CACHE_DIR", &["pad@1.0.0@@@1/a", "pad"]),
    ];
    for (variable, files) in lookalikes {
        let pretend = mac();
        fill(&pretend, "work", files);
        let items = check(&pretend, &[(variable, "/work")]).items();
        assert_eq!(items, [], "{variable}: {files:?}");
    }
}

#[test]
fn links_inside_a_cache_are_no_evidence() {
    let pretend = mac();
    fill(&pretend, "big/v6", &YARN);
    fill(&pretend, "big/_cacache", &["index-v5/a", "content-v2/a"]);
    pretend.touch("Users/sam/.npm/_npx/0a/a");
    pretend.touch("Users/sam/Library/Caches/Yarn/.DS_Store");
    let link = |target: &str, link: &str| {
        let root = &pretend.root;
        symlink(root.join(target), root.join("Users/sam").join(link)).unwrap();
    };
    link("big/v6", "Library/Caches/Yarn/v6");
    link("big/_cacache", ".npm/_cacache");

    let checked = check(&pretend, &[]);

    assert_eq!(
        checked.items(),
        [
            item("Users/sam/.npm/_npx", "npm cache", Careful),
            item("Users/sam/Library/Caches/Yarn", "App caches", Careful),
            item("big/_cacache", "npm cache", Safe),
        ]
    );
    let mut items = checked.scan.reclaimable();
    let npx = items.find(|item| item.path().ends_with("_npx")).unwrap();
    assert_eq!(npx.evidence, None);
}

#[test]
fn a_folder_that_hides_whether_there_is_a_cache_is_shown() {
    let pretend = mac();
    fill(&pretend, "Users/sam/.npm", &NPM);
    let npm = pretend.root.join("Users/sam/.npm");
    fs::set_permissions(&npm, Permissions::from_mode(0o000)).unwrap();

    let checked = check(&pretend, &[]);
    // So that the temporary folder can be removed.
    fs::set_permissions(&npm, Permissions::from_mode(0o700)).unwrap();

    assert_eq!(checked.locations(), ["Users/sam/.npm"]);
    let npm = checked.scan.tree().children(EntryId::ROOT).next().unwrap();
    assert_eq!(npm.unreadable, Some(Unreadable::Permission));
}

#[test]
fn each_disk_is_named_once() {
    let mut pretend = mac();
    pretend.attach("Volumes/Stick", "/dev/disk8s1", "exfat", true);
    pretend.attach("Users/sam/.cache/uv", "//sam@nas/uv", "smbfs", false);
    pretend.attach("home", "map auto_home", "autofs", false);
    fill(&pretend, "Volumes/Stick/python", &PIP);
    fill(&pretend, "Volumes/Stick/bun", &BUN);
    let variables = [
        ("PIP_CACHE_DIR", "/Volumes/Stick/python"),
        ("BUN_INSTALL_CACHE_DIR", "/Volumes/Stick/bun"),
        ("CARGO_HOME", "/home/sam/.cargo"),
    ];

    let checked = check(&pretend, &variables);

    assert_eq!(checked.locations(), ["Users/sam/.cache", "Volumes/Stick"]);
    assert_eq!(checked.scan.skipped_disks().len(), 2);
}

#[test]
fn moved_caches_of_java_tools_are_known_by_what_is_in_them() {
    let pretend = mac();
    let plugin = "org/apache/maven/plugins/maven-jar-plugin/3.4/_remote.repositories";
    pretend.touch(&format!("moved/m2/{plugin}"));
    pretend.touch("moved/gradle/caches/7.6/a");
    pretend.touch("moved/gradle/wrapper/dists/gradle-7.6-bin/a");
    let path = |path: &str| pretend.root.join(path).display().to_string();
    let property = "-Dmaven.repo.local=";
    let options = format!("{property}{} {property}{}", path("work"), path("moved/m2"));
    let variables = [
        ("GRADLE_USER_HOME", "/moved/gradle"),
        ("MAVEN_ARGS", &options),
    ];

    assert_eq!(
        check(&pretend, &variables).items(),
        [
            item("moved/gradle/caches", "Gradle caches", Careful),
            item(
                "moved/gradle/wrapper/dists",
                "Gradle distributions",
                Careful
            ),
            item("moved/m2", "Maven repository", Careful),
        ]
    );
}

#[test]
fn both_kinds_of_yarn_can_share_a_folder() {
    let pretend = mac();
    fill(&pretend, "yarn", &YARN_ARCHIVES);
    fill(&pretend, "yarn/v6", &YARN);

    let items = check(&pretend, &[("YARN_CACHE_FOLDER", "/yarn")]).items();

    assert_eq!(items, [item("yarn", "Yarn cache", Careful)]);
}
