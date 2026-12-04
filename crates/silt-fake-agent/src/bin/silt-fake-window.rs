//! A window on an X display for computer use's tests (ADR 0161): it logs
//! each click and key it gets as `click <x> <y> <button>` and `key <keysym>`,
//! after `ready`, to `FAKE_WINDOW_LOG`, by default `$HOME/fake-window.log`.
//!
//! `FAKE_WINDOW_CLASS` (`FakeWindow`), `FAKE_WINDOW_GEOMETRY`
//! (`400x300+100+100`) and `FAKE_WINDOW_COLOR` (`ffffff`) shape it, and
//! `FAKE_WINDOW_FOCUS=0` leaves the focus where it is.
//!
//! `silt-fake-window hold-escape <ms>` instead holds Escape that long on a
//! keyboard of its own, as a person's would be, and exits.

#[cfg(target_os = "linux")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::io::Write as _;

    use x11rb::connection::Connection as _;
    use x11rb::protocol::Event;
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, PropMode, WindowClass};
    use x11rb::wrapper::ConnectionExt as _;

    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("hold-escape") {
        let ms = args.get(1).and_then(|ms| ms.parse().ok()).unwrap_or(1500);
        return hold_escape(std::time::Duration::from_millis(ms));
    }
    let var = |name: &str, default: &str| std::env::var(name).unwrap_or_else(|_| default.to_owned());
    let log = match std::env::var_os("FAKE_WINDOW_LOG") {
        Some(log) => std::path::PathBuf::from(log),
        None => std::path::Path::new(&std::env::var_os("HOME").ok_or("no HOME")?).join("fake-window.log"),
    };
    let mut log = std::fs::OpenOptions::new().create(true).append(true).open(log)?;
    let class = var("FAKE_WINDOW_CLASS", "FakeWindow");
    let geometry = var("FAKE_WINDOW_GEOMETRY", "400x300+100+100");
    let (size, at) = geometry.split_once('+').ok_or("geometry is WxH+X+Y")?;
    let (width, height) = size.split_once('x').ok_or("geometry is WxH+X+Y")?;
    let (x, y) = at.split_once('+').ok_or("geometry is WxH+X+Y")?;
    let color = u32::from_str_radix(&var("FAKE_WINDOW_COLOR", "ffffff"), 16)?;
    let take_focus = var("FAKE_WINDOW_FOCUS", "1") != "0";

    let (conn, screen) = x11rb::connect(None)?;
    let screen = &conn.setup().roots[screen];
    let window = conn.generate_id()?;
    let events = EventMask::KEY_PRESS | EventMask::BUTTON_PRESS | EventMask::EXPOSURE;
    let aux = CreateWindowAux::new().background_pixel(color).event_mask(events);
    conn.create_window(
        screen.root_depth,
        window,
        screen.root,
        x.parse()?,
        y.parse()?,
        width.parse()?,
        height.parse()?,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &aux,
    )?;
    conn.change_property8(PropMode::REPLACE, window, AtomEnum::WM_NAME, AtomEnum::STRING, b"Fake window")?;
    let wm_class = format!("{}\0{class}\0", class.to_ascii_lowercase());
    conn.change_property8(PropMode::REPLACE, window, AtomEnum::WM_CLASS, AtomEnum::STRING, wm_class.as_bytes())?;
    conn.map_window(window)?;
    conn.flush()?;
    let setup = conn.setup();
    let (first, count) = (setup.min_keycode, setup.max_keycode - setup.min_keycode + 1);
    let mut ready = false;
    loop {
        match conn.wait_for_event()? {
            // With no window manager, the window takes the focus itself.
            Event::Expose(_) if !ready => {
                if take_focus {
                    conn.set_input_focus(x11rb::protocol::xproto::InputFocus::PARENT, window, 0u32)?;
                    conn.flush()?;
                }
                ready = true;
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

/// Holds Escape on a keyboard that isn't Silt's: a master pair of its own,
/// whose XTest device this client's input then goes through.
#[cfg(target_os = "linux")]
fn hold_escape(held: std::time::Duration) -> Result<(), Box<dyn std::error::Error>> {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xinput::{self, ConnectionExt as _};
    use x11rb::protocol::xproto::ConnectionExt as _;
    use x11rb::protocol::xtest::ConnectionExt as _;
    use x11rb::wrapper::ConnectionExt as _;

    const ESCAPE: u32 = 0xff1b;
    let (conn, _) = x11rb::connect(None)?;
    conn.xinput_xi_query_version(2, 2)?.reply()?;
    let name = format!("Person {}", std::process::id());
    let add = xinput::HierarchyChange {
        len: 0,
        data: xinput::HierarchyChangeData::AddMaster(xinput::HierarchyChangeDataAddMaster {
            send_core: true,
            enable: true,
            name: name.clone().into_bytes(),
        }),
    };
    conn.xinput_xi_change_hierarchy(&[add])?.check()?;
    let devices = conn.xinput_xi_query_device(xinput::Device::ALL)?.reply()?.infos;
    let pointer = format!("{name} pointer");
    let pointer = devices.iter().find(|device| device.name == pointer.as_bytes()).ok_or("its pointer")?.deviceid;
    conn.xinput_xi_set_client_pointer(0u32, pointer)?.check()?;
    let setup = conn.setup();
    let mapping = conn.get_keyboard_mapping(setup.min_keycode, setup.max_keycode - setup.min_keycode + 1)?.reply()?;
    let per = usize::from(mapping.keysyms_per_keycode);
    let escape = (setup.min_keycode..=setup.max_keycode)
        .find(|code| mapping.keysyms[usize::from(code - setup.min_keycode) * per..][..per].contains(&ESCAPE))
        .ok_or("a key for Escape")?;
    conn.xtest_fake_input(x11rb::protocol::xproto::KEY_PRESS_EVENT, escape, 0, 0, 0, 0, 0)?;
    conn.flush()?;
    std::thread::sleep(held);
    conn.xtest_fake_input(x11rb::protocol::xproto::KEY_RELEASE_EVENT, escape, 0, 0, 0, 0, 0)?;
    conn.sync()?;
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("silt-fake-window runs on Linux's X11 only");
    std::process::exit(1);
}
