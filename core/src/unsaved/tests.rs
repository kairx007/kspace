use std::collections::BTreeMap;
use std::fs::{self, Permissions};
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use super::*;
use crate::deletion::UnsavedWork::{self, *};
use crate::mac::tests::Pretend;
use crate::programs::RealPrograms;
use crate::programs::tests::PretendPrograms;

/// A pretend Mac with real repos in it.
struct Folder {
    pretend: Pretend,
    root: PathBuf,
}

type Found = Vec<(String, UnsavedWork)>;

impl Folder {
    fn new() -> Self {
        let mut pretend = Pretend::new(vec![]);
        pretend.set_home("Users/sam");
        let root = pretend.root.join("work");
        fs::create_dir(&root).unwrap();
        Self { pretend, root }
    }

    /// Runs git as the pretend user, without any settings but the pretend ones.
    fn try_git(&self, folder: &str, arguments: &[&str]) -> std::process::Output {
        Command::new(stand_in::find().expect("tests need git"))
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.pretend.root.join("Users/sam"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["-c", "user.name=Sam", "-c", "user.email=sam@example.com"])
            .args(["-c", "init.defaultBranch=main"])
            .args(["-c", "protocol.file.allow=always"])
            .args(arguments)
            .current_dir(self.root.join(folder))
            .output()
            .unwrap()
    }

    fn git(&self, folder: &str, arguments: &[&str]) -> String {
        let output = self.try_git(folder, arguments);
        let errors = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "git {arguments:?}: {errors}");
        String::from_utf8_lossy(&output.stdout).trim().into()
    }

    fn write(&self, path: &str, content: &str) {
        let path = self.root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn remove(&self, path: &str) {
        fs::remove_file(self.root.join(path)).unwrap();
    }

    /// A clone in which everything is saved, with the files `kept` and
    /// `docs/guide`. What it was cloned from is in `remotes`.
    fn clean(&self, name: &str) {
        let remote = format!("remotes/{name}");
        self.write(&format!("{remote}/kept"), "kept\n");
        self.write(&format!("{remote}/docs/guide"), "guide\n");
        self.git(&remote, &["init", "-q"]);
        self.commit(&remote);
        fs::create_dir_all(self.root.join(name).parent().unwrap()).unwrap();
        let from = self.root.join(remote);
        self.git("", &["clone", "-q", from.to_str().unwrap(), name]);
    }

    fn commit(&self, folder: &str) {
        self.git(folder, &["add", "-A"]);
        self.git(folder, &["commit", "-qm", "Work", "--allow-empty"]);
    }

    fn found(&self, item: &str) -> Found {
        let programs = RealPrograms {
            limit: Duration::from_secs(30),
        };
        self.found_with(item, &programs)
    }

    fn found_with(&self, item: &str, programs: &dyn Programs) -> Found {
        let item = self.root.join(item);
        self.relative(warnings(&item, &self.pretend.mac, programs))
    }

    fn relative(&self, warnings: Vec<Warning>) -> Found {
        let warnings = warnings.into_iter().map(|warning| match warning {
            Warning::UnsavedWork { repo, work } => {
                let repo = repo.strip_prefix(&self.root).unwrap();
                (repo.to_str().unwrap().to_owned(), work)
            }
            other => panic!("{other:?}"),
        });
        warnings.collect()
    }

    /// Everything about each file and folder that a program could change,
    /// other than when it was last read.
    fn snapshot(&self) -> BTreeMap<PathBuf, (Vec<i64>, Vec<u8>)> {
        let mut found = BTreeMap::new();
        let mut waiting = vec![self.root.clone()];
        while let Some(path) = waiting.pop() {
            let metadata = path.symlink_metadata().unwrap();
            let content = if metadata.is_dir() {
                waiting.extend(path.read_dir().unwrap().map(|entry| entry.unwrap().path()));
                vec![]
            } else if metadata.is_symlink() {
                fs::read_link(&path)
                    .unwrap()
                    .into_os_string()
                    .into_encoded_bytes()
            } else {
                fs::read(&path).unwrap()
            };
            let numbers = vec![
                metadata.ino() as i64,
                metadata.mode().into(),
                metadata.nlink() as i64,
                metadata.mtime(),
                metadata.mtime_nsec(),
                metadata.ctime(),
                metadata.ctime_nsec(),
            ];
            found.insert(path, (numbers, content));
        }
        found
    }
}

fn unpushed(branch: &str, commits: u64) -> UnsavedWork {
    Unpushed {
        branch: Some(branch.into()),
        commits,
    }
}

fn on_no_branch(commits: u64) -> UnsavedWork {
    Unpushed {
        branch: None,
        commits,
    }
}

fn ignored(names: &[&str]) -> UnsavedWork {
    Ignored {
        names: names.iter().map(PathBuf::from).collect(),
        more: 0,
    }
}

fn only(repo: &str, work: impl IntoIterator<Item = UnsavedWork>) -> Found {
    work.into_iter().map(|work| (repo.into(), work)).collect()
}

const NOTHING: Found = Vec::new();

#[test]
fn a_clone_with_everything_pushed_has_no_unsaved_work() {
    let folder = Folder::new();
    folder.clean("repo");
    folder.write("plain/file", "not in a repo");
    // As in the source of some libraries.
    folder.write("plain/objects/mod.rs", "");
    folder.write("plain/refs/mod.rs", "");

    assert_eq!(folder.found("repo"), NOTHING);
    assert_eq!(folder.found("plain"), NOTHING);
    assert_eq!(folder.found("plain/file"), NOTHING);
}

#[test]
fn every_kind_of_work_is_found() {
    let folder = Folder::new();
    folder.clean("repo");
    folder.write("repo/new", "stash me");
    folder.git("repo", &["stash", "-u"]);
    folder.write("repo/kept", "stash this too");
    folder.git("repo", &["stash"]);
    folder.write("repo/committed", "1");
    folder.commit("repo");
    folder.git("repo", &["checkout", "-qb", "topic"]);
    folder.write("repo/.gitignore", ".env\n");
    folder.commit("repo");
    folder.write("repo/kept", "changed");
    folder.remove("repo/committed");
    folder.write("repo/staged", "new");
    folder.git("repo", &["add", "staged"]);
    folder.write("repo/a/b/untracked", "");
    folder.write("repo/a/other", "");
    folder.write("repo/.env", "SECRET=1");

    assert_eq!(
        folder.found("repo"),
        only(
            "repo",
            [
                Uncommitted { files: 3 },
                Untracked { files: 2 },
                unpushed("main", 1),
                unpushed("topic", 2),
                Stashes { count: 2 },
                ignored(&[".env"]),
            ]
        )
    );
}

#[test]
fn a_repo_without_a_remote_says_so() {
    let folder = Folder::new();
    folder.write("repo/file", "");
    folder.git("repo", &["init", "-q"]);
    assert_eq!(
        folder.found("repo"),
        only("repo", [Untracked { files: 1 }, NoRemote])
    );

    folder.commit("repo");

    assert_eq!(
        folder.found("repo"),
        only("repo", [unpushed("main", 1), NoRemote])
    );
}

#[test]
fn a_remote_that_goes_away_with_the_item_is_none() {
    let folder = Folder::new();
    folder.clean("repo");
    fs::create_dir(folder.root.join("both")).unwrap();
    for name in ["repo", "remotes"] {
        fs::rename(folder.root.join(name), folder.root.join("both").join(name)).unwrap();
    }
    folder.git(
        "both/repo",
        &["remote", "set-url", "origin", "../remotes/repo"],
    );

    let found = folder.found("both");

    let expected = [unpushed("main", 1), NoRemote];
    assert_eq!(
        found,
        [
            only("both/remotes/repo", expected.clone()),
            only("both/repo", expected)
        ]
        .concat()
    );
    assert_eq!(folder.found("both/repo"), NOTHING);

    // Nor is one that is already gone.
    fs::rename(folder.root.join("both/remotes"), folder.root.join("moved")).unwrap();
    assert_eq!(
        folder.found("both/repo"),
        only("both/repo", [unpushed("main", 1), NoRemote])
    );
}

#[test]
fn repos_are_found_at_any_depth() {
    let folder = Folder::new();
    folder.clean("outer");
    folder.write("outer/.gitignore", "node_modules\n");
    folder.write("outer/package.json", "{}");
    folder.commit("outer");
    folder.git("outer", &["push", "-q", "origin", "HEAD:refs/heads/new"]);
    for inner in ["outer/node_modules/pad", "outer/a/b/c", "plain/deep/repo"] {
        folder.clean(inner);
        folder.write(&format!("{inner}/note"), "");
    }
    folder.git("plain", &["init", "-q", "--bare", "bare"]);

    let note = [Untracked { files: 1 }];
    // It isn't also reported by the repo around it.
    assert_eq!(
        folder.found("outer/a/b/c"),
        only("outer/a/b/c", note.clone())
    );
    assert_eq!(
        folder.found("outer"),
        [
            only("outer/a/b/c", note.clone()),
            only("outer/node_modules/pad", note.clone())
        ]
        .concat()
    );
    assert_eq!(
        folder.found("plain"),
        [
            only("plain/bare", [NoRemote]),
            only("plain/deep/repo", note)
        ]
        .concat()
    );
}

#[test]
fn commits_on_no_remote_are_found_wherever_they_are() {
    let folder = Folder::new();
    folder.clean("repo");
    // On a tag alone.
    folder.git("repo", &["checkout", "-q", "--detach"]);
    folder.commit("repo");
    folder.git("repo", &["tag", "-am", "Note", "tagged"]);
    folder.git("repo", &["checkout", "-q", "main"]);
    assert_eq!(folder.found("repo"), only("repo", [on_no_branch(1)]));

    // On no ref at all.
    folder.git("repo", &["tag", "-d", "tagged"]);
    folder.git("repo", &["checkout", "-q", "--detach"]);
    folder.commit("repo");
    folder.commit("repo");
    assert_eq!(folder.found("repo"), only("repo", [on_no_branch(2)]));

    // Each branch has its own, and refs can be packed.
    folder.git("repo", &["branch", "a/topic"]);
    folder.git("repo", &["branch", "b", "HEAD~1"]);
    folder.git("repo", &["pack-refs", "--all"]);
    assert_eq!(
        folder.found("repo"),
        only("repo", [unpushed("a/topic", 2), unpushed("b", 1)])
    );

    folder.git("repo", &["push", "-q", "origin", "a/topic"]);
    assert_eq!(folder.found("repo"), NOTHING);
}

#[test]
fn a_part_of_a_repo_has_only_the_work_in_it() {
    let folder = Folder::new();
    folder.clean("repo");
    folder.write("repo/.gitignore", ".env\nsecret\n");
    folder.write("repo/a/tracked", "1");
    folder.write("repo/a/gone", "1");
    folder.write("repo/a-b/tracked", "1");
    folder.commit("repo");
    folder.git("repo", &["push", "-q", "origin", "HEAD:refs/heads/new"]);
    for item in ["repo/a", "repo/a/tracked", "repo/docs"] {
        assert_eq!(folder.found(item), NOTHING, "{item}");
    }

    folder.write("repo/kept", "changed");
    folder.write("repo/a-b/tracked", "changed");
    folder.write("repo/other", "");
    folder.write("repo/.env", "");
    folder.git("repo", &["commit", "-q", "--allow-empty", "-m", "Unpushed"]);
    // What is already gone can't be lost.
    folder.remove("repo/a/gone");
    for item in ["repo/a", "repo/a/tracked", "repo/docs"] {
        assert_eq!(folder.found(item), NOTHING, "{item}");
    }

    folder.write("repo/a/tracked", "changed");
    folder.write("repo/a/staged", "");
    folder.git("repo", &["add", "a/staged"]);
    folder.write("repo/a/new/file", "");
    folder.write("repo/a/.env", "");
    folder.write("repo/a/secret/key", "");
    let changed = Uncommitted { files: 1 };
    let new = Untracked { files: 1 };
    for (item, work) in [
        ("repo/a/tracked", vec![changed]),
        ("repo/a/new", vec![new.clone()]),
        ("repo/a/new/file", vec![new.clone()]),
        ("repo/a/.env", vec![ignored(&["a/.env"])]),
        ("repo/a/secret", vec![ignored(&["a/secret"])]),
        ("repo/a/secret/key", vec![ignored(&["a/secret/key"])]),
        (
            "repo/a",
            vec![
                Uncommitted { files: 2 },
                new,
                ignored(&["a/.env", "a/secret"]),
            ],
        ),
    ] {
        assert_eq!(folder.found(item), only("repo", work), "{item}");
    }
}

#[test]
fn deleting_what_git_keeps_loses_all_that_is_only_there() {
    let folder = Folder::new();
    folder.clean("repo");
    assert_eq!(folder.found("repo/.git"), NOTHING);

    folder.write("repo/new", "stash me");
    folder.git("repo", &["stash", "-u"]);
    folder.commit("repo");
    folder.write("repo/staged", "");
    folder.git("repo", &["add", "."]);
    // These stay, as they are not in the item.
    folder.write("repo/untracked", "");
    folder.write("repo/kept", "changed");

    assert_eq!(
        folder.found("repo/.git"),
        only(
            "repo",
            [
                Uncommitted { files: 1 },
                unpushed("main", 1),
                Stashes { count: 1 }
            ]
        )
    );
    for part in [
        "repo/.git/objects",
        "repo/.git/refs/heads",
        "repo/.git/HEAD",
    ] {
        assert_eq!(folder.found(part), only("repo", [Unchecked]), "{part}");
    }
}

#[test]
fn a_linked_worktree_loses_only_what_is_not_in_its_repo() {
    let folder = Folder::new();
    folder.clean("repo");
    folder.git("repo", &["worktree", "add", "-q", "../tree"]);
    folder.git("tree", &["commit", "-q", "--allow-empty", "-m", "Unpushed"]);
    assert_eq!(folder.found("tree"), NOTHING);

    folder.write("tree/kept", "changed");
    folder.write("tree/new", "");
    let files = [Uncommitted { files: 1 }, Untracked { files: 1 }];
    assert_eq!(folder.found("tree"), only("tree", files.clone()));

    folder.git("tree", &["checkout", "-q", "--detach"]);
    folder.git("tree", &["commit", "-q", "--allow-empty", "-m", "Detached"]);
    let work = files.into_iter().chain([on_no_branch(1)]);
    assert_eq!(folder.found("tree"), only("tree", work));
    // What is at the other end of its `.git` file is lost with that file.
    assert_eq!(folder.found("tree/.git"), only("tree", [Unchecked]));
}

#[test]
fn a_repo_with_worktrees_elsewhere_is_never_clean() {
    let folder = Folder::new();
    folder.clean("all/repo");
    folder.git("all/repo", &["worktree", "add", "-q", "../tree"]);
    // One that is deleted too makes no difference.
    assert_eq!(folder.found("all"), NOTHING);
    assert_eq!(
        folder.found("all/repo"),
        only("all/repo", [Unchecked]),
        "the worktree would stop working"
    );

    folder.git("all/tree", &["checkout", "-q", "--detach"]);
    folder.git(
        "all/tree",
        &["commit", "-q", "--allow-empty", "-m", "Detached"],
    );
    let work = [on_no_branch(1), Unchecked];
    assert_eq!(folder.found("all/repo"), only("all/repo", work));

    // Git isn't told when one is moved, and it goes on working.
    fs::rename(folder.root.join("all/tree"), folder.root.join("moved")).unwrap();
    folder.git("moved", &["status"]);
    let work = only("all/repo", [on_no_branch(1), Unchecked]);
    assert_eq!(folder.found("all/repo"), work);
    assert_eq!(folder.found("all"), work);
    fs::remove_dir_all(folder.root.join("moved")).unwrap();
    folder.git("all/repo", &["worktree", "prune"]);
    assert_eq!(folder.found("all/repo"), NOTHING);
}

#[test]
fn repos_without_a_working_folder_are_checked_too() {
    let folder = Folder::new();
    folder.clean("repo");
    folder.commit("repo");
    folder.git("", &["clone", "-q", "--bare", "repo", "bare.git"]);
    // Nothing says that they are on the remote.
    assert_eq!(
        folder.found("bare.git"),
        only("bare.git", [unpushed("main", 2)])
    );

    // Some keep it in a folder with all its worktrees.
    fs::create_dir(folder.root.join("project")).unwrap();
    folder.git(
        "",
        &["clone", "-q", "--bare", "remotes/repo", "project/.bare"],
    );
    folder.write("project/.git", "gitdir: ./.bare\n");
    folder.git(
        "project",
        &[
            "config",
            "remote.origin.fetch",
            "+refs/heads/*:refs/remotes/origin/*",
        ],
    );
    folder.git("project", &["fetch", "-q"]);
    folder.git("project", &["worktree", "add", "-q", "main"]);
    assert_eq!(folder.found("project"), NOTHING);
    folder.write("project/notes", "");
    assert_eq!(
        folder.found("project"),
        only("project", [Untracked { files: 1 }])
    );
    folder.remove("project/notes");
    folder.write("project/main/new", "");
    assert_eq!(
        folder.found("project"),
        only("project/main", [Untracked { files: 1 }])
    );
}

/// A clone with the submodule `part`.
fn with_submodule() -> Folder {
    let folder = Folder::new();
    folder.clean("repo");
    folder.clean("library");
    let from = folder.root.join("remotes/library");
    let from = from.to_str().unwrap();
    folder.git("repo", &["submodule", "add", "-q", from, "part"]);
    folder.commit("repo");
    folder.git("repo", &["push", "-q", "origin", "HEAD:refs/heads/new"]);
    folder
}

#[test]
fn submodules_have_work_of_their_own() {
    let folder = with_submodule();
    assert_eq!(folder.found("repo"), NOTHING);
    assert_eq!(folder.found("repo/part"), NOTHING);
    // Git can be told to say nothing about it.
    folder.git("repo", &["config", "submodule.part.ignore", "all"]);
    folder.git("repo", &["config", "diff.ignoreSubmodules", "all"]);

    folder.write("repo/part/new", "");
    let new = only("repo/part", [Untracked { files: 1 }]);
    assert_eq!(folder.found("repo"), new);
    assert_eq!(folder.found("repo/part"), new);

    folder.commit("repo/part");
    let changed = only("repo", [Uncommitted { files: 1 }]);
    let commit = only("repo/part", [unpushed("main", 1)]);
    assert_eq!(folder.found("repo"), [changed, commit.clone()].concat());
    // Its commits are in the folder of the repo around it.
    assert_eq!(folder.found("repo/part"), NOTHING);
    let store = "repo/.git/modules/part";
    assert_eq!(folder.found(store), only(store, [unpushed("main", 1)]));

    // They stay there without a working folder.
    folder.git("repo", &["submodule", "--quiet", "deinit", "-f", "part"]);
    assert_eq!(folder.found("repo"), only(store, [unpushed("main", 1)]));
}

#[test]
fn a_submodule_in_a_linked_worktree_goes_with_it() {
    let folder = with_submodule();
    folder.git("repo", &["worktree", "add", "-q", "../tree"]);
    folder.git("tree", &["submodule", "--quiet", "update", "--init"]);
    assert_eq!(folder.found("tree"), NOTHING);

    folder.git("tree/part", &["checkout", "-qb", "topic"]);
    folder.commit("tree/part");
    folder.write("tree/part/new", "stash me");
    folder.git("tree/part", &["stash", "-u"]);
    folder.commit("tree");

    let work = [unpushed("topic", 1), Stashes { count: 1 }];
    assert_eq!(folder.found("tree"), only("tree/part", work));
    // Git keeps them as long as there is the worktree.
    assert_eq!(folder.found("tree/part"), NOTHING);
}

#[test]
fn refs_that_only_a_worktree_has_count() {
    let folder = Folder::new();
    folder.clean("all/repo");
    folder.git("all/repo", &["worktree", "add", "-q", "../tree"]);
    folder.git("all/tree", &["checkout", "-q", "--detach"]);
    folder.commit("all/tree");
    folder.git("all/tree", &["update-ref", "refs/worktree/mine", "HEAD"]);
    folder.git("all/tree", &["checkout", "-q", "tree"]);

    assert_eq!(folder.found("all"), only("all/repo", [on_no_branch(1)]));
}

#[test]
fn an_empty_folder_is_no_remote() {
    let folder = Folder::new();
    folder.clean("repo");
    fs::create_dir(folder.root.join("empty")).unwrap();
    folder.git("repo", &["remote", "set-url", "origin", "../empty"]);

    assert_eq!(
        folder.found("repo"),
        only("repo", [unpushed("main", 1), NoRemote])
    );
}

#[test]
fn an_endless_path_in_an_index_is_not_followed() {
    let folder = Folder::new();
    folder.clean("repo");
    let path = [&b"a/".repeat(200_000)[..], b"a"].concat();
    let mut index = b"DIRC\0\0\0\x02\0\0\0\x01".to_vec();
    index.extend([0; 24]);
    index.extend(0o100_644_u32.to_be_bytes());
    index.extend([0; 12 + 20]);
    index.extend(0xfff_u16.to_be_bytes());
    index.extend(&path);
    let entry = 62 + path.len();
    index.resize(12 + (entry + 1).next_multiple_of(8), 0);
    index.extend([0; 20]);
    fs::write(folder.root.join("repo/.git/index"), index).unwrap();

    assert_eq!(folder.found("repo"), only("repo", [Unchecked]));
}

#[test]
fn git_can_not_be_told_to_hide_work() {
    let folder = Folder::new();
    folder.clean("repo");
    for name in ["assumed", "skipped", "sparse/file", "same size"] {
        folder.write(&format!("repo/{name}"), "1");
    }
    folder.commit("repo");
    folder.git("repo", &["push", "-q", "origin", "HEAD:refs/heads/new"]);
    folder.git("repo", &["config", "status.showUntrackedFiles", "no"]);
    folder.git("repo", &["config", "core.trustctime", "false"]);
    folder.git("repo", &["config", "core.checkStat", "minimal"]);
    folder.git("repo", &["update-index", "--assume-unchanged", "assumed"]);
    folder.git("repo", &["update-index", "--skip-worktree", "skipped"]);
    assert_eq!(folder.found("repo"), NOTHING);

    folder.write("repo/assumed", "2");
    folder.write("repo/skipped", "2");
    assert_eq!(folder.git("repo", &["status", "--short"]), "", "all hidden");
    let path = folder.root.join("repo/same size");
    let time = path.metadata().unwrap().modified().unwrap();
    fs::write(&path, "2").unwrap();
    let file = fs::File::options().append(true).open(&path).unwrap();
    file.set_modified(time).unwrap();
    folder.write("repo/.git/info/exclude", "hidden\n");
    folder.write("repo/hidden", "");
    folder.write("Users", "");
    let home = folder.pretend.root.join("Users/sam");
    fs::write(home.join(".gitconfig"), "[core]\nexcludesFile = ~/mine\n").unwrap();
    fs::write(home.join("mine"), "*.private\n").unwrap();
    folder.write("repo/a.private", "");
    folder.write("repo/new", "");

    assert_eq!(
        folder.found("repo"),
        only(
            "repo",
            [
                Uncommitted { files: 3 },
                Untracked { files: 1 },
                ignored(&["a.private", "hidden"])
            ]
        )
    );
}

#[test]
fn files_left_out_of_a_sparse_checkout_are_no_change() {
    let folder = Folder::new();
    folder.clean("repo");
    folder.write("repo/left/out/file", "1");
    folder.write("repo/right/file", "1");
    folder.commit("repo");
    folder.git("repo", &["push", "-q", "origin", "HEAD:refs/heads/new"]);
    for index in ["--no-sparse-index", "--sparse-index"] {
        let set = ["sparse-checkout", "set", "--cone", index, "right"];
        folder.git("repo", &set);
        assert!(!folder.root.join("repo/left").exists());
        assert_eq!(folder.found("repo"), NOTHING, "{index}");

        // Git may not even look at this.
        folder.write("repo/left/out/file", "2");
        folder.write("repo/left/new", "");
        let work = [Uncommitted { files: 1 }, Untracked { files: 1 }];
        assert_eq!(folder.found("repo"), only("repo", work.clone()), "{index}");
        assert_eq!(folder.found("repo/left"), only("repo", work), "{index}");
        fs::remove_dir_all(folder.root.join("repo/left")).unwrap();
    }
}

#[test]
fn unfinished_changes_count() {
    let folder = Folder::new();
    folder.clean("repo");
    folder.git("repo", &["checkout", "-qb", "other"]);
    folder.write("repo/kept", "other\n");
    folder.commit("repo");
    folder.git("repo", &["checkout", "-q", "main"]);
    folder.write("repo/kept", "main\n");
    folder.commit("repo");
    folder.git(
        "repo",
        &["push", "-q", "origin", "other", "HEAD:refs/heads/new"],
    );
    assert_eq!(folder.found("repo"), NOTHING);

    assert!(!folder.try_git("repo", &["merge", "other"]).status.success());
    folder.write("repo/announced", "");
    folder.git("repo", &["add", "--intent-to-add", "announced"]);
    // Whatever the files are like now.
    folder.write("repo/kept", "main\n");
    assert_eq!(
        folder.found("repo"),
        only("repo", [Uncommitted { files: 2 }])
    );

    folder.git("repo", &["reset", "-q", "--hard"]);
    folder.git("repo", &["rm", "-q", "--cached", "docs/guide"]);
    folder.write("repo/kept", "changed");
    fs::set_permissions(folder.root.join("repo/docs"), Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        folder.found("repo"),
        only("repo", [Uncommitted { files: 2 }, Untracked { files: 1 }])
    );
}

#[test]
fn changes_that_git_put_away_for_a_rebase_count() {
    let folder = Folder::new();
    folder.clean("repo");
    folder.write("repo/kept", "topic");
    folder.commit("repo");
    folder.git("repo", &["push", "-q", "origin", "HEAD:refs/heads/new"]);
    folder.write("repo/docs/guide", "changed");
    let rebase = ["rebase", "--autostash", "--exec", "exit 1", "HEAD~1"];
    assert!(!folder.try_git("repo", &rebase).status.success());
    assert_eq!(folder.git("repo", &["status", "--short"]), "");

    // Git keeps such changes as two commits.
    assert_eq!(folder.found("repo"), only("repo", [on_no_branch(2)]));
}

#[test]
fn only_changed_content_counts_as_a_change() {
    let folder = Folder::new();
    folder.clean("repo");
    folder.write("repo/run", "#!/bin/sh");
    symlink("kept", folder.root.join("repo/link")).unwrap();
    folder.commit("repo");
    folder.git("repo", &["push", "-q", "origin", "HEAD:refs/heads/new"]);
    // As a backup or another Mac would leave it.
    let copied = Command::new("/bin/cp")
        .args(["-R", "repo", "copy"])
        .current_dir(&folder.root)
        .status();
    assert!(copied.unwrap().success());
    assert_eq!(folder.found("copy"), NOTHING);

    fs::remove_file(folder.root.join("copy/link")).unwrap();
    symlink("docs", folder.root.join("copy/link")).unwrap();
    let run = folder.root.join("copy/run");
    fs::set_permissions(run, Permissions::from_mode(0o755)).unwrap();
    // A folder that became a link isn't followed.
    fs::rename(folder.root.join("copy/docs"), folder.root.join("docs")).unwrap();
    symlink("../docs", folder.root.join("copy/docs")).unwrap();
    assert_eq!(
        folder.found("copy"),
        only("copy", [Uncommitted { files: 3 }, Untracked { files: 1 }])
    );
}

#[test]
fn ignored_files_count_unless_they_are_reclaimable() {
    let folder = Folder::new();
    folder.clean("repo");
    folder.write(
        "repo/.gitignore",
        "node_modules\ntarget\n.env*\nlocal\nbuild\nempty\n",
    );
    folder.write("repo/package.json", "{}");
    folder.write("repo/web/package.json", "{}");
    folder.commit("repo");
    folder.git("repo", &["push", "-q", "origin", "HEAD:refs/heads/new"]);
    folder.write("repo/node_modules/pad/index.js", "");
    folder.write("repo/node_modules/pad/.env", "");
    folder.write("repo/web/node_modules/pad/index.js", "");
    folder.write("repo/web/.DS_Store", "");
    fs::create_dir_all(folder.root.join("repo/empty/inside")).unwrap();
    assert_eq!(folder.found("repo"), NOTHING);
    for item in ["repo/node_modules", "repo/node_modules/pad", "repo/web"] {
        assert_eq!(folder.found(item), NOTHING, "{item}");
    }

    // Only the name of one, which anyone's folder can have.
    folder.write("repo/target/notes", "");
    folder.write("repo/web/.env.local", "SECRET=1");
    folder.write("repo/local/deep/.env", "");
    folder.write("repo/local/deep/notes", "");
    folder.write("repo/build/package.json", "{}");
    folder.write("repo/build/node_modules/pad/index.js", "");
    folder.write("repo/build/deep/.env", "");
    let names = [
        "build/deep",
        "build/package.json",
        "local",
        "target",
        "web/.env.local",
    ];
    assert_eq!(folder.found("repo"), only("repo", [ignored(&names)]));
    assert_eq!(
        folder.found("repo/web"),
        only("repo", [ignored(&["web/.env.local"])])
    );
}

#[test]
fn of_many_ignored_files_only_some_are_named() {
    let folder = Folder::new();
    folder.clean("repo");
    folder.write("repo/.git/info/exclude", "*.log\n");
    for number in 0..130 {
        folder.write(&format!("repo/{number:03}.log"), "");
    }

    let found = folder.found("repo");

    let [(_, Ignored { names, more: 30 })] = &found[..] else {
        panic!("{found:?}");
    };
    assert_eq!(names.len(), 100);
    assert_eq!(names[0], Path::new("000.log"));
    assert_eq!(found, folder.found("repo"), "the same each time");
}

#[test]
fn any_name_is_fine() {
    let folder = Folder::new();
    folder.clean("repo");
    // In the form that the Finder uses for an accent, unlike git.
    let names = [
        "cafe\u{301}/menu",
        "Icon\r",
        ":(top)a",
        "-n",
        "a\nb",
        "\"q\"",
        "tab\t\\",
    ];
    for name in names {
        folder.write(&format!("repo/{name}"), "1");
    }
    folder.write("repo/.gitignore", "*.log\n");
    folder.commit("repo");
    folder.git("repo", &["push", "-q", "origin", "HEAD:refs/heads/new"]);
    assert_eq!(folder.found("repo"), NOTHING);
    assert_eq!(folder.found("repo/cafe\u{301}"), NOTHING);

    folder.write("repo/cafe\u{301}/menu", "2");
    assert_eq!(
        folder.found("repo/cafe\u{301}"),
        only("repo", [Uncommitted { files: 1 }])
    );
    let logs = names.map(|name| format!("{name}.log"));
    for name in &logs {
        folder.write(&format!("repo/{name}"), "");
        folder.write(&format!("repo/{name}.new"), "");
    }
    let mut logs: Vec<_> = logs.iter().map(String::as_str).collect();
    logs.sort_unstable();
    assert_eq!(
        folder.found("repo"),
        only(
            "repo",
            [
                Uncommitted { files: 1 },
                Untracked { files: 7 },
                ignored(&logs)
            ]
        )
    );
}

#[test]
fn unusual_repos_are_understood() {
    let folder = Folder::new();
    folder.clean("repo");
    folder.git("", &["clone", "-q", "--shared", "repo", "shared"]);
    let from = format!("file://{}", folder.root.join("repo").display());
    folder.git("repo", &["commit", "-q", "--allow-empty", "-m", "Second"]);
    folder.git("", &["clone", "-q", "--depth=1", &from, "shallow"]);
    folder.git("", &["init", "-q", "--object-format=sha256", "sha256"]);
    folder.write("sha256/file", "");
    folder.commit("sha256");
    folder.write("sha256/file", "changed");

    assert_eq!(folder.found("shared"), NOTHING);
    assert_eq!(folder.found("shallow"), NOTHING);
    assert_eq!(
        folder.found("sha256"),
        only(
            "sha256",
            [Uncommitted { files: 1 }, unpushed("main", 1), NoRemote]
        )
    );
}

#[test]
fn a_repo_that_is_not_understood_is_never_clean() {
    type Damage = fn(&Folder);
    let damages: [(&str, Damage); 18] = [
        ("no HEAD", |folder| folder.remove("repo/.git/HEAD")),
        ("a strange HEAD", |folder| {
            folder.write("repo/.git/HEAD", "?")
        }),
        ("a cut index", |folder| {
            let path = folder.root.join("repo/.git/index");
            let index = fs::read(&path).unwrap();
            fs::write(path, &index[..index.len() / 2]).unwrap();
        }),
        ("a split index", |folder| {
            folder.git("repo", &["update-index", "--split-index"]);
        }),
        ("an empty ref", |folder| {
            folder.write("repo/.git/refs/heads/crashed", "");
        }),
        ("a ref to nothing", |folder| {
            folder.write("repo/.git/refs/heads/lost", &"1".repeat(40));
        }),
        ("strange packed refs", |folder| {
            folder.write("repo/.git/packed-refs", "nonsense\n");
        }),
        ("a tag of a file", |folder| {
            folder.git("repo", &["tag", "file", "HEAD:kept"]);
        }),
        ("strange settings", |folder| {
            folder.write("repo/.git/config", "[remote");
        }),
        ("an unknown format", |folder| {
            folder.git("repo", &["config", "core.repositoryFormatVersion", "2"]);
        }),
        ("an unknown extension", |folder| {
            folder.git("repo", &["config", "extensions.future", "1"]);
        }),
        ("no HEAD without a working folder", |folder| {
            fs::rename(folder.root.join("repo/.git"), folder.root.join("moved")).unwrap();
            fs::remove_dir_all(folder.root.join("repo")).unwrap();
            fs::rename(folder.root.join("moved"), folder.root.join("repo")).unwrap();
            folder.remove("repo/HEAD");
        }),
        ("no objects", |folder| {
            fs::remove_dir_all(folder.root.join("repo/.git/objects")).unwrap();
        }),
        ("lost objects", |folder| {
            fs::remove_dir_all(folder.root.join("repo/.git/objects")).unwrap();
            fs::create_dir(folder.root.join("repo/.git/objects")).unwrap();
        }),
        ("a missing lender", |folder| {
            folder.write("repo/.git/objects/info/alternates", "/nowhere\n");
        }),
        ("nothing in .git", |folder| {
            fs::remove_dir_all(folder.root.join("repo/.git")).unwrap();
            fs::create_dir(folder.root.join("repo/.git")).unwrap();
        }),
        ("a .git file to nowhere", |folder| {
            fs::rename(folder.root.join("repo/.git"), folder.root.join("moved")).unwrap();
            folder.write("repo/.git", "gitdir: ../gone\n");
        }),
        ("a .git link", |folder| {
            fs::rename(folder.root.join("repo/.git"), folder.root.join("moved")).unwrap();
            symlink("../moved", folder.root.join("repo/.git")).unwrap();
        }),
    ];
    for (name, damage) in damages {
        let folder = Folder::new();
        folder.clean("repo");
        assert_eq!(folder.found("repo"), NOTHING);
        damage(&folder);
        for item in ["repo", ""] {
            let found = folder.found(item);
            assert!(
                found.contains(&("repo".into(), Unchecked)),
                "{name}: {found:?}"
            );
        }
    }
}

#[test]
fn a_new_way_to_store_refs_is_not_understood() {
    let folder = Folder::new();
    folder.git("", &["init", "-q", "repo"]);
    assert_eq!(folder.found("repo"), only("repo", [NoRemote]));

    // As `git init --ref-format=reftable` leaves it, which older versions of
    // git don't know.
    folder.git("repo", &["config", "core.repositoryformatversion", "1"]);
    folder.git("repo", &["config", "extensions.refstorage", "reftable"]);
    folder.write("repo/.git/HEAD", "ref: refs/heads/.invalid\n");
    folder.write("repo/.git/reftable/tables.list", "");

    assert_eq!(folder.found("repo"), only("repo", [Unchecked]));
}

#[test]
fn what_can_not_be_read_may_hold_work() {
    let folder = Folder::new();
    folder.clean("repo");
    folder.write("plain/closed/file", "");
    folder.write("repo/closed/file", "");
    let set = |path: &str, mode| {
        fs::set_permissions(folder.root.join(path), Permissions::from_mode(mode)).unwrap();
    };
    set("plain/closed", 0);
    set("repo/closed", 0);
    let plain = folder.found("plain");
    let repo = folder.found("repo");
    set("plain/closed", 0o755);
    set("repo/closed", 0o755);
    assert_eq!(plain, only("plain/closed", [Unchecked]));
    assert_eq!(
        repo,
        [only("repo", [Unchecked]), only("repo/closed", [Unchecked])].concat()
    );

    folder.remove("repo/closed/file");
    set("repo/.git/refs", 0);
    let repo = folder.found("repo");
    set("repo/.git/refs", 0o755);
    assert!(repo.contains(&("repo".into(), Unchecked)), "{repo:?}");
}

#[test]
fn without_git_or_time_no_repo_is_clean() {
    let folder = Folder::new();
    folder.clean("all/repo");
    let item = folder.root.join("all");
    let mac = &folder.pretend.mac;
    let real = RealPrograms {
        limit: Duration::from_secs(30),
    };
    let check = |programs: &dyn Programs, change: fn(&mut Means)| {
        let mut means = Means::of_this_mac();
        change(&mut means);
        folder.relative(warnings_with(&item, mac, programs, &means))
    };
    let unchecked = only("all/repo", [Unchecked]);

    assert_eq!(check(&real, |_| {}), NOTHING);
    assert_eq!(check(&real, |means| means.git = None), unchecked);
    assert_eq!(check(&real, |means| means.temp = None), unchecked);
    // Found, but it can't be started.
    assert_eq!(check(&PretendPrograms::default(), |_| {}), unchecked);
    let slow = RealPrograms {
        limit: Duration::ZERO,
    };
    assert_eq!(check(&slow, |_| {}), unchecked);
    let nothing_seen = only("all", [Unchecked]);
    let late = check(&real, |means| means.time = Duration::ZERO);
    assert_eq!(late, nothing_seen);
}

#[test]
fn a_check_leaves_the_folder_for_temporary_files_alone_if_that_is_the_item() {
    let folder = Folder::new();
    folder.clean("temp/repo");
    let real = RealPrograms {
        limit: Duration::from_secs(30),
    };
    let item = folder.root.join("temp");
    let means = Means {
        temp: Some(item.clone()),
        ..Means::of_this_mac()
    };
    let before = folder.snapshot();

    let found = warnings_with(&item, &folder.pretend.mac, &real, &means);

    assert_eq!(folder.relative(found), only("temp/repo", [Unchecked]));
    assert_eq!(folder.snapshot(), before);
}

#[test]
fn apples_stand_in_for_git_is_never_started() {
    // It would ask the user to install the Command Line Tools.
    let git = stand_in::find().unwrap();
    assert_ne!(git, Path::new("/usr/bin/git"));
    let folder = Folder::new();
    folder.clean("repo");
    folder.found_with("repo", &folder.pretend.programs);

    let recorded = folder.pretend.programs.recorded();

    assert!(!recorded.is_empty());
    let started = format!(" {} ", git.display());
    assert!(recorded.iter().all(|command| command.contains(&started)));
}

#[test]
fn nothing_is_downloaded_to_check_a_repo() {
    let folder = Folder::new();
    folder.clean("repo");
    folder.write("repo/unchanged", "in the cloud");
    folder.commit("repo");
    folder.git("repo", &["push", "-q", "origin", "HEAD:refs/heads/new"]);
    let item = folder.root.join("repo");
    let check = |is_cloud_only| {
        let real = RealPrograms {
            limit: Duration::from_secs(30),
        };
        let means = Means {
            is_cloud_only,
            ..Means::of_this_mac()
        };
        let found = warnings_with(&item, &folder.pretend.mac, &real, &means);
        folder.relative(found)
    };
    // Tests can't make files that really are, so their size says it.
    let cloud_only = |stat: &Stat| stat.st_size == 12;
    assert_eq!(check(cloud_only), NOTHING, "known without reading it");

    let now = fs::File::options()
        .append(true)
        .open(item.join("unchanged"));
    now.unwrap()
        .set_modified(std::time::SystemTime::now())
        .unwrap();
    assert_eq!(check(cloud_only), only("repo", [Unchecked]));

    // Any part of the repo itself.
    let objects = |stat: &Stat| stat.st_mode & 0o777 == 0o444;
    assert_eq!(check(objects), only("repo", [Unchecked]));
}

#[test]
fn other_disks_are_not_entered() {
    let mut folder = Folder::new();
    folder.clean("repo");
    folder.clean("repo/disk/other");
    folder.write("repo/disk/other/new", "");
    folder.write("repo/.git/info/exclude", "disk\n");
    folder
        .pretend
        .attach("work/repo/disk", "/dev/disk9s1", "exfat", true);

    assert_eq!(
        folder.found("repo"),
        [only("repo", [Unchecked]), only("repo/disk", [Unchecked])].concat()
    );
}

/// Makes a repo in which every setting that can start a program does. Each
/// leaves a file in `traps`.
fn with_traps() -> Folder {
    let folder = with_submodule();
    fs::create_dir(folder.root.join("traps")).unwrap();
    let trap = |name: &str| {
        let mark = folder.root.join("traps").join(name);
        let path = folder.root.join(format!("programs/{name}"));
        folder.write(
            &format!("programs/{name}"),
            &format!("#!/bin/sh\n/usr/bin/touch '{}'\nexit 1\n", mark.display()),
        );
        fs::set_permissions(&path, Permissions::from_mode(0o755)).unwrap();
        path.to_str().unwrap().to_owned()
    };
    let mut settings = String::new();
    for (section, name) in [
        ("core", "fsmonitor"),
        ("core", "pager"),
        ("core", "editor"),
        ("core", "sshCommand"),
        ("core", "askPass"),
        ("core", "gitProxy"),
        ("core", "alternateRefsCommand"),
        ("filter \"trap\"", "clean"),
        ("filter \"trap\"", "smudge"),
        ("filter \"long\"", "process"),
        ("diff", "external"),
        ("diff \"trap\"", "command"),
        ("diff \"trap\"", "textconv"),
        ("merge \"trap\"", "driver"),
        ("credential", "helper"),
        ("gpg", "program"),
        ("uploadpack", "packObjectsHook"),
        ("pager", "status"),
        ("remote \"origin\"", "uploadpack"),
    ] {
        let program = trap(name);
        settings += &format!("[{section}]\n{name} = {program}\n");
    }
    for command in [
        "config",
        "rev-list",
        "ls-tree",
        "hash-object",
        "check-ignore",
    ] {
        settings += &format!("[alias]\n{command} = !{}\n", trap("alias"));
    }
    settings += &format!("[submodule \"part\"]\nupdate = !{}\n", trap("update"));
    settings += "[filter \"trap\"]\nrequired = true\n[status]\nsubmoduleSummary = true\n";
    // Through another file as well.
    folder.write("included", &settings);
    let included = folder.root.join("included");
    let include = format!("[include]\npath = {}\n", included.display());
    for config in ["repo/.git/config", "repo/.git/modules/part/config"] {
        let path = folder.root.join(config);
        let own = fs::read_to_string(&path).unwrap();
        fs::write(&path, own + &settings + &include).unwrap();
    }
    for hook in [
        "post-index-change",
        "reference-transaction",
        "pre-auto-gc",
        "post-checkout",
    ] {
        fs::copy(trap(hook), folder.root.join("repo/.git/hooks").join(hook)).unwrap();
    }
    let home = folder.pretend.root.join("Users/sam/.gitconfig");
    fs::write(home, settings + &include).unwrap();
    folder.write(
        "repo/.gitattributes",
        "* filter=trap diff=trap merge=trap\ndocs/* filter=long\n",
    );
    folder.write("repo/kept", "changed");
    folder.write("repo/docs/guide", "changed");
    folder.write("repo/part/kept", "changed");
    folder
}

fn traps(folder: &Folder) -> Vec<String> {
    let traps = folder.root.join("traps").read_dir().unwrap();
    let names = traps.map(|entry| entry.unwrap().file_name().into_string().unwrap());
    names.collect()
}

#[test]
fn nothing_a_repo_says_starts_a_program_or_changes_it() {
    let folder = with_traps();
    let before = folder.snapshot();

    let found = folder.found("repo");

    assert_eq!(folder.snapshot(), before);
    assert_eq!(traps(&folder), [""; 0]);
    assert_eq!(
        found,
        [
            only("repo", [Uncommitted { files: 2 }, Untracked { files: 1 }]),
            only("repo/part", [Uncommitted { files: 1 }])
        ]
        .concat()
    );

    // The traps do work, for anyone who runs git in there.
    // `status` runs a filter only to compare a file of the same length as the
    // one in the index. Otherwise it takes one that was written in the same
    // second as the index, which happens only by chance.
    folder.write("repo/kept", "KEPT\n");
    folder.try_git("repo", &["status"]);
    folder.try_git("repo", &["add", "docs"]);
    let without_filters = ["-c", "filter.trap.clean=cat", "-c", "filter.long.process="];
    let diff = [&without_filters[..], &["diff", "HEAD~1", "HEAD"]].concat();
    folder.try_git("repo", &diff);
    let add = [&without_filters[..], &["add", "kept"]].concat();
    folder.try_git("repo", &add);
    folder.try_git("repo", &["fetch"]);
    let sprung = traps(&folder);
    for name in [
        "fsmonitor",
        "clean",
        "process",
        "command",
        "uploadpack",
        "post-index-change",
    ] {
        assert!(sprung.iter().any(|trap| trap == name), "{name}: {sprung:?}");
    }
}

/// Runs only as a part of the next test, in an environment full of traps.
#[test]
fn check_in_the_folder_that_a_variable_names() {
    let Some(root) = std::env::var_os("KSPACE_TEST_ROOT") else {
        return;
    };
    let item = Path::new(&root).join("repo");
    let mac = crate::mac::tests::bare(Path::new(&root));
    let programs = RealPrograms {
        limit: Duration::from_secs(30),
    };
    let found = warnings(&item, &mac, &programs);
    assert_eq!(found.len(), 3, "{found:?}");
    assert!(!found.contains(&Warning::UnsavedWork {
        repo: item,
        work: Unchecked
    }));
}

#[test]
fn no_variable_starts_a_program_or_misleads_git() {
    let folder = with_traps();
    let program = |name: &str| folder.root.join("programs").join(name);
    let traced = folder.root.join("traps/trace");
    let before = folder.snapshot();

    let status = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "unsaved::tests::check_in_the_folder_that_a_variable_names",
        ])
        .env("KSPACE_TEST_ROOT", &folder.root)
        .env("GIT_EXTERNAL_DIFF", program("external"))
        .env("GIT_PAGER", program("pager"))
        .env("GIT_SSH_COMMAND", program("sshCommand"))
        .env("GIT_ASKPASS", program("askPass"))
        .env("GIT_CONFIG_GLOBAL", folder.root.join("included"))
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "core.fsmonitor")
        .env("GIT_CONFIG_VALUE_0", program("fsmonitor"))
        .env("GIT_TRACE", &traced)
        .env("GIT_TRACE2_EVENT", &traced)
        .env("GIT_DIR", "/nowhere")
        .env("GIT_INDEX_FILE", "/nowhere")
        .env("GIT_EXEC_PATH", folder.root.join("programs"))
        .env("GIT_CEILING_DIRECTORIES", &folder.root)
        .output()
        .unwrap();

    let printed = String::from_utf8_lossy(&status.stdout);
    assert!(status.status.success(), "{printed}");
    assert!(printed.contains("1 passed"), "{printed}");
    assert_eq!(folder.snapshot(), before);
}

#[test]
fn missing_objects_are_not_fetched() {
    let folder = Folder::new();
    folder.clean("repo");
    let remote = folder.root.join("remotes/repo");
    folder.git(
        "remotes/repo",
        &["config", "uploadpack.allowFilter", "true"],
    );
    let from = format!("file://{}", remote.display());
    let clone = [
        "clone",
        "-q",
        "--no-checkout",
        "--filter=tree:0",
        &from,
        "partial",
    ];
    folder.git("", &clone);
    let before = folder.snapshot();

    let found = folder.found("partial");

    assert_eq!(found, only("partial", [Unchecked]));
    assert_eq!(folder.snapshot(), before);
    // Git itself would fetch them.
    folder.git("partial", &["ls-tree", "-r", "HEAD"]);
    assert_ne!(folder.snapshot(), before);
}

#[test]
fn nothing_is_left_behind() {
    // Other tests make some at the same time, so only this one's count.
    let folder = Folder::new();
    folder.clean("repo");
    folder.found_with("repo", &folder.pretend.programs);
    let recorded = folder.pretend.programs.recorded();
    let stand_in = recorded[0].split(" GIT_DIR=").nth(1).unwrap();
    let stand_in = Path::new(stand_in.split(' ').next().unwrap());

    assert!(stand_in.is_absolute());
    assert!(!stand_in.starts_with(&folder.root));
    assert!(!stand_in.exists());
}
