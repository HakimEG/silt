//! Folders that aren't git repositories (ADR 0147): recorded through a git
//! directory of Silt's own, continued on another machine, and kept once the
//! person makes the folder a repository.

mod common;

use std::fs;
use std::path::{Path, PathBuf};

use common::{Machine, Server, canonical, eventually, git, origin};

/// Fields drop in order: the machines stop their daemons before the
/// directories holding their sockets go away.
struct World {
    laptop: Machine,
    home: Machine,
    server: Server,
    folder: PathBuf,
    _root: tempfile::TempDir,
}

fn world() -> World {
    let root = common::temp_root("silt-folders");
    let origin = origin(root.path());
    let server = Server::start(&root.path().join("server"));
    let laptop = Machine::new(root.path(), "laptop", &origin, &server);
    let home = Machine::new(root.path(), "home", &origin, &server);
    let folder = root.path().join("photos");
    fs::create_dir_all(folder.join("node_modules/left-pad")).expect("mkdir");
    fs::write(folder.join("node_modules/left-pad/index.js"), "module.exports = 1\n").expect("write");
    fs::write(folder.join("rename.py"), "print('rename')\n").expect("write");
    World { laptop, home, server, folder: canonical(&folder), _root: root }
}

fn in_folder(machine: &Machine, folder: &Path, args: &[&str]) -> std::process::Output {
    let output = machine.command(args, &[]).current_dir(folder).output().expect("silt runs");
    assert!(
        output.status.success(),
        "silt {args:?} failed: {}\ndaemon.log:\n{}",
        String::from_utf8_lossy(&output.stderr),
        machine.daemon_log()
    );
    output
}

fn threads_in(machine: &Machine, project: &str) -> Vec<String> {
    let threads = machine.web("GET", "/api/threads", None);
    threads
        .as_array()
        .expect("threads")
        .iter()
        .filter(|listed| listed["repo"] == project)
        .filter_map(|listed| listed["id"].as_str().map(str::to_owned))
        .collect()
}

#[test]
fn a_folder_without_git_is_recorded_continued_and_kept_through_git_init() {
    let world = world();
    let (laptop, home, folder) = (&world.laptop, &world.home, &world.folder);
    let project = silt_git::normalize_remote(&folder.to_string_lossy());

    let ran = in_folder(laptop, folder, &["claude"]);
    assert!(String::from_utf8_lossy(&ran.stderr).contains("Silt records it without adding a .git"));
    assert!(!folder.join(".git").exists(), "the folder gets no .git");
    let made: Vec<String> = fs::read_dir(laptop.silt_home.join("folders"))
        .expect("Silt's git directories")
        .map(|entry| entry.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    assert!(made.len() == 1 && made[0].starts_with("photos-"), "{made:?}");

    let threads = threads_in(laptop, &project);
    assert_eq!(threads.len(), 1, "recorded in the folder's project");
    let thread = threads[0].clone();
    let show = laptop.stdout(&["show", &thread]);
    assert!(show.contains("src/main.rs"), "the agent's edit: {show}");
    assert!(!show.contains("node_modules"), "left out by default: {show}");
    assert!(laptop.web("GET", "/api/projects", None).to_string().contains(&project), "a project to start threads in");

    let isolated = laptop.command(&["claude", "--isolated"], &[]).current_dir(folder).output().expect("silt runs");
    assert!(!isolated.status.success());
    assert!(String::from_utf8_lossy(&isolated.stderr).contains("threads work in the folder itself"));

    // Like any project without a remote, its threads stay here until its home is a server (ADR 0053).
    assert!(laptop.stdout(&["log"]).contains("this machine only"), "{}", laptop.stdout(&["log"]));
    let moved = serde_json::json!({"repo": project, "home": world.server.url});
    laptop.web("PUT", "/api/projects/home", Some(moved));
    // Another machine continues it in the same folder, recorded its own way.
    assert!(
        eventually(|| home.try_stdout(&["show", &thread]).contains("src/main.rs")),
        "the thread and its history reach the other machine"
    );
    let resumed = in_folder(home, folder, &["resume", &thread]);
    assert!(
        String::from_utf8_lossy(&resumed.stderr).contains(&folder.to_string_lossy().into_owned()),
        "{}",
        String::from_utf8_lossy(&resumed.stderr)
    );
    assert!(fs::read_dir(home.silt_home.join("folders")).expect("its own git directory").count() == 1);

    // The person makes it a repository: what was recorded stays, and more goes on.
    git(folder, &["init", "-q"]);
    in_folder(laptop, folder, &["claude"]);
    let listed = laptop.web("GET", "/api/threads", None);
    let recorded_here = listed
        .as_array()
        .expect("threads")
        .iter()
        .filter(|listed| listed["repo"] == project && listed["location"] == "here" && listed["id"] != thread.as_str())
        .count();
    assert_eq!(recorded_here, 1, "the new thread is in the same project, which is the folder's: {listed}");
    let repo = silt_git::Repo::discover(folder).expect("a repository");
    assert!(!repo.is_folder());
    assert!(repo.has_commit(first_commit(laptop, folder)), "the first commit was carried over");
    assert!(laptop.stdout(&["show", &thread]).contains("src/main.rs"), "nothing recorded is lost");
}

/// The first commit of the folder's git directory on `machine`.
fn first_commit(machine: &Machine, folder: &Path) -> silt_types::GitOid {
    let git_dir = silt_git::folder_git_dir(&canonical(&machine.silt_home.join("folders")), folder);
    let head = fs::read_to_string(git_dir.join("refs/heads/main")).expect("main");
    head.trim().parse().expect("a commit")
}

#[test]
fn silt_project_home_gives_a_folder_without_git_a_server_home() {
    let world = world();
    let (laptop, home, folder) = (&world.laptop, &world.home, &world.folder);
    let project = silt_git::normalize_remote(&folder.to_string_lossy());

    let unrecorded =
        laptop.command(&["project", "home", &world.server.url], &[]).current_dir(folder).output().expect("silt runs");
    assert!(!unrecorded.status.success());
    assert!(String::from_utf8_lossy(&unrecorded.stderr).contains("start a thread here first"));

    in_folder(laptop, folder, &["claude"]);
    let thread = threads_in(laptop, &project).pop().expect("recorded in the folder's project");
    let named = laptop.command(&["project", "set", "--name", "Photos"], &[]).current_dir(folder).output().expect("silt runs");
    assert!(!named.status.success());
    assert!(
        String::from_utf8_lossy(&named.stderr).contains("give it a server home first"),
        "{}",
        String::from_utf8_lossy(&named.stderr)
    );

    let moved = in_folder(laptop, folder, &["project", "home", &world.server.url]);
    let said = String::from_utf8_lossy(&moved.stdout);
    assert!(said.contains(&format!("new threads of {project} sync with {}", world.server.url)), "{said}");
    assert!(eventually(|| home.try_stdout(&["show", &thread]).contains("src/main.rs")), "the thread reaches the other machine");
}
