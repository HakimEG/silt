//! A thread's virtual desktop (ADR 0161): an Xvfb in a sandbox of its own,
//! started through `silt sandbox-run`, that the daemon drives from outside.
#![cfg(target_os = "linux")]

use std::path::Path;
use std::time::{Duration, Instant};

use silt_daemon::computer::{Desktop, DesktopStart, SIZE};

fn ready() -> bool {
    let missing = silt_daemon::sandbox::unavailable(silt_workspace::Backend::Bubblewrap)
        .map(str::to_owned)
        .or_else(|| silt_os::find_program("Xvfb", &silt_os::program_path()).is_none().then(|| "no Xvfb".to_owned()));
    match missing {
        Some(why) if std::env::var_os("SILT_REQUIRE_XVFB").is_some() => panic!("CI has the desktop's tools: {why}"),
        Some(why) => {
            eprintln!("skipped: {why}");
            false
        }
        None => true,
    }
}

fn wait_for(file: &Path, wanted: &str) -> String {
    let began = Instant::now();
    loop {
        let text = std::fs::read_to_string(file).unwrap_or_default();
        if text.contains(wanted) {
            return text;
        }
        assert!(began.elapsed() < Duration::from_secs(10), "{wanted:?} in {}: {text}", file.display());
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_desktop_runs_in_its_own_sandbox_and_is_driven_from_outside() {
    if !ready() {
        return;
    }
    let data = tempfile::tempdir().expect("data dir");
    let checkout = tempfile::tempdir().expect("checkout");
    std::fs::write(checkout.path().join("README.md"), "built").expect("written");
    // The network pasta makes needs a user namespace this machine may not give.
    let reach = silt_workspace::Reach { network: silt_workspace::Network::None, ..silt_workspace::Reach::default() };
    let desktop = Desktop::start(DesktopStart {
        data_dir: data.path(),
        thread: "t1",
        checkout: checkout.path(),
        reach: &reach,
        silt: Path::new(env!("CARGO_BIN_EXE_silt")),
    })
    .await
    .expect("starts");

    let display = desktop.display();
    let shot = tokio::task::spawn_blocking(move || display.lock().expect("display").capture()).await.expect("joins");
    let shot = shot.expect("captures");
    assert_eq!((shot.width, shot.height), SIZE);

    let readme = checkout.path().join("README.md");
    let command = format!(
        "echo display=$DISPLAY; ls /tmp/.X11-unix; cat {}; touch {} 2>/dev/null || echo read-only; ls {} 2>/dev/null || echo no-data; echo done",
        readme.display(),
        checkout.path().join("new").display(),
        data.path().join("desktops").display(),
    );
    desktop.launch(&command).expect("launches");
    let log = wait_for(&data.path().join("desktops/t1/launched.log"), "done");
    for seen in ["display=:0", "X0", "built", "read-only", "no-data"] {
        assert!(log.contains(seen), "{seen:?} in: {log}");
    }
    assert!(!checkout.path().join("new").exists());
    desktop.stop().await;
}
