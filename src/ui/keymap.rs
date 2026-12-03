//! winit keys → X11 keysyms, which the host's RFB key handler expects.
//!
//! Printable keys are sent as the character the local layout produced, so
//! AZERTY/Dvorak etc. type what the user sees. On the Mac, Super is Command
//! and Meta (which the Alt key sends) is Option; Alt also swaps in the
//! Option-plane character from [`super::option_keys`], because the host types
//! a keysym in the plane of its own layout that holds it.

use winit::keyboard::{Key, KeyCode, NamedKey, PhysicalKey};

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

/// Modifier keys by physical position (left/right matters to the host).
fn modifier_keysym(code: KeyCode) -> Option<u32> {
    Some(match code {
        KeyCode::ShiftLeft => 0xffe1,
        KeyCode::ShiftRight => 0xffe2,
        KeyCode::ControlLeft => XK_CONTROL_L,
        KeyCode::ControlRight => XK_CONTROL_R,
        KeyCode::AltLeft => XK_META_L,
        KeyCode::AltRight => XK_META_R,
        KeyCode::SuperLeft => XK_SUPER_L,
        KeyCode::SuperRight => XK_SUPER_R,
        _ => return None,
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

/// The key to translate when a shortcut modifier (Ctrl/Alt/Super) is held.
///
/// The shortcut modifiers are dropped, because the host expects the character
/// itself (Ctrl+C is `c`, not U+0003). Shift is kept: the host derives a key's
/// shift level from the keysym, so Ctrl+Shift+T must send `T`. A bare
/// `key_without_modifiers` strips Shift as well, which the host reads as plain
/// Ctrl+T.
pub fn shortcut_key(key_without_modifiers: Key, logical: &Key) -> Key {
    match logical {
        // `logical_key` heeds Shift (and the layout's other levels) but is a
        // control character on some platforms when Ctrl is held, so only use
        // it when it is a single printable character.
        Key::Character(s) if s.chars().count() == 1 && !s.chars().any(char::is_control) => {
            logical.clone()
        }
        _ => key_without_modifiers,
    }
}

/// Maps a key event to a keysym. `logical` should be the key without the
/// shortcut modifiers applied, so e.g. Ctrl+C sends `c` rather than a control
/// character (see [`shortcut_key`]).
pub fn keysym(physical: PhysicalKey, logical: &Key, swap_ctrl_cmd: bool) -> Option<u32> {
    if let PhysicalKey::Code(code) = physical {
        if let Some(ks) = modifier_keysym(code) {
            if !swap_ctrl_cmd {
                return Some(ks);
            }
            // Ctrl takes what the Super key sends (Command), Super takes Ctrl.
            return Some(match code {
                KeyCode::ControlLeft => XK_SUPER_L,
                KeyCode::ControlRight => XK_SUPER_R,
                KeyCode::SuperLeft => XK_CONTROL_L,
                KeyCode::SuperRight => XK_CONTROL_R,
                _ => ks,
            });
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

    #[test]
    fn maps_keys() {
        let p = PhysicalKey::Code(KeyCode::KeyA);
        assert_eq!(keysym(p, &Key::Character("a".into()), false), Some(0x61));
        assert_eq!(keysym(p, &Key::Character("é".into()), false), Some(0xe9));
        assert_eq!(keysym(p, &Key::Character("€".into()), false), Some(0x0100_20ac));
        assert_eq!(keysym(p, &Key::Named(NamedKey::Enter), false), Some(0xff0d));
        let ctrl = PhysicalKey::Code(KeyCode::ControlLeft);
        assert_eq!(keysym(ctrl, &Key::Named(NamedKey::Control), false), Some(XK_CONTROL_L));
        assert_eq!(keysym(ctrl, &Key::Named(NamedKey::Control), true), Some(XK_SUPER_L));
        let alt = PhysicalKey::Code(KeyCode::AltLeft);
        assert_eq!(keysym(alt, &Key::Named(NamedKey::Alt), false), Some(XK_META_L));
        let super_key = PhysicalKey::Code(KeyCode::SuperLeft);
        assert_eq!(keysym(super_key, &Key::Named(NamedKey::Super), false), Some(XK_SUPER_L));
        assert_eq!(keysym(super_key, &Key::Named(NamedKey::Super), true), Some(XK_CONTROL_L));
    }

    #[test]
    fn shortcuts_keep_shift_but_drop_shortcut_modifiers() {
        // Ctrl+Shift+T: the host needs `T` to see that Shift is down.
        let t = shortcut_key(Key::Character("t".into()), &Key::Character("T".into()));
        assert_eq!(keysym(PhysicalKey::Code(KeyCode::KeyT), &t, false), Some(0x54));
        // Ctrl+C on a platform where `logical_key` is a control character.
        let c = shortcut_key(Key::Character("c".into()), &Key::Character("\u{3}".into()));
        assert_eq!(keysym(PhysicalKey::Code(KeyCode::KeyC), &c, false), Some(0x63));
        // Non-character keys are unaffected.
        let enter = shortcut_key(Key::Named(NamedKey::Enter), &Key::Named(NamedKey::Enter));
        assert_eq!(keysym(PhysicalKey::Code(KeyCode::Enter), &enter, false), Some(0xff0d));
    }
}
