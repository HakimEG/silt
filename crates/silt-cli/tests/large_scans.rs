//! A scan that takes in more new files than it should names the directory they
//! came from, which can be ignored or kept from warning again (#221).

mod common;

use std::fs;

use common::{Machine, eventually, origin, replica_deltas, thread_of};
use serde_json::{Value, json};

/// The daemon's threshold of new files here, in place of 5,000, which the
/// unit tests of `large_scan` hold to without writing files.
const LIMIT: &str = "50";
/// The files [`fill`] puts in the dependency directory.
const FILLED: u64 = 60;

/// More new files than a scan takes in without warning, all in one
/// dependency directory, beside one of the project's own.
fn fill(repo: &std::path::Path) {
    for n in 0..FILLED {
        let dir = repo.join(format!("web/node_modules/pkg{}", n % 6));
        fs::create_dir_all(&dir).expect("mkdir");
        fs::write(dir.join(format!("f{n}.js")), "module.exports = {}\n").expect("write");
    }
    fs::write(repo.join("NOTES.md"), "notes\n").expect("write");
}

fn scans(machine: &Machine) -> Value {
    machine.web("GET", "/api/large-scans", None)
}

fn the_scan(machine: &Machine) -> Option<Value> {
    scans(machine)["scans"].as_array().and_then(|scans| scans.first().cloned())
}

/// A machine whose first thread's scan took in [`fill`]'s files, and the
/// warning about it.
fn warned(root: &std::path::Path) -> (Machine, Value) {
    let laptop = Machine::without_server(root, "laptop", &origin(root));
    fill(&laptop.repo);
    // The daemon keeps the warning, so it runs the capture (ADR 0018).
    laptop.silt_with(&["daemon", "start"], &[("SILT_LARGE_SCAN_FILES", LIMIT)]);
    assert_eq!(scans(&laptop)["scans"], json!([]));
    laptop.silt(&["claude"]);
    let mut found = None;
    let warned = eventually(|| {
        found = the_scan(&laptop);
        found.is_some()
    });
    assert!(warned, "no warning: {}", scans(&laptop));
    (laptop, found.expect("checked above"))
}

#[test]
fn a_large_first_scan_names_its_directory_and_ignoring_it_takes_the_files_out_through_gitignore() {
    let root = common::temp_root("silt-large-scans");
    let (laptop, scan) = warned(root.path());
    let short = thread_of(&laptop);
    assert_eq!(scan["dir"], "web/node_modules", "{scan}");
    assert_eq!(scan["dir_files"], FILLED, "{scan}");
    assert!(scan["files"].as_u64() >= Some(FILLED), "{scan}");
    assert_eq!(scan["folder"], false);
    let thread = scan["thread"].as_str().expect("thread").to_owned();
    assert!(thread.ends_with(&short));

    // Only the directory a scan named can be ignored.
    let (status, _) = laptop.web_answer(
        "POST",
        "/api/large-scans/ignore",
        Some(json!({ "thread": thread, "dir": "src", "place": "gitignore" })),
    );
    assert_ne!(status, "200");

    let ignored = laptop.web(
        "POST",
        "/api/large-scans/ignore",
        Some(json!({ "thread": thread, "dir": "web/node_modules", "place": "gitignore" })),
    );
    assert_eq!(ignored["rule"], "/web/node_modules/");
    assert_eq!(ignored["file"], ".gitignore");
    assert_eq!(ignored["files"], FILLED, "{ignored}");
    let gitignore = fs::read_to_string(laptop.repo.join(".gitignore")).expect("written");
    assert_eq!(gitignore, "/web/node_modules/\n");
    assert!(eventually(|| the_scan(&laptop).is_none()), "{}", scans(&laptop));

    // `.gitignore` is the thread's change.
    let deltas = replica_deltas(|path| laptop.web("GET", path, None), &thread);
    let thread_id: silt_types::ThreadId = thread.parse().expect("a thread id");
    assert!(!common::file_ops(&deltas, thread_id, ".gitignore").is_empty(), "the edit is recorded");
}

#[test]
fn a_dismissed_directory_stays_dismissed_across_a_restart_until_warned_about_again() {
    let root = common::temp_root("silt-large-scans");
    let (laptop, scan) = warned(root.path());
    let repo = scan["repo"].as_str().expect("repo").to_owned();

    laptop.web("POST", "/api/large-scans/dismiss", Some(json!({ "repo": repo, "dir": "web/node_modules" })));
    let after = scans(&laptop);
    assert_eq!(after["scans"], json!([]), "{after}");
    assert_eq!(after["dismissed"], json!([{ "repo": repo, "dir": "web/node_modules" }]));

    laptop.silt(&["daemon", "stop"]);
    assert_eq!(scans(&laptop)["dismissed"], json!([{ "repo": repo, "dir": "web/node_modules" }]), "kept in the store");

    laptop.web("POST", "/api/large-scans/warn-again", Some(json!({ "repo": repo, "dir": "web/node_modules" })));
    assert_eq!(scans(&laptop)["dismissed"], json!([]));
    assert!(!fs::exists(laptop.repo.join(".gitignore")).expect("stat"), "dismissing writes nothing");
}

#[test]
fn ignoring_in_this_clone_only_writes_its_exclude_file_and_changes_no_file_of_the_thread() {
    let root = common::temp_root("silt-large-scans");
    let (laptop, scan) = warned(root.path());
    let thread = scan["thread"].as_str().expect("thread").to_owned();

    let ignored = laptop.web(
        "POST",
        "/api/large-scans/ignore",
        Some(json!({ "thread": thread, "dir": "web/node_modules", "place": "exclude" })),
    );
    assert_eq!(ignored["file"], ".git/info/exclude");
    assert_eq!(ignored["files"], FILLED, "{ignored}");
    let exclude = fs::read_to_string(laptop.repo.join(".git/info/exclude")).expect("written");
    assert!(exclude.lines().any(|line| line == "/web/node_modules/"), "{exclude}");
    assert!(!fs::exists(laptop.repo.join(".gitignore")).expect("stat"));
    assert!(eventually(|| the_scan(&laptop).is_none()), "{}", scans(&laptop));
    let status = common::git(&laptop.repo, &["status", "--porcelain"]);
    assert!(!status.contains("node_modules"), "{status}");
}
