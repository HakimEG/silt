//! Two machines and a Silt server, all real processes: a thread recorded on
//! a laptop continues on a home machine with its conversation and files.

mod common;

use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::Instant;

use common::{HostedBrowser, Machine, Server, checkout_from, eventually, git, origin, thread_of};

/// Fields drop in order: the machines stop their daemons before the
/// directories holding their sockets go away.
struct World {
    laptop: Machine,
    home: Machine,
    server: Server,
    root: tempfile::TempDir,
}

/// An origin with one pushed commit, and a laptop clone with one more that
/// only the laptop has.
fn world() -> World {
    let root = common::temp_root("silt-sync");
    let origin = origin(root.path());

    let server = Server::start(&root.path().join("server"));
    let laptop = Machine::new(root.path(), "laptop", &origin, &server);
    let home = Machine::new(root.path(), "home", &origin, &server);
    fs::write(laptop.repo.join("src/lib.rs"), "pub fn wip() {}\n").expect("write");
    git(&laptop.repo, &["add", "."]);
    git(&laptop.repo, &["commit", "-q", "-m", "wip, not pushed"]);
    World { root, server, laptop, home }
}

/// Which of the person's machines holds the thread, as the web UI is told.
fn machine_of(machine: &Machine, thread: &str) -> Option<String> {
    let threads = machine.web("GET", "/api/threads", None);
    let summary = threads.as_array()?.iter().find(|summary| summary["id"].as_str().is_some_and(|id| id.ends_with(thread)))?;
    summary["machine"].as_str().map(str::to_owned)
}

#[test]
fn a_thread_continues_on_another_machine() {
    let world = world();
    let (laptop, home) = (&world.laptop, &world.home);
    laptop.silt(&["claude"]);
    let thread = thread_of(laptop);
    assert!(fs::read_to_string(laptop.repo.join("src/main.rs")).expect("read").contains("fn farewell"));

    assert!(
        eventually(|| home.log_line(&thread).is_some_and(|line| line.contains("remote") && line.contains("2 msgs"))),
        "the home machine sees the laptop's thread: {}",
        home.stdout(&["log"])
    );
    assert!(
        eventually(|| machine_of(home, &thread).as_deref() == Some("laptop")),
        "the home machine names the machine it was made on: {:?}",
        machine_of(home, &thread)
    );
    // The laptop pushes its commits to the mirror in the background, apart
    // from the bundle, and resuming asks the mirror only once.
    let wip = git(&laptop.repo, &["rev-parse", "HEAD"]).trim().to_owned();
    assert!(
        eventually(|| mirrored(&world.server.data).contains(&wip)),
        "the unpushed commit is on the server's mirror: {}",
        mirrored(&world.server.data)
    );
    let resumed = home.silt(&["resume", &thread]);
    let checkout = checkout_from(&resumed.stderr);
    assert!(checkout.starts_with(&home.repo));
    let main = fs::read_to_string(checkout.join("src/main.rs")).expect("read");
    assert_eq!(main, "fn main() {}\nfn farewell() {}\nfn home() {}\n");
    assert_eq!(
        fs::read_to_string(checkout.join("src/lib.rs")).expect("the unpushed commit came in a bundle"),
        "pub fn wip() {}\n"
    );
    assert_eq!(fs::read_to_string(home.repo.join("src/main.rs")).expect("read"), "fn main() {}\n");
    let fetched = git(&home.repo, &["for-each-ref", "--format=%(objectname)", "refs/silt/mirror/"]);
    assert!(fetched.contains(&wip), "the home machine fetched it from the mirror: {fetched}");

    assert!(eventually(|| home.stdout(&["diff", &thread]).contains("+fn home() {}")));
    let show = home.stdout(&["show", &thread]);
    assert!(show.contains("> Please add a farewell line to main"), "{show}");
    assert!(show.contains("> Continuing at home: add a home line"), "{show}");
    let token = "ghp_abcdefghijklmnopqrstuvwxyz0123";
    // Named by the key of the machine that redacted it, the laptop (ADR 0123).
    let key = silt_redact::RedactionKey::load_or_create(&laptop.silt_home.join(silt_redact::KEY_FILE)).expect("the laptop's key");
    let placeholder = silt_redact::placeholder(&key, token);
    assert!(show.contains(&format!("I used {placeholder} to fetch it")), "the home machine doesn't know the token: {show}");
    assert!(laptop.stdout(&["show", &thread]).contains("ghp_abcdefghijklmnopqrstuvwxyz0123"));
    assert!(!dir_contains(&world.server.data, b"ghp_abcdefghijklmnopqrstuvwxyz0123"), "secrets stay off the server");
    assert!(home.log_line(&thread).is_some_and(|line| line.contains("here")));

    assert!(
        eventually(|| laptop.stdout(&["show", &thread]).contains("Continuing at home")),
        "the laptop sees what happened at home"
    );
    assert!(laptop.log_line(&thread).is_some_and(|line| line.contains("moved")), "{}", laptop.stdout(&["log"]));
    assert_eq!(machine_of(laptop, &thread).as_deref(), Some("home"), "the laptop names the machine it moved to");
    assert_eq!(machine_of(home, &thread), None, "nor does a machine name itself");
    let log = laptop.stdout(&["log"]);
    assert!(
        log.lines().any(|line| line.contains(&format!("fork of {thread}")) && line.contains("here")),
        "the laptop's checkout continues in a fork: {log}"
    );
    assert!(!fs::read_to_string(laptop.repo.join("src/main.rs")).expect("read").contains("fn home"));

    // Knowing the token puts nothing back (ADR 0019).
    let desk_home = world.root.path().join("desk").join("silt");
    fs::create_dir_all(&desk_home).expect("mkdir");
    fs::write(desk_home.join("secrets"), format!("# deploy token\n{token}\n")).expect("write");
    let desk = Machine::new(world.root.path(), "desk", &world.root.path().join("origin.git"), &world.server);
    assert!(eventually(|| desk.try_stdout(&["show", &thread]).contains(&placeholder)), "{}", desk.try_stdout(&["show", &thread]));
    assert!(!desk.stdout(&["show", &thread]).contains(token));
}

/// Not text, and larger than the 8 MiB a blob goes whole up to; zstd can't
/// make it smaller, so it's kept raw.
fn incompressible() -> Vec<u8> {
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    (0..9 * 1024 * 1024 + 7u32)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 32) as u8
        })
        .collect()
}

#[test]
fn a_large_file_waits_for_handoff_and_reaches_the_other_machine_once_it_arrives() {
    large_file_reaches_the_other_machine(&incompressible(), false);
}

#[test]
fn a_large_file_on_a_machine_with_no_server_waits_for_no_handoff() {
    let root = common::temp_root("silt-sync");
    let laptop = Machine::without_server(root.path(), "laptop", &origin(root.path()));
    let large = incompressible();
    fs::write(laptop.repo.join("assets.bin"), &large).expect("write");
    laptop.silt(&["claude"]);
    let thread = thread_of(&laptop);
    let hash = blake3::hash(&large).to_hex().to_string();
    if !silt_os::clones_between(&laptop.repo, &laptop.silt_home) {
        assert!(laptop.silt_home.join("blobs/.held").join(&hash).is_file(), "adopted, it's held back as on any machine");
    }

    let view = laptop.web("GET", &format!("/api/threads/{thread}/handoff"), None);
    assert_eq!(view["only_on"], serde_json::json!([]), "with no server there's nothing to hand off: {view}");
    let kept = laptop.web("GET", "/api/storage/kept", None);
    assert_eq!(kept["held"], serde_json::json!([]), "{kept}");
    assert!(
        kept["parts"].as_array().expect("parts").iter().all(|part| part["kind"] != "held"),
        "nothing is held for Hand off: {kept}"
    );
}

#[test]
fn a_large_compressed_file_uploads_and_arrives_as_its_raw_bytes() {
    // Not text either, but zstd makes it much smaller: kept compressed on
    // both machines, and sent and read back raw (ADR 0149).
    let large: Vec<u8> = (0..9 * 1024 * 1024 + 7u32).map(|i| if i % 64 < 8 { 0 } else { (i / 4096) as u8 }).collect();
    large_file_reaches_the_other_machine(&large, true);
}

/// Whether blob `bytes` is kept compressed in `machine`'s store.
fn kept_compressed(machine: &Machine, bytes: &[u8]) -> bool {
    let hex = blake3::hash(bytes).to_hex().to_string();
    machine.silt_home.join("blobs").join(&hex[..2]).join(format!("{}.zst", &hex[2..])).is_file()
}

fn large_file_reaches_the_other_machine(large: &[u8], compressed: bool) {
    let world = world();
    let (laptop, home) = (&world.laptop, &world.home);
    assert!(large.contains(&0));
    fs::write(laptop.repo.join("assets.bin"), large).expect("write");
    laptop.silt(&["claude"]);
    let thread = thread_of(laptop);

    assert!(
        eventually(|| home.log_line(&thread).is_some_and(|line| line.contains("2 msgs"))),
        "the conversation doesn't wait for the file: {}",
        home.stdout(&["log"])
    );
    // Where the volume doesn't clone, the laptop adopts it: no copy at all,
    // which no compressed copy beats (ADR 0154).
    let stored_here = silt_os::clones_between(&laptop.repo, &laptop.silt_home);
    assert_eq!(kept_compressed(laptop, large), compressed && stored_here, "kept compressed only when that saves space");
    let resumed = home.silt(&["resume", &thread]);
    let checkout = checkout_from(&resumed.stderr);
    assert_eq!(
        fs::read_to_string(checkout.join("src/main.rs")).expect("read"),
        "fn main() {}\nfn farewell() {}\nfn home() {}\n",
        "the other files are written"
    );
    assert!(!checkout.join("assets.bin").exists(), "the file isn't there before its upload");
    // Both serving modes say why it waits (ADR 0146): the home machine's
    // checkout parked it, and the server doesn't have it.
    let waiting_here = || home.web("GET", &format!("/api/threads/{thread}/waiting"), None);
    let only_on_laptop = |files: &serde_json::Value| {
        files.as_array().is_some_and(|files| files.len() == 1)
            && files[0]["path"] == "assets.bin"
            && !files[0]["text"].as_bool().expect("text")
            && files[0]["size"] == large.len()
            && files[0]["why"] == serde_json::json!({"state": "not_uploaded", "from": "laptop"})
    };
    assert!(eventually(|| only_on_laptop(&waiting_here())), "the thread says why the file waits: {}", waiting_here());
    let browser = HostedBrowser::sign_in(&world.server, "owner", world.root.path().join("cookies"));
    let on_server = browser.call("GET", &format!("/threads/{thread}/waiting"), None);
    assert!(only_on_laptop(&on_server), "the hosted app says so too: {on_server}");
    // Each machine's Handoff section says what's only on the laptop (ADR 0146).
    let only = |view: &serde_json::Value, here: bool| {
        view["only_on"].as_array().and_then(|all| all.iter().find(|only| only["here"] == here)).cloned().unwrap_or_default()
    };
    let on_laptop = laptop.web("GET", &format!("/api/threads/{thread}/handoff"), None);
    assert_eq!(only(&on_laptop, true)["files"], serde_json::json!([{"path": "assets.bin", "size": large.len()}]), "{on_laptop}");
    assert_eq!(only(&on_laptop, true)["device"], "laptop");
    for view in [
        home.web("GET", &format!("/api/threads/{thread}/handoff"), None),
        browser.call("GET", &format!("/threads/{thread}/handoff"), None),
    ] {
        assert_eq!(only(&view, false)["device"], "laptop", "{view}");
        assert_eq!(only(&view, false)["size"], large.len(), "{view}");
    }
    // Nothing uploads it by itself: it waits on the laptop for Hand off.
    std::thread::sleep(std::time::Duration::from_secs(3));
    assert!(!checkout.join("assets.bin").exists(), "nothing sent it before Hand off");
    assert!(only_on_laptop(&browser.call("GET", &format!("/threads/{thread}/waiting"), None)));

    let handed = laptop.silt(&["handoff", &thread]);
    let said = String::from_utf8_lossy(&handed.stderr);
    assert!(said.contains("handed off"), "{said}");
    let after = laptop.web("GET", &format!("/api/threads/{thread}/handoff"), None);
    assert_eq!(only(&after, true)["files"], serde_json::json!([]), "nothing is only on the laptop after Hand off: {after}");
    assert_eq!(after["run"]["state"], "done", "{after}");
    assert!(
        eventually(|| fs::read(checkout.join("assets.bin")).is_ok_and(|bytes| bytes == large)),
        "the file is written once it arrives: {}",
        home.daemon_log()
    );
    assert_eq!(kept_compressed(home, large), compressed, "kept on the other machine as it was here");
    assert_eq!(waiting_here(), serde_json::json!([]), "nothing waits once it's written");
    let on_server = browser.call("GET", &format!("/threads/{thread}/waiting"), None);
    assert_eq!(on_server, serde_json::json!([]), "the server has it");
}

#[test]
fn the_daemon_answers_while_a_large_file_is_written_into_its_checkout() {
    let world = world();
    let home = &world.home;
    let (thread, checkout, large) = large_file_handed_off_home(&world);
    if cloned_into_checkouts(home, &checkout, &large) {
        return;
    }

    // Asked again and again while it arrives and is written: each answer
    // comes as quickly as when nothing is written. A thread notes when the
    // write's temporary file is there, to tell which answers it overlapped.
    let (written, partial) = (checkout.join("model.bin"), checkout.join(".model.bin.off-core.silt-tmp"));
    let window = std::sync::Arc::new(std::sync::Mutex::new(None::<(Instant, Instant)>));
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let watching = {
        let (window, done, partial) = (window.clone(), done.clone(), partial.clone());
        std::thread::spawn(move || {
            while !done.load(std::sync::atomic::Ordering::Relaxed) {
                if partial.exists() {
                    let now = Instant::now();
                    let mut window = window.lock().expect("never poisoned");
                    *window = Some(window.map_or((now, now), |(first, _)| (first, now)));
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        })
    };
    let started = Instant::now();
    let mut answers = Vec::new();
    while fs::metadata(&written).map_or(true, |metadata| metadata.len() != large.len() as u64) {
        assert!(started.elapsed() < std::time::Duration::from_secs(120), "the file is written: {}", home.daemon_log());
        let asked = Instant::now();
        let waiting = home.web("GET", &format!("/api/threads/{thread}/waiting"), None);
        answers.push((asked, Instant::now(), waiting));
    }
    done.store(true, std::sync::atomic::Ordering::Relaxed);
    watching.join().expect("watches");
    let (first, last) = window.lock().expect("never poisoned").expect("the file was written through a temporary file");
    let during: Vec<_> = answers.iter().filter(|(asked, answered, _)| *asked <= last && *answered >= first).collect();
    let slowest = during.iter().map(|(asked, answered, _)| *answered - *asked).max().unwrap_or_default();
    eprintln!(
        "writing took about {:?}; asked {} times meanwhile, the slowest answer took {slowest:?}",
        last - first,
        during.len()
    );
    assert!(!during.is_empty(), "the daemon was asked while the file was written");
    assert!(
        slowest < std::time::Duration::from_secs(1),
        "the daemon answers while the file is written, slowest {slowest:?}: {}",
        home.daemon_log()
    );
    let arriving = |waiting: &serde_json::Value| waiting[0]["why"]["state"] == "arriving" && waiting[0]["path"] == "model.bin";
    assert!(during.iter().any(|(_, _, waiting)| arriving(waiting)), "the file shows as arriving while it's written");
    assert!(fs::read(&written).is_ok_and(|bytes| bytes == large), "the file is written whole");
    assert!(eventually(|| home.web("GET", &format!("/api/threads/{thread}/waiting"), None) == serde_json::json!([])));
    // Recorded as the thread's, not taken in as an edit: nothing to hand back.
    let after = home.web("GET", &format!("/api/threads/{thread}/handoff"), None);
    let only_here = after["only_on"].as_array().into_iter().flatten().filter(|only| only["here"] == true);
    assert!(only_here.flat_map(|only| only["files"].as_array().cloned().unwrap_or_default()).next().is_none(), "{after}");
}

#[test]
fn a_large_file_a_restart_stopped_writing_is_written_after_it() {
    let world = world();
    let home = &world.home;
    let (thread, checkout, large) = large_file_handed_off_home(&world);
    if cloned_into_checkouts(home, &checkout, &large) {
        return;
    }
    let partial = checkout.join(".model.bin.off-core.silt-tmp");
    let deadline = Instant::now() + std::time::Duration::from_secs(60);
    while !partial.exists() {
        assert!(Instant::now() < deadline, "the file is being written: {}", home.daemon_log());
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let asked = Instant::now();
    home.silt(&["daemon", "stop"]);
    eprintln!("the daemon stopped in {:?}, mid-write", asked.elapsed());
    home.silt(&["log"]);
    assert!(
        eventually(|| fs::read(checkout.join("model.bin")).is_ok_and(|bytes| bytes == large)),
        "the restarted daemon writes it: {}",
        home.daemon_log()
    );
    assert!(eventually(|| home.web("GET", &format!("/api/threads/{thread}/waiting"), None) == serde_json::json!([])));
    assert!(!partial.exists(), "nothing is left of the write that stopped");
}

/// Whether `machine` clones blobs into `checkout`, its store sharing a
/// volume that clones: then nothing is copied, so there's no copy to time
/// or stop, only the file to see arrive whole.
fn cloned_into_checkouts(machine: &Machine, checkout: &Path, large: &[u8]) -> bool {
    if !silt_os::clones_between(checkout, &machine.silt_home) {
        return false;
    }
    let written = checkout.join("model.bin");
    assert!(eventually(|| fs::read(&written).is_ok_and(|bytes| bytes == large)), "{}", machine.daemon_log());
    true
}

/// A 512 MiB file recorded on the laptop, and its thread resumed at home
/// and handed off there. Large enough that copying it takes the core well
/// past a request's time, and noise, so it's kept raw and copied rather
/// than unpacked.
fn large_file_handed_off_home(world: &World) -> (String, std::path::PathBuf, Vec<u8>) {
    let (laptop, home) = (&world.laptop, &world.home);
    laptop.stdout(&["workspace", "record-limit", "--set", "1024"]);
    let large = noise_fast(512 << 20, 3);
    fs::write(laptop.repo.join("model.bin"), &large).expect("write");
    laptop.silt(&["claude"]);
    let thread = thread_of(laptop);
    assert!(eventually(|| home.log_line(&thread).is_some_and(|line| line.contains("2 msgs"))));
    let checkout = checkout_from(&home.silt(&["resume", &thread]).stderr);
    laptop.silt(&["handoff", &thread]);
    (thread, checkout, large)
}

/// [`noise`], a word at a time, for files of hundreds of MiB.
fn noise_fast(len: usize, seed: u64) -> Vec<u8> {
    let mut state = 0x9E37_79B9_7F4A_7C15u64 ^ seed;
    let mut bytes = Vec::with_capacity(len + 8);
    while bytes.len() < len {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        bytes.extend_from_slice(&state.to_le_bytes());
    }
    bytes.truncate(len);
    bytes
}

/// Noise that zstd can't shrink, `seed` making each its own.
fn noise(len: usize, seed: u64) -> Vec<u8> {
    let mut state = 0x9E37_79B9_7F4A_7C15u64 ^ seed;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 32) as u8
        })
        .collect()
}

#[test]
fn an_adopted_file_changed_before_its_handoff_never_reaches_the_server() {
    let world = world();
    let laptop = &world.laptop;
    if silt_os::clones_between(&laptop.repo, &laptop.silt_home) {
        // Cloned there, so the store's copy can't change (ADR 0146).
        return;
    }
    let (first, second) = (noise(9 << 20, 1), noise(9 << 20, 2));
    fs::write(laptop.repo.join("model.bin"), &first).expect("write");
    laptop.silt(&["claude"]);
    let thread = thread_of(laptop);
    assert!(eventually(|| world.home.log_line(&thread).is_some_and(|line| line.contains("2 msgs"))));
    let held = laptop.silt_home.join("blobs/.held");
    let waiting = || fs::read_dir(&held).map_or(0, |entries| entries.count());
    assert!(waiting() > 0, "the adopted file waits for Hand off");

    // Changed in place by the person before it was handed off: Hand off says
    // that version wasn't kept, rather than fail and try it again.
    let mut file = fs::OpenOptions::new().write(true).open(laptop.repo.join("model.bin")).expect("opens");
    std::io::Write::write_all(&mut file, &second).expect("writes");
    drop(file);
    let handed = laptop.silt(&["handoff", &thread]);
    let said = String::from_utf8_lossy(&handed.stderr);
    assert!(said.contains("not kept: model.bin"), "{said}");
    let view = laptop.web("GET", &format!("/api/threads/{thread}/handoff"), None);
    assert_eq!(view["run"]["state"], "done", "{view}");
    assert_eq!(view["run"]["not_kept"], serde_json::json!(["model.bin"]), "{view}");
    assert_eq!(waiting(), 0, "nothing is held back once it's known not to be kept");
    let old = blake3::hash(&first).to_hex().to_string();
    let server_blobs = world.server.data.join("blobs");
    assert!(!dir_has_name(&server_blobs, &old[2..]), "the server holds no part of the version that changed");
    assert!(
        !server_blobs.exists() || !dir_contains(&server_blobs, &first[1 << 20..(1 << 20) + 64]),
        "none of its bytes were sent"
    );
}

#[test]
fn a_version_changed_before_its_handoff_is_named_not_kept_and_never_fetched() {
    let world = world();
    let (laptop, home) = (&world.laptop, &world.home);
    if silt_os::clones_between(&laptop.repo, &laptop.silt_home) {
        // Cloned there, so the store's copy can't change (ADR 0146).
        return;
    }
    let (first, second) = (noise(9 << 20, 3), noise(9 << 20, 4));
    let file = laptop.repo.join("model.bin");
    fs::write(&file, &first).expect("write");
    laptop.silt(&["claude"]);
    let thread = thread_of(laptop);
    laptop.next_turn();
    fs::write(&file, &second).expect("write");
    laptop.next_turn();

    // The push after the change tells the server, with no Hand off.
    let old = blake3::hash(&first).to_hex().to_string();
    let note = || {
        fs::read(world.server.data.join("blob-notes").join(format!("{old}.json")))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
            .unwrap_or_default()
    };
    let listing = |dir: &str| {
        fs::read_dir(laptop.silt_home.join("blobs").join(dir))
            .map(|entries| entries.flatten().map(|entry| entry.file_name().to_string_lossy().into_owned()).collect::<Vec<_>>())
            .unwrap_or_default()
    };
    assert!(
        eventually(|| note()["not_kept"] == true),
        "{}\nheld {:?}\nnot kept {:?}\nold {old}\n{}\n{}",
        note(),
        listing(".held"),
        listing(".not-kept"),
        laptop.stdout(&["diff", &thread]),
        laptop.daemon_log()
    );
    assert_eq!(note()["from"], "laptop");
    // Eviction over a budget of nothing keeps the note, and the version held
    // back now, which only its working file has.
    fs::write(laptop.silt_home.join("storage.json"), r#"{"blob_budget_gib": 0}"#).expect("write");
    laptop.silt(&["daemon", "evict"]);
    assert!(laptop.silt_home.join("blobs/.not-kept").join(&old).is_file(), "{:?}", listing(".not-kept"));
    let new = blake3::hash(&second).to_hex().to_string();
    assert!(listing(".held").contains(&new), "{:?}", listing(".held"));
    let diff = laptop.stdout(&["diff", &thread]);
    assert!(diff.contains("Not kept file b/model.bin: 9.0 MB (changed on this machine before it was uploaded)"), "{diff}");

    // Revert writes back the rest, names this one, and leaves it.
    let reverted = laptop.stdout(&["revert", "--turn", "1"]);
    assert!(reverted.contains("not kept, left as is:\n  model.bin (9.0 MB)"), "{reverted}");
    assert!(!reverted.contains("not on this machine"), "{reverted}");
    assert_eq!(fs::read(&file).expect("reads"), second, "left as it is");

    // The other machine's fork from turn 1 names it, its page says so, and
    // nothing keeps asking for it.
    assert!(eventually(|| home.log_line(&thread).is_some()));
    let forked = home.silt(&["fork", &thread, "--turn", "1"]);
    let said = String::from_utf8_lossy(&forked.stdout);
    assert!(said.contains("not kept, so not in the fork:\n  model.bin (9.0 MB)"), "{said}");
    let checkout = checkout_from(&forked.stderr);
    assert!(!checkout.join("model.bin").exists());
    let fork = home
        .stdout(&["log"])
        .lines()
        .find(|line| line.contains("fork of"))
        .and_then(|line| line.split_whitespace().next())
        .expect("the fork")
        .to_owned();
    let page = home.web("GET", &format!("/api/threads/{fork}/files/at?path=model.bin"), None);
    assert_eq!(page["not_kept"], serde_json::json!({"size": 9 << 20, "from": "laptop", "here": false}), "{page}");
    let waiting = || home.web("GET", &format!("/api/threads/{fork}/waiting"), None);
    assert!(eventually(|| waiting()[0]["why"]["state"] == "not_kept"), "{}", waiting());
    std::thread::sleep(std::time::Duration::from_secs(3));
    assert!(!home.silt_home.join("downloads").join(&old).exists(), "never fetched");
    assert_eq!(waiting()[0]["why"], serde_json::json!({"state": "not_kept", "from": "laptop"}));
}

/// Whether `machine`'s store keeps blob `bytes` as a file, raw or not.
fn kept_as_file(machine: &Machine, bytes: &[u8]) -> bool {
    let hex = blake3::hash(bytes).to_hex().to_string();
    let dir = machine.silt_home.join("blobs").join(&hex[..2]);
    dir.join(&hex[2..]).is_file() || dir.join(format!("{}.zst", &hex[2..])).is_file()
}

/// Makes every blob file of `machine`'s as though last read hours ago.
fn age_blobs(machine: &Machine) {
    let then = std::time::SystemTime::now() - std::time::Duration::from_secs(3 * 60 * 60);
    for dir in fs::read_dir(machine.silt_home.join("blobs")).expect("blobs").flatten() {
        if dir.file_name().len() != 2 {
            continue;
        }
        for file in fs::read_dir(dir.path()).expect("dir").flatten() {
            let _ = fs::File::options().write(true).open(file.path()).and_then(|file| file.set_modified(then));
        }
    }
}

#[test]
fn files_the_server_has_are_evicted_over_budget_and_come_back_when_read() {
    let world = world();
    let laptop = &world.laptop;
    let (first, second) = (noise(64 << 10, 3), noise(64 << 10, 4));
    let file = laptop.repo.join("texture.png");
    fs::write(&file, &first).expect("write");
    laptop.silt(&["claude"]);
    let thread = thread_of(laptop);
    laptop.next_turn();
    fs::write(&file, &second).expect("write");
    laptop.next_turn();
    assert!(kept_as_file(laptop, &first) && kept_as_file(laptop, &second), "both versions are copies here");

    // Nothing goes while the budget holds them.
    age_blobs(laptop);
    let kept = laptop.stdout(&["daemon", "evict"]);
    assert!(kept.starts_with("evicted 0 files"), "{kept}");
    assert!(kept_as_file(laptop, &first) && kept_as_file(laptop, &second));

    // Over the budget, both go once the server has acknowledged them.
    fs::write(laptop.silt_home.join("storage.json"), r#"{"blob_budget_gib": 0}"#).expect("write");
    assert!(
        eventually(|| {
            age_blobs(laptop);
            laptop.silt(&["daemon", "evict"]);
            !kept_as_file(laptop, &first) && !kept_as_file(laptop, &second)
        }),
        "{}",
        laptop.daemon_log()
    );
    assert_eq!(fs::read(&file).expect("reads"), second, "the working file is never touched");

    // A file page shows it by its name, and its blob comes from the server.
    let page = laptop.web("GET", &format!("/api/threads/{thread}/files/at?path=texture.png"), None);
    let hex = blake3::hash(&second).to_hex().to_string();
    assert_eq!(page["media"]["blob"], hex, "{page}");
    let (status, _) = laptop.web_answer("GET", &format!("/api/threads/{thread}/blobs/{hex}"), None);
    assert_eq!(status, "200", "{}", laptop.daemon_log());
    // A fork's checkout fetches what it writes again.
    let forked = laptop.silt(&["fork", &thread]);
    let checkout = checkout_from(&forked.stderr);
    assert!(eventually(|| fs::read(checkout.join("texture.png")).is_ok_and(|bytes| bytes == second)), "{}", laptop.daemon_log());
    assert!(kept_as_file(laptop, &second), "kept again once fetched");
    // As is a revert's.
    let reverted = laptop.stdout(&["revert", &thread, "--turn", "1"]);
    assert_eq!(fs::read(&file).expect("reads"), first, "{reverted}");
    assert!(kept_as_file(laptop, &first));
}

/// Whether a file under `dir` is named with `name` in it.
fn dir_has_name(dir: &Path, name: &str) -> bool {
    fs::read_dir(dir).into_iter().flatten().flatten().any(|entry| {
        entry.file_name().to_string_lossy().contains(name) || (entry.path().is_dir() && dir_has_name(&entry.path(), name))
    })
}

#[test]
fn a_file_waiting_for_its_content_is_written_after_the_daemon_restarts() {
    let world = world();
    let (laptop, home) = (&world.laptop, &world.home);
    let large: Vec<u8> = (0..9 * 1024 * 1024 + 7u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
    fs::write(laptop.repo.join("assets.bin"), &large).expect("write");
    laptop.silt(&["claude"]);
    let thread = thread_of(laptop);
    assert!(eventually(|| home.log_line(&thread).is_some_and(|line| line.contains("2 msgs"))), "{}", home.stdout(&["log"]));
    let checkout = checkout_from(&home.silt(&["resume", &thread]).stderr);
    let waiting = || home.web("GET", &format!("/api/threads/{thread}/waiting"), None);
    let waits =
        |files: &serde_json::Value| files.as_array().is_some_and(|files| files.len() == 1 && files[0]["path"] == "assets.bin");
    assert!(eventually(|| waits(&waiting())), "the file waits: {}", waiting());

    home.silt(&["daemon", "stop"]);
    home.silt(&["log"]);
    assert!(eventually(|| waits(&waiting())), "a restarted daemon still knows the file waits: {}", waiting());
    assert!(!checkout.join("assets.bin").exists());

    laptop.silt(&["handoff", &thread]);
    assert!(
        eventually(|| fs::read(checkout.join("assets.bin")).is_ok_and(|bytes| bytes == large)),
        "the file is written once it arrives, though the daemon restarted meanwhile: {}",
        home.daemon_log()
    );
    assert_eq!(waiting(), serde_json::json!([]), "nothing waits once it's written");
}

#[test]
fn sync_recovers_from_server_restarts_and_rollbacks() {
    let mut world = world();
    let backup = world.root.path().join("server-backup");
    world.laptop.silt(&["claude"]);
    let thread = thread_of(&world.laptop);
    assert!(eventually(|| world.home.log_line(&thread).is_some_and(|line| line.contains("2 msgs"))));

    world.server.stop();
    copy_dir(&world.server.data, &backup);
    world.server.run();
    let status = world.laptop.stdout(&["auth", "status"]);
    assert!(status.contains(&world.server.url), "{status}");

    world.home.silt(&["resume", &thread]);
    assert!(eventually(|| world.laptop.stdout(&["show", &thread]).contains("Continuing at home")));

    world.server.stop();
    fs::remove_dir_all(&world.server.data).expect("remove server data");
    copy_dir(&backup, &world.server.data);
    world.server.run();
    let machine = Machine {
        silt_home: world.root.path().join("fresh"),
        claude_dir: world.root.path().join("fresh-claude"),
        repo: world.home.repo.clone(),
        fake: world.home.fake.clone(),
        agents: world.home.agents.clone(),
    };
    fs::create_dir_all(&machine.claude_dir).expect("mkdir");
    let code = world.server.pairing_code();
    machine.silt(&["auth", "login", "--server", &world.server.url, "--code", &code, "--name", "fresh"]);
    assert!(
        eventually(|| machine.log_line(&thread).is_some_and(|line| line.contains("3 msgs"))),
        "after a rollback the clients push what the server lost: {}",
        machine.stdout(&["log"])
    );
}

/// The commits of every thread ref in the server's git mirror, a bare
/// repository per family.
fn mirrored(server_data: &Path) -> String {
    let Some(mirror) = fs::read_dir(server_data.join("git")).ok().and_then(|mut dirs| dirs.next()).and_then(Result::ok) else {
        return String::new();
    };
    git(&mirror.path(), &["for-each-ref", "--format=%(objectname)", "refs/silt/threads/"])
}

fn dir_contains(dir: &Path, needle: &[u8]) -> bool {
    fs::read_dir(dir).expect("read dir").flatten().any(|entry| {
        let path = entry.path();
        if path.is_dir() {
            dir_contains(&path, needle)
        } else {
            fs::read(&path).is_ok_and(|bytes| bytes.windows(needle.len()).any(|window| window == needle))
        }
    })
}

/// Copies the directory `from` to `to`, as `cp -a` would.
fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("mkdir");
    for entry in fs::read_dir(from).expect("lists") {
        let entry = entry.expect("an entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("a type").is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).expect("copies");
        }
    }
}

#[test]
fn resume_here_uses_the_current_clone() {
    let world = world();
    let (laptop, home) = (&world.laptop, &world.home);
    laptop.silt(&["claude"]);
    let thread = thread_of(laptop);
    assert!(eventually(|| home.log_line(&thread).is_some_and(|line| line.contains("2 msgs"))));

    fs::write(home.repo.join("scratch.txt"), "untracked\n").expect("write");
    let refused = home.run(&["resume", "--here", &thread]);
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("clean working tree"));
    assert!(!laptop.stdout(&["log"]).contains("moved"), "a refused resume leaves the lease alone");
    fs::remove_file(home.repo.join("scratch.txt")).expect("remove");

    let resumed = home.silt(&["resume", "--here", &thread]);
    assert_eq!(checkout_from(&resumed.stderr), home.repo);
    assert_eq!(
        fs::read_to_string(home.repo.join("src/main.rs")).expect("read"),
        "fn main() {}\nfn farewell() {}\nfn home() {}\n"
    );
    assert_eq!(git(&home.repo, &["log", "-1", "--format=%s"]).trim(), "wip, not pushed");
}

#[test]
fn a_client_restored_from_a_backup_recovers_its_work_in_a_fork() {
    let world = world();
    let (laptop, home) = (&world.laptop, &world.home);
    laptop.silt(&["claude"]);
    let thread = thread_of(laptop);
    assert!(eventually(|| home.log_line(&thread).is_some_and(|line| line.contains("2 msgs"))));

    laptop.silt(&["daemon", "stop"]);
    let backup = world.root.path().join("laptop-backup");
    copy_dir(&laptop.silt_home, &backup);
    laptop.silt(&["daemon", "start"]);
    let main = laptop.repo.join("src/main.rs");
    fs::write(&main, fs::read_to_string(&main).expect("read") + "fn synced() {}\n").expect("write");
    laptop.next_turn();
    assert!(eventually(|| home.try_stdout(&["show", &thread]).contains("farewell")
        && laptop.stdout(&["diff", &thread]).contains("+fn synced() {}")));
    assert!(eventually(|| {
        let output = Command::new(env!("CARGO_BIN_EXE_silt"))
            .args(["auth", "status"])
            .env("SILT_HOME", &laptop.silt_home)
            .output()
            .expect("runs");
        output.status.success()
    }));
    std::thread::sleep(std::time::Duration::from_secs(2));

    laptop.silt(&["daemon", "stop"]);
    fs::remove_dir_all(&laptop.silt_home).expect("remove");
    copy_dir(&backup, &laptop.silt_home);
    laptop.silt(&["daemon", "start"]);
    fs::write(&main, fs::read_to_string(&main).expect("read") + "fn after_restore() {}\n").expect("write");
    laptop.next_turn();

    assert!(
        eventually(|| laptop.stdout(&["auth", "status"]).contains("recovery thread")),
        "{}",
        laptop.stdout(&["auth", "status"])
    );
    let log = laptop.stdout(&["log"]);
    let recovery = log
        .lines()
        .find(|line| line.contains(&format!("fork of {thread}")))
        .and_then(|line| line.split_whitespace().next())
        .unwrap_or_else(|| panic!("a recovery fork is listed: {log}"))
        .to_owned();
    assert!(
        eventually(|| laptop.stdout(&["diff", &recovery, "--base", "merge-base"]).contains("+fn after_restore() {}")),
        "{}",
        laptop.stdout(&["diff", &recovery, "--base", "merge-base"])
    );
    assert!(!laptop.stdout(&["diff", &thread]).contains("after_restore"), "the original thread keeps the server's version");
    assert!(fs::read_to_string(&main).expect("read").contains("fn after_restore() {}"), "the disk keeps the local work");
    assert!(
        eventually(|| home.try_stdout(&["in-flight", "src/main.rs"]).contains(&recovery)),
        "the recovery's work reaches the server: {}",
        home.try_stdout(&["in-flight", "src/main.rs"])
    );
}

#[test]
fn a_pin_on_one_machine_reaches_the_persons_other_machines_and_survives_a_restart() {
    let world = world();
    let (laptop, home) = (&world.laptop, &world.home);
    laptop.silt(&["claude"]);
    let thread = thread_of(laptop);
    assert!(eventually(|| home.log_line(&thread).is_some()));

    let pinned = |machine: &Machine| {
        machine.web("GET", "/api/threads", None).as_array().expect("threads").iter().any(|summary| {
            summary["id"].as_str().is_some_and(|id| id.ends_with(&thread))
                && summary["mine"]["pinned"] == serde_json::Value::Bool(true)
        })
    };
    laptop.web("PATCH", &format!("/api/threads/{thread}/state"), Some(serde_json::json!({ "pinned": true })));
    assert!(pinned(laptop));
    assert!(eventually(|| pinned(home)), "the home machine hears of the pin");

    home.silt(&["daemon", "stop"]);
    assert!(eventually(|| pinned(home)), "the pin is kept on the home machine");
}

/// The family of `thread` as the browser's replica gets it from `machine`.
fn replica_family(machine: &Machine, thread: &str) -> silt_log::Family {
    use base64::Engine as _;
    let mut family = silt_log::Family::new();
    let mut after = 0;
    loop {
        let reply = machine.web("GET", &format!("/api/threads/{thread}/replica?after={after}"), None);
        let bytes = base64::engine::general_purpose::STANDARD.decode(reply["deltas"].as_str().expect("deltas")).expect("base64");
        let deltas: Vec<silt_log::Delta> = postcard::from_bytes(&bytes).expect("postcard");
        after += deltas.len();
        for delta in deltas {
            let _ = family.apply(delta, &mut std::collections::HashMap::new());
        }
        if reply["total"].as_u64().is_none_or(|total| after as u64 >= total) {
            return family;
        }
    }
}

#[test]
fn an_edit_pulled_without_its_text_base_fetches_it_and_writes_the_file_as_text() {
    edit_on_a_fetched_text_base(b"base line\n".to_vec(), false);
}

#[test]
fn a_large_text_base_is_kept_compressed_and_read_back_as_its_text() {
    let base: String = (0..20_000).map(|line| format!("base line {line}\n")).collect();
    edit_on_a_fetched_text_base(base.into_bytes(), true);
}

/// An edit on a text base only the laptop holds, raw as a store kept every
/// blob before compression: the home machine fetches the base, kept
/// compressed there when that saves space (ADR 0149), and writes the file.
fn edit_on_a_fetched_text_base(base: Vec<u8>, compressed: bool) {
    use base64::Engine as _;
    use silt_log::{Author, Content, Op};

    let world = world();
    let (laptop, home) = (&world.laptop, &world.home);
    laptop.silt(&["claude"]);
    let short = thread_of(laptop);
    assert!(eventually(|| home.log_line(&short).is_some()), "{}", home.stdout(&["log"]));
    let checkout = checkout_from(&home.silt(&["resume", &short]).stderr);

    // The laptop's browser adds a file on a text base and an edit on it in
    // one go, the base kept in the laptop's blob store as capture keeps one.
    let base = &base[..];
    let hash = silt_types::BlobHash(*blake3::hash(base).as_bytes());
    let hex = hash.to_string();
    let stored = laptop.silt_home.join("blobs").join(&hex[..2]).join(&hex[2..]);
    fs::create_dir_all(stored.parent().expect("a dir")).expect("mkdir");
    fs::write(&stored, base).expect("store the base");
    let summaries = laptop.web("GET", "/api/threads", None);
    let id = summaries
        .as_array()
        .and_then(|all| all.iter().find_map(|summary| summary["id"].as_str().filter(|id| id.ends_with(&short))))
        .expect("the thread")
        .to_owned();
    let thread: silt_types::ThreadId = id.parse().expect("an id");
    let mut family = replica_family(laptop, &id);
    let actor = silt_types::ActorId(0x7e57);
    let op = Op::Create {
        kind: silt_crdt::InodeKind::File,
        parent: silt_crdt::Parent::Root,
        name: "notes.txt".into(),
        content: Content::TextBlob(hash),
        executable: false,
    };
    let created = family.delta(actor, thread, Author::User, 0, family.thread_head(thread), op);
    let mut bases = std::collections::HashMap::from([(silt_log::Base::Blob(hash), String::from_utf8_lossy(base).into_owned())]);
    family.apply(created.clone(), &mut bases).expect("applies");
    let inode = silt_crdt::InodeId(created.span.first());
    let insert = Op::Text { inode, op: silt_crdt::TextOp::Insert { pos: 0, content: "edited\n".into() } };
    let edited = family.delta(actor, thread, Author::User, 0, family.thread_head(thread), insert);
    family.apply(edited.clone(), &mut bases).expect("applies");
    let encoded =
        base64::engine::general_purpose::STANDARD.encode(postcard::to_allocvec(&vec![created, edited]).expect("encodes"));
    laptop.web("POST", &format!("/api/threads/{id}/replica"), Some(serde_json::json!({ "deltas": encoded })));

    let notes = checkout.join("notes.txt");
    let expected = format!("edited\n{}", String::from_utf8_lossy(base));
    assert!(
        eventually(|| fs::read_to_string(&notes).is_ok_and(|text| text == expected)),
        "the home machine fetched the base and wrote the file as text: {:?}\n{}",
        fs::read_to_string(&notes).map(|text| text.len()),
        home.daemon_log()
    );
    assert_eq!(kept_compressed(home, base), compressed, "the base is kept compressed only when that saves space");

    // A base the server doesn't have yet: the laptop lacks it too, so its
    // push can't send it.
    let later = b"later line\n";
    let later_hash = silt_types::BlobHash(*blake3::hash(later).as_bytes());
    let op = Op::Create {
        kind: silt_crdt::InodeKind::File,
        parent: silt_crdt::Parent::Root,
        name: "later.txt".into(),
        content: Content::TextBlob(later_hash),
        executable: false,
    };
    let created = family.delta(actor, thread, Author::User, 0, family.thread_head(thread), op);
    family.apply(created.clone(), &mut bases).expect("applies");
    let encoded = base64::engine::general_purpose::STANDARD.encode(postcard::to_allocvec(&vec![created]).expect("encodes"));
    laptop.web("POST", &format!("/api/threads/{id}/replica"), Some(serde_json::json!({ "deltas": encoded })));
    assert!(
        eventually(|| home.daemon_log().contains("waits for its text base")),
        "the write waits for the base: {}",
        home.daemon_log()
    );
    assert!(!checkout.join("later.txt").exists(), "never written without its base");

    // The base reaches the server by a delta that touches no file, so only
    // the waiting write's retries bring it to the home machine.
    let hex = later_hash.to_string();
    let stored = laptop.silt_home.join("blobs").join(&hex[..2]).join(&hex[2..]);
    fs::create_dir_all(stored.parent().expect("a dir")).expect("mkdir");
    fs::write(&stored, later).expect("store the base");
    let session = silt_log::SessionRef { agent: "claude".into(), id: "notes".into() };
    let attach = Op::Conv(silt_log::ConvOp::Attachment { session, name: "later.txt".into(), blob: later_hash });
    let attached = family.delta(actor, thread, Author::User, 0, family.thread_head(thread), attach);
    let encoded = base64::engine::general_purpose::STANDARD.encode(postcard::to_allocvec(&vec![attached]).expect("encodes"));
    laptop.web("POST", &format!("/api/threads/{id}/replica"), Some(serde_json::json!({ "deltas": encoded })));
    let written = checkout.join("later.txt");
    assert!(
        eventually(|| fs::read_to_string(&written).is_ok_and(|text| text == "later line\n")),
        "written as text once its base arrives: {:?}\n{}",
        fs::read_to_string(&written),
        home.daemon_log()
    );
}

#[test]
fn untracked_text_is_one_base_the_other_machine_resumes_and_edits() {
    use silt_log::Content;

    let world = world();
    let (laptop, home) = (&world.laptop, &world.home);
    let notes = common::long_text("untracked notes");
    let notes = notes.as_str();
    fs::write(laptop.repo.join("notes.md"), notes).expect("write");
    laptop.silt(&["claude"]);
    let short = thread_of(laptop);
    let base = common::text_base(notes);
    assert!(common::holds_blob(&laptop.silt_home, base), "the base is stored once: {}", laptop.daemon_log());
    let id = full_id(laptop, &short);
    let thread: silt_types::ThreadId = id.parse().expect("an id");
    let deltas = common::replica_deltas(|path| laptop.web("GET", path, None), &id);
    let based = format!("{:?}", Content::TextBlob(base));
    assert_eq!(common::file_ops(&deltas, thread, "notes.md"), std::slice::from_ref(&based), "a base and no insert");

    // A second thread in the same folder names the same base and stores nothing more.
    let blobs = common::blob_count(&laptop.silt_home);
    laptop.silt(&["claude"]);
    let second = laptop.web("GET", "/api/threads", None);
    let second = second
        .as_array()
        .and_then(|all| all.iter().find_map(|summary| summary["id"].as_str().filter(|other| *other != id)))
        .expect("a second thread")
        .to_owned();
    let second_deltas = common::replica_deltas(|path| laptop.web("GET", path, None), &second);
    let second_thread: silt_types::ThreadId = second.parse().expect("an id");
    assert_eq!(common::file_ops(&second_deltas, second_thread, "notes.md"), [based]);
    assert_eq!(common::blob_count(&laptop.silt_home), blobs, "no blob added");

    // The home machine fetches the base, writes the file, and its edit is text on it.
    assert!(eventually(|| home.log_line(&short).is_some()), "{}", home.stdout(&["log"]));
    let checkout = checkout_from(&home.silt(&["resume", &short]).stderr);
    assert_eq!(fs::read_to_string(checkout.join("notes.md")).expect("written at home"), notes);
    fs::write(checkout.join("notes.md"), format!("{notes}edited at home\n")).expect("edit");
    home.next_turn();
    assert!(
        eventually(|| laptop.stdout(&["diff", &short]).contains("+edited at home")),
        "the laptop sees the edit: {}\n{}",
        laptop.stdout(&["diff", &short]),
        laptop.daemon_log()
    );
    let deltas = common::replica_deltas(|path| laptop.web("GET", path, None), &id);
    let ops = common::file_ops(&deltas, thread, "notes.md");
    assert!(ops.len() > 1 && ops[1..].iter().all(|op| op == "text"), "edited as text: {ops:?}");
}

/// The full id of the thread whose short id is `short`.
fn full_id(machine: &Machine, short: &str) -> String {
    let summaries = machine.web("GET", "/api/threads", None);
    summaries
        .as_array()
        .and_then(|all| all.iter().find_map(|summary| summary["id"].as_str().filter(|id| id.ends_with(short))))
        .expect("the thread")
        .to_owned()
}

/// The fake Claude's screenshot, as its transcript carries it.
const SCREENSHOT: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

/// The screenshot in the thread's history as `machine`'s web UI reads it.
fn screenshot_entry(machine: &Machine, thread: &str) -> Option<serde_json::Value> {
    let (status, history) = machine.web_answer("GET", &format!("/api/threads/{thread}/history?whole=true"), None);
    if status != "200" {
        return None;
    }
    let history: serde_json::Value = serde_json::from_str(&history).ok()?;
    history["entries"].as_array()?.iter().find(|entry| entry["kind"] == "image").map(|entry| entry["image"].clone())
}

/// What the fake Claude found in its transcript when `machine` resumed it.
fn resumed_screenshot(machine: &Machine, thread: &str) -> String {
    machine.silt_with(&["resume", thread], &[("FAKE_SCREENSHOT", "1")]);
    fs::read_to_string(machine.claude_dir.join("screenshot-restored")).expect("the fake Claude says what it found")
}

#[test]
fn a_computer_screenshot_stays_on_its_machine_and_syncs_as_a_stub() {
    let world = world();
    let (laptop, home) = (&world.laptop, &world.home);
    laptop.silt_with(&["claude"], &[("FAKE_SCREENSHOT", "1")]);
    let thread = thread_of(laptop);

    let here = screenshot_entry(laptop, &thread).expect("the laptop shows the screenshot");
    assert_eq!(here["stored"]["kept_on"], serde_json::Value::Null, "the laptop has it: {here}");
    assert_eq!(here["stored"]["width"], 1, "{here}");
    assert!(
        eventually(|| screenshot_entry(home, &thread).is_some_and(|image| image["stored"]["kept_on"] == "laptop")),
        "the home machine shows where it is: {:?}",
        screenshot_entry(home, &thread)
    );
    assert!(!dir_contains(&world.server.data, SCREENSHOT.as_bytes()), "the screenshot stays off the server");
    assert_eq!(resumed_screenshot(home, &thread), "placeholder", "the agent reads words where it was");
}

#[test]
fn a_workspace_that_syncs_screenshots_syncs_them_whole() {
    let world = world();
    let (laptop, home) = (&world.laptop, &world.home);
    laptop.silt(&["workspace", "policy", "Default", "--computer-sync-screenshots", "on"]);
    laptop.silt_with(&["claude"], &[("FAKE_SCREENSHOT", "1")]);
    let thread = thread_of(laptop);

    assert!(
        eventually(|| screenshot_entry(home, &thread).is_some_and(|image| image["data"] == SCREENSHOT)),
        "the home machine has the screenshot itself: {:?}",
        screenshot_entry(home, &thread)
    );
    assert_eq!(resumed_screenshot(home, &thread), "image");
}
