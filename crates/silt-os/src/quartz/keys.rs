//! Keys as macOS posts them: the virtual key codes of `HIToolbox/Events.h`,
//! which name places on an ANSI keyboard, and the flags a held modifier
//! sets on every event.

use silt_computer::Key;

/// How a key is posted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stroke {
    /// A virtual key code, with Shift where only the shifted level types it.
    Code { code: u16, shift: bool },
    /// No key on an ANSI keyboard types it: the event carries the character
    /// itself, as typing text does.
    Unicode(char),
}

/// `kCGEventFlagMaskShift`, and the rest of the modifiers' flags.
pub const FLAG_SHIFT: u64 = 0x0002_0000;
pub const FLAG_CONTROL: u64 = 0x0004_0000;
pub const FLAG_OPTION: u64 = 0x0008_0000;
pub const FLAG_COMMAND: u64 = 0x0010_0000;

/// `kVK_Escape`.
pub const ESCAPE: u16 = 0x35;
/// `kVK_Return`.
pub const RETURN: u16 = 0x24;
/// `kVK_Tab`.
pub const TAB: u16 = 0x30;

/// The flag a modifier sets while it's held.
pub const fn flag(key: Key) -> Option<u64> {
    match key {
        Key::Shift => Some(FLAG_SHIFT),
        Key::Ctrl => Some(FLAG_CONTROL),
        Key::Alt => Some(FLAG_OPTION),
        Key::Super => Some(FLAG_COMMAND),
        _ => None,
    }
}

/// How `key` is posted, or `None` for a key a Mac keyboard lacks.
pub fn stroke(key: Key) -> Option<Stroke> {
    let code = |code| Some(Stroke::Code { code, shift: false });
    match key {
        Key::Ctrl => code(0x3b),
        Key::Shift => code(0x38),
        Key::Alt => code(0x3a),
        Key::Super => code(0x37),
        Key::Enter => code(RETURN),
        Key::Tab => code(TAB),
        Key::Escape => code(ESCAPE),
        Key::Backspace => code(0x33),
        Key::Delete => code(0x75),
        // Help sits where Insert is on a PC keyboard.
        Key::Insert => code(0x72),
        Key::Space => code(0x31),
        Key::Up => code(0x7e),
        Key::Down => code(0x7d),
        Key::Left => code(0x7b),
        Key::Right => code(0x7c),
        Key::Home => code(0x73),
        Key::End => code(0x77),
        Key::PageUp => code(0x74),
        Key::PageDown => code(0x79),
        Key::CapsLock => code(0x39),
        Key::Menu => code(0x6e),
        Key::PrintScreen => None,
        Key::F(n) => function(n).and_then(code),
        Key::Char(c) => Some(char_stroke(c)),
    }
}

fn function(n: u8) -> Option<u16> {
    const CODES: [u16; 20] =
        [0x7a, 0x78, 0x63, 0x76, 0x60, 0x61, 0x62, 0x64, 0x65, 0x6d, 0x67, 0x6f, 0x69, 0x6b, 0x71, 0x6a, 0x40, 0x4f, 0x50, 0x5a];
    CODES.get(usize::from(n.checked_sub(1)?)).copied()
}

/// The ANSI key that types `c`, and whether with Shift.
fn char_stroke(c: char) -> Stroke {
    const UNSHIFTED: &str = "asdfhgzxcv\0bqweryt123465=97-80]ou[ip\0lj'k;\\,/nm.\0\0`";
    const SHIFTED: &[(char, char)] = &[
        ('!', '1'),
        ('@', '2'),
        ('#', '3'),
        ('$', '4'),
        ('%', '5'),
        ('^', '6'),
        ('&', '7'),
        ('*', '8'),
        ('(', '9'),
        (')', '0'),
        ('_', '-'),
        ('+', '='),
        ('{', '['),
        ('}', ']'),
        ('|', '\\'),
        (':', ';'),
        ('"', '\''),
        ('<', ','),
        ('>', '.'),
        ('?', '/'),
        ('~', '`'),
    ];
    let at = |c: char| UNSHIFTED.chars().position(|key| key == c && c != '\0').and_then(|at| u16::try_from(at).ok());
    match c {
        '\n' | '\r' => Stroke::Code { code: RETURN, shift: false },
        '\t' => Stroke::Code { code: TAB, shift: false },
        ' ' => Stroke::Code { code: 0x31, shift: false },
        _ if c.is_ascii_uppercase() => {
            at(c.to_ascii_lowercase()).map_or(Stroke::Unicode(c), |code| Stroke::Code { code, shift: true })
        }
        _ => match at(c) {
            Some(code) => Stroke::Code { code, shift: false },
            None => SHIFTED
                .iter()
                .find(|(shifted, _)| *shifted == c)
                .and_then(|(_, base)| at(*base))
                .map_or(Stroke::Unicode(c), |code| Stroke::Code { code, shift: true }),
        },
    }
}

/// Text cut into the pieces one keyboard event carries: at most 20 UTF-16
/// units each, as `CGEventKeyboardSetUnicodeString` takes, with line breaks
/// and tabs on their own as the keys that type them, since a text field
/// takes a `\n` character as nothing at all.
pub fn text_pieces(text: &str) -> Vec<TextPiece> {
    const MOST: usize = 20;
    let mut pieces = Vec::new();
    let mut run: Vec<u16> = Vec::new();
    let flush = |run: &mut Vec<u16>, pieces: &mut Vec<TextPiece>| {
        if !run.is_empty() {
            pieces.push(TextPiece::Utf16(std::mem::take(run)));
        }
    };
    for c in text.chars() {
        match c {
            '\n' | '\r' | '\t' => {
                flush(&mut run, &mut pieces);
                pieces.push(TextPiece::Key(if c == '\t' { TAB } else { RETURN }));
            }
            _ => {
                if run.len() + c.len_utf16() > MOST {
                    flush(&mut run, &mut pieces);
                }
                let mut units = [0; 2];
                run.extend_from_slice(c.encode_utf16(&mut units));
            }
        }
    }
    flush(&mut run, &mut pieces);
    pieces
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextPiece {
    Utf16(Vec<u16>),
    Key(u16),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code(code: u16, shift: bool) -> Option<Stroke> {
        Some(Stroke::Code { code, shift })
    }

    #[test]
    fn characters_map_to_their_ansi_keys() {
        assert_eq!(stroke(Key::Char('a')), code(0x00, false));
        assert_eq!(stroke(Key::Char('c')), code(0x08, false));
        assert_eq!(stroke(Key::Char('v')), code(0x09, false));
        assert_eq!(stroke(Key::Char('b')), code(0x0b, false));
        assert_eq!(stroke(Key::Char('q')), code(0x0c, false));
        assert_eq!(stroke(Key::Char('5')), code(0x17, false));
        assert_eq!(stroke(Key::Char('6')), code(0x16, false));
        assert_eq!(stroke(Key::Char('l')), code(0x25, false));
        assert_eq!(stroke(Key::Char('m')), code(0x2e, false));
        assert_eq!(stroke(Key::Char('.')), code(0x2f, false));
        assert_eq!(stroke(Key::Char('`')), code(0x32, false));
        assert_eq!(stroke(Key::Char('Z')), code(0x06, true));
        assert_eq!(stroke(Key::Char('?')), code(0x2c, true));
        assert_eq!(stroke(Key::Char('~')), code(0x32, true));
        assert_eq!(stroke(Key::Char('é')), Some(Stroke::Unicode('é')));
    }

    #[test]
    fn named_keys_have_their_codes() {
        assert_eq!(stroke(Key::Enter), code(0x24, false));
        assert_eq!(stroke(Key::Super), code(0x37, false));
        assert_eq!(stroke(Key::Left), code(0x7b, false));
        assert_eq!(stroke(Key::F(1)), code(0x7a, false));
        assert_eq!(stroke(Key::F(12)), code(0x6f, false));
        assert_eq!(stroke(Key::F(20)), code(0x5a, false));
        assert_eq!(stroke(Key::F(21)), None, "no Mac keyboard has F21");
        assert_eq!(stroke(Key::PrintScreen), None);
        assert_eq!(flag(Key::Super), Some(FLAG_COMMAND));
        assert_eq!(flag(Key::Enter), None);
    }

    #[test]
    fn text_goes_in_pieces_one_event_carries() {
        let long = "x".repeat(45);
        let pieces = text_pieces(&format!("{long}\nok\t😀"));
        let lengths: Vec<usize> = pieces
            .iter()
            .map(|piece| match piece {
                TextPiece::Utf16(units) => units.len(),
                TextPiece::Key(_) => 0,
            })
            .collect();
        assert_eq!(lengths, [20, 20, 5, 0, 2, 0, 2]);
        assert_eq!(pieces[3], TextPiece::Key(RETURN));
        assert_eq!(pieces[5], TextPiece::Key(TAB));
        // A surrogate pair is never split across events.
        let emoji = text_pieces(&format!("{}😀", "x".repeat(19)));
        assert_eq!(emoji.len(), 2);
        assert!(text_pieces("").is_empty());
    }
}
