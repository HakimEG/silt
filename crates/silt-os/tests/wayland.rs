//! The Wayland desktop's frames and input against a real compositor:
//! mutter, headless, in a private D-Bus session with PipeWire. mutter's own
//! ScreenCast and RemoteDesktop interfaces stand in for the portal, whose
//! dialog needs a person; everything below the portal is what a real
//! session runs. Skipped where mutter, PipeWire, WirePlumber or zenity
//! aren't installed.
#![cfg(target_os = "linux")]

use std::collections::HashMap;
use std::io::Read as _;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use silt_computer::OsPoint;
use silt_os::wayland::Desktop;
use silt_os::wayland::eis::button;
use silt_os::wayland::portal::SharedWindow;
use zbus::blocking::Connection;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

const DISPLAY: &str = "wayland-silt-test";

struct Stack {
    dir: tempfile::TempDir,
    children: Vec<Child>,
}

impl Stack {
    fn runtime(&self) -> PathBuf {
        self.dir.path().join("run")
    }

    fn bus(&self) -> String {
        format!("unix:path={}", self.runtime().join("bus").display())
    }

    fn command(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        command
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", self.dir.path())
            .env("XDG_CONFIG_HOME", self.dir.path().join("config"))
            .env("XDG_RUNTIME_DIR", self.runtime())
            .env("DBUS_SESSION_BUS_ADDRESS", self.bus())
            .env("WAYLAND_DISPLAY", DISPLAY)
            .env("GDK_BACKEND", "wayland")
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        command
    }

    fn start(&mut self, program: &str, args: &[&str]) {
        let child = self.command(program).args(args).stdout(Stdio::null()).spawn().expect(program);
        self.children.push(child);
    }
}

impl Drop for Stack {
    fn drop(&mut self) {
        for child in self.children.iter_mut().rev() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn installed(program: &str) -> bool {
    which::which(program).is_ok()
}

fn wait_for(what: &str, mut ready: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(20);
    while !ready() {
        assert!(Instant::now() < until, "{what} didn't come up");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// D-Bus, PipeWire, WirePlumber and a headless mutter.
fn stack() -> Option<Stack> {
    if !["dbus-daemon", "pipewire", "wireplumber", "mutter", "zenity"].iter().all(|program| installed(program)) {
        eprintln!("skipped: needs dbus-daemon, pipewire, wireplumber, mutter and zenity");
        return None;
    }
    let mut stack = Stack { dir: tempfile::tempdir().expect("temp dir"), children: Vec::new() };
    std::fs::create_dir(stack.runtime()).expect("runtime dir");
    // WirePlumber's Bluetooth monitor needs logind, which a container lacks.
    let bluetooth = stack.dir.path().join("config/wireplumber/bluetooth.lua.d");
    std::fs::create_dir_all(&bluetooth).expect("WirePlumber's config");
    std::fs::write(bluetooth.join("51-silt.lua"), "bluez_monitor.enabled = false\nbluez_midi_monitor.enabled = false\n")
        .expect("WirePlumber's config");
    let address = format!("--address={}", stack.bus());
    stack.start("dbus-daemon", &["--session", "--nofork", &address]);
    let runtime = stack.runtime();
    wait_for("D-Bus", || runtime.join("bus").exists());
    stack.start("pipewire", &[]);
    wait_for("PipeWire", || runtime.join("pipewire-0").exists());
    stack.start("wireplumber", &[]);
    stack
        .start("mutter", &["--headless", "--wayland", "--no-x11", "--virtual-monitor", "1024x768", "--wayland-display", DISPLAY]);
    wait_for("mutter", || runtime.join(DISPLAY).exists());
    Some(stack)
}

fn call<B>(conn: &Connection, name: &str, path: &str, interface: &str, method: &str, body: &B) -> zbus::Message
where
    B: serde::Serialize + zbus::zvariant::DynamicType,
{
    conn.call_method(Some(name), path, Some(interface), method, body).unwrap_or_else(|error| panic!("{method}: {error}"))
}

/// A remote desktop session recording the focused window, as the portal's
/// GNOME backend makes one: its stream, and the connections for frames and
/// input.
fn record_focused_window(stack: &Stack, conn: &Connection) -> (SharedWindow, std::os::fd::OwnedFd, std::os::fd::OwnedFd) {
    const RD: &str = "org.gnome.Mutter.RemoteDesktop";
    const SC: &str = "org.gnome.Mutter.ScreenCast";
    let session: OwnedObjectPath =
        call(conn, RD, "/org/gnome/Mutter/RemoteDesktop", RD, "CreateSession", &()).body().deserialize().expect("a session");
    let id: OwnedValue =
        call(conn, RD, session.as_str(), "org.freedesktop.DBus.Properties", "Get", &(format!("{RD}.Session"), "SessionId"))
            .body()
            .deserialize()
            .expect("its id");
    let id = String::try_from(id).expect("a string");
    let options: HashMap<&str, Value<'_>> = HashMap::from([("remote-desktop-session-id", Value::from(id))]);
    let cast: OwnedObjectPath =
        call(conn, SC, "/org/gnome/Mutter/ScreenCast", SC, "CreateSession", &(options,)).body().deserialize().expect("a cast");
    let mut stream = None;
    wait_for("a window to record", || {
        let none: HashMap<&str, Value<'_>> = HashMap::new();
        let recorded =
            conn.call_method(Some(SC), cast.as_str(), Some(format!("{SC}.Session").as_str()), "RecordWindow", &(none,));
        stream = recorded.ok().and_then(|reply| reply.body().deserialize::<OwnedObjectPath>().ok());
        stream.is_some()
    });
    let stream = stream.expect("a stream");
    let proxy = zbus::blocking::Proxy::new(conn, SC, stream.as_str(), format!("{SC}.Stream")).expect("its proxy");
    let mut added = proxy.receive_signal("PipeWireStreamAdded").expect("its signal");
    call(conn, RD, session.as_str(), &format!("{RD}.Session"), "Start", &());
    let node: u32 = added.next().expect("a node").body().deserialize().expect("its id");
    let parameters: HashMap<String, OwnedValue> = proxy.get_property("Parameters").expect("its parameters");
    let mapping_id = parameters.get("mapping-id").and_then(|id| String::try_from(id.clone()).ok());
    let none: HashMap<&str, Value<'_>> = HashMap::new();
    let eis: zbus::zvariant::OwnedFd = call(conn, RD, session.as_str(), &format!("{RD}.Session"), "ConnectToEIS", &(none,))
        .body()
        .deserialize()
        .expect("an EIS connection");
    let pipewire = UnixStream::connect(stack.runtime().join("pipewire-0")).expect("PipeWire's socket");
    (SharedWindow { node, mapping_id }, pipewire.into(), eis.into())
}

fn count_shade(capture: &silt_computer::Capture) -> usize {
    capture.rgba.as_chunks::<4>().0.iter().filter(|pixel| pixel[..3] != [0, 0, 0]).count()
}

#[test]
fn a_shared_window_is_seen_and_typed_into() {
    let Some(stack) = stack() else { return };
    let mut zenity =
        stack.command("zenity").args(["--entry", "--title=Silt", "--text=Name"]).stdout(Stdio::piped()).spawn().expect("zenity");
    let conn = zbus::blocking::connection::Builder::address(stack.bus().as_str())
        .and_then(|builder| builder.build())
        .expect("the test's bus");
    let (window, pipewire, eis) = record_focused_window(&stack, &conn);
    let mut desktop = Desktop::on(pipewire, eis, vec![window]).expect("the shared window opens");
    // A headless compositor has no keyboard or pointer until the session's
    // virtual ones appear; its clients take a moment to see them.
    std::thread::sleep(Duration::from_secs(1));

    let screen = desktop.capture().expect("a capture");
    assert_eq!(screen.size, desktop.size());
    assert!(screen.size.width > 100 && screen.size.height > 50, "a dialog's size, not {:?}", screen.size);
    assert!(count_shade(&screen) > screen.rgba.len() / 4 / 3, "the window's pixels, not black");

    let outside = OsPoint { x: f64::from(screen.size.width) + 5.0, y: 5.0 };
    assert!(matches!(desktop.move_to(outside), Err(silt_os::wayland::WaylandError::Outside)));

    // zenity's entry sits just below the middle of its dialog.
    let entry = OsPoint { x: f64::from(screen.size.width) * 0.5, y: f64::from(screen.size.height) * 0.52 };
    desktop.move_to(entry).expect("the pointer moves");
    assert_eq!(desktop.cursor(), entry);
    desktop.button(button::LEFT, true).expect("pressed");
    desktop.button(button::LEFT, false).expect("released");
    // A character no key on the keymap types is refused before any is sent.
    assert!(matches!(
        desktop.text("aü"),
        Err(silt_os::wayland::WaylandError::Input(silt_os::wayland::eis::EisError::NoKey(c))) if c == "ü"
    ));
    desktop.text("Silt 2!").expect("typed");
    desktop.key(0xff0d, true).expect("Enter");
    desktop.key(0xff0d, false).expect("Enter");

    let until = Instant::now() + Duration::from_secs(10);
    while zenity.try_wait().expect("zenity").is_none() {
        assert!(Instant::now() < until, "zenity didn't take Enter");
        std::thread::sleep(Duration::from_millis(100));
    }
    let mut typed = String::new();
    zenity.stdout.take().expect("its output").read_to_string(&mut typed).expect("read");
    assert_eq!(typed.trim_end(), "Silt 2!");
}
