//! An X11 display Silt drives: its screen, XTest input and its windows. The
//! virtual desktop of ADR 0161 is an Xvfb whose socket the daemon reaches
//! from outside the desktop's sandbox; the person's own is the one `DISPLAY`
//! names, watched for Escape held on a real keyboard.

use std::collections::HashMap;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use x11rb::connection::{Connection as _, RequestConnection as _};
use x11rb::errors::{ConnectError, ConnectionError, ReplyError};
use x11rb::protocol::xinput::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    AtomEnum, ConnectionExt as _, ImageFormat, ImageOrder, Keycode, Keysym, MapState, Visualtype, Window,
};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::{DefaultStream, RustConnection};

#[derive(Debug, thiserror::Error)]
pub enum X11Error {
    #[error("cannot reach the X display: {0}")]
    Socket(#[from] std::io::Error),
    #[error("cannot open the X display: {0}")]
    Connect(#[from] ConnectError),
    #[error("the X connection failed: {0}")]
    Connection(#[from] ConnectionError),
    #[error("the X server refused a request: {0}")]
    Reply(#[from] ReplyError),
    #[error("the X display has no XTest, so it can't be given input")]
    NoXTest,
    #[error("the screen's pixels ({depth}-bit, {bits} bits each) aren't a format Silt reads")]
    Format { depth: u8, bits: u8 },
    #[error("no key code is free to type {0:#x}")]
    NoKeycode(Keysym),
    #[error("the X display has no XInput 2.2, so a held Escape can't be told from Silt's own")]
    NoXInput,
}

/// A screen's pixels, 8-bit RGB, row by row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Screenshot {
    pub width: u16,
    pub height: u16,
    pub rgb: Vec<u8>,
}

impl Screenshot {
    pub fn pixel(&self, x: u16, y: u16) -> [u8; 3] {
        let at = (usize::from(y) * usize::from(self.width) + usize::from(x)) * 3;
        [self.rgb[at], self.rgb[at + 1], self.rgb[at + 2]]
    }
}

/// X11's pointer buttons, by number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Button {
    Left = 1,
    Middle = 2,
    Right = 3,
    WheelUp = 4,
    WheelDown = 5,
    WheelLeft = 6,
    WheelRight = 7,
    Back = 8,
    Forward = 9,
}

/// A top-level window, where it is on the screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowInfo {
    pub id: u32,
    pub title: String,
    /// `WM_CLASS`'s class, such as `Firefox`: what an allowlist names.
    pub class: String,
    pub x: i16,
    pub y: i16,
    pub width: u16,
    pub height: u16,
}

/// Where the keyboard's input goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    /// The top-level window holding the focus, or holding the window that
    /// does.
    Window(u32),
    /// To whichever window is under the pointer.
    Pointer,
    None,
}

/// `Shift_L`, pressed for a character only on a key's shifted level.
pub const SHIFT: Keysym = 0xffe1;
/// `Escape`.
pub const ESCAPE: Keysym = 0xff1b;

/// The keysym that types `c`: Latin-1 as itself, the rest as Unicode.
pub fn char_keysym(c: char) -> Keysym {
    match c {
        '\n' | '\r' => 0xff0d,
        '\t' => 0xff09,
        '\u{8}' => 0xff08,
        ' '..='~' | '\u{a0}'..='\u{ff}' => u32::from(c),
        other => 0x0100_0000 + u32::from(other),
    }
}

pub struct Display {
    conn: RustConnection,
    root: Window,
    width: u16,
    height: u16,
    keys: Keymap,
}

impl Display {
    /// Connects to the X server listening on `socket`, such as an Xvfb's
    /// `/tmp/.X11-unix/X3` seen from outside its sandbox.
    pub fn connect(socket: &Path) -> Result<Self, X11Error> {
        let (stream, _) = DefaultStream::from_unix_stream(UnixStream::connect(socket)?)?;
        Self::on(RustConnection::connect_to_stream(stream, 0)?, 0)
    }

    /// Connects to the display `name` gives, such as `:0`, or `DISPLAY`'s,
    /// with the cookie `XAUTHORITY` holds for it: the person's own.
    pub fn open(name: Option<&str>) -> Result<Self, X11Error> {
        let (conn, screen) = x11rb::connect(name)?;
        Self::on(conn, screen)
    }

    fn on(conn: RustConnection, screen: usize) -> Result<Self, X11Error> {
        if conn.extension_information(x11rb::protocol::xtest::X11_EXTENSION_NAME)?.is_none() {
            return Err(X11Error::NoXTest);
        }
        let screen = conn.setup().roots.get(screen).unwrap_or(&conn.setup().roots[0]);
        let (root, width, height) = (screen.root, screen.width_in_pixels, screen.height_in_pixels);
        let keys = Keymap::read(&conn)?;
        Ok(Self { conn, root, width, height, keys })
    }

    pub fn size(&self) -> (u16, u16) {
        (self.width, self.height)
    }

    /// The whole screen.
    pub fn capture(&self) -> Result<Screenshot, X11Error> {
        let image = self.conn.get_image(ImageFormat::Z_PIXMAP, self.root, 0, 0, self.width, self.height, !0)?.reply()?;
        let setup = self.conn.setup();
        let bits =
            setup.pixmap_formats.iter().find(|format| format.depth == image.depth).map_or(0, |format| format.bits_per_pixel);
        let visual = setup.roots[0]
            .allowed_depths
            .iter()
            .flat_map(|depth| &depth.visuals)
            .find(|visual| visual.visual_id == image.visual)
            .copied();
        let (Some(visual), 24 | 32) = (visual, bits) else {
            return Err(X11Error::Format { depth: image.depth, bits });
        };
        let bytes = usize::from(bits / 8);
        let stride = image.data.len() / usize::from(self.height.max(1));
        let channels = Channels::of(&visual);
        let mut rgb = Vec::with_capacity(usize::from(self.width) * usize::from(self.height) * 3);
        for row in image.data.chunks_exact(stride).take(usize::from(self.height)) {
            for pixel in row.chunks_exact(bytes).take(usize::from(self.width)) {
                let value = match setup.image_byte_order {
                    ImageOrder::MSB_FIRST => pixel.iter().fold(0u32, |value, byte| value << 8 | u32::from(*byte)),
                    _ => pixel.iter().rev().fold(0u32, |value, byte| value << 8 | u32::from(*byte)),
                };
                rgb.extend(channels.split(value));
            }
        }
        Ok(Screenshot { width: self.width, height: self.height, rgb })
    }

    pub fn move_pointer(&self, x: i16, y: i16) -> Result<(), X11Error> {
        self.conn.xtest_fake_input(x11rb::protocol::xproto::MOTION_NOTIFY_EVENT, 0, 0, self.root, x, y, 0)?;
        self.conn.flush()?;
        Ok(())
    }

    pub fn pointer(&self) -> Result<(i16, i16), X11Error> {
        let reply = self.conn.query_pointer(self.root)?.reply()?;
        Ok((reply.root_x, reply.root_y))
    }

    pub fn button(&self, button: Button, down: bool) -> Result<(), X11Error> {
        let kind = if down { x11rb::protocol::xproto::BUTTON_PRESS_EVENT } else { x11rb::protocol::xproto::BUTTON_RELEASE_EVENT };
        self.conn.xtest_fake_input(kind, button as u8, 0, self.root, 0, 0, 0)?;
        self.conn.flush()?;
        Ok(())
    }

    /// Presses or releases the key that types `keysym` on its own level,
    /// giving a free key code the keysym when no key has it.
    pub fn key(&mut self, keysym: Keysym, down: bool) -> Result<(), X11Error> {
        let (code, _) = self.code(keysym)?;
        self.fake_key(code, down)
    }

    /// Types `c`, with Shift when only a shifted level has it.
    pub fn type_char(&mut self, c: char) -> Result<(), X11Error> {
        let (code, shifted) = self.code(char_keysym(c))?;
        let shift = if shifted { Some(self.code(SHIFT)?.0) } else { None };
        if let Some(shift) = shift {
            self.fake_key(shift, true)?;
        }
        self.fake_key(code, true)?;
        self.fake_key(code, false)?;
        if let Some(shift) = shift {
            self.fake_key(shift, false)?;
        }
        Ok(())
    }

    /// Waits until the server has handled everything sent so far.
    pub fn sync(&self) -> Result<(), X11Error> {
        self.conn.get_input_focus()?.reply()?;
        Ok(())
    }

    /// The top-level windows a person would see, bottom first: the window
    /// manager's client list when it keeps one, else the root's mapped
    /// children.
    pub fn windows(&self) -> Result<Vec<WindowInfo>, X11Error> {
        let atom = |name: &[u8]| -> Result<u32, X11Error> { Ok(self.conn.intern_atom(false, name)?.reply()?.atom) };
        let (clients, net_name, utf8) = (atom(b"_NET_CLIENT_LIST")?, atom(b"_NET_WM_NAME")?, atom(b"UTF8_STRING")?);
        let listed = self.conn.get_property(false, self.root, clients, AtomEnum::WINDOW, 0, 4096)?.reply()?;
        let ids: Vec<Window> = match listed.value32() {
            Some(ids) if listed.value_len > 0 => ids.collect(),
            _ => self.conn.query_tree(self.root)?.reply()?.children,
        };
        let mut windows = Vec::new();
        for id in ids {
            let Ok(attributes) = self.conn.get_window_attributes(id)?.reply() else { continue };
            if attributes.map_state != MapState::VIEWABLE || attributes.override_redirect {
                continue;
            }
            let Ok(geometry) = self.conn.get_geometry(id)?.reply() else { continue };
            let Ok(at) = self.conn.translate_coordinates(id, self.root, 0, 0)?.reply() else { continue };
            let text = |property: u32, kind: u32| -> Result<String, X11Error> {
                let reply = self.conn.get_property(false, id, property, kind, 0, 1024)?.reply()?;
                Ok(String::from_utf8_lossy(&reply.value).into_owned())
            };
            let title = match text(net_name, utf8)? {
                title if title.is_empty() => text(AtomEnum::WM_NAME.into(), AtomEnum::STRING.into())?,
                title => title,
            };
            let class = text(AtomEnum::WM_CLASS.into(), AtomEnum::STRING.into())?;
            let class = class.split('\0').nth(1).unwrap_or_default().to_owned();
            windows.push(WindowInfo {
                id,
                title,
                class,
                x: at.dst_x,
                y: at.dst_y,
                width: geometry.width,
                height: geometry.height,
            });
        }
        Ok(windows)
    }

    /// The top-level windows, bottom first as they're stacked, each with its
    /// own place and the class of the app inside: the frame a window manager
    /// put around it, and menus and popups too, which a person sees on top.
    /// A popup with no class of its own gets that of a window of the same
    /// process.
    pub fn stack(&self) -> Result<Vec<WindowInfo>, X11Error> {
        let atom = |name: &[u8]| -> Result<u32, X11Error> { Ok(self.conn.intern_atom(false, name)?.reply()?.atom) };
        let (wm_state, net_pid) = (atom(b"WM_STATE")?, atom(b"_NET_WM_PID")?);
        let mut stacked: Vec<(WindowInfo, Option<u32>)> = Vec::new();
        for id in self.conn.query_tree(self.root)?.reply()?.children {
            let Ok(attributes) = self.conn.get_window_attributes(id)?.reply() else { continue };
            if attributes.map_state != MapState::VIEWABLE {
                continue;
            }
            let Ok(geometry) = self.conn.get_geometry(id)?.reply() else { continue };
            let client = self.client_of(id, wm_state)?;
            let class = self.class_of(client)?;
            let pid = self
                .conn
                .get_property(false, client, net_pid, AtomEnum::CARDINAL, 0, 1)?
                .reply()?
                .value32()
                .and_then(|mut values| values.next());
            let border = geometry.border_width.saturating_mul(2);
            let window = WindowInfo {
                id,
                title: String::new(),
                class,
                x: geometry.x,
                y: geometry.y,
                width: geometry.width.saturating_add(border),
                height: geometry.height.saturating_add(border),
            };
            stacked.push((window, pid));
        }
        let classes: HashMap<u32, String> = stacked
            .iter()
            .filter_map(|(window, pid)| {
                Some((pid.as_ref().copied()?, window.class.clone())).filter(|(_, class)| !class.is_empty())
            })
            .collect();
        Ok(stacked
            .into_iter()
            .map(|(mut window, pid)| {
                if window.class.is_empty()
                    && let Some(class) = pid.and_then(|pid| classes.get(&pid))
                {
                    window.class.clone_from(class);
                }
                window
            })
            .collect())
    }

    /// Where keys go now.
    pub fn focus(&self) -> Result<Focus, X11Error> {
        let focus = self.conn.get_input_focus()?.reply()?.focus;
        match focus {
            0 => Ok(Focus::None),
            1 => Ok(Focus::Pointer),
            window if window == self.root => Ok(Focus::Pointer),
            mut window => loop {
                let parent = self.conn.query_tree(window)?.reply()?.parent;
                if parent == self.root || parent == 0 {
                    return Ok(Focus::Window(window));
                }
                window = parent;
            },
        }
    }

    /// The window inside `frame` that a client made, which a window manager
    /// marks with `WM_STATE`; `frame` itself where it's the client.
    fn client_of(&self, frame: Window, wm_state: u32) -> Result<Window, X11Error> {
        let mut level = vec![frame];
        for _ in 0..4 {
            let mut next = Vec::new();
            for window in level {
                let state = self.conn.get_property(false, window, wm_state, AtomEnum::ANY, 0, 0)?.reply()?;
                if state.type_ != 0 {
                    return Ok(window);
                }
                if let Ok(tree) = self.conn.query_tree(window)?.reply() {
                    next.extend(tree.children);
                }
            }
            level = next;
        }
        Ok(frame)
    }

    /// `WM_CLASS`'s class, such as `Firefox`, or nothing.
    fn class_of(&self, window: Window) -> Result<String, X11Error> {
        let reply = self.conn.get_property(false, window, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 1024)?.reply()?;
        let class = String::from_utf8_lossy(&reply.value);
        Ok(class.split('\0').nth(1).unwrap_or_default().to_owned())
    }

    fn fake_key(&self, code: Keycode, down: bool) -> Result<(), X11Error> {
        let kind = if down { x11rb::protocol::xproto::KEY_PRESS_EVENT } else { x11rb::protocol::xproto::KEY_RELEASE_EVENT };
        self.conn.xtest_fake_input(kind, code, 0, self.root, 0, 0, 0)?;
        self.conn.flush()?;
        Ok(())
    }

    fn code(&mut self, keysym: Keysym) -> Result<(Keycode, bool), X11Error> {
        if let Some(found) = self.keys.find(keysym) {
            return Ok(found);
        }
        let code = self.keys.spare(keysym).ok_or(X11Error::NoKeycode(keysym))?;
        let per = self.keys.per_code;
        let syms = vec![keysym; usize::from(per)];
        self.conn.change_keyboard_mapping(1, code, per, &syms)?;
        self.sync()?;
        Ok((code, false))
    }
}

/// Watches a display's keyboards for Escape held a second, the kill switch
/// of the person's desktop (ADR 0161). Input Silt sends goes through the
/// XTest keyboard of the default pointer's pair, which is left out, so an
/// agent can neither set it off nor hold it back. Dropping it stops it.
pub struct EscapeWatch {
    stop: Arc<AtomicBool>,
}

impl EscapeWatch {
    /// How often it looks for keys, and for a hold that has lasted.
    const TICK: Duration = Duration::from_millis(40);

    /// Starts watching the display `name` gives, or `DISPLAY`'s; `held`
    /// runs once, on the watch's own thread, when Escape has been held.
    pub fn start(name: Option<&str>, held: impl FnOnce() + Send + 'static) -> Result<Self, X11Error> {
        let (conn, screen) = x11rb::connect(name)?;
        let version = conn.xinput_xi_query_version(2, 2)?.reply().map_err(|_| X11Error::NoXInput)?;
        if (version.major_version, version.minor_version) < (2, 2) {
            return Err(X11Error::NoXInput);
        }
        let root = conn.setup().roots.get(screen).unwrap_or(&conn.setup().roots[0]).root;
        let silts = silts_keyboards(&conn)?;
        let escapes = escape_codes(&conn)?;
        let mask = xinput::XIEventMask::RAW_KEY_PRESS | xinput::XIEventMask::RAW_KEY_RELEASE;
        let all_masters = xinput::Device::ALL_MASTER.into();
        conn.xinput_xi_select_events(root, &[xinput::EventMask { deviceid: all_masters, mask: vec![mask] }])?.check()?;
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        std::thread::Builder::new().name("silt-escape-watch".into()).spawn(move || {
            let began = Instant::now();
            let now = || u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX);
            let mut hold = silt_computer::host::Hold::default();
            while !stopping.load(Ordering::SeqCst) {
                loop {
                    let event = match conn.poll_for_event() {
                        Ok(Some(event)) => event,
                        Ok(None) => break,
                        Err(_) => return,
                    };
                    let (down, key) = match &event {
                        x11rb::protocol::Event::XinputRawKeyPress(key) => (true, key),
                        x11rb::protocol::Event::XinputRawKeyRelease(key) => (false, key),
                        _ => continue,
                    };
                    if !silts.contains(&key.sourceid) && u8::try_from(key.detail).is_ok_and(|code| escapes.contains(&code)) {
                        hold.key(down, now());
                    }
                }
                if hold.stops(now()) {
                    held();
                    return;
                }
                std::thread::sleep(Self::TICK);
            }
        })?;
        Ok(Self { stop })
    }
}

impl Drop for EscapeWatch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

/// The XTest keyboards Silt's own input goes through: those of the master
/// keyboard paired with this client's pointer, which is the default one for
/// every client that hasn't chosen another.
fn silts_keyboards(conn: &RustConnection) -> Result<Vec<xinput::DeviceId>, X11Error> {
    let chosen = conn.xinput_xi_get_client_pointer(0u32)?.reply()?;
    let devices = conn.xinput_xi_query_device(xinput::Device::ALL)?.reply()?.infos;
    // A client that chose none gets the core pointer, the first master.
    let pointer = if chosen.set {
        Some(chosen.deviceid)
    } else {
        devices.iter().filter(|device| device.type_ == xinput::DeviceType::MASTER_POINTER).map(|device| device.deviceid).min()
    };
    let keyboard = devices.iter().find(|device| Some(device.deviceid) == pointer).map(|device| device.attachment);
    Ok(devices
        .iter()
        .filter(|device| {
            device.type_ == xinput::DeviceType::SLAVE_KEYBOARD
                && Some(device.attachment) == keyboard
                && String::from_utf8_lossy(&device.name).contains("XTEST")
        })
        .map(|device| device.deviceid)
        .collect())
}

/// The key codes that type Escape.
fn escape_codes(conn: &RustConnection) -> Result<Vec<Keycode>, X11Error> {
    let setup = conn.setup();
    let (first, last) = (setup.min_keycode, setup.max_keycode);
    let reply = conn.get_keyboard_mapping(first, last - first + 1)?.reply()?;
    Ok(reply
        .keysyms
        .chunks(usize::from(reply.keysyms_per_keycode.max(1)))
        .zip(first..=last)
        .filter(|(syms, _)| syms.contains(&ESCAPE))
        .map(|(_, code)| code)
        .collect())
}

/// Which key codes type which keysyms, and the codes Silt gave keysyms no
/// key had, reused round-robin.
struct Keymap {
    first: Keycode,
    per_code: u8,
    syms: Vec<Keysym>,
    given: HashMap<Keysym, Keycode>,
    spares: Vec<Keycode>,
    next_spare: usize,
}

impl Keymap {
    fn read(conn: &RustConnection) -> Result<Self, X11Error> {
        let setup = conn.setup();
        let (first, last) = (setup.min_keycode, setup.max_keycode);
        let reply = conn.get_keyboard_mapping(first, last - first + 1)?.reply()?;
        let per_code = reply.keysyms_per_keycode;
        let spares = reply
            .keysyms
            .chunks(usize::from(per_code.max(1)))
            .zip(first..=last)
            .filter(|(syms, _)| syms.iter().all(|sym| *sym == 0))
            .map(|(_, code)| code)
            .collect();
        Ok(Self { first, per_code, syms: reply.keysyms, given: HashMap::new(), spares, next_spare: 0 })
    }

    /// The code and whether it needs Shift.
    fn find(&self, keysym: Keysym) -> Option<(Keycode, bool)> {
        if let Some(code) = self.given.get(&keysym) {
            return Some((*code, false));
        }
        let per = usize::from(self.per_code.max(1));
        self.syms.chunks(per).zip(self.first..=Keycode::MAX).find_map(|(syms, code)| {
            match syms.iter().position(|sym| *sym == keysym) {
                Some(0) => Some((code, false)),
                Some(1) => Some((code, true)),
                _ => None,
            }
        })
    }

    fn spare(&mut self, keysym: Keysym) -> Option<Keycode> {
        let code = *self.spares.get(self.next_spare % self.spares.len().max(1))?;
        self.next_spare += 1;
        self.given.retain(|_, given| *given != code);
        self.given.insert(keysym, code);
        Some(code)
    }
}

/// Where each colour sits in a pixel of the visual.
struct Channels([(u32, u32); 3]);

impl Channels {
    fn of(visual: &Visualtype) -> Self {
        let channel = |mask: u32| (mask.trailing_zeros().min(31), mask >> mask.trailing_zeros().min(31));
        Self([channel(visual.red_mask), channel(visual.green_mask), channel(visual.blue_mask)])
    }

    fn split(&self, value: u32) -> [u8; 3] {
        self.0.map(|(shift, max)| {
            let level = (value >> shift) & max;
            (level * 255).checked_div(max).map_or(0, |level| u8::try_from(level).unwrap_or(u8::MAX))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn characters_map_to_their_keysyms() {
        assert_eq!(char_keysym('a'), 0x61);
        assert_eq!(char_keysym('é'), 0xe9);
        assert_eq!(char_keysym('\n'), 0xff0d);
        assert_eq!(char_keysym('€'), 0x0100_20ac);
    }

    #[test]
    fn pixels_split_by_the_visual_s_masks() {
        let visual = Visualtype {
            visual_id: 0,
            class: x11rb::protocol::xproto::VisualClass::TRUE_COLOR,
            bits_per_rgb_value: 8,
            colormap_entries: 256,
            red_mask: 0xff_0000,
            green_mask: 0xff00,
            blue_mask: 0xff,
        };
        assert_eq!(Channels::of(&visual).split(0x12_3456), [0x12, 0x34, 0x56]);
        let narrow = Visualtype { red_mask: 0xf800, green_mask: 0x07e0, blue_mask: 0x1f, ..visual };
        assert_eq!(Channels::of(&narrow).split(0xffff), [255, 255, 255]);
    }
}
