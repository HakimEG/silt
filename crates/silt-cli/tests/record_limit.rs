//! The record limit (ADR 0146): a file over it is in its thread by path
//! and size, never read, on real machines and a real server.

mod common;

use std::fs;
use std::time::{Duration, SystemTime};

use common::{Machine, Server, checkout_from, eventually, git, origin, thread_of};
use silt_crdt::InodeId;
use silt_log::{Content, Op};

struct World {
    laptop: Machine,
    home: Machine,
    _server: Server,
    _root: tempfile::TempDir,
}

fn world() -> World {
    let root = common::temp_root("silt-record-limit");
    let origin = origin(root.path());
    let server = Server::start(&root.path().join("server"));
    let laptop = Machine::new(root.path(), "laptop", &origin, &server);
    let home = Machine::new(root.path(), "home", &origin, &server);
    World { laptop, home, _server: server, _root: root }
}

/// The thread's deltas on `machine`, as its replica gives them. They're
/// read as they are rather than applied, as applying text edits needs git's
/// bases.
fn deltas_of(machine: &Machine, short: &str) -> Vec<silt_log::Delta> {
    use base64::Engine as _;
    let summaries = machine.web("GET", "/api/threads", None);
    let id = summaries
        .as_array()
        .and_then(|all| all.iter().find_map(|summary| summary["id"].as_str().filter(|id| id.ends_with(short))))
        .expect("the thread")
        .to_owned();
    let mut all = Vec::new();
    loop {
        let reply = machine.web("GET", &format!("/api/threads/{id}/replica?after={}", all.len()), None);
        let bytes = base64::engine::general_purpose::STANDARD.decode(reply["deltas"].as_str().expect("deltas")).expect("base64");
        let deltas: Vec<silt_log::Delta> = postcard::from_bytes(&bytes).expect("postcard");
        let done = deltas.is_empty() || reply["total"].as_u64().is_none_or(|total| (all.len() + deltas.len()) as u64 >= total);
        all.extend(deltas);
        if done {
            return all;
        }
    }
}

/// The file `name` at the root, by the delta that made it.
fn inode_of(deltas: &[silt_log::Delta], name: &str) -> Option<InodeId> {
    deltas.iter().find_map(|delta| match &delta.op {
        Op::Create { name: made, .. } if made == name => Some(InodeId(delta.span.first())),
        _ => None,
    })
}

/// The content `name` was last given.
fn content_of(machine: &Machine, thread: &str, name: &str) -> Option<Content> {
    let deltas = deltas_of(machine, thread);
    let inode = inode_of(&deltas, name)?;
    deltas.iter().rev().find_map(|delta| match &delta.op {
        Op::SetContent { inode: set, content } if *set == inode => Some(*content),
        Op::Create { content, .. } if InodeId(delta.span.first()) == inode => Some(*content),
        _ => None,
    })
}

/// How many times `name`'s content was set after it was made.
fn content_changes(machine: &Machine, thread: &str, name: &str) -> usize {
    let deltas = deltas_of(machine, thread);
    let Some(inode) = inode_of(&deltas, name) else {
        return 0;
    };
    deltas.iter().filter(|delta| matches!(delta.op, Op::SetContent { inode: set, .. } if set == inode)).count()
}

fn deletes(deltas: &[silt_log::Delta]) -> usize {
    deltas.iter().filter(|delta| matches!(delta.op, Op::Delete { .. })).count()
}

/// The laptop daemon's bytes read and peak memory, where Linux says.
#[cfg(target_os = "linux")]
fn read_and_peak(machine: &Machine) -> (u64, u64) {
    let pid = common::daemon_serving(&machine.stdout(&["daemon", "status"]));
    let field = |file: &str, name: &str| {
        let text = fs::read_to_string(format!("/proc/{pid}/{file}")).expect("reads /proc");
        let line = text.lines().find(|line| line.starts_with(name)).expect("has the field");
        line[name.len()..].trim().trim_end_matches(" kB").trim().parse::<u64>().expect("a number")
    };
    (field("io", "rchar:"), field("status", "VmHWM:") << 10)
}

/// Sparse where a plain `set_len` makes one; NTFS allocates it all.
const BIG: u64 = if cfg!(windows) { 256 << 20 } else { 1 << 40 };

#[test]
fn a_file_over_the_record_limit_is_recorded_unread_changes_by_its_stat_and_stays_out_elsewhere() {
    let world = world();
    let (laptop, home) = (&world.laptop, &world.home);
    let set = laptop.stdout(&["workspace", "record-limit", "--set", "1"]);
    assert!(set.contains("1 MiB, the project's own"), "{set}");
    // Sparse, so it costs nothing on disk; reading it would take minutes.
    let big = laptop.repo.join("game.pak");
    fs::File::create(&big).and_then(|file| file.set_len(BIG)).expect("a sparse file");
    // Over the limit for now; raised past later.
    fs::write(laptop.repo.join("textures.bin"), vec![0u8; 2 << 20]).expect("write");

    laptop.silt(&["claude"]);
    let thread = thread_of(laptop);
    assert_eq!(content_of(laptop, &thread, "game.pak"), Some(Content::Unrecorded { size: BIG }));
    assert_eq!(content_of(laptop, &thread, "textures.bin"), Some(Content::Unrecorded { size: 2 << 20 }));
    #[cfg(target_os = "linux")]
    {
        let (read, peak) = read_and_peak(laptop);
        assert!(read < 1 << 30, "the daemon read {read} bytes");
        assert!(peak < 1 << 30, "the daemon's memory peaked at {peak} bytes");
    }
    let blobs: u64 = walkdir(&laptop.silt_home.join("blobs"));
    assert!(blobs < 1 << 30, "{blobs} bytes in the blob store");

    // Touched: the same size, a new time. A change all the same.
    let file = fs::File::options().write(true).open(&big).expect("opens");
    file.set_modified(SystemTime::now() + Duration::from_secs(10)).expect("touches");
    drop(file);
    laptop.next_turn();
    assert!(
        eventually(|| content_changes(laptop, &thread, "game.pak") == 1),
        "a touch records one change: {}",
        laptop.daemon_log()
    );
    laptop.next_turn();
    assert_eq!(content_changes(laptop, &thread, "game.pak"), 1, "an unchanged one isn't recorded again");

    // Raised: the file now under it is read at the next scan.
    let raised = laptop.stdout(&["workspace", "record-limit", "--set", "4"]);
    assert!(raised.contains("4 MiB"), "{raised}");
    laptop.next_turn();
    assert!(
        eventually(|| matches!(content_of(laptop, &thread, "textures.bin"), Some(Content::Blob(_)))),
        "{:?}",
        content_of(laptop, &thread, "textures.bin")
    );
    assert_eq!(content_of(laptop, &thread, "game.pak"), Some(Content::Unrecorded { size: BIG }));

    // Elsewhere: left out, and its absence is no delete.
    assert!(eventually(|| home.log_line(&thread).is_some()), "{}", home.stdout(&["log"]));
    let resumed = home.silt(&["resume", &thread]);
    let checkout = checkout_from(&resumed.stderr);
    assert!(!checkout.join("game.pak").exists(), "nothing to write");
    assert!(checkout.join("src/main.rs").exists(), "the rest is written");
    home.next_turn();
    let elsewhere = deltas_of(home, &thread);
    assert_eq!(deletes(&elsewhere), 0, "{:?}", elsewhere.iter().map(|delta| &delta.op).collect::<Vec<_>>());
    assert_eq!(content_of(home, &thread, "game.pak"), Some(Content::Unrecorded { size: BIG }));
    let status = git(&checkout, &["status", "--porcelain"]);
    assert!(!status.contains("game.pak"), "{status}");
}

#[test]
fn the_record_limit_is_a_workspaces_unless_its_project_sets_one() {
    let world = world();
    let laptop = &world.laptop;
    let shown = laptop.stdout(&["workspace", "record-limit"]);
    assert!(shown.contains("100 MiB, the default"), "{shown}");
    let workspace = laptop.stdout(&["workspace", "record-limit", "--workspace", "default", "--set", "50"]);
    assert!(workspace.contains("default: 50 MiB, its own"), "{workspace}");
    assert!(laptop.stdout(&["workspace", "record-limit"]).contains("50 MiB, workspace default's"));
    laptop.stdout(&["workspace", "record-limit", "--set", "500"]);
    assert!(laptop.stdout(&["workspace", "record-limit"]).contains("500 MiB, the project's own"));
    let view = laptop.web("GET", "/api/projects/record-limit", None);
    assert_eq!(view["effective_mib"], 50, "without a project, the default workspace's: {view}");
    laptop.stdout(&["workspace", "record-limit", "--clear"]);
    assert!(laptop.stdout(&["workspace", "record-limit"]).contains("50 MiB, workspace default's"));
    let refused = laptop.run(&["workspace", "record-limit", "--set", "0"]);
    assert!(!refused.status.success(), "a limit of nothing is refused");
}

fn walkdir(dir: &std::path::Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|entry| match entry.metadata() {
            Ok(metadata) if metadata.is_dir() => walkdir(&entry.path()),
            Ok(metadata) => metadata.len(),
            Err(_) => 0,
        })
        .sum()
}

/// `len` bytes that aren't text, different for each `seed`.
fn binary(len: usize, seed: u8) -> Vec<u8> {
    (0..len).map(|at| (at as u8).wrapping_mul(31).wrapping_add(seed) | 0x80).collect()
}

#[test]
fn reverts_and_forks_go_on_past_an_unrecorded_file_a_fork_copies_one_unchanged_and_it_records_on_request() {
    let world = world();
    let laptop = &world.laptop;
    laptop.stdout(&["workspace", "record-limit", "--set", "1"]);
    let size = 2 << 20;
    let file = laptop.repo.join("levels.pak");
    fs::write(&file, binary(size, 1)).expect("write");
    laptop.silt(&["claude"]);
    let thread = thread_of(laptop);
    assert_eq!(content_of(laptop, &thread, "levels.pak"), Some(Content::Unrecorded { size: size as u64 }));

    // A change is taken in at the next prompt, so the one after turn 2's
    // starts belongs to turn 2.
    laptop.next_turn();
    fs::write(&file, binary(size, 2)).expect("write");
    laptop.next_turn();
    assert!(eventually(|| content_changes(laptop, &thread, "levels.pak") == 1), "{}", laptop.daemon_log());

    // A fork as the thread is now has it as it is on disk.
    let forked = laptop.silt(&["fork", &thread]);
    let checkout = checkout_from(&forked.stderr);
    assert_eq!(fs::read(checkout.join("levels.pak")).expect("copied"), binary(size, 2));
    assert!(!String::from_utf8_lossy(&forked.stdout).contains("not recorded"));

    // As turn 1 left it, it was never read: forks and reverts name it and go on.
    let forked = laptop.silt(&["fork", &thread, "--turn", "1"]);
    let said = String::from_utf8_lossy(&forked.stdout);
    assert!(said.contains("not recorded, so not in the fork:\n  levels.pak (2.0 MB)"), "{said}");
    assert!(!checkout_from(&forked.stderr).join("levels.pak").exists());
    let reverted = laptop.stdout(&["revert", "--turn", "1"]);
    assert!(reverted.contains("not recorded, left as is:\n  levels.pak (2.0 MB)"), "{reverted}");
    assert_eq!(fs::read(&file).expect("reads"), binary(size, 2), "left as it is");

    let recorded = laptop.stdout(&["record", "levels.pak"]);
    assert!(recorded.contains("recorded levels.pak (2.0 MB)"), "{recorded}");
    assert!(matches!(content_of(laptop, &thread, "levels.pak"), Some(Content::Blob(_))));
    let again = laptop.run(&["record", "levels.pak"]);
    assert!(String::from_utf8_lossy(&again.stderr).contains("recorded already"));
}

#[test]
fn the_daemon_takes_hooks_while_a_large_file_is_recorded_and_stop_ends_it() {
    let world = world();
    let laptop = &world.laptop;
    laptop.stdout(&["workspace", "record-limit", "--set", "1"]);
    // Where the store clones it, it's recorded without being read here.
    if silt_os::clones_between(&laptop.repo, &laptop.silt_home) {
        return;
    }
    // Sparse: as large as reading takes seconds, without taking the disk.
    // NTFS keeps room for it all the same, so it's smaller there.
    let size: u64 = if cfg!(windows) { 2 << 30 } else { 8 << 30 };
    let file = laptop.repo.join("disk.img");
    fs::File::create(&file).and_then(|created| created.set_len(size)).expect("a sparse file");
    laptop.silt(&["claude"]);
    let thread = thread_of(laptop);
    assert_eq!(content_of(laptop, &thread, "disk.img"), Some(Content::Unrecorded { size }));

    let recording = format!("/api/threads/{thread}/recording?path=disk.img");
    let read_so_far = || laptop.web("GET", &recording, None)["read"].as_u64();
    let mut record = laptop
        .command(&["record", "disk.img"], &[])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("silt runs");
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while !read_so_far().is_some_and(|read| read > 0) {
        assert!(record.try_wait().expect("waits").is_none(), "the file is still being read: {}", laptop.daemon_log());
        assert!(std::time::Instant::now() < deadline, "the file is being read: {}", laptop.daemon_log());
    }

    let asked = std::time::Instant::now();
    laptop.next_turn();
    let took = asked.elapsed();
    let read = read_so_far();
    eprintln!("a hook took {took:?} while {size} bytes were recorded; {read:?} read after");
    assert!(read.is_some_and(|read| read < size), "the hook was answered while the file was read: {}", laptop.daemon_log());
    assert!(took < Duration::from_secs(1), "the hook took {took:?}: {}", laptop.daemon_log());

    let asked = std::time::Instant::now();
    laptop.web("POST", &format!("/api/threads/{thread}/record/stop"), Some(serde_json::json!({ "path": "disk.img" })));
    let stopped = record.wait_with_output().expect("silt record ends");
    eprintln!("Stop ended the recording in {:?}", asked.elapsed());
    assert!(!stopped.status.success());
    assert!(String::from_utf8_lossy(&stopped.stderr).contains("stopped; nothing was recorded"), "{stopped:?}");
    assert_eq!(read_so_far(), None);
    assert_eq!(content_of(laptop, &thread, "disk.img"), Some(Content::Unrecorded { size }));

    // Changed while it's read: refused, and the change taken in after.
    let mut record =
        laptop.command(&["record", "disk.img"], &[]).stderr(std::process::Stdio::piped()).spawn().expect("silt runs");
    while !read_so_far().is_some_and(|read| read > 0) {
        assert!(record.try_wait().expect("waits").is_none(), "the file is still being read: {}", laptop.daemon_log());
    }
    fs::OpenOptions::new().write(true).open(&file).and_then(|opened| opened.set_len(size + 1)).expect("grows");
    let changed = record.wait_with_output().expect("silt record ends");
    assert!(String::from_utf8_lossy(&changed.stderr).contains("the file changed while it was read"), "{changed:?}");
    assert!(
        eventually(|| content_of(laptop, &thread, "disk.img") == Some(Content::Unrecorded { size: size + 1 })),
        "{}",
        laptop.daemon_log()
    );
    let size = size + 1;

    // Recorded again, and ended as the daemon stops.
    let mut record =
        laptop.command(&["record", "disk.img"], &[]).stderr(std::process::Stdio::piped()).spawn().expect("silt runs");
    while !read_so_far().is_some_and(|read| read > 0) {
        assert!(record.try_wait().expect("waits").is_none(), "the file is still being read: {}", laptop.daemon_log());
    }
    let asked = std::time::Instant::now();
    laptop.silt(&["daemon", "stop"]);
    eprintln!("the daemon stopped in {:?}, mid-recording", asked.elapsed());
    assert!(asked.elapsed() < Duration::from_secs(10));
    let ended = record.wait_with_output().expect("silt record ends");
    assert!(String::from_utf8_lossy(&ended.stderr).contains("the daemon stopped; nothing was recorded"), "{ended:?}");
    assert_eq!(content_of(laptop, &thread, "disk.img"), Some(Content::Unrecorded { size }));
}
