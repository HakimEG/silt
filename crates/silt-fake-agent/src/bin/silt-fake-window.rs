//! A window on an X display for computer use's tests (ADR 0161): it logs
//! each click and key it gets to `$HOME/fake-window.log`, as
//! `click <x> <y> <button>` and `key <keysym>`, after `ready`.

#[cfg(target_os = "linux")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::io::Write as _;

    use x11rb::connection::Connection as _;
    use x11rb::protocol::Event;
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, PropMode, WindowClass};
    use x11rb::wrapper::ConnectionExt as _;

    let home = std::env::var_os("HOME").ok_or("no HOME")?;
    let mut log =
        std::fs::OpenOptions::new().create(true).append(true).open(std::path::Path::new(&home).join("fake-window.log"))?;
    let (conn, screen) = x11rb::connect(None)?;
    let screen = &conn.setup().roots[screen];
    let window = conn.generate_id()?;
    let events = EventMask::KEY_PRESS | EventMask::BUTTON_PRESS | EventMask::EXPOSURE;
    let aux = CreateWindowAux::new().background_pixel(screen.white_pixel).event_mask(events);
    conn.create_window(screen.root_depth, window, screen.root, 100, 100, 400, 300, 0, WindowClass::INPUT_OUTPUT, 0, &aux)?;
    conn.change_property8(PropMode::REPLACE, window, AtomEnum::WM_NAME, AtomEnum::STRING, b"Fake window")?;
    conn.change_property8(PropMode::REPLACE, window, AtomEnum::WM_CLASS, AtomEnum::STRING, b"fake-window\0FakeWindow\0")?;
    conn.map_window(window)?;
    conn.flush()?;
    let setup = conn.setup();
    let (first, count) = (setup.min_keycode, setup.max_keycode - setup.min_keycode + 1);
    let mut focused = false;
    loop {
        match conn.wait_for_event()? {
            // With no window manager, the window takes the focus itself.
            Event::Expose(_) if !focused => {
                conn.set_input_focus(x11rb::protocol::xproto::InputFocus::PARENT, window, 0u32)?;
                conn.flush()?;
                focused = true;
                writeln!(log, "ready")?;
            }
            Event::ButtonPress(click) => writeln!(log, "click {} {} {}", click.event_x, click.event_y, click.detail)?,
            Event::KeyPress(key) => {
                // Mappings change as keys are given keysyms, so read it now.
                let mapping = conn.get_keyboard_mapping(first, count)?.reply()?;
                let per = usize::from(mapping.keysyms_per_keycode);
                let at = usize::from(key.detail - first) * per;
                let shifted = u16::from(key.state) & u16::from(x11rb::protocol::xproto::KeyButMask::SHIFT) != 0;
                let keysym = mapping.keysyms.get(at + usize::from(shifted)).filter(|sym| **sym != 0).or(mapping.keysyms.get(at));
                writeln!(log, "key {:#x}", keysym.copied().unwrap_or_default())?;
            }
            _ => {}
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("silt-fake-window runs on Linux's X11 only");
    std::process::exit(1);
}
