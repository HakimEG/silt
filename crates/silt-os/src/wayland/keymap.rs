//! Which key a keysym is on, in the keymap an EIS keyboard sends. An EI
//! sender presses keys by evdev code and can't change the keymap, so a
//! keysym no key types, with Shift or AltGr at most, can't be typed.

use std::collections::HashMap;

use kbvm::lookup::LookupTable;
use kbvm::xkb::Context;
use kbvm::xkb::diagnostic::Diagnostic;
use kbvm::{GroupIndex, ModifierMask};

/// `Shift_L` and `ISO_Level3_Shift` (AltGr).
const SHIFT_L: u32 = 0xffe1;
const LEVEL3_SHIFT: u32 = 0xfe03;

/// A key as an EI keyboard presses it: its evdev code, and the modifier
/// keys held for it, by evdev code too.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Press {
    pub code: u32,
    pub held: Vec<u32>,
}

#[derive(Debug, thiserror::Error)]
#[error("the keyboard's keymap can't be read: {0}")]
pub struct KeymapError(String);

/// The first group of a keymap, keysym by keysym.
#[derive(Debug, Default)]
pub struct Keys {
    keys: HashMap<u32, Press>,
}

impl Keys {
    /// Reads an XKB text keymap, as EIS's `ei_keyboard.keymap` gives it.
    pub fn parse(text: &[u8]) -> Result<Self, KeymapError> {
        let text = text.strip_suffix(&[0]).unwrap_or(text);
        let mut diagnostics: Vec<Diagnostic> = Vec::new();
        let keymap =
            Context::default().keymap_from_bytes(&mut diagnostics, None, text).map_err(|error| KeymapError(error.to_string()))?;
        let table: LookupTable = keymap.to_builder().build_lookup_table();
        let codes: Vec<kbvm::Keycode> = keymap.keys().map(kbvm::xkb::keymap::Key::keycode).collect();
        let on_its_own =
            |keysym: u32| codes.iter().copied().find(|code| looked_up(&table, ModifierMask::NONE, *code).contains(&keysym));
        let shift = on_its_own(SHIFT_L);
        let level3 = on_its_own(LEVEL3_SHIFT);
        let mut keys = HashMap::new();
        let levels = [
            (ModifierMask::NONE, vec![]),
            (ModifierMask::SHIFT, shift.into_iter().collect()),
            (ModifierMask::MOD5, level3.into_iter().collect()),
            (ModifierMask::SHIFT | ModifierMask::MOD5, shift.into_iter().chain(level3).collect::<Vec<_>>()),
        ];
        for (mods, held) in levels {
            if held.len() != (mods.0.count_ones() as usize) {
                continue;
            }
            for code in &codes {
                for keysym in looked_up(&table, mods, *code) {
                    keys.entry(keysym).or_insert_with(|| Press {
                        code: code.to_evdev(),
                        held: held.iter().map(|held| held.to_evdev()).collect(),
                    });
                }
            }
        }
        Ok(Self { keys })
    }

    pub fn press(&self, keysym: u32) -> Option<&Press> {
        self.keys.get(&keysym)
    }
}

fn looked_up(table: &LookupTable, mods: ModifierMask, code: kbvm::Keycode) -> Vec<u32> {
    let lookup = table.lookup(GroupIndex::ZERO, mods, code);
    // Only a level the modifiers choose by themselves: with a Ctrl
    // fallback or a Caps transform the keysym isn't what the key types.
    lookup
        .with_ctrl_fallback(false)
        .with_caps_transform(false)
        .with_ctrl_transform(false)
        .into_iter()
        .map(|props| props.keysym().0)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEYMAP: &str = r#"
        xkb_keymap {
            xkb_keycodes {
                <lfsh> = 50;
                <ralt> = 108;
                <ac01> = 38;
                <ae02> = 11;
                <rtrn> = 36;
            };
            xkb_types {
                virtual_modifiers LevelThree;
                type "ONE_LEVEL" { modifiers = None; map[None] = Level1; };
                type "TWO_LEVEL" { modifiers = Shift; map[Shift] = Level2; };
                type "FOUR_LEVEL" {
                    modifiers = Shift + Mod5;
                    map[Shift] = Level2;
                    map[Mod5] = Level3;
                    map[Shift + Mod5] = Level4;
                };
            };
            xkb_compat {
                interpret Shift_L { action = SetMods(modifiers = Shift); };
                interpret ISO_Level3_Shift { action = SetMods(modifiers = Mod5); };
            };
            xkb_symbols {
                key <lfsh> { type = "ONE_LEVEL", [ Shift_L ] };
                key <ralt> { type = "ONE_LEVEL", [ ISO_Level3_Shift ] };
                key <ac01> { type = "FOUR_LEVEL", [ a, A, ae, AE ] };
                key <ae02> { type = "FOUR_LEVEL", [ 2, at, twosuperior, oneeighth ] };
                key <rtrn> { type = "ONE_LEVEL", [ Return ] };
                modifier_map Shift { <lfsh> };
                modifier_map Mod5 { <ralt> };
            };
        };
    "#;

    #[test]
    fn keysyms_are_found_with_the_modifiers_they_need() {
        let keys = Keys::parse(KEYMAP.as_bytes()).expect("parses");
        // evdev codes are XKB's less 8.
        let (shift, altgr) = (42, 100);
        assert_eq!(keys.press(u32::from('a')), Some(&Press { code: 30, held: vec![] }));
        assert_eq!(keys.press(u32::from('A')), Some(&Press { code: 30, held: vec![shift] }));
        assert_eq!(keys.press(u32::from('@')), Some(&Press { code: 3, held: vec![shift] }));
        assert_eq!(keys.press(0xe6), Some(&Press { code: 30, held: vec![altgr] }), "æ");
        assert_eq!(keys.press(0xc6), Some(&Press { code: 30, held: vec![shift, altgr] }), "Æ");
        assert_eq!(keys.press(0xff0d), Some(&Press { code: 28, held: vec![] }), "Return");
        assert_eq!(keys.press(u32::from('z')), None, "no key types it");
    }

    #[test]
    fn a_keymap_ending_in_nul_is_read() {
        let mut text = KEYMAP.as_bytes().to_vec();
        text.push(0);
        assert!(Keys::parse(&text).is_ok());
        assert!(Keys::parse(b"not a keymap").is_err());
    }
}
