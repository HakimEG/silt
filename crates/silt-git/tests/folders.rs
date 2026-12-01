use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use silt_git::{GitError, Repo, folder_git_dir};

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

/// A folder without git, and a data dir's `folders` apart from it.
struct World {
    _dir: tempfile::TempDir,
    folder: PathBuf,
    folders: PathBuf,
}

fn world() -> World {
    let dir = tempfile::tempdir().expect("temp dir");
    let base = silt_os::canonicalize(dir.path()).expect("canonical");
    let folder = base.join("photos");
    fs::create_dir_all(folder.join("2026/trip")).expect("mkdir");
    fs::write(folder.join("rename.py"), "print('hi')\n").expect("write");
    fs::write(folder.join("2026/trip/notes.md"), "# Trip\n").expect("write");
    for ignored in ["node_modules/left-pad", "target/debug", "Library/cache", ".hg", "__pycache__"] {
        fs::create_dir_all(folder.join(ignored)).expect("mkdir");
        fs::write(folder.join(ignored).join("file"), "x").expect("write");
    }
    fs::write(folder.join(".gitignore"), "*.log\n").expect("write");
    fs::write(folder.join("debug.log"), "noise").expect("write");
    World { _dir: dir, folder, folders: base.join("data").join("folders") }
}

#[test]
fn a_folder_is_recorded_without_a_git_of_its_own() {
    let world = world();
    let made = Repo::init_folder(&world.folder, &world.folders).expect("recorded");
    assert!(made.is_folder());
    assert!(!world.folder.join(".git").exists(), "the folder gets no .git");
    assert!(made.git_dir().starts_with(&world.folders));
    assert!(made.git_dir().file_name().expect("named").to_string_lossy().starts_with("photos-"));

    let repo = Repo::discover_in(&world.folder.join("2026/trip"), &world.folders).expect("found from inside");
    assert!(repo.is_folder());
    assert_eq!(repo.root(), world.folder);
    assert_eq!(repo.head_branch().expect("branch").as_deref(), Some("main"));
    assert_eq!(repo.project().expect("project"), silt_git::normalize_remote(&world.folder.to_string_lossy()));
    assert!(!repo.is_chat());

    let chat = tempfile::tempdir().expect("temp dir");
    let chat = Repo::init_chat(&chat.path().join("chat")).expect("chat");
    assert_eq!(repo.head_commit().expect("head"), chat.head_commit().expect("head"), "a chat's first commit");
    assert!(repo.files_at(repo.head_commit().expect("head").expect("a commit")).expect("tree").is_empty());

    let files = repo.worktree_files().expect("listed");
    assert_eq!(files, [".gitignore", "2026/trip/notes.md", "rename.py"], "default excludes and .gitignore apply");
    repo.keep_walks();
    assert_eq!(repo.worktree_files().expect("walked"), files, "walked in process alike");
    assert_eq!(repo.ignored(&["debug.log".into(), "target/debug/file".into()]).expect("checked").len(), 2);

    let mut filters = repo.filters().expect("filters");
    assert_eq!(filters.to_git("rename.py", b"print('hi')\n").expect("clean"), b"print('hi')\n");

    assert!(Repo::discover_in(world.folder.parent().expect("parent"), &world.folders).is_err(), "only inside it");
    let again = Repo::init_folder(&world.folder, &world.folders).expect("the same one");
    assert_eq!(again.git_dir(), made.git_dir());
}

#[test]
fn a_watch_of_a_folder_leaves_out_what_its_excludes_do() {
    let world = world();
    let repo = Repo::init_folder(&world.folder, &world.folders).expect("recorded");
    let skipped = repo.dirs_to_skip(&world.folder, &world.folder).expect("dirs");
    let mut names: Vec<&str> =
        skipped.iter().map(|path| path.strip_prefix(&world.folder).expect("under").to_str().expect("utf-8")).collect();
    names.sort_unstable();
    assert_eq!(names, [".hg", "Library", "__pycache__", "node_modules", "target"]);
    let written = [world.folder.join("node_modules/left-pad/new.js"), world.folder.join("2026/trip/more.md")];
    assert_eq!(repo.skipped_among(&world.folder, &written).expect("skipped"), [world.folder.join("node_modules")]);

    let before = repo.watch_rules_stamp();
    std::thread::sleep(std::time::Duration::from_millis(20));
    let mut text = fs::read_to_string(repo.excludes_file()).expect("excludes");
    text.push_str("2026/\n");
    fs::write(repo.excludes_file(), text).expect("edited");
    assert_ne!(repo.watch_rules_stamp(), before, "editing the excludes is noticed");
}

#[test]
fn its_exclude_file_is_the_persons_to_edit() {
    let world = world();
    let repo = Repo::init_folder(&world.folder, &world.folders).expect("recorded");
    let excludes = repo.excludes_file();
    let mut text = fs::read_to_string(&excludes).expect("excludes");
    assert!(text.contains("node_modules/") && text.contains("DerivedDataCache/"));
    text.push_str("2026/\n");
    fs::write(&excludes, text).expect("edited");
    let repo = Repo::discover_in(&world.folder, &world.folders).expect("found");
    assert_eq!(repo.worktree_files().expect("listed"), [".gitignore", "rename.py"]);
}

#[test]
fn git_init_in_the_folder_takes_over_with_the_first_commit() {
    let world = world();
    let first = Repo::init_folder(&world.folder, &world.folders).expect("recorded").head_commit().expect("head");
    git(&world.folder, &["init", "-q"]);
    let repo = Repo::discover_in(&world.folder, &world.folders).expect("found");
    assert!(!repo.is_folder(), "its own repository now");
    assert_eq!(repo.head_commit().expect("head"), None, "its refs are left alone");
    assert!(repo.has_commit(first.expect("a commit")), "so what was recorded goes on from it");
    assert_eq!(repo.project().expect("project"), silt_git::normalize_remote(&world.folder.to_string_lossy()));
}

#[test]
fn a_repository_made_around_the_folder_leaves_it_recorded() {
    let world = world();
    Repo::init_folder(&world.folder, &world.folders).expect("recorded");
    git(world.folder.parent().expect("parent"), &["init", "-q"]);
    let repo = Repo::discover_in(&world.folder.join("2026"), &world.folders).expect("found");
    assert!(repo.is_folder());
    assert_eq!(repo.root(), world.folder);
}

#[test]
fn a_folder_has_no_managed_checkouts() {
    let world = world();
    let repo = Repo::init_folder(&world.folder, &world.folders).expect("recorded");
    let head = repo.head_commit().expect("head").expect("a commit");
    assert!(matches!(repo.create_managed_checkout("t", head, None), Err(GitError::FolderOnly { .. })));
}

#[test]
fn a_git_directory_naming_another_folder_is_not_taken() {
    let world = world();
    fs::create_dir_all(&world.folders).expect("mkdir");
    let folders = silt_os::canonicalize(&world.folders).expect("canonical");
    let taken = folder_git_dir(&folders, &world.folder);
    git(&folders, &["init", "-q", "--bare", taken.to_str().expect("utf-8")]);
    git(&taken, &["config", "silt.folder", "/somewhere/else"]);
    assert!(Repo::discover_in(&world.folder, &folders).is_err());
    assert!(matches!(Repo::init_folder(&world.folder, &folders), Err(GitError::FolderRefused { .. })));
}

#[test]
fn silts_own_data_is_never_recorded() {
    let world = world();
    let inside = world.folders.parent().expect("data").to_owned();
    fs::create_dir_all(&world.folders).expect("mkdir");
    assert!(matches!(Repo::init_folder(&inside, &world.folders), Err(GitError::FolderRefused { .. })));
    assert!(matches!(Repo::init_folder(Path::new("/"), &world.folders), Err(GitError::FolderRefused { .. })));
}

#[test]
fn a_watcher_leaves_out_what_the_folder_excludes() {
    let world = world();
    Repo::init_folder(&world.folder, &world.folders).expect("recorded");
    let repo = Repo::discover_in(&world.folder, &world.folders).expect("found");
    let watched = repo.dirs_to_watch(&world.folder, &world.folder).expect("listed");
    let watched: Vec<String> =
        watched.iter().map(|dir| dir.strip_prefix(&world.folder).expect("inside").to_string_lossy().replace('\\', "/")).collect();
    assert!(watched.contains(&String::new()) && watched.contains(&"2026/trip".to_owned()), "{watched:?}");
    for excluded in ["node_modules", "target", "Library", ".hg", "__pycache__"] {
        assert!(!watched.iter().any(|dir| dir.starts_with(excluded)), "{excluded} isn't watched: {watched:?}");
    }
}
