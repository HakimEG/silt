//! An X11 display Silt drives: its screen, XTest input and its windows. The
//! virtual desktop of ADR 0161 is an Xvfb whose socket the daemon reaches
//! from outside the desktop's sandbox.

use std::collections::HashMap;
use std::os::unix::net::UnixStream;
use std::path::Path;

use x11rb::connection::{Connection as _, RequestConnection as _};
use x11rb::errors::{ConnectError, ConnectionError, ReplyError};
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

/// `Shift_L`, pressed for a character only on a key's shifted level.
pub const SHIFT: Keysym = 0xffe1;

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
        let conn = RustConnection::connect_to_stream(stream, 0)?;
        if conn.extension_information(x11rb::protocol::xtest::X11_EXTENSION_NAME)?.is_none() {
            return Err(X11Error::NoXTest);
        }
        let screen = &conn.setup().roots[0];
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
