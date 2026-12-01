//! A scan that takes in thousands of new files names the directory they
//! came from, which can be ignored or kept from warning again (#221).

mod common;

use std::fs;

use common::{Machine, eventually, origin, replica_deltas, thread_of};
use serde_json::{Value, json};

/// More new files than a scan takes in without warning, all in one
/// dependency directory, beside a few of the project's own.
fn fill(repo: &std::path::Path) {
    for n in 0..5_100 {
        let dir = repo.join(format!("web/node_modules/pkg{}", n % 60));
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

#[test]
fn a_large_first_scan_names_its_directory_and_ignoring_it_takes_the_files_out_through_gitignore() {
    let root = common::temp_root("silt-large-scans");
    let laptop = Machine::without_server(root.path(), "laptop", &origin(root.path()));
    fill(&laptop.repo);
    // The daemon keeps the warning, so it runs the capture (ADR 0018).
    assert_eq!(scans(&laptop)["scans"], json!([]));
    laptop.silt(&["claude"]);
    let short = thread_of(&laptop);

    let mut found = None;
    assert!(
        eventually(|| {
            found = the_scan(&laptop);
            found.is_some()
        }),
        "no warning: {}",
        scans(&laptop)
    );
    let scan = found.expect("checked above");
    assert_eq!(scan["dir"], "web/node_modules", "{scan}");
    assert_eq!(scan["dir_files"], 5_100, "{scan}");
    assert!(scan["files"].as_u64() >= Some(5_100), "{scan}");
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
    assert_eq!(ignored["files"], 5_100, "{ignored}");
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
    let laptop = Machine::without_server(root.path(), "laptop", &origin(root.path()));
    fill(&laptop.repo);
    // The daemon keeps the warning, so it runs the capture (ADR 0018).
    assert_eq!(scans(&laptop)["scans"], json!([]));
    laptop.silt(&["claude"]);
    let mut found = None;
    assert!(
        eventually(|| {
            found = the_scan(&laptop);
            found.is_some()
        }),
        "no warning"
    );
    let repo = found.expect("checked above")["repo"].as_str().expect("repo").to_owned();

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
    let laptop = Machine::without_server(root.path(), "laptop", &origin(root.path()));
    fill(&laptop.repo);
    assert_eq!(scans(&laptop)["scans"], json!([]));
    laptop.silt(&["claude"]);
    let mut found = None;
    assert!(
        eventually(|| {
            found = the_scan(&laptop);
            found.is_some()
        }),
        "no warning"
    );
    let thread = found.expect("checked above")["thread"].as_str().expect("thread").to_owned();

    let ignored = laptop.web(
        "POST",
        "/api/large-scans/ignore",
        Some(json!({ "thread": thread, "dir": "web/node_modules", "place": "exclude" })),
    );
    assert_eq!(ignored["file"], ".git/info/exclude");
    assert_eq!(ignored["files"], 5_100, "{ignored}");
    let exclude = fs::read_to_string(laptop.repo.join(".git/info/exclude")).expect("written");
    assert!(exclude.lines().any(|line| line == "/web/node_modules/"), "{exclude}");
    assert!(!fs::exists(laptop.repo.join(".gitignore")).expect("stat"));
    assert!(eventually(|| the_scan(&laptop).is_none()), "{}", scans(&laptop));
    let status = common::git(&laptop.repo, &["status", "--porcelain"]);
    assert!(!status.contains("node_modules"), "{status}");
}
