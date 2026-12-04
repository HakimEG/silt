//! The X11 display on a real Xvfb: what's drawn is captured, and the input
//! sent reaches a window as a person's would.
#![cfg(target_os = "linux")]

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use silt_os::x11::{Button, Display, ESCAPE, EscapeWatch, Focus, SHIFT};
use x11rb::connection::Connection as _;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, PropMode, WindowClass};
use x11rb::rust_connection::{DefaultStream, RustConnection};
use x11rb::wrapper::ConnectionExt as _;

struct Xvfb {
    child: Child,
    socket: PathBuf,
}

impl Drop for Xvfb {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// An Xvfb on a free display, once it answers; `None` without Xvfb, unless
/// the gate's CI, which installs it, says it's required.
fn xvfb() -> Option<Xvfb> {
    if which::which("Xvfb").is_err() {
        assert!(std::env::var_os("SILT_REQUIRE_XVFB").is_none(), "CI installs Xvfb");
        eprintln!("skipped: no Xvfb");
        return None;
    }
    // Tests run at once, so each takes a number of its own before looking
    // for a free one.
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(200);
    let number = std::iter::repeat_with(|| NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst))
        .take_while(|n| *n < 400)
        .find(|n| !PathBuf::from(format!("/tmp/.X{n}-lock")).exists())
        .expect("a free display");
    let child = Command::new("Xvfb")
        .args([format!(":{number}"), "-screen".into(), "0".into(), "640x400x24".into(), "-nolisten".into(), "tcp".into()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("starts Xvfb");
    let socket = PathBuf::from(format!("/tmp/.X11-unix/X{number}"));
    let started = Instant::now();
    while std::os::unix::net::UnixStream::connect(&socket).is_err() {
        assert!(started.elapsed() < Duration::from_secs(10), "Xvfb answers");
        std::thread::sleep(Duration::from_millis(20));
    }
    Some(Xvfb { child, socket })
}

fn client(socket: &PathBuf) -> RustConnection {
    let (stream, _) =
        DefaultStream::from_unix_stream(std::os::unix::net::UnixStream::connect(socket).expect("connects")).expect("stream");
    RustConnection::connect_to_stream(stream, 0).expect("a client")
}

fn next_event(conn: &RustConnection, wanted: impl Fn(&Event) -> bool) -> Event {
    let started = Instant::now();
    loop {
        if let Some(event) = conn.poll_for_event().expect("events")
            && wanted(&event)
        {
            return event;
        }
        assert!(started.elapsed() < Duration::from_secs(5), "the event arrives");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn captures_the_screen_and_drives_a_window() {
    let Some(xvfb) = xvfb() else { return };
    let app = client(&xvfb.socket);
    let screen = &app.setup().roots[0];
    let window = app.generate_id().expect("id");
    let events = EventMask::KEY_PRESS | EventMask::BUTTON_PRESS | EventMask::EXPOSURE;
    app.create_window(
        screen.root_depth,
        window,
        screen.root,
        20,
        10,
        300,
        200,
        0,
        WindowClass::INPUT_OUTPUT,
        screen.root_visual,
        &CreateWindowAux::new().background_pixel(0xff_0000).event_mask(events),
    )
    .expect("a window");
    app.change_property8(PropMode::REPLACE, window, AtomEnum::WM_NAME, AtomEnum::STRING, b"Ledger").expect("titled");
    app.change_property8(PropMode::REPLACE, window, AtomEnum::WM_CLASS, AtomEnum::STRING, b"ledger\0Ledger\0").expect("classed");
    app.map_window(window).expect("mapped");
    app.flush().expect("flushed");
    next_event(&app, |event| matches!(event, Event::Expose(_)));
    app.set_input_focus(x11rb::protocol::xproto::InputFocus::PARENT, window, 0u32).expect("focused");
    app.flush().expect("flushed");

    let mut display = Display::connect(&xvfb.socket).expect("connects");
    assert_eq!(display.size(), (640, 400));
    let shot = display.capture().expect("captures");
    assert_eq!((shot.width, shot.height, shot.rgb.len()), (640, 400, 640 * 400 * 3));
    assert_eq!(shot.pixel(100, 100), [255, 0, 0], "inside the window");
    assert_eq!(shot.pixel(5, 5), [0, 0, 0], "the root outside it");

    let windows = display.windows().expect("lists");
    let ledger = windows.iter().find(|listed| listed.id == window).expect("listed");
    assert_eq!((ledger.title.as_str(), ledger.class.as_str()), ("Ledger", "Ledger"));
    assert_eq!((ledger.x, ledger.y, ledger.width, ledger.height), (20, 10, 300, 200));

    display.move_pointer(120, 60).expect("moves");
    display.button(Button::Left, true).expect("presses");
    display.button(Button::Left, false).expect("releases");
    display.sync().expect("synced");
    assert_eq!(display.pointer().expect("pointer"), (120, 60));
    let Event::ButtonPress(click) = next_event(&app, |event| matches!(event, Event::ButtonPress(_))) else { unreachable!() };
    assert_eq!((click.detail, click.event_x, click.event_y), (1, 100, 50), "at the window's own coordinates");

    let mapping = |conn: &RustConnection, code: u8| {
        let setup = conn.setup();
        let reply = conn
            .get_keyboard_mapping(setup.min_keycode, setup.max_keycode - setup.min_keycode + 1)
            .expect("asks")
            .reply()
            .expect("mapping");
        let per = usize::from(reply.keysyms_per_keycode);
        reply.keysyms[usize::from(code - setup.min_keycode) * per..][..per].to_vec()
    };
    for (c, keysym, shifted) in [('a', 0x61, false), ('A', 0x41, true), ('€', 0x0100_20ac, false)] {
        display.type_char(c).expect("types");
        display.sync().expect("synced");
        let typed = |event: &Event| matches!(event, Event::KeyPress(key) if !mapping(&app, key.detail).contains(&SHIFT));
        let Event::KeyPress(key) = next_event(&app, typed) else { unreachable!() };
        assert!(mapping(&app, key.detail).contains(&keysym), "{c} is typed by a key with its keysym");
        let shift = u16::from(x11rb::protocol::xproto::KeyButMask::SHIFT);
        assert_eq!(u16::from(key.state) & shift != 0, shifted, "{c} with Shift only where needed");
    }
}

fn atom(conn: &RustConnection, name: &[u8]) -> u32 {
    conn.intern_atom(false, name).expect("asks").reply().expect("an atom").atom
}

/// A mapped window at `at`, `size`, with a class, a process and a frame
/// around it as a window manager would make, or none.
fn window(
    conn: &RustConnection,
    parent: u32,
    at: (i16, i16),
    size: (u16, u16),
    class: Option<&[u8]>,
    pid: u32,
    popup: bool,
) -> u32 {
    let screen = &conn.setup().roots[0];
    let id = conn.generate_id().expect("id");
    let aux = CreateWindowAux::new().background_pixel(0xffffff).override_redirect(u32::from(popup));
    conn.create_window(screen.root_depth, id, parent, at.0, at.1, size.0, size.1, 0, WindowClass::INPUT_OUTPUT, 0, &aux)
        .expect("a window");
    if let Some(class) = class {
        conn.change_property8(PropMode::REPLACE, id, AtomEnum::WM_CLASS, AtomEnum::STRING, class).expect("classed");
        let state = atom(conn, b"WM_STATE");
        conn.change_property32(PropMode::REPLACE, id, state, state, &[1, 0]).expect("managed");
    }
    let net_pid = atom(conn, b"_NET_WM_PID");
    conn.change_property32(PropMode::REPLACE, id, net_pid, AtomEnum::CARDINAL, &[pid]).expect("its process");
    conn.map_window(id).expect("mapped");
    id
}

#[test]
fn lists_the_stack_with_each_app_and_where_keys_go() {
    let Some(xvfb) = xvfb() else { return };
    let app = client(&xvfb.socket);
    let root = app.setup().roots[0].root;
    let display = Display::connect(&xvfb.socket).expect("connects");
    assert_eq!(display.focus().expect("focus"), Focus::Pointer, "a bare server's focus follows the pointer");

    let ledger = window(&app, root, (10, 10), (200, 100), Some(b"ledger\0Ledger\0"), 41, false);
    // A window manager's frame, with the client inside it.
    let frame = window(&app, root, (100, 50), (300, 200), None, 0, false);
    let mail = window(&app, frame, (0, 20), (300, 180), Some(b"mail\0Mail\0"), 42, false);
    // The ledger's menu, a popup with no class of its own.
    window(&app, root, (20, 20), (50, 80), None, 41, true);
    app.set_input_focus(x11rb::protocol::xproto::InputFocus::PARENT, mail, 0u32).expect("focused");
    app.sync().expect("synced");

    let stack = display.stack().expect("lists");
    let seen: Vec<(&str, i16, i16, u16, u16)> =
        stack.iter().map(|window| (window.class.as_str(), window.x, window.y, window.width, window.height)).collect();
    assert_eq!(seen, [("Ledger", 10, 10, 200, 100), ("Mail", 100, 50, 300, 200), ("Ledger", 20, 20, 50, 80)]);
    assert_eq!((stack[0].id, stack[1].id), (ledger, frame));
    assert_eq!(display.focus().expect("focus"), Focus::Window(frame), "the frame holding the focused client");
}

/// Escape held through Silt's own XTest keyboard isn't the person's, so it
/// never stops anything; held on another keyboard, it does.
#[test]
fn escape_held_on_a_real_keyboard_stops_and_silts_own_does_not() {
    use x11rb::protocol::xinput::{self, ConnectionExt as _};

    let Some(xvfb) = xvfb() else { return };
    let name = format!(":{}", xvfb.socket.file_name().and_then(|name| name.to_str()).expect("X<n>").trim_start_matches('X'));
    let (fired, heard) = std::sync::mpsc::channel();
    let watch = EscapeWatch::start(Some(&name), move || {
        let _ = fired.send(());
    })
    .expect("watches");

    let mut silt = Display::connect(&xvfb.socket).expect("connects");
    silt.key(ESCAPE, true).expect("holds");
    silt.sync().expect("synced");
    assert!(heard.recv_timeout(Duration::from_millis(1600)).is_err(), "Silt's own Escape is left out");
    silt.key(ESCAPE, false).expect("lets go");
    silt.sync().expect("synced");

    // A second keyboard, as a person's: a master pair of its own, whose
    // XTest device this client's input goes through.
    let person = client(&xvfb.socket);
    person.xinput_xi_query_version(2, 2).expect("asks").reply().expect("XInput 2.2");
    let add = xinput::HierarchyChange {
        len: 0,
        data: xinput::HierarchyChangeData::AddMaster(xinput::HierarchyChangeDataAddMaster {
            send_core: true,
            enable: true,
            name: b"Person".to_vec(),
        }),
    };
    person.xinput_xi_change_hierarchy(&[add]).expect("asks").check().expect("a new master");
    let devices = person.xinput_xi_query_device(xinput::Device::ALL).expect("asks").reply().expect("devices").infos;
    let pointer = devices.iter().find(|device| device.name == b"Person pointer").expect("its pointer").deviceid;
    person.xinput_xi_set_client_pointer(0u32, pointer).expect("asks").check().expect("its pointer");
    let setup = person.setup();
    let mapping = person
        .get_keyboard_mapping(setup.min_keycode, setup.max_keycode - setup.min_keycode + 1)
        .expect("asks")
        .reply()
        .expect("mapping");
    let per = usize::from(mapping.keysyms_per_keycode);
    let escape = (setup.min_keycode..=setup.max_keycode)
        .find(|code| mapping.keysyms[usize::from(code - setup.min_keycode) * per..][..per].contains(&ESCAPE))
        .expect("a key for Escape");
    let press = |kind: u8| {
        x11rb::protocol::xtest::ConnectionExt::xtest_fake_input(&person, kind, escape, 0, 0, 0, 0, 0).expect("presses");
        person.flush().expect("flushed");
    };
    press(x11rb::protocol::xproto::KEY_PRESS_EVENT);
    std::thread::sleep(Duration::from_millis(400));
    press(x11rb::protocol::xproto::KEY_RELEASE_EVENT);
    assert!(heard.recv_timeout(Duration::from_millis(900)).is_err(), "a tap doesn't stop");
    press(x11rb::protocol::xproto::KEY_PRESS_EVENT);
    heard.recv_timeout(Duration::from_secs(3)).expect("a held Escape stops");
    press(x11rb::protocol::xproto::KEY_RELEASE_EVENT);
    drop(watch);
}
