//! The person's own desktop on Windows (ADR 0161): what its backend works
//! out without calling Windows, so that it's tested on every platform. The
//! calls themselves are in `windows/desktop.rs`, re-exported here on Windows.

use silt_computer::Key;

#[cfg(windows)]
pub use crate::windows::desktop::{Acted, Desktop, EscapeWatch, TopWindow, Win32Error, WindowId};

/// A key as `SendInput` presses it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VirtualKey {
    pub code: u16,
    /// Keys on the extended part of the keyboard, such as the arrows, send
    /// an `0xE0`-prefixed scan code; without the flag, Num Lock decides
    /// whether Home is Home or 7.
    pub extended: bool,
}

const fn plain(code: u16) -> VirtualKey {
    VirtualKey { code, extended: false }
}

const fn extended(code: u16) -> VirtualKey {
    VirtualKey { code, extended: true }
}

/// The virtual key `key` presses. A character's is the key that types it on
/// a US layout, with Shift left to the chord, as on X11: `Key::Char('+')` is
/// the `=` key. `None` for a character no US key types.
pub fn virtual_key(key: Key) -> Option<VirtualKey> {
    let vk = match key {
        Key::Ctrl => plain(0x11),
        Key::Shift => plain(0x10),
        Key::Alt => plain(0x12),
        Key::Super => extended(0x5B),
        Key::Enter => plain(0x0D),
        Key::Tab => plain(0x09),
        Key::Escape => plain(0x1B),
        Key::Backspace => plain(0x08),
        Key::Delete => extended(0x2E),
        Key::Insert => extended(0x2D),
        Key::Space => plain(0x20),
        Key::Up => extended(0x26),
        Key::Down => extended(0x28),
        Key::Left => extended(0x25),
        Key::Right => extended(0x27),
        Key::Home => extended(0x24),
        Key::End => extended(0x23),
        Key::PageUp => extended(0x21),
        Key::PageDown => extended(0x22),
        Key::CapsLock => plain(0x14),
        Key::Menu => extended(0x5D),
        Key::PrintScreen => extended(0x2C),
        Key::F(n) => plain(0x70 + u16::from(n.clamp(1, 24)) - 1),
        Key::Char(c) => plain(us_key(c)?),
    };
    Some(vk)
}

/// The virtual key that types `c` on a US layout, shifted or not.
pub fn us_key(c: char) -> Option<u16> {
    let c = c.to_ascii_lowercase();
    let code = match c {
        'a'..='z' => u16::from(c.to_ascii_uppercase() as u8),
        '0'..='9' => u16::from(c as u8),
        ')' => 0x30,
        '!' => 0x31,
        '@' => 0x32,
        '#' => 0x33,
        '$' => 0x34,
        '%' => 0x35,
        '^' => 0x36,
        '&' => 0x37,
        '*' => 0x38,
        '(' => 0x39,
        ' ' => 0x20,
        ';' | ':' => 0xBA,
        '=' | '+' => 0xBB,
        ',' | '<' => 0xBC,
        '-' | '_' => 0xBD,
        '.' | '>' => 0xBE,
        '/' | '?' => 0xBF,
        '`' | '~' => 0xC0,
        '[' | '{' => 0xDB,
        '\\' | '|' => 0xDC,
        ']' | '}' => 0xDD,
        '\'' | '"' => 0xDE,
        '\n' => 0x0D,
        '\t' => 0x09,
        _ => return None,
    };
    Some(code)
}

/// One keystroke of typed text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stroke {
    /// A key pressed and let go: Enter and Tab, which apps read as keys
    /// rather than as characters.
    Key(VirtualKey),
    /// A UTF-16 code unit, sent as `KEYEVENTF_UNICODE`, so it types the
    /// same whatever the keyboard layout.
    Unit(u16),
}

/// `text` as keystrokes. A line break, `\r\n` or a lone `\r` or `\n`, is
/// one Enter.
pub fn strokes(text: &str) -> Vec<Stroke> {
    let mut out = Vec::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                chars.next_if_eq(&'\n');
                out.push(Stroke::Key(plain(0x0D)));
            }
            '\n' => out.push(Stroke::Key(plain(0x0D))),
            '\t' => out.push(Stroke::Key(plain(0x09))),
            c => out.extend(c.encode_utf16(&mut [0; 2]).iter().copied().map(Stroke::Unit)),
        }
    }
    out
}

/// A physical coordinate as `MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK`
/// takes it: 0 to 65535 across the virtual desktop that starts at `start`
/// and is `length` pixels long. Windows maps `n` back to pixel
/// `n * length / 65536`, rounding down, so this rounds up to land on `at`.
pub fn absolute(at: i32, start: i32, length: i32) -> i32 {
    if length <= 0 {
        return 0;
    }
    let offset = i64::from(at) - i64::from(start);
    let scaled = (offset * 65536).div_euclid(i64::from(length)) + i64::from((offset * 65536).rem_euclid(i64::from(length)) != 0);
    i32::try_from(scaled.clamp(0, 65535)).unwrap_or_default()
}

/// One wheel notch, as Windows counts it.
pub const WHEEL_DELTA: i32 = 120;

/// The `mouseData` of `MOUSEEVENTF_WHEEL` for `notches` down: Windows'
/// positive is away from the person, up the page.
pub fn wheel_down(notches: i32) -> i32 {
    notches.saturating_mul(-WHEEL_DELTA)
}

/// The `mouseData` of `MOUSEEVENTF_HWHEEL` for `notches` right, which is
/// Windows' positive.
pub fn wheel_right(notches: i32) -> i32 {
    notches.saturating_mul(WHEEL_DELTA)
}

/// A capture's rows, `pitch` bytes apart, of BGRA pixels, as tightly packed
/// RGBA. Desktop pixels are opaque, whatever their alpha byte says.
pub fn bgra_to_rgba(bgra: &[u8], pitch: usize, width: usize, height: usize) -> Vec<u8> {
    let mut rgba = Vec::with_capacity(width * height * 4);
    for row in bgra.chunks(pitch.max(1)).take(height) {
        let pixels = row.get(..width * 4).unwrap_or(row);
        rgba.extend(pixels.as_chunks::<4>().0.iter().flat_map(|[b, g, r, _]| [*r, *g, *b, u8::MAX]));
    }
    rgba
}

/// An app's name as grants hold it: its executable's file name without
/// `.exe`, lower-cased, so `C:\Program Files\Mozilla Firefox\firefox.exe`
/// is `firefox`.
pub fn app_name(image: &str) -> String {
    let file = image.rsplit(['\\', '/']).next().unwrap_or_default();
    let lower = file.to_lowercase();
    lower.strip_suffix(".exe").map_or_else(|| lower.clone(), str::to_owned)
}

/// The host of UWP apps' frames: the app is the process of the window it
/// frames, not this one.
pub const FRAME_HOST: &str = "applicationframehost";

/// Whether a top-level window shows on the desktop. A window both layered
/// and transparent to clicks, such as a game overlay, lets input through to
/// what's under it, so it neither takes input nor covers anything.
pub const fn shows(visible: bool, minimized: bool, cloaked: bool, click_through: bool, width: i32, height: i32) -> bool {
    visible && !minimized && !cloaked && !click_through && width > 0 && height > 0
}

/// The longest value a node reports, as AT-SPI2's do.
pub const MAX_VALUE: usize = 500;

/// UI Automation's control type as AT-SPI2 names its role, so that a model
/// reads the same tree on every desktop.
pub fn role(control_type: i32) -> &'static str {
    match control_type {
        50000 => "push button",
        50001 => "calendar",
        50002 => "check box",
        50003 => "combo box",
        50004 => "entry",
        50005 => "link",
        50006 => "image",
        50007 => "list item",
        50008 => "list",
        50009 => "menu",
        50010 => "menu bar",
        50011 => "menu item",
        50012 => "progress bar",
        50013 => "radio button",
        50014 => "scroll bar",
        50015 => "slider",
        50016 => "spin button",
        50017 => "status bar",
        50018 => "page tab list",
        50019 => "page tab",
        50020 => "label",
        50021 | 50040 => "tool bar",
        50022 => "tool tip",
        50023 => "tree",
        50024 => "tree item",
        50026 | 50033 | 50039 => "panel",
        50027 => "slider thumb",
        50028 | 50036 => "table",
        50029 => "table row",
        50030 => "document frame",
        50031 => "split button",
        50032 => "frame",
        50034 => "header",
        50035 => "column header",
        50037 => "title bar",
        50038 => "separator",
        _ => "unknown",
    }
}

/// What UI Automation says of a node that a model acts on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Facts {
    pub focused: bool,
    pub enabled: bool,
    /// `ToggleState`: 0 off, 1 on, 2 indeterminate.
    pub toggle: Option<i32>,
    pub selected: Option<bool>,
    /// `ExpandCollapseState`: 0 collapsed, 1 expanded, 2 partly, 3 a leaf.
    pub expand: Option<i32>,
    /// Whether its Value pattern is read-only, when it has one.
    pub value_read_only: Option<bool>,
    pub required: bool,
    pub modal: bool,
}

/// The states worth a model's attention, named and ordered as the AT-SPI2
/// backend's.
pub fn states(facts: &Facts) -> Vec<&'static str> {
    let mut out = Vec::new();
    let mut add = |on: bool, name| {
        if on {
            out.push(name);
        }
    };
    add(facts.focused, "focused");
    add(facts.toggle == Some(1), "checked");
    add(facts.toggle == Some(2), "mixed");
    add(facts.selected == Some(true), "selected");
    add(matches!(facts.expand, Some(1 | 2)), "expanded");
    add(facts.expand == Some(0), "collapsed");
    add(!facts.enabled, "disabled");
    add(facts.value_read_only == Some(false), "editable");
    add(facts.value_read_only == Some(true), "read-only");
    add(facts.required, "required");
    add(facts.modal, "modal");
    out
}

/// A node's handle: the snapshot it came from and its place in it, so that
/// a ref from an older snapshot is refused rather than acting on whatever
/// now has its number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AxHandle {
    pub snapshot: u64,
    pub index: usize,
}

impl std::fmt::Display for AxHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "uia:{}:{}", self.snapshot, self.index)
    }
}

impl std::str::FromStr for AxHandle {
    type Err = ();

    fn from_str(text: &str) -> Result<Self, ()> {
        let (snapshot, index) = text.strip_prefix("uia:").and_then(|rest| rest.split_once(':')).ok_or(())?;
        Ok(Self { snapshot: snapshot.parse().map_err(drop)?, index: index.parse().map_err(drop)? })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_press_their_virtual_keys() {
        assert_eq!(virtual_key(Key::F(1)), Some(plain(0x70)));
        assert_eq!(virtual_key(Key::F(24)), Some(plain(0x87)));
        assert_eq!(virtual_key(Key::Char('A')), Some(plain(0x41)), "the key, with Shift a key of its own in the chord");
        assert_eq!(virtual_key(Key::Char('s')), Some(plain(0x53)));
        assert_eq!(virtual_key(Key::Char('+')), Some(plain(0xBB)), "ctrl++ is the = key, as browsers zoom with");
        assert_eq!(virtual_key(Key::Char('7')), Some(plain(0x37)));
        assert_eq!(virtual_key(Key::Left), Some(extended(0x25)));
        assert_eq!(virtual_key(Key::Enter), Some(plain(0x0D)));
        assert_eq!(virtual_key(Key::Super), Some(extended(0x5B)));
        assert_eq!(virtual_key(Key::Char('é')), None);
    }

    #[test]
    fn text_types_as_characters_and_line_breaks_as_enter() {
        let enter = Stroke::Key(plain(0x0D));
        assert_eq!(
            strokes("a\r\nb\nc\rd"),
            [
                Stroke::Unit(u16::from(b'a')),
                enter,
                Stroke::Unit(u16::from(b'b')),
                enter,
                Stroke::Unit(u16::from(b'c')),
                enter,
                Stroke::Unit(u16::from(b'd')),
            ]
        );
        assert_eq!(strokes("\t"), [Stroke::Key(plain(0x09))]);
        assert_eq!(strokes("é😀"), [Stroke::Unit(0xE9), Stroke::Unit(0xD83D), Stroke::Unit(0xDE00)], "surrogate pairs, in order");
    }

    #[test]
    fn absolute_coordinates_land_on_their_pixel() {
        for (start, length) in [(0, 1920), (-1280, 3200), (0, 3840), (0, 1366), (-2560, 7041)] {
            for at in [start, start + 1, start + length / 2, start + length - 2, start + length - 1] {
                let n = absolute(at, start, length);
                assert!((0..=65535).contains(&n));
                let back = i64::from(start) + i64::from(n) * i64::from(length) / 65536;
                assert_eq!(back, i64::from(at), "{at} on {start}+{length} went to {n}");
            }
        }
        assert_eq!(absolute(-5, 0, 100), 0, "held to the desktop");
        assert_eq!(absolute(500, 0, 100), 65535);
        assert_eq!(absolute(3, 0, 0), 0);
    }

    #[test]
    fn wheel_notches_point_the_way_windows_counts() {
        assert_eq!(wheel_down(2), -240);
        assert_eq!(wheel_down(-1), 120);
        assert_eq!(wheel_right(1), 120);
    }

    #[test]
    fn captures_drop_row_padding_and_swap_to_rgba() {
        // Two pixels a row, padded to 12 bytes.
        let bgra = [1, 2, 3, 0, 4, 5, 6, 9, 0xEE, 0xEE, 0xEE, 0xEE, 7, 8, 9, 0, 10, 11, 12, 0, 0xEE, 0xEE, 0xEE, 0xEE];
        assert_eq!(bgra_to_rgba(&bgra, 12, 2, 2), [3, 2, 1, 255, 6, 5, 4, 255, 9, 8, 7, 255, 12, 11, 10, 255]);
    }

    #[test]
    fn apps_are_their_executables() {
        assert_eq!(app_name(r"C:\Program Files\Mozilla Firefox\firefox.exe"), "firefox");
        assert_eq!(app_name(r"C:\Windows\System32\NOTEPAD.EXE"), "notepad");
        assert_eq!(app_name(r"\\?\C:\tools\my.app.exe"), "my.app");
        assert_eq!(app_name("C:/odd/path/tool"), "tool");
        assert_eq!(app_name(""), "");
    }

    #[test]
    fn hidden_windows_and_overlays_dont_count() {
        assert!(shows(true, false, false, false, 10, 10));
        assert!(!shows(false, false, false, false, 10, 10));
        assert!(!shows(true, true, false, false, 10, 10), "minimized");
        assert!(!shows(true, false, true, false, 10, 10), "on another virtual desktop");
        assert!(!shows(true, false, false, true, 10, 10), "clicks go through it");
        assert!(!shows(true, false, false, false, 0, 10));
    }

    #[test]
    fn control_types_read_as_atspi_roles() {
        assert_eq!(role(50000), "push button");
        assert_eq!(role(50004), "entry");
        assert_eq!(role(50033), "panel", "a pane only lays out, as AT-SPI2's panels do");
        assert_eq!(role(50040), "tool bar");
        assert_eq!(role(1), "unknown");
    }

    #[test]
    fn states_a_model_reads() {
        let facts = Facts { focused: true, enabled: true, toggle: Some(1), expand: Some(0), ..Facts::default() };
        assert_eq!(states(&facts), ["focused", "checked", "collapsed"]);
        let entry = Facts { enabled: false, value_read_only: Some(false), required: true, expand: Some(3), ..Facts::default() };
        assert_eq!(states(&entry), ["disabled", "editable", "required"], "a leaf is neither expanded nor collapsed");
    }

    #[test]
    fn handles_name_their_snapshot() {
        let handle = AxHandle { snapshot: 7, index: 41 };
        assert_eq!(handle.to_string().parse(), Ok(handle));
        for bad in ["", "uia:", "uia:7", "uia:x:1", "atspi:1:2", "uia:1:-1"] {
            assert_eq!(bad.parse::<AxHandle>(), Err(()), "{bad:?}");
        }
    }
}
