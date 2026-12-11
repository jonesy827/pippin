//! winit keys → X11 keysyms, which the host's RFB key handler expects.
//!
//! Printable keys are sent as the character the local layout produced, so
//! AZERTY/Dvorak etc. type what the user sees. On the Mac, Super is Command
//! and Meta (which the Alt key sends) is Option.

use winit::keyboard::{Key, KeyCode, NamedKey, PhysicalKey};

/// What a local modifier key does on the Mac.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MacModifier {
    Control,
    Command,
    Option,
    /// Not sent at all.
    None,
}

/// One `--map` entry, e.g. `alt=cmd` or `right-alt=none`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Remap {
    key: LocalModifier,
    /// `None` for both sides.
    side: Option<Side>,
    to: MacModifier,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LocalModifier {
    Ctrl,
    Super,
    Alt,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Side {
    Left,
    Right,
}

impl std::str::FromStr for Remap {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        let (from, to) = s.split_once('=').ok_or("expected KEY=MODIFIER, e.g. alt=cmd")?;
        let (from, to) = (from.trim().to_lowercase(), to.trim().to_lowercase());
        let (side, key) = match from.split_once('-') {
            Some(("left", k)) => (Some(Side::Left), k),
            Some(("right", k)) => (Some(Side::Right), k),
            _ => (None, from.as_str()),
        };
        let key = match key {
            "ctrl" => LocalModifier::Ctrl,
            "super" => LocalModifier::Super,
            "alt" => LocalModifier::Alt,
            _ => return Err(format!("unknown key `{from}`: use ctrl, super or alt, optionally with left- or right-")),
        };
        let to = match to.as_str() {
            "ctrl" => MacModifier::Control,
            "cmd" => MacModifier::Command,
            "option" => MacModifier::Option,
            "none" => MacModifier::None,
            _ => return Err(format!("unknown Mac modifier `{to}`: use ctrl, cmd, option or none")),
        };
        Ok(Self { key, side, to })
    }
}

/// What each local modifier key does on the Mac.
#[derive(Clone, Debug, Default)]
pub struct ModifierMap {
    remaps: Vec<Remap>,
}

impl ModifierMap {
    /// `remaps` take precedence over `swap_ctrl_cmd`.
    pub fn new(swap_ctrl_cmd: bool, remaps: &[Remap]) -> Self {
        let mut all = Vec::new();
        if swap_ctrl_cmd {
            all.push(Remap { key: LocalModifier::Ctrl, side: None, to: MacModifier::Command });
            all.push(Remap { key: LocalModifier::Super, side: None, to: MacModifier::Control });
        }
        all.extend_from_slice(remaps);
        Self { remaps: all }
    }

    /// An entry for one side beats one for both; otherwise the last wins.
    fn get(&self, key: LocalModifier, side: Side) -> MacModifier {
        let find = |s| self.remaps.iter().rev().find(|r| r.key == key && r.side == s);
        find(Some(side)).or_else(|| find(None)).map_or(
            match key {
                LocalModifier::Ctrl => MacModifier::Control,
                LocalModifier::Super => MacModifier::Command,
                LocalModifier::Alt => MacModifier::Option,
            },
            |r| r.to,
        )
    }
}

pub const XK_SHIFT_L: u32 = 0xffe1;
pub const XK_SHIFT_R: u32 = 0xffe2;
pub const XK_CONTROL_L: u32 = 0xffe3;
pub const XK_CONTROL_R: u32 = 0xffe4;
/// `Meta_L`/`Meta_R`: the host maps these to Option, not `Alt_L`/`Alt_R`,
/// which it also maps to Command.
pub const XK_META_L: u32 = 0xffe7;
pub const XK_META_R: u32 = 0xffe8;
pub const XK_SUPER_L: u32 = 0xffeb;
pub const XK_SUPER_R: u32 = 0xffec;

/// Keysym for a typed character: Latin-1 maps directly, everything else
/// uses the Unicode keysym range.
pub fn char_keysym(c: char) -> u32 {
    let cp = c as u32;
    match cp {
        0x20..=0x7e | 0xa0..=0xff => cp,
        _ => 0x0100_0000 | cp,
    }
}

fn named_keysym(k: NamedKey) -> Option<u32> {
    use NamedKey::*;
    Some(match k {
        Escape => 0xff1b,
        Tab => 0xff09,
        Backspace => 0xff08,
        Enter => 0xff0d,
        Space => 0x20,
        Delete => 0xffff,
        Insert => 0xff63,
        Home => 0xff50,
        End => 0xff57,
        PageUp => 0xff55,
        PageDown => 0xff56,
        ArrowLeft => 0xff51,
        ArrowUp => 0xff52,
        ArrowRight => 0xff53,
        ArrowDown => 0xff54,
        CapsLock => 0xffe5,
        Help => 0xff6a,
        PrintScreen => 0xff61,
        F1 => 0xffbe,
        F2 => 0xffbf,
        F3 => 0xffc0,
        F4 => 0xffc1,
        F5 => 0xffc2,
        F6 => 0xffc3,
        F7 => 0xffc4,
        F8 => 0xffc5,
        F9 => 0xffc6,
        F10 => 0xffc7,
        F11 => 0xffc8,
        F12 => 0xffc9,
        F13 => 0xffca,
        F14 => 0xffcb,
        F15 => 0xffcc,
        F16 => 0xffcd,
        F17 => 0xffce,
        F18 => 0xffcf,
        F19 => 0xffd0,
        F20 => 0xffd1,
        _ => return None,
    })
}

/// The local modifier at a physical position (left/right matters to the host).
fn local_modifier(code: KeyCode) -> Option<(LocalModifier, Side)> {
    Some(match code {
        KeyCode::ControlLeft => (LocalModifier::Ctrl, Side::Left),
        KeyCode::ControlRight => (LocalModifier::Ctrl, Side::Right),
        KeyCode::SuperLeft => (LocalModifier::Super, Side::Left),
        KeyCode::SuperRight => (LocalModifier::Super, Side::Right),
        KeyCode::AltLeft => (LocalModifier::Alt, Side::Left),
        KeyCode::AltRight => (LocalModifier::Alt, Side::Right),
        _ => return None,
    })
}

fn mac_keysym(to: MacModifier, side: Side) -> Option<u32> {
    Some(match (to, side) {
        (MacModifier::Control, Side::Left) => XK_CONTROL_L,
        (MacModifier::Control, Side::Right) => XK_CONTROL_R,
        (MacModifier::Command, Side::Left) => XK_SUPER_L,
        (MacModifier::Command, Side::Right) => XK_SUPER_R,
        (MacModifier::Option, Side::Left) => XK_META_L,
        (MacModifier::Option, Side::Right) => XK_META_R,
        (MacModifier::None, _) => return None,
    })
}

/// Keypad keys, sent as their main-keyboard equivalents so they work the
/// same regardless of NumLock handling on either side.
fn keypad_keysym(code: KeyCode) -> Option<u32> {
    Some(match code {
        KeyCode::NumpadEnter => 0xff0d,
        _ => return None,
    })
}

/// Maps a key event to a keysym. `logical` should be the key without
/// modifiers applied when a shortcut modifier (Ctrl/Alt/Super) is held, so
/// e.g. Ctrl+C sends `c` rather than a control character.
pub fn keysym(physical: PhysicalKey, logical: &Key, map: &ModifierMap) -> Option<u32> {
    if let PhysicalKey::Code(code) = physical {
        if let Some((key, side)) = local_modifier(code) {
            return mac_keysym(map.get(key, side), side);
        }
        match code {
            KeyCode::ShiftLeft => return Some(XK_SHIFT_L),
            KeyCode::ShiftRight => return Some(XK_SHIFT_R),
            _ => {}
        }
        if let Some(ks) = keypad_keysym(code) {
            return Some(ks);
        }
    }
    match logical {
        Key::Named(n) => named_keysym(*n),
        Key::Character(s) => {
            let mut chars = s.chars();
            let c = chars.next()?;
            // Multi-character strings (ligatures, compose results) have no
            // single keysym.
            chars.next().is_none().then(|| char_keysym(c))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(swap: bool, entries: &str) -> ModifierMap {
        let remaps: Vec<Remap> = entries.split(',').map(|e| e.parse().unwrap()).collect();
        ModifierMap::new(swap, &remaps)
    }

    fn sent(map: &ModifierMap, code: KeyCode, named: NamedKey) -> Option<u32> {
        keysym(PhysicalKey::Code(code), &Key::Named(named), map)
    }

    #[test]
    fn remaps_modifiers() {
        let m = map(false, "ctrl=cmd, Super=ctrl,alt=cmd");
        assert_eq!(sent(&m, KeyCode::ControlLeft, NamedKey::Control), Some(XK_SUPER_L));
        assert_eq!(sent(&m, KeyCode::SuperRight, NamedKey::Super), Some(XK_CONTROL_R));
        assert_eq!(sent(&m, KeyCode::AltLeft, NamedKey::Alt), Some(XK_SUPER_L));
        assert_eq!(sent(&m, KeyCode::ShiftRight, NamedKey::Shift), Some(XK_SHIFT_R));
    }

    #[test]
    fn one_side_beats_both_in_any_order() {
        for entries in ["right-alt=none,alt=cmd", "alt=cmd,right-alt=none"] {
            let m = map(false, entries);
            assert_eq!(sent(&m, KeyCode::AltLeft, NamedKey::Alt), Some(XK_SUPER_L));
            assert_eq!(sent(&m, KeyCode::AltRight, NamedKey::AltGraph), None);
        }
    }

    #[test]
    fn map_beats_swap_ctrl_cmd() {
        let m = map(true, "super=option");
        assert_eq!(sent(&m, KeyCode::ControlLeft, NamedKey::Control), Some(XK_SUPER_L));
        assert_eq!(sent(&m, KeyCode::SuperLeft, NamedKey::Super), Some(XK_META_L));
    }

    #[test]
    fn rejects_bad_remaps() {
        for bad in ["", "alt", "alt=", "hyper=cmd", "middle-alt=cmd", "alt=shift"] {
            assert!(bad.parse::<Remap>().is_err(), "{bad:?} should be rejected");
        }
    }

    #[test]
    fn maps_keys() {
        let plain = &ModifierMap::default();
        let swap = &ModifierMap::new(true, &[]);
        let p = PhysicalKey::Code(KeyCode::KeyA);
        assert_eq!(keysym(p, &Key::Character("a".into()), plain), Some(0x61));
        assert_eq!(keysym(p, &Key::Character("é".into()), plain), Some(0xe9));
        assert_eq!(keysym(p, &Key::Character("€".into()), plain), Some(0x0100_20ac));
        assert_eq!(keysym(p, &Key::Named(NamedKey::Enter), plain), Some(0xff0d));
        let ctrl = PhysicalKey::Code(KeyCode::ControlLeft);
        assert_eq!(keysym(ctrl, &Key::Named(NamedKey::Control), plain), Some(XK_CONTROL_L));
        assert_eq!(keysym(ctrl, &Key::Named(NamedKey::Control), swap), Some(XK_SUPER_L));
        let alt = PhysicalKey::Code(KeyCode::AltLeft);
        assert_eq!(keysym(alt, &Key::Named(NamedKey::Alt), plain), Some(XK_META_L));
        let super_key = PhysicalKey::Code(KeyCode::SuperLeft);
        assert_eq!(keysym(super_key, &Key::Named(NamedKey::Super), plain), Some(XK_SUPER_L));
        assert_eq!(keysym(super_key, &Key::Named(NamedKey::Super), swap), Some(XK_CONTROL_L));
    }
}
