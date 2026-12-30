//! The `core` seam: what the detectors for Python, Gradle, Maven, Xcode and
//! Homebrew recognise in real temporary folders. What every item has in common,
//! such as git and ages, is tested in `classify.rs`.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::PathBuf;
use std::sync::Once;
use std::time::{Duration, SystemTime};

use kspace_core::{Level, ScanState};

/// A temporary folder to lay out files in.
struct Folder {
    _temp: tempfile::TempDir,
    root: PathBuf,
}

/// The path, category, level and evidence of a reclaimable item.
type Found = (String, &'static str, Level, Option<String>);

fn safe(path: &str, category: &'static str, evidence: &str) -> Found {
    (path.into(), category, Level::Safe, Some(evidence.into()))
}

fn careful(path: &str, category: &'static str, evidence: Option<&str>) -> Found {
    let evidence = evidence.map(Into::into);
    (path.into(), category, Level::Careful, evidence)
}

impl Folder {
    /// Creates empty files, with the folders around them.
    fn with(files: &[&str]) -> Self {
        // No test may depend on the home folder of whoever runs it.
        static PRETEND_HOME: Once = Once::new();
        // SAFETY: nothing here reads the environment other than through the
        // standard library, which guards it with a lock.
        PRETEND_HOME.call_once(|| unsafe { std::env::set_var("HOME", "/nowhere") });
        let temp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        let folder = Self { _temp: temp, root };
        for file in files {
            folder.write(file, "");
        }
        folder
    }

    fn write(&self, file: &str, text: &str) {
        let path = self.root.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    /// All reclaimable items, sorted by path.
    fn items(&self) -> Vec<Found> {
        let mut scan = kspace_core::scan(&self.root).unwrap();
        scan.wait();
        assert_eq!(scan.state(), ScanState::Finished);
        let mut items: Vec<_> = scan
            .reclaimable()
            .map(|item| {
                let path = item.path();
                let path = path.strip_prefix(&self.root).unwrap();
                (
                    path.to_str().unwrap().to_owned(),
                    item.category.name(),
                    item.level,
                    item.evidence.map(ToString::to_string),
                )
            })
            .collect();
        items.sort_by(|a, b| a.0.cmp(&b.0));
        items
    }
}

const BYTECODE: &str = "Python bytecode";
const ENVIRONMENT: &str = "Python virtual environments";

#[test]
fn pycache_is_safe_when_a_project_has_the_source_of_all_of_it() {
    let folder = Folder::with(&[
        "app/pyproject.toml",
        "app/src/a.py",
        "app/src/b.min.py",
        "app/src/__pycache__/a.cpython-312.pyc",
        "app/src/__pycache__/a.cpython-312.opt-1.pyc",
        "app/src/__pycache__/a.cpython-312-pytest-8.3.4.pyc",
        "app/src/__pycache__/a.pypy310.pyc",
        "app/src/__pycache__/b.min.cpython-312.pyc",
    ]);

    assert_eq!(
        folder.items(),
        [safe("app/src/__pycache__", BYTECODE, "pyproject.toml")]
    );
}

#[test]
fn pycache_is_careful_when_anything_in_it_could_not_be_made_again() {
    let folder = Folder::with(&[
        "app/requirements.txt",
        // Only the compiled file is left.
        "app/gone/__pycache__/a.cpython-312.pyc",
        "app/gone/__pycache__/b.cpython-312.pyc",
        "app/gone/b.py",
        "app/other/a.py",
        "app/other/__pycache__/a.cpython-312.pyc",
        "app/other/__pycache__/notes.txt",
        "app/nested/a.py",
        "app/nested/__pycache__/a.cpython-312.pyc",
        "app/nested/__pycache__/b.cpython-312.pyc/file",
        "app/nested/b.py",
        // Python doesn't put these here, so it wouldn't again.
        "app/untagged/a.py",
        "app/untagged/__pycache__/a.pyc",
    ]);
    fs::create_dir_all(folder.root.join("app/empty/__pycache__")).unwrap();
    folder.write("app/link/a.py", "");
    fs::create_dir(folder.root.join("app/link/__pycache__")).unwrap();
    let link = folder.root.join("app/link/__pycache__/a.cpython-312.pyc");
    symlink("elsewhere", link).unwrap();

    assert_eq!(
        folder.items(),
        ["empty", "gone", "link", "nested", "other", "untagged"].map(|name| careful(
            &format!("app/{name}/__pycache__"),
            BYTECODE,
            None
        ))
    );
}

#[test]
fn pycache_outside_a_python_project_is_careful() {
    let folder = Folder::with(&[
        "tools/a.py",
        "tools/__pycache__/a.cpython-312.pyc",
        // A repo is not part of a project around it.
        "app/setup.py",
        "app/repo/.git/HEAD",
        "app/repo/a.py",
        "app/repo/__pycache__/a.cpython-312.pyc",
    ]);

    assert_eq!(
        folder.items(),
        [
            careful("app/repo/__pycache__", BYTECODE, None),
            careful("tools/__pycache__", BYTECODE, None),
        ]
    );
}

#[test]
fn pycache_of_an_installed_python_is_not_listed() {
    let mut files = Vec::new();
    for package in [
        "Python.framework/Versions/3.13/lib/python3.13/json",
        "app/env-3.12/lib/python3.12/site-packages/pip",
        // Not a Python of its own.
        "app/lib/python/tools",
    ] {
        files.push(format!("{package}/a.py"));
        files.push(format!("{package}/__pycache__/a.cpython-312.pyc"));
    }
    let mut files: Vec<_> = files.iter().map(String::as_str).collect();
    files.push("app/setup.py");

    assert_eq!(
        Folder::with(&files).items(),
        [safe(
            "app/lib/python/tools/__pycache__",
            BYTECODE,
            "setup.py"
        )]
    );
}

#[test]
fn virtual_environments_are_always_careful() {
    let folder = Folder::with(&[
        "app/pyproject.toml",
        "app/.venv/pyvenv.cfg",
        "app/.venv/lib/a.py",
        "app/.venv/lib/__pycache__/a.cpython-312.pyc",
        "copy/.venv/lib/a.py",
        "old/venv/pyvenv.cfg",
        "older/env/pyvenv.cfg",
        "test/.venv-3.12/pyvenv.cfg",
        // Ordinary words need evidence to be listed at all.
        "own/.venv-notes/a",
        "own/env/production",
        "own/venv/notes",
        "file/.venv",
    ]);

    let evidence = Some("pyvenv.cfg");
    assert_eq!(
        folder.items(),
        [
            careful("app/.venv", ENVIRONMENT, evidence),
            careful("copy/.venv", ENVIRONMENT, None),
            careful("old/venv", ENVIRONMENT, evidence),
            careful("older/env", ENVIRONMENT, evidence),
            careful("test/.venv-3.12", ENVIRONMENT, evidence),
        ]
    );
}

#[test]
fn work_anywhere_in_a_python_project_counts_towards_its_age() {
    let folder = Folder::with(&[
        "app/pyproject.toml",
        "app/.venv/pyvenv.cfg",
        "app/src/a.py",
        "app/src/__pycache__/a.cpython-312.pyc",
    ]);
    let day = |number: u64| SystemTime::UNIX_EPOCH + Duration::from_secs(number * 24 * 60 * 60);
    for (path, time) in [
        ("app/src/a.py", day(10_002)),
        ("app/pyproject.toml", day(10_001)),
        ("app/src", day(10_000)),
        ("app", day(10_000)),
    ] {
        let file = fs::File::open(folder.root.join(path)).unwrap();
        file.set_modified(time).unwrap();
    }

    let mut scan = kspace_core::scan(&folder.root).unwrap();
    scan.wait();

    let ages: Vec<_> = scan.reclaimable().map(|item| item.modified).collect();
    assert_eq!(ages, [Some(day(10_002)); 2]);
}

const GRADLE_CACHES: &str = "Gradle caches";
const GRADLE_DISTRIBUTIONS: &str = "Gradle distributions";
const MAVEN: &str = "Maven repository";

const GRADLE_TAG: &str = "Signature: 8a477f597d28d172789f06886806bc55
# This file is a cache directory tag created by Gradle.";

#[test]
fn gradle_caches_are_safe_when_gradle_marked_them() {
    let folder = Folder::with(&[
        "home/.gradle/gradle.properties",
        "home/.gradle/init.gradle",
        "home/.gradle/init.d/company.gradle",
        "home/.gradle/jdks/21/bin/java",
        "home/.gradle/caches/modules-2/files-2.1/junit.jar",
        "home/.gradle/wrapper/dists/gradle-9.2.1-bin/hash/gradle-9.2.1/bin/gradle",
        // Moved with Gradle's own setting.
        "moved/caches/modules-2/files-2.1/junit.jar",
        "moved/wrapper/dists/gradle-9.2.1-bin/hash/gradle-9.2.1/bin/gradle",
    ]);
    for home in ["home/.gradle", "moved"] {
        for name in ["caches", "wrapper/dists"] {
            folder.write(&format!("{home}/{name}/CACHEDIR.TAG"), GRADLE_TAG);
        }
    }

    // What the user wrote is never listed, and neither are the toolchains.
    let evidence = "CACHEDIR.TAG";
    assert_eq!(
        folder.items(),
        [
            safe("home/.gradle/caches", GRADLE_CACHES, evidence),
            careful(
                "home/.gradle/wrapper/dists",
                GRADLE_DISTRIBUTIONS,
                Some(evidence)
            ),
            safe("moved/caches", GRADLE_CACHES, evidence),
            careful("moved/wrapper/dists", GRADLE_DISTRIBUTIONS, Some(evidence)),
        ]
    );
}

#[test]
fn gradle_caches_without_gradles_mark_are_careful_or_not_listed() {
    let folder = Folder::with(&[
        "home/.gradle/caches/modules-2/files-2.1/junit.jar",
        "home/.gradle/wrapper/dists/gradle-7.6-bin/hash/gradle-7.6/bin/gradle",
        // Ordinary words, also in a Gradle project.
        "app/build.gradle",
        "app/build/libs/app.jar",
        "app/caches/a",
        "app/dists/a",
        "empty/caches/CACHEDIR.TAG",
    ]);
    folder.write(
        "other/caches/CACHEDIR.TAG",
        "Signature: 8a477f597d28d172789f06886806bc55\n# Created by another tool.",
    );

    assert_eq!(
        folder.items(),
        [
            careful("home/.gradle/caches", GRADLE_CACHES, None),
            careful("home/.gradle/wrapper/dists", GRADLE_DISTRIBUTIONS, None),
        ]
    );
}

#[test]
fn a_maven_repository_is_careful_as_it_may_hold_the_only_copy() {
    let plugin = "org/apache/maven/plugins/maven-jar-plugin/3.4.1";
    let folder = Folder::with(&[
        "home/.m2/settings.xml",
        "home/.m2/settings-security.xml",
        "home/.m2/repository/com/example/app/1.0/app-1.0.jar",
        "new/.m2/repository/com/example/app/1.0/app-1.0.jar",
        // A repository that Maven didn't download into, and an ordinary word.
        "published/repository/com/example/app/1.0/app-1.0.jar",
        "app/src/repository/UserRepository.java",
    ]);
    for repository in ["home/.m2/repository", "moved/repository"] {
        folder.write(
            &format!("{repository}/{plugin}/_remote.repositories"),
            "maven-jar-plugin-3.4.1.jar>central=",
        );
    }
    // `mvn install` leaves the repository's name empty.
    folder.write(
        "home/.m2/repository/com/example/app/1.0/_remote.repositories",
        "app-1.0.jar>=",
    );

    let evidence = Some("_remote.repositories");
    assert_eq!(
        folder.items(),
        [
            careful("home/.m2/repository", MAVEN, evidence),
            careful("moved/repository", MAVEN, evidence),
            careful("new/.m2/repository", MAVEN, None),
        ]
    );
}

const DERIVED_DATA: &str = "Xcode DerivedData";
const SIMULATORS: &str = "Xcode simulators";

const XCODE: &str = "home/Library/Developer/Xcode";
/// What Xcode adds to the name of a project.
const HASH: &str = "auhphbgexasooyejoigdrhjxwcis";

#[test]
fn derived_data_is_safe_only_for_projects_that_are_still_there() {
    let folder = Folder::with(&[
        "app/App.xcodeproj/project.pbxproj",
        &format!("{XCODE}/Archives/2026-11-05/App.xcarchive/Info.plist"),
        &format!("{XCODE}/UserData/KeyBindings/Mine.idekeybindings"),
        &format!("{XCODE}/DerivedData/App-{HASH}/Build/Products/App"),
        &format!("{XCODE}/DerivedData/Bundle-{HASH}/Build/Products/App"),
        &format!("{XCODE}/DerivedData/Gone-{HASH}/Build/Products/App"),
        &format!("{XCODE}/DerivedData/Logs-{HASH}/Logs/Build/log"),
        &format!("{XCODE}/DerivedData/ModuleCache.noindex/a.pcm"),
        // Not named by Xcode, so not listed.
        &format!("{XCODE}/DerivedData/notes.txt"),
        &format!("{XCODE}/DerivedData/App-old/main.swift"),
        &format!("{XCODE}/DerivedData/Upper-{}/a", HASH.to_uppercase()),
        &format!("{XCODE}/DerivedData/-{HASH}/a"),
        &format!("{XCODE}/DerivedData/File-{HASH}"),
        &format!("elsewhere/App-{HASH}/a"),
    ]);
    for (name, key, project) in [
        ("App", "WorkspacePath", "App.xcodeproj"),
        // An app has a file of this name too, apart from letter case.
        ("Bundle", "CFBundleName", "App.xcodeproj"),
        // What was built may be all that is left of this one.
        ("Gone", "WorkspacePath", "Gone.xcodeproj"),
    ] {
        let project = folder.root.join("app").join(project);
        folder.write(
            &format!("{XCODE}/DerivedData/{name}-{HASH}/info.plist"),
            &format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>LastAccessedDate</key><date>2026-11-05T09:29:01Z</date>
<key>{key}</key><string>{}</string>
</dict></plist>"#,
                project.display()
            ),
        );
    }

    let path = |name: &str| format!("{XCODE}/DerivedData/{name}");
    let project = |name: &str| path(&format!("{name}-{HASH}"));
    assert_eq!(
        folder.items(),
        [
            safe(&project("App"), DERIVED_DATA, "info.plist"),
            careful(&project("Bundle"), DERIVED_DATA, None),
            careful(&project("Gone"), DERIVED_DATA, None),
            careful(&project("Logs"), DERIVED_DATA, None),
            careful(&path("ModuleCache.noindex"), DERIVED_DATA, None),
        ]
    );
}

#[test]
fn derived_data_laid_out_differently_is_careful_as_a_whole() {
    let folder = Folder::with(&["app/DerivedData.swift", "app/DerivedData/Build/App"]);

    let expected = [careful("app/DerivedData", DERIVED_DATA, None)];
    assert_eq!(folder.items(), expected);
}

#[test]
fn simulators_are_always_careful() {
    let developer = "home/Library/Developer";
    let app = "9A1B0C2D/data/Containers/Data/Application/notes.sqlite";
    let folder = Folder::with(&[
        &format!("{developer}/CoreSimulator/Devices/device_set.plist"),
        &format!("{developer}/CoreSimulator/Devices/{app}"),
        &format!("{developer}/XCTestDevices/device_set.plist"),
        &format!("{developer}/XCTestDevices/{app}"),
        &format!("other/CoreSimulator/Devices/{app}"),
        &format!("other/Developer/XCTestDevices/{app}"),
        // An ordinary word.
        "app/Devices/Phone.swift",
    ]);

    let evidence = Some("device_set.plist");
    assert_eq!(
        folder.items(),
        [
            careful(
                &format!("{developer}/CoreSimulator/Devices"),
                SIMULATORS,
                evidence
            ),
            careful(&format!("{developer}/XCTestDevices"), SIMULATORS, evidence),
            careful("other/CoreSimulator/Devices", SIMULATORS, None),
            careful("other/Developer/XCTestDevices", SIMULATORS, None),
        ]
    );
}

const HOMEBREW: &str = "Homebrew downloads";
/// Homebrew names each download after its address, hashed.
const DOWNLOAD: &str = "92ce1bea31debc24153e70281a71fde3cd7dc9df7ffd331e11b142e6f55d8d56";

#[test]
fn homebrews_downloads_are_safe_when_all_are_named_by_homebrew() {
    let cache = "home/Library/Caches/Homebrew";
    let folder = Folder::with(&[
        &format!("{cache}/downloads/{DOWNLOAD}--gh--2.108.0.bottle.tar.gz"),
        &format!("{cache}/downloads/{DOWNLOAD}--App.dmg.incomplete"),
        &format!("{cache}/downloads/{DOWNLOAD}.incomplete"),
        // The Finder's, which says nothing.
        &format!("{cache}/downloads/.DS_Store"),
        // Homebrew moves installed files here that were in its way.
        &format!("{cache}/Backup/bin/tool"),
        &format!("moved/downloads/{DOWNLOAD}--gh--2.108.0.bottle.tar.gz"),
    ]);

    let evidence = "names given by Homebrew";
    assert_eq!(
        folder.items(),
        [
            safe(&format!("{cache}/downloads"), HOMEBREW, evidence),
            safe("moved/downloads", HOMEBREW, evidence),
        ]
    );
}

#[test]
fn other_downloads_are_careful_in_homebrews_place_and_not_listed_elsewhere() {
    let own = [
        "letter.pdf".to_owned(),
        // Too short, not hexadecimal, and without a separator.
        format!("{}--a", &DOWNLOAD[1..]),
        format!("{}g--a", &DOWNLOAD[1..]),
        format!("{DOWNLOAD}a"),
        format!("{DOWNLOAD}--folder/letter"),
    ];
    for own in own {
        let folder = Folder::with(&[
            &format!("Homebrew/downloads/{DOWNLOAD}--App.dmg"),
            &format!("Homebrew/downloads/{own}"),
            &format!("mine/downloads/{DOWNLOAD}--App.dmg"),
            &format!("mine/downloads/{own}"),
        ]);
        let expected = [careful("Homebrew/downloads", HOMEBREW, None)];
        assert_eq!(folder.items(), expected, "{own}");
    }
    let folder = Folder::with(&[]);
    fs::create_dir_all(folder.root.join("Homebrew/downloads")).unwrap();
    fs::create_dir_all(folder.root.join("empty/downloads")).unwrap();
    let expected = [careful("Homebrew/downloads", HOMEBREW, None)];
    assert_eq!(folder.items(), expected);
}

#[test]
fn software_installed_by_homebrew_is_never_listed() {
    let mut files = Vec::new();
    for installed in [
        "homebrew/Cellar/tool/1.0/libexec",
        "homebrew/Caskroom/conda/1.0/base",
    ] {
        for file in [
            "pyproject.toml",
            "a.py",
            "__pycache__/a.cpython-312.pyc",
            ".venv/pyvenv.cfg",
            "package.json",
            "node_modules/pad/index.js",
            "Cargo.toml",
            "target/CACHEDIR.TAG",
        ] {
            files.push(format!("{installed}/{file}"));
        }
        files.push(format!("{installed}/downloads/{DOWNLOAD}--a"));
        files.push(format!("{installed}/.m2/repository/a"));
    }
    let packages = "homebrew/lib/python3.14/site-packages/pip";
    files.push(format!("{packages}/a.py"));
    files.push(format!("{packages}/__pycache__/a.cpython-314.pyc"));
    files.push("homebrew/lib/node_modules/npm/index.js".into());
    files.push("homebrew/bin/brew".into());
    let files: Vec<_> = files.iter().map(String::as_str).collect();
    let folder = Folder::with(&files);

    assert_eq!(folder.items(), []);
}

#[test]
fn a_folder_that_only_resembles_homebrews_hides_nothing_beside_it() {
    let app = "app/.venv/pyvenv.cfg";
    let expected = [careful("app/.venv", ENVIRONMENT, Some("pyvenv.cfg"))];

    for own in ["Cellar/wine", "bin/brew"] {
        assert_eq!(Folder::with(&[app, own]).items(), expected, "{own}");
    }
}
