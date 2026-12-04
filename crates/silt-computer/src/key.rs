//! Keys, named once for every profile: Claude's xdotool-style `ctrl+s`,
//! OpenAI's `["CTRL", "S"]` and Gemini's Playwright-style `Control+A` all
//! parse to the same [`Combo`].

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Key {
    Ctrl,
    Shift,
    Alt,
    /// The Windows key, or Command on macOS.
    Super,
    Enter,
    Tab,
    Escape,
    Backspace,
    Delete,
    Insert,
    Space,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    CapsLock,
    Menu,
    PrintScreen,
    /// F1 to F24.
    F(u8),
    /// A key that types this character, as on a US layout.
    Char(char),
}

impl Key {
    pub const fn is_modifier(self) -> bool {
        matches!(self, Key::Ctrl | Key::Shift | Key::Alt | Key::Super)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum KeyError {
    #[error("no key is named {0:?}")]
    Unknown(String),
    #[error("an empty key combination")]
    Empty,
    #[error("{0:?} names keys other than modifiers")]
    NotModifiers(String),
}

impl FromStr for Key {
    type Err = KeyError;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        let mut chars = name.chars();
        if let (Some(c), None) = (chars.next(), chars.next()) {
            return Ok(if c == ' ' { Key::Space } else { Key::Char(c) });
        }
        let lower = name.to_ascii_lowercase().replace(['_', '-'], "");
        let key = match lower.as_str() {
            "ctrl" | "control" | "controll" | "controlr" | "ctrll" | "ctrlr" => Key::Ctrl,
            "shift" | "shiftl" | "shiftr" => Key::Shift,
            "alt" | "altl" | "altr" | "option" | "opt" => Key::Alt,
            "super" | "superl" | "superr" | "meta" | "metal" | "cmd" | "command" | "win" | "windows" | "os" => Key::Super,
            "enter" | "return" | "kpenter" => Key::Enter,
            "tab" => Key::Tab,
            "esc" | "escape" => Key::Escape,
            "backspace" | "bksp" => Key::Backspace,
            "delete" | "del" => Key::Delete,
            "insert" | "ins" => Key::Insert,
            "space" | "spacebar" => Key::Space,
            "up" | "arrowup" => Key::Up,
            "down" | "arrowdown" => Key::Down,
            "left" | "arrowleft" => Key::Left,
            "right" | "arrowright" => Key::Right,
            "home" => Key::Home,
            "end" => Key::End,
            "pageup" | "pgup" | "prior" => Key::PageUp,
            "pagedown" | "pgdn" | "next" => Key::PageDown,
            "capslock" => Key::CapsLock,
            "menu" | "contextmenu" | "apps" => Key::Menu,
            "print" | "printscreen" | "prtsc" => Key::PrintScreen,
            "plus" => Key::Char('+'),
            "minus" => Key::Char('-'),
            _ => match lower.strip_prefix('f').map(str::parse::<u8>) {
                Some(Ok(n @ 1..=24)) => Key::F(n),
                _ => return Err(KeyError::Unknown(name.to_owned())),
            },
        };
        Ok(key)
    }
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Key::F(n) => write!(f, "F{n}"),
            Key::Char(c) => write!(f, "{c}"),
            other => fmt::Debug::fmt(other, f),
        }
    }
}

/// Keys pressed together, in order, and released in reverse.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Combo(pub Vec<Key>);

impl Combo {
    /// In a chord, `CTRL+A` means the A key, not a capital: letters held
    /// with modifiers are lower case, so no Shift is implied.
    fn chord(mut keys: Vec<Key>) -> Self {
        if keys.len() > 1 {
            for key in &mut keys {
                if let Key::Char(c) = key {
                    *c = c.to_ascii_lowercase();
                }
            }
        }
        Combo(keys)
    }

    /// A `+`-joined combination: `ctrl+s`, `Control+Shift+T`, `ctrl++`.
    pub fn parse(text: &str) -> Result<Self, KeyError> {
        let text = text.trim();
        if text.is_empty() {
            return Err(KeyError::Empty);
        }
        if text == "+" {
            return Ok(Combo(vec![Key::Char('+')]));
        }
        // A trailing `++` is the `+` key after a separator.
        if let Some(head) = text.strip_suffix("++") {
            let mut combo = Self::parse(head)?;
            combo.0.push(Key::Char('+'));
            return Ok(combo);
        }
        let keys = text.split('+').map(|part| part.trim().parse()).collect::<Result<Vec<Key>, _>>()?;
        Ok(Self::chord(keys))
    }

    /// Keys given one per element: `["CTRL", "S"]`.
    pub fn from_names<'a>(names: impl IntoIterator<Item = &'a str>) -> Result<Self, KeyError> {
        let keys = names.into_iter().map(|n| n.trim().parse()).collect::<Result<Vec<Key>, _>>()?;
        if keys.is_empty() {
            return Err(KeyError::Empty);
        }
        Ok(Self::chord(keys))
    }

    /// Modifiers to hold during a click or a scroll; nothing else.
    pub fn modifiers(text: &str) -> Result<Self, KeyError> {
        let combo = Self::parse(text)?;
        if combo.0.iter().all(|k| k.is_modifier()) { Ok(combo) } else { Err(KeyError::NotModifiers(text.to_owned())) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_providers_spelling() {
        let ctrl_s = Combo(vec![Key::Ctrl, Key::Char('s')]);
        assert_eq!(Combo::parse("ctrl+s").unwrap(), ctrl_s);
        assert_eq!(Combo::from_names(["CTRL", "s"]).unwrap(), ctrl_s);
        assert_eq!(Combo::parse("Control+s").unwrap(), ctrl_s);
        assert_eq!(Combo::parse("Return").unwrap(), Combo(vec![Key::Enter]));
        assert_eq!(Combo::from_names(["ENTER"]).unwrap(), Combo(vec![Key::Enter]));
        assert_eq!(Combo::parse("alt+Tab").unwrap(), Combo(vec![Key::Alt, Key::Tab]));
        assert_eq!(Combo::parse("Meta+A").unwrap(), Combo(vec![Key::Super, Key::Char('a')]));
        assert_eq!(Combo::parse("A").unwrap(), Combo(vec![Key::Char('A')]));
        assert_eq!(Combo::from_names(["ARROWLEFT"]).unwrap(), Combo(vec![Key::Left]));
        assert_eq!(Combo::parse("page_down").unwrap(), Combo(vec![Key::PageDown]));
        assert_eq!(Combo::parse("F12").unwrap(), Combo(vec![Key::F(12)]));
        assert_eq!(Combo::parse("KP_Enter").unwrap(), Combo(vec![Key::Enter]));
    }

    #[test]
    fn plus_as_a_key() {
        assert_eq!(Combo::parse("ctrl++").unwrap(), Combo(vec![Key::Ctrl, Key::Char('+')]));
        assert_eq!(Combo::parse("+").unwrap(), Combo(vec![Key::Char('+')]));
        assert_eq!(Combo::parse("ctrl+plus").unwrap(), Combo(vec![Key::Ctrl, Key::Char('+')]));
    }

    #[test]
    fn refused() {
        assert_eq!(Combo::parse(""), Err(KeyError::Empty));
        assert!(matches!(Combo::parse("ctrl+banana"), Err(KeyError::Unknown(_))));
        assert!(matches!(Combo::parse("F25"), Err(KeyError::Unknown(_))));
        assert!(Combo::modifiers("ctrl+shift").is_ok());
        assert!(matches!(Combo::modifiers("ctrl+a"), Err(KeyError::NotModifiers(_))));
    }
}
