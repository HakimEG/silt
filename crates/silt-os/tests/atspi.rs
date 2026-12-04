//! The accessibility tree of a real GTK window on a real Xvfb, read over its
//! own accessibility bus and acted on.
#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use silt_os::atspi::{Accessibility, Act, Acted, Node};

/// Kills what it started when the test ends.
struct Started(Vec<Child>);

impl Drop for Started {
    fn drop(&mut self) {
        for child in &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

const A11Y_CONFIG: &str = "/usr/share/defaults/at-spi2/accessibility.conf";

/// A Python that has GTK 3's bindings; distributions pin them to their own
/// Python, which needn't be the first on `PATH`.
fn gtk_python() -> Option<PathBuf> {
    let candidates = ["python3", "/usr/bin/python3", "/usr/bin/python3.12", "/usr/bin/python3.13", "/usr/bin/python3.11"];
    candidates.iter().map(PathBuf::from).find(|python| {
        Command::new(python)
            .args(["-c", "import gi; gi.require_version('Gtk', '3.0'); from gi.repository import Gtk"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    })
}

fn wait_for(what: &str, mut ready: impl FnMut() -> bool) {
    let started = Instant::now();
    while !ready() {
        assert!(started.elapsed() < Duration::from_secs(15), "{what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// An Xvfb, an accessibility bus and the counter window on them; `None`
/// without the tools, unless the gate's CI, which installs them, says
/// they're required.
fn desktop(dir: &Path) -> Option<(Started, PathBuf)> {
    let missing = if which::which("Xvfb").is_err() {
        Some("Xvfb")
    } else if which::which("dbus-daemon").is_err() || !Path::new(A11Y_CONFIG).exists() {
        Some("dbus-daemon and at-spi2-core")
    } else {
        None
    };
    let python = gtk_python();
    if let Some(missing) = missing.or_else(|| python.is_none().then_some("python3-gi and gir1.2-gtk-3.0")) {
        assert!(std::env::var_os("SILT_REQUIRE_XVFB").is_none(), "CI installs {missing}");
        eprintln!("skipped: no {missing}");
        return None;
    }
    let number = (400..600).find(|n| !PathBuf::from(format!("/tmp/.X{n}-lock")).exists()).expect("a free display");
    let bus = dir.join("a11y");
    let address = format!("unix:path={}", bus.display());
    let mut started = Started(Vec::new());
    started.0.push(
        Command::new("Xvfb")
            .args([format!(":{number}"), "-screen".into(), "0".into(), "800x600x24".into(), "-nolisten".into(), "tcp".into()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("starts Xvfb"),
    );
    started.0.push(
        Command::new("dbus-daemon")
            .args(["--nofork", "--config-file", A11Y_CONFIG])
            .arg(format!("--address={address}"))
            .env("AT_SPI_BUS_ADDRESS", &address)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("starts the accessibility bus"),
    );
    wait_for("the X server answers", || PathBuf::from(format!("/tmp/.X11-unix/X{number}")).exists());
    wait_for("the bus answers", || std::os::unix::net::UnixStream::connect(&bus).is_ok());
    started.0.push(
        Command::new(python.expect("checked"))
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/counter.py"))
            .env("DISPLAY", format!(":{number}"))
            .env("AT_SPI_BUS_ADDRESS", &address)
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .env_remove("NO_AT_BRIDGE")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("starts the window"),
    );
    Some((started, bus))
}

fn find<'a>(node: &'a Node, role: &str, name: &str) -> Option<&'a Node> {
    if node.role == role && node.name == name {
        return Some(node);
    }
    node.children.iter().find_map(|child| find(child, role, name))
}

#[test]
fn reads_a_window_s_tree_and_acts_on_its_nodes() {
    let dir = tempfile::tempdir().expect("a folder");
    let Some((_started, bus)) = desktop(dir.path()) else { return };
    let ax = Accessibility::connect(&bus).expect("connects");
    let mut tree = None;
    wait_for("the window is in the tree", || {
        tree = ax.tree(500).ok().filter(|tree| find(tree, "label", "clicks: 0").is_some());
        tree.is_some()
    });
    let tree = tree.expect("read");
    let count = find(&tree, "button", "Count").expect("the button");
    let bounds = count.bounds.expect("the button's place on screen");
    assert!(bounds.width > 0 && bounds.height > 0, "{bounds:?}");
    let note = find(&tree, "text", "Note").expect("the field");
    assert_eq!(note.value.as_deref(), Some("draft"));
    assert!(note.states.contains(&"editable"), "{:?}", note.states);

    assert_eq!(ax.act(&count.handle, Act::Click).expect("clicks"), Acted::Done);
    wait_for("the click counted", || ax.tree(500).is_ok_and(|tree| find(&tree, "label", "clicks: 1").is_some()));

    assert_eq!(ax.act(&note.handle, Act::SetValue("final")).expect("sets"), Acted::Done);
    let tree = ax.tree(500).expect("read");
    assert_eq!(find(&tree, "text", "Note").and_then(|n| n.value.as_deref()), Some("final"));

    let agree = find(&tree, "check box", "Agree").expect("the check box");
    assert!(!agree.states.contains(&"checked"));
    ax.act(&agree.handle, Act::Click).expect("ticks");
    wait_for("it's ticked", || {
        ax.tree(500).is_ok_and(|tree| find(&tree, "check box", "Agree").is_some_and(|n| n.states.contains(&"checked")))
    });

    assert!(ax.act(&note.handle, Act::Expand).is_err(), "a field has nothing to expand");
    assert!(ax.act(&count.handle, Act::Focus).is_ok(), "a button takes focus");
}
