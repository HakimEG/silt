use std::fs;
use std::path::Path;
use std::process::Command;

use silt_git::{FileMode, Repo};

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=test", "-c", "user.email=test@example.invalid"])
        .args(args)
        .status()
        .expect("git runs");
    assert!(status.success(), "git {args:?}");
}

fn repo_with_commit() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("temp dir");
    let root = dir.path();
    git(root, &["init", "-q", "-b", "main"]);
    fs::create_dir(root.join("src")).expect("mkdir");
    fs::write(root.join("src/main.rs"), "fn main() {}\n").expect("write");
    fs::write(root.join("run.sh"), "#!/bin/sh\n").expect("write");
    fs::write(root.join(".gitignore"), "target/\n*.log\n").expect("write");
    git(root, &["add", "."]);
    git(root, &["update-index", "--chmod=+x", "run.sh"]);
    git(root, &["commit", "-q", "-m", "init"]);
    git(root, &["remote", "add", "origin", "git@github.com:Urcra/silt.git"]);
    dir
}

#[test]
fn reads_head_branch_remote_and_tree() {
    let dir = repo_with_commit();
    let repo = Repo::discover(&dir.path().join("src")).expect("discovers from a subdirectory");
    assert_eq!(repo.root(), silt_os::canonicalize(dir.path()).expect("canonical"));
    assert_eq!(repo.head_branch().expect("branch").as_deref(), Some("main"));
    assert_eq!(repo.remote_url("origin").expect("remote").as_deref(), Some("git@github.com:Urcra/silt.git"));
    assert_eq!(repo.remote_url("upstream").expect("remote"), None);

    let head = repo.head_commit().expect("head").expect("has a commit");
    let mut files = repo.files_at(head).expect("tree");
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let summary: Vec<(&str, FileMode)> = files.iter().map(|f| (f.path.as_str(), f.mode)).collect();
    assert_eq!(
        summary,
        vec![(".gitignore", FileMode::Regular), ("run.sh", FileMode::Executable), ("src/main.rs", FileMode::Regular),]
    );
    let main = files.iter().find(|f| f.path == "src/main.rs").expect("main.rs");
    assert_eq!(repo.blob(main.oid).expect("blob"), b"fn main() {}\n");
}

#[test]
fn a_remote_url_is_read_before_url_rewrites() {
    let dir = repo_with_commit();
    let root = dir.path();
    git(root, &["config", "url.https://github.com/.insteadOf", "git@github.com:"]);
    git(root, &["remote", "add", "fork", "git@github.com:someone/silt.git"]);
    let repo = Repo::discover(root).expect("discovers");
    assert_eq!(repo.remote_url("origin").expect("remote").as_deref(), Some("git@github.com:Urcra/silt.git"));
    assert_eq!(repo.remote_url("fork").expect("remote").as_deref(), Some("git@github.com:someone/silt.git"));
}

#[test]
fn lists_branches_and_finds_the_commit_a_name_means() {
    let dir = repo_with_commit();
    let root = dir.path();
    git(root, &["branch", "feature"]);
    git(root, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    git(root, &["symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/main"]);
    let repo = Repo::discover(root).expect("repo");
    assert_eq!(repo.branches().expect("branches"), ["feature", "main", "origin/main"]);

    let head = repo.head_commit().expect("head");
    assert_eq!(repo.commit_of("origin/main").expect("resolves"), head);
    assert_eq!(repo.commit_of(&head.expect("commit").to_string()).expect("resolves"), head);
    assert_eq!(repo.commit_of("nowhere").expect("resolves"), None);
    assert_eq!(repo.commit_of("--all").expect("resolves"), None);
}

// macOS' file systems refuse names that aren't UTF-8.
#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn files_whose_names_are_not_utf8_are_left_out() {
    use std::os::unix::ffi::OsStrExt as _;
    let dir = repo_with_commit();
    let root = dir.path();
    fs::write(root.join(std::ffi::OsStr::from_bytes(b"caf\xe9.txt")), "latin-1\n").expect("write");
    git(root, &["add", "."]);
    git(root, &["commit", "-q", "-m", "latin-1 name"]);
    let repo = Repo::discover(root).expect("discovers");
    let head = repo.head_commit().expect("head").expect("has a commit");
    let paths: Vec<String> = repo.files_at(head).expect("tree").into_iter().map(|file| file.path).collect();
    assert_eq!(paths.len(), 3, "{paths:?}");
    assert_eq!(repo.worktree_files().expect("files"), vec![".gitignore", "run.sh", "src/main.rs"]);
}

#[test]
fn file_mode_and_case_follow_git_config() {
    let dir = repo_with_commit();
    let repo = Repo::discover(dir.path()).expect("discovers");
    // As `git init` found the file system: Windows' keeps no executable bit.
    assert_eq!(repo.tracks_file_mode(), cfg!(unix));
    git(dir.path(), &["config", "core.fileMode", "false"]);
    git(dir.path(), &["config", "core.ignoreCase", "true"]);
    let repo = Repo::discover(dir.path()).expect("discovers");
    assert!(!repo.tracks_file_mode());
    assert!(repo.ignores_case());
}

#[test]
fn unborn_repository_has_no_head_commit() {
    let dir = tempfile::tempdir().expect("temp dir");
    git(dir.path(), &["init", "-q"]);
    let repo = Repo::discover(dir.path()).expect("discovers");
    assert_eq!(repo.head_commit().expect("head"), None);
}

#[test]
fn worktree_files_include_untracked_but_not_ignored_or_deleted() {
    let dir = repo_with_commit();
    let root = dir.path();
    fs::write(root.join("notes.txt"), "untracked\n").expect("write");
    fs::write(root.join("debug.log"), "ignored\n").expect("write");
    fs::create_dir(root.join("target")).expect("mkdir");
    fs::write(root.join("target/out"), "ignored\n").expect("write");
    fs::remove_file(root.join("run.sh")).expect("delete tracked file");
    let repo = Repo::discover(root).expect("discovers");
    assert_eq!(repo.worktree_files().expect("files"), vec![".gitignore", "notes.txt", "src/main.rs"]);
    let ignored =
        repo.ignored(&["debug.log".into(), "target/out".into(), "src/main.rs".into(), "new.rs".into()]).expect("check-ignore");
    assert_eq!(ignored, ["debug.log".to_owned(), "target/out".to_owned()].into());
    assert!(repo.ignored(&["src/main.rs".into()]).expect("check-ignore").is_empty());
}

#[test]
fn filters_follow_autocrlf_and_attributes() {
    let dir = repo_with_commit();
    let root = dir.path();
    fs::write(root.join(".gitattributes"), "*.bat text eol=crlf\n").expect("write");
    let repo = Repo::discover(root).expect("discovers");
    let mut filters = repo.filters().expect("filters");
    assert_eq!(filters.to_worktree("x.bat", b"a\nb\n").expect("smudge"), b"a\r\nb\r\n");
    assert_eq!(filters.to_git("x.bat", b"a\r\nb\r\n").expect("clean"), b"a\nb\n");
    assert_eq!(filters.to_worktree("x.rs", b"a\nb\n").expect("smudge"), b"a\nb\n");
}

#[test]
fn ident_attribute_falls_back_to_git() {
    let dir = repo_with_commit();
    let root = dir.path();
    fs::write(root.join(".gitattributes"), "*.c ident\n").expect("write");
    let repo = Repo::discover(root).expect("discovers");
    let mut filters = repo.filters().expect("filters");
    let smudged = filters.to_worktree("a.c", b"/* $Id$ */\n").expect("smudge");
    let smudged = String::from_utf8(smudged).expect("utf-8");
    assert!(smudged.starts_with("/* $Id: ") && smudged.ends_with(" $ */\n"), "{smudged}");
    assert_eq!(filters.to_git("a.c", smudged.as_bytes()).expect("clean"), b"/* $Id$ */\n");
}

fn loose_objects(root: &Path) -> usize {
    fs::read_dir(root.join(".git/objects"))
        .expect("objects")
        .flatten()
        .filter(|dir| dir.file_name().len() == 2)
        .map(|dir| fs::read_dir(dir.path()).expect("fan-out").count())
        .sum()
}

#[test]
fn converting_through_git_leaves_no_objects_behind() {
    let dir = repo_with_commit();
    let root = dir.path();
    fs::write(root.join(".gitattributes"), "*.c ident\n").expect("write");
    let before = loose_objects(root);
    let repo = Repo::discover(root).expect("discovers");
    let mut filters = repo.filters().expect("filters");
    let smudged = filters.to_worktree("a.c", b"/* $Id$ */ unsaved draft\n").expect("smudge");
    filters.to_git("a.c", &smudged).expect("clean");
    assert_eq!(loose_objects(root), before);
}

#[test]
fn a_nested_attributes_file_counts_once_it_is_noticed() {
    let dir = repo_with_commit();
    let root = dir.path();
    let repo = Repo::discover(root).expect("discovers");
    let id = |repo: &Repo| repo.filters().expect("filters").to_worktree("src/a.c", b"$Id$\n").expect("smudge");
    assert_eq!(id(&repo), b"$Id$\n");
    fs::write(root.join("src/.gitattributes"), "*.c ident\n").expect("write");
    repo.attributes_changed();
    assert_ne!(id(&repo), b"$Id$\n", "expanded by git");
}

#[test]
fn filters_built_again_follow_an_attributes_file_changed_since() {
    let dir = repo_with_commit();
    let root = dir.path();
    let repo = Repo::discover(root).expect("discovers");
    let smudge = |repo: &Repo| repo.filters().expect("filters").to_worktree("x.bat", b"a\n").expect("smudge");
    assert_eq!(smudge(&repo), b"a\n");
    fs::write(root.join(".gitattributes"), "*.bat text eol=crlf\n").expect("write");
    assert_eq!(smudge(&repo), b"a\r\n", "the worktree's attributes files are read again");
    fs::write(root.join(".gitattributes"), "").expect("write");
    assert_eq!(smudge(&repo), b"a\n");
}

#[test]
fn checks_more_ignored_paths_than_a_pipe_holds() {
    let dir = tempfile::tempdir().expect("tempdir");
    let status = std::process::Command::new("git").args(["init", "-q"]).current_dir(dir.path()).status().expect("git");
    assert!(status.success());
    std::fs::write(dir.path().join(".gitignore"), "*.log\n").expect("write");
    let root = dir.path().to_owned();
    let paths: Vec<String> = (0..20_000).map(|n| format!("target/build/output-{n}.log")).collect();
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let repo = Repo::discover(&root).expect("repo");
        let _ = sender.send(repo.ignored(&paths).map(|ignored| ignored.len()));
    });
    let ignored = receiver.recv_timeout(std::time::Duration::from_secs(30)).expect("git answered");
    assert_eq!(ignored.expect("checked"), 20_000);
}

/// What git lists of the worktree: its tracked files and the untracked ones
/// it doesn't ignore, as a listing of the worktree should find them.
fn listed_by_git(root: &Path) -> Vec<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["ls-files", "-z", "--cached", "--others", "--exclude-standard"])
        .output()
        .expect("git runs");
    let mut paths: Vec<String> = output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .map(|path| String::from_utf8_lossy(path).into_owned())
        .collect();
    paths.sort();
    paths.dedup();
    paths
}

/// Makes every directory and ignore file look changed a while ago, so a
/// walk keeps what it read of them.
fn age(root: &Path) {
    let then = std::time::SystemTime::now() - std::time::Duration::from_secs(30);
    let mut pending = vec![root.to_owned()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).expect("reads") {
            let path = entry.expect("entry").path();
            if path.file_name() == Some(".git".as_ref()) {
                continue;
            }
            if path.is_dir() {
                pending.push(path);
            } else if path.file_name() == Some(".gitignore".as_ref()) {
                fs::File::options().write(true).open(&path).expect("opens").set_modified(then).expect("ages");
            }
        }
        directory(&dir).set_modified(then).expect("ages");
    }
    let exclude = root.join(".git/info/exclude");
    if exclude.exists() {
        fs::File::options().write(true).open(&exclude).expect("opens").set_modified(then).expect("ages");
    }
}

#[test]
fn the_worktree_listing_finds_the_untracked_files_git_does_as_they_change() {
    let dir = repo_with_commit();
    let root = dir.path();
    let write = |path: &str, text: &str| {
        let path = root.join(path);
        fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
        fs::write(path, text).expect("write");
    };
    write("notes.txt", "untracked\n");
    write("sub/b.txt", "untracked\n");
    write("sub/a.log", "ignored\n");
    write("sub/keep.log", "kept by a negation\n");
    write("sub/.gitignore", "skipped/\n");
    write("sub/skipped/c.txt", "in an ignored directory\n");
    write("only-ignored/d.log", "all its files are ignored\n");
    write("target/debug/out", "ignored directory\n");
    write("nested/inner/f", "another repository\n");
    git(&root.join("nested"), &["init", "-q"]);
    fs::write(root.join(".gitignore"), "target/\n*.log\n!keep.log\n").expect("write");
    let walking = Repo::discover(root).expect("discovers");
    walking.keep_walks();
    let asking_git = Repo::discover(root).expect("discovers");
    let listed = || walking.worktree_files_under("").expect("lists");
    let check = |when: &str| {
        assert_eq!(listed(), listed_by_git(root), "{when}, walked");
        assert_eq!(asking_git.worktree_files_under("").expect("lists"), listed_by_git(root), "{when}, by git");
    };

    check("at first");
    age(root);
    check("walked again with what it kept");
    check("and again");

    write("sub/deeper/new.rs", "a new file in a new directory\n");
    check("a file added");
    age(root);
    check("kept after adding");

    fs::write(root.join("sub/.gitignore"), "skipped/\nb.txt\n").expect("write");
    check("a rule added below");
    age(root);
    fs::write(root.join(".gitignore"), "target/\n*.log\n!keep.log\n*.rs\n").expect("write");
    check("a rule added above");
    age(root);

    fs::write(root.join(".git/info/exclude"), "notes.txt\n").expect("write");
    check("the repository's own excludes");
    age(root);

    git(root, &["add", "sub/keep.log"]);
    check("a file added to the index");
    fs::remove_file(root.join("sub/keep.log")).expect("removes");
    git(root, &["rm", "-q", "--cached", "sub/keep.log"]);
    check("a file removed");
    assert!(listed().contains(&"nested/".to_owned()), "another repository is listed whole");
}

/// What a walk kept, as the store holds it between processes.
type Stored = std::collections::BTreeMap<String, Vec<u8>>;

fn store(repo: &Repo, stored: &mut Stored) -> usize {
    let mut walks = repo.take_walks();
    let changes = walks.take_changes();
    repo.give_walks(walks);
    for (dir, record) in &changes {
        match record {
            Some(record) => stored.insert(dir.clone(), record.clone()),
            None => stored.remove(dir),
        };
    }
    changes.len()
}

fn restarted(root: &Path, stored: &Stored) -> Repo {
    let repo = Repo::discover(root).expect("discovers");
    repo.keep_walks();
    let mut walks = repo.take_walks();
    assert!(walks.wants_stored());
    walks.take_stored(stored.clone());
    assert!(!walks.wants_stored());
    repo.give_walks(walks);
    repo
}

#[test]
fn walks_stored_and_taken_up_by_the_next_process_find_what_changed_meanwhile() {
    let dir = repo_with_commit();
    let root = dir.path();
    let write = |path: &str, text: &str| {
        let path = root.join(path);
        fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
        fs::write(path, text).expect("write");
    };
    write("notes.txt", "untracked\n");
    write("sub/b.txt", "untracked\n");
    write("sub/deeper/c.txt", "untracked\n");
    write("sub/a.log", "ignored\n");
    write("gone/d.txt", "untracked\n");
    write("plain/e.txt", "untracked\n");
    age(root);
    let mut stored = Stored::new();
    let first = Repo::discover(root).expect("discovers");
    first.keep_walks();
    assert_eq!(first.worktree_files_under("").expect("lists"), listed_by_git(root));
    assert!(store(&first, &mut stored) > 0, "the first walk reads every directory");
    assert_eq!(first.worktree_files_under("").expect("lists"), listed_by_git(root));
    assert_eq!(store(&first, &mut stored), 0, "an unchanged tree's walk reads no directory");
    drop(first);

    let unchanged = restarted(root, &stored);
    assert_eq!(unchanged.worktree_files_under("").expect("lists"), listed_by_git(root));
    assert_eq!(store(&unchanged, &mut stored), 0, "after a restart, nothing is read again");
    drop(unchanged);

    // While no process runs.
    write("sub/deeper/new.txt", "a new file\n");
    fs::remove_dir_all(root.join("gone")).expect("removes");
    fs::write(root.join("sub/.gitignore"), "b.txt\n").expect("write");
    git(root, &["add", "notes.txt"]);
    write("plain/inner/f.txt", "becomes another repository\n");
    git(&root.join("plain/inner"), &["init", "-q"]);
    // A file added to a directory whose mtime is then put back.
    let plain = root.join("plain");
    let mtime = fs::metadata(&plain).expect("stat").modified().expect("mtime");
    write("plain/g.txt", "added under an mtime put back\n");
    directory(&plain).set_modified(mtime).expect("puts back");
    write("sub/a.log", "still ignored, changed\n");

    let after = restarted(root, &stored);
    let listed = after.worktree_files_under("").expect("lists");
    assert_eq!(listed, listed_by_git(root));
    for path in ["sub/deeper/new.txt", "plain/g.txt", "plain/inner/"] {
        assert!(listed.contains(&path.to_owned()), "{path} is found");
    }
    for path in ["gone/d.txt", "sub/b.txt"] {
        assert!(!listed.contains(&path.to_owned()), "{path} isn't");
    }
    store(&after, &mut stored);
    assert!(!stored.contains_key("gone"), "a directory gone is forgotten");

    // A record that can't be read is read again from the disk.
    let mut damaged = stored.clone();
    for record in damaged.values_mut() {
        record.truncate(3);
    }
    let after_damage = restarted(root, &damaged);
    assert_eq!(after_damage.worktree_files_under("").expect("lists"), listed_by_git(root));
}

#[test]
fn a_commit_or_an_unrelated_add_keeps_what_other_directories_held() {
    let dir = repo_with_commit();
    let root = dir.path();
    fs::create_dir_all(root.join("a")).expect("mkdir");
    fs::create_dir_all(root.join("b")).expect("mkdir");
    fs::write(root.join("a/x.txt"), "untracked\n").expect("write");
    fs::write(root.join("b/y.txt"), "untracked\n").expect("write");
    age(root);
    let repo = Repo::discover(root).expect("discovers");
    repo.keep_walks();
    let mut stored = Stored::new();
    repo.worktree_files_under("").expect("lists");
    store(&repo, &mut stored);

    git(root, &["add", "a/x.txt"]);
    // The index's own mtime is new, which no longer throws everything away.
    assert_eq!(repo.worktree_files_under("").expect("lists"), listed_by_git(root));
    let read = repo.take_walks().take_changes();
    assert_eq!(read.iter().map(|(dir, _)| dir.as_str()).collect::<Vec<_>>(), ["a"], "only the directory of what was added");
    git(root, &["commit", "-q", "-m", "a"]);
    let repo = Repo::discover(root).expect("discovers");
    repo.keep_walks();
    let mut walks = repo.take_walks();
    walks.take_stored(stored);
    repo.give_walks(walks);
    assert_eq!(repo.worktree_files_under("").expect("lists"), listed_by_git(root));
}

#[test]
fn the_commit_at_a_time_is_the_one_head_was_at() {
    let dir = repo_with_commit();
    let root = dir.path();
    let repo = Repo::discover(root).expect("discovers");
    let first = repo.head_commit().expect("head").expect("a commit");
    // The reflog is dated by the committer's date, so the second commit is
    // dated an hour on rather than waited for: the wall clock can step.
    let later = now_ms().div_euclid(1000) + 3600;
    fs::write(root.join("src/main.rs"), "fn main() { later() }\n").expect("write");
    let status = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["-c", "user.name=test", "-c", "user.email=test@example.invalid", "commit", "-q", "-am", "later"])
        .env("GIT_COMMITTER_DATE", format!("@{later} +0000"))
        .env("GIT_AUTHOR_DATE", format!("@{later} +0000"))
        .status()
        .expect("git runs");
    assert!(status.success(), "git commit");
    let second = repo.head_commit().expect("head").expect("a commit");
    assert_ne!(first, second);
    assert_eq!(repo.commit_at((later - 1800) * 1000).expect("reads"), Some(first));
    assert_eq!(repo.commit_at((later - 1) * 1000 + 999).expect("reads"), Some(first), "the second before it");
    assert_eq!(repo.commit_at(later * 1000).expect("reads"), Some(second));
    assert_eq!(repo.commit_at(0).expect("reads"), Some(second), "before any commit, HEAD's own");
}

fn now_ms() -> i64 {
    i64::try_from(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("after the epoch").as_millis())
        .expect("fits")
}

/// A directory opened to change its times: on Windows only with backup
/// semantics and the right to write its attributes.
fn directory(dir: &Path) -> fs::File {
    let mut options = fs::File::options();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        options.access_mode(FILE_WRITE_ATTRIBUTES).custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
    }
    #[cfg(not(windows))]
    options.read(true);
    options.open(dir).expect("opens")
}

#[test]
fn a_checkout_stash_or_reset_rewrites_the_worktree_and_a_commit_does_not() {
    let dir = repo_with_commit();
    let root = dir.path();
    let repo = Repo::discover(root).expect("discovers");
    git(root, &["branch", "topic"]);

    let before = repo.git_state();
    fs::write(root.join("src/main.rs"), "fn main() { run() }\n").expect("write");
    git(root, &["commit", "-q", "-am", "run"]);
    assert!(!repo.rewritten_since(&before), "a commit of the agent's own edit");

    let before = repo.git_state();
    git(root, &["checkout", "-q", "topic"]);
    assert!(repo.rewritten_since(&before), "a checkout");

    fs::write(root.join("src/main.rs"), "fn main() { wip() }\n").expect("write");
    let before = repo.git_state();
    git(root, &["stash", "-q"]);
    assert!(repo.rewritten_since(&before), "a stash");
    let before = repo.git_state();
    git(root, &["stash", "pop", "-q"]);
    assert!(repo.rewritten_since(&before), "a stash pop");

    fs::write(root.join("src/main.rs"), "fn main() { kept() }\n").expect("write");
    git(root, &["stash", "-q"]);
    let before = repo.git_state();
    git(root, &["stash", "apply", "-q"]);
    assert!(!repo.rewritten_since(&before), "an apply moves no ref");
    assert!(repo.applied_from_stash(&["src/main.rs".to_owned()]), "but writes what the stash has");
    fs::write(root.join("src/main.rs"), "fn main() { mine() }\n").expect("write");
    assert!(!repo.applied_from_stash(&["src/main.rs".to_owned()]), "an edit of the agent's own");
    git(root, &["checkout", "-q", "--", "src/main.rs"]);

    let before = repo.git_state();
    fs::write(root.join("run.sh"), "#!/bin/sh\necho\n").expect("write");
    assert!(!repo.rewritten_since(&before), "an edit");
    assert_eq!(repo.git_state().to_string().parse::<silt_git::GitState>().expect("parses"), repo.git_state());
}

#[test]
fn names_what_may_differ_from_head() {
    let dir = repo_with_commit();
    let root = dir.path();
    fs::write(root.join("a b.txt"), "one\n").expect("write");
    fs::write(root.join("kept.txt"), "kept\n").expect("write");
    fs::write(root.join("skipped.txt"), "skipped\n").expect("write");
    fs::write(root.join("assumed.txt"), "assumed\n").expect("write");
    git(root, &["add", "."]);
    git(root, &["commit", "-q", "-m", "more"]);
    fs::write(root.join("src/main.rs"), "fn main() { changed() }\n").expect("write");
    fs::write(root.join("a b.txt"), "two\n").expect("write");
    git(root, &["add", "a b.txt"]);
    fs::write(root.join("staged.txt"), "new\n").expect("write");
    git(root, &["add", "staged.txt"]);
    fs::remove_file(root.join("run.sh")).expect("remove");
    fs::write(root.join("untracked.txt"), "untracked\n").expect("write");
    git(root, &["update-index", "--skip-worktree", "skipped.txt"]);
    git(root, &["update-index", "--assume-unchanged", "assumed.txt"]);
    let repo = Repo::discover(root).expect("discovers");
    let mut differing: Vec<String> = repo.differing_from_head().expect("status").into_iter().collect();
    differing.sort();
    assert_eq!(differing, ["a b.txt", "assumed.txt", "run.sh", "skipped.txt", "src/main.rs", "staged.txt"]);
}

#[test]
fn a_blobs_id_is_gits_when_its_bytes_go_by_in_parts() {
    let dir = repo_with_commit();
    let bytes: Vec<u8> = (0..70_000u32).map(|n| (n % 251) as u8).collect();
    fs::write(dir.path().join("asset.bin"), &bytes).expect("writes");
    let output = Command::new("git").args(["hash-object", "asset.bin"]).current_dir(dir.path()).output().expect("git");
    let expected = String::from_utf8(output.stdout).expect("hex");
    let mut id = silt_git::BlobId::new(bytes.len() as u64);
    for part in bytes.chunks(4096) {
        id.update(part);
    }
    assert_eq!(id.finish().expect("an id").to_string(), expected.trim());
    let mut short = silt_git::BlobId::new(bytes.len() as u64 + 1);
    short.update(&bytes);
    assert!(short.finish().is_none(), "fewer bytes than said have no id");
}
