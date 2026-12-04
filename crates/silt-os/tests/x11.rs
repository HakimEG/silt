//! The X11 display on a real Xvfb: what's drawn is captured, and the input
//! sent reaches a window as a person's would.
#![cfg(target_os = "linux")]

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use silt_os::x11::{Button, Display, SHIFT};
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
    let number = (200..400).find(|n| !PathBuf::from(format!("/tmp/.X{n}-lock")).exists()).expect("a free display");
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
