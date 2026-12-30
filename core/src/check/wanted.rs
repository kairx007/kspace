//! Which places a Cache Check looks at, worked out from environment variables
//! alone. Each tool's variables are read in the order the tool gives them.

use std::env;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use crate::places::Tool;

/// The usual places, inside the home folder. Those in a general cache folder
/// are here in case someone replaced them with a link to another place.
const USUAL: [(Tool, &str); 19] = [
    (Tool::Npm, ".npm/_cacache"),
    (Tool::Npm, ".npm/_npx"),
    (Tool::Pnpm, "Library/Caches/pnpm"),
    (Tool::Yarn, "Library/Caches/Yarn"),
    (Tool::Yarn, ".yarn/berry/cache"),
    (Tool::Yarn, ".yarn/zpm/cache"),
    (Tool::Bun, ".bun/install/cache"),
    (Tool::Cargo, ".cargo/registry"),
    (Tool::Cargo, ".cargo/git"),
    (Tool::Pip, "Library/Caches/pip"),
    (Tool::Uv, ".cache/uv"),
    (Tool::Uv, "Library/Caches/uv"),
    (Tool::Gradle, ".gradle/caches"),
    (Tool::Gradle, ".gradle/wrapper/dists"),
    (Tool::Maven, ".m2/repository"),
    (Tool::Homebrew, "Library/Caches/Homebrew/downloads"),
    (Tool::Xcode, "Library/Developer/Xcode/DerivedData"),
    (Tool::Xcode, "Library/Developer/CoreSimulator/Devices"),
    (Tool::Xcode, "Library/Developer/XCTestDevices"),
];

/// Environment variables, in the order in which programs see them.
#[derive(Debug, Default)]
pub(crate) struct Environment(pub(crate) Vec<(OsString, OsString)>);

impl Environment {
    pub(super) fn read() -> Self {
        Self(env::vars_os().collect())
    }

    /// The first of these variables that is set. Every tool here takes an
    /// empty one for unset.
    pub(super) fn first(&self, names: &[&str]) -> Option<&OsStr> {
        let value = |name| {
            let mut set = self.0.iter().filter(|(_, value)| !value.is_empty());
            Some(&*set.find(|(set, _)| set == name)?.1)
        };
        names.iter().find_map(value)
    }

    /// For tools that ignore the letter case of names, and let the last win.
    fn any_case(&self, name: &str) -> Option<&OsStr> {
        let mut set = self.0.iter().filter(|(_, value)| !value.is_empty());
        Some(&*set.rfind(|(set, _)| set.eq_ignore_ascii_case(name))?.1)
    }
}

/// A place to look at, as far as is known without the disk.
pub(super) struct Wanted {
    pub(super) tool: Tool,
    pub(super) path: PathBuf,
    /// Whether only a variable says that there is a cache.
    pub(super) named: bool,
    /// Whether the caches are the folders inside called `v` and a number.
    pub(super) versions: bool,
}

/// The places to look at, for a user with this home folder.
pub(super) fn wanted(environment: &Environment, home: Option<&Path>) -> Vec<Wanted> {
    let usual = |tool, path: &str, versions| {
        home.map(|home| Wanted {
            tool,
            path: home.join(path),
            named: false,
            versions,
        })
    };
    let places = USUAL
        .iter()
        .filter_map(|&(tool, path)| usual(tool, path, false));
    let mut wanted: Vec<_> = places.collect();
    wanted.extend(usual(Tool::Pnpm, "Library/pnpm/store", true));
    let mut variables = Variables {
        environment,
        home,
        caches: environment.first(&["XDG_CACHE_HOME"]),
        data: environment.first(&["XDG_DATA_HOME"]),
        wanted,
    };
    variables.npm();
    variables.pnpm();
    variables.yarn();
    variables.bun();
    variables.python();
    variables.others();
    variables.wanted
}

/// Collects the places that variables name.
struct Variables<'a> {
    environment: &'a Environment,
    home: Option<&'a Path>,
    /// Where many tools keep a folder of their own, unless told otherwise.
    caches: Option<&'a OsStr>,
    data: Option<&'a OsStr>,
    wanted: Vec<Wanted>,
}

impl Variables<'_> {
    fn npm(&mut self) {
        let npm = self.with_home(self.environment.any_case("npm_config_cache"));
        self.add(Tool::Npm, npm.as_deref(), &["_cacache", "_npx"]);
    }

    fn pnpm(&mut self) {
        // Version 11 has its own variables, and older ones read npm's.
        let new = self
            .environment
            .first(&["pnpm_config_store_dir", "PNPM_CONFIG_STORE_DIR"]);
        let old = self.environment.any_case("npm_config_store_dir");
        for store in [new, old] {
            self.add_versions(Tool::Pnpm, self.with_home(store).as_deref());
        }
        if new.is_none() {
            let store = match self.environment.first(&["PNPM_HOME"]) {
                Some(pnpm) => absolute(Some(pnpm)).map(|pnpm| pnpm.join("store")),
                None => absolute(self.data).map(|data| data.join("pnpm/store")),
            };
            self.add_versions(Tool::Pnpm, store.as_deref());
        }
        let cache = self
            .environment
            .first(&["pnpm_config_cache_dir", "PNPM_CONFIG_CACHE_DIR"]);
        match cache.or_else(|| self.environment.any_case("npm_config_cache_dir")) {
            Some(cache) => self.add_itself(Tool::Pnpm, self.with_home(Some(cache)).as_deref()),
            None => self.add(Tool::Pnpm, absolute(self.caches), &["pnpm"]),
        }
    }

    fn yarn(&mut self) {
        match self.environment.any_case("yarn_cache_folder") {
            // Version 2 and later use the folder itself.
            Some(yarn) => {
                self.add_versions(Tool::Yarn, absolute(Some(yarn)));
                self.add_itself(Tool::Yarn, absolute(Some(yarn)));
            }
            None => self.add(Tool::Yarn, absolute(self.caches), &["yarn"]),
        }
        match self.environment.any_case("yarn_global_folder") {
            Some(yarn) => self.add(Tool::Yarn, absolute(Some(yarn)), &["cache"]),
            None => self.add(
                Tool::Yarn,
                absolute(self.data),
                &["yarn/berry/cache", "yarn/zpm/cache"],
            ),
        }
    }

    fn bun(&mut self) {
        if let Some(cache) = self.environment.first(&["BUN_INSTALL_CACHE_DIR"]) {
            self.add_itself(Tool::Bun, absolute(Some(cache)));
        } else if let Some(bun) = self.environment.first(&["BUN_INSTALL"]) {
            self.add(Tool::Bun, absolute(Some(bun)), &["install/cache"]);
        } else {
            self.add(Tool::Bun, absolute(self.caches), &[".bun/install/cache"]);
        }
    }

    fn python(&mut self) {
        match self.environment.first(&["PIP_CACHE_DIR"]) {
            Some(pip) => self.add_itself(Tool::Pip, self.with_home(Some(pip)).as_deref()),
            None => self.add(Tool::Pip, absolute(self.caches), &["pip"]),
        }
        match self.environment.first(&["UV_CACHE_DIR"]) {
            Some(uv) => self.add_itself(Tool::Uv, absolute(Some(uv))),
            None => self.add(Tool::Uv, absolute(self.caches), &["uv"]),
        }
    }

    fn others(&mut self) {
        for (tool, variable, inside) in [
            (Tool::Cargo, "CARGO_HOME", &["registry", "git"][..]),
            (
                Tool::Gradle,
                "GRADLE_USER_HOME",
                &["caches", "wrapper/dists"],
            ),
            (Tool::Homebrew, "HOMEBREW_CACHE", &["downloads"]),
        ] {
            self.add(tool, absolute(self.environment.first(&[variable])), inside);
        }
        // Maven itself has no variable for this, only for its arguments.
        for arguments in ["MAVEN_OPTS", "MAVEN_ARGS"] {
            let arguments = self.environment.first(&[arguments]).and_then(OsStr::to_str);
            let arguments = arguments.unwrap_or_default().split_whitespace();
            let mut repositories = arguments.filter_map(|a| a.strip_prefix("-Dmaven.repo.local="));
            // Java lets the last one win.
            self.add_itself(
                Tool::Maven,
                absolute(repositories.next_back().map(OsStr::new)),
            );
        }
    }

    fn add(&mut self, tool: Tool, folder: Option<&Path>, inside: &[&str]) {
        let Some(folder) = folder else { return };
        for inside in inside {
            self.add_itself(tool, Some(&folder.join(inside)));
        }
    }

    fn add_itself(&mut self, tool: Tool, folder: Option<&Path>) {
        self.wanted.extend(folder.map(|folder| Wanted {
            tool,
            path: folder.into(),
            named: true,
            versions: false,
        }));
    }

    /// Adds the folders inside called `v` and a number.
    fn add_versions(&mut self, tool: Tool, folder: Option<&Path>) {
        self.wanted.extend(folder.map(|folder| Wanted {
            tool,
            path: folder.into(),
            named: true,
            versions: true,
        }));
    }

    /// For tools that accept a `~` the shell left alone.
    fn with_home(&self, path: Option<&OsStr>) -> Option<PathBuf> {
        match (Path::new(path?).strip_prefix("~"), self.home) {
            (Ok(inside), Some(home)) => Some(home.join(inside)),
            _ => absolute(path).map(Into::into),
        }
    }
}

/// Tools take a relative path from the folder they run in, which can't be known
/// here, so those are left out.
fn absolute(path: Option<&OsStr>) -> Option<&Path> {
    path.map(Path::new).filter(|path| path.is_absolute())
}
