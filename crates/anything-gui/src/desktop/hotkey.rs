//! The global keyboard shortcut that shows the window: what it is, how it
//! is written, and how the keys are called on each platform.

use std::fmt;

use eframe::egui;

use crate::i18n::{t, tf};

/// The shortcut used unless another one is chosen. (On a Mac the Alt key is
/// the Option key, and nothing of the system's is on this combination.)
pub const DEFAULT: &str = "Alt+Shift+Space";

/// A key combination: modifiers plus one key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hotkey {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    /// The Windows key (Super).
    pub logo: bool,
    key: &'static KeyInfo,
}

struct KeyInfo {
    name: &'static str,
    egui: egui::Key,
    /// Windows virtual key code.
    #[cfg_attr(not(windows), allow(dead_code))]
    vk: u32,
    /// X11 keysym.
    #[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
    keysym: u32,
    /// macOS virtual key code: where the key is on a US keyboard.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    mac: u32,
}

impl fmt::Debug for KeyInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name)
    }
}

impl PartialEq for KeyInfo {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
    }
}

impl Eq for KeyInfo {}

macro_rules! keys {
    ($(($name:literal, $egui:ident, $vk:expr, $keysym:expr, $mac:expr)),* $(,)?) => {
        const KEYS: &[KeyInfo] = &[
            $(KeyInfo {
                name: $name,
                egui: egui::Key::$egui,
                vk: $vk,
                keysym: $keysym,
                mac: $mac,
            }),*
        ];
    };
}

keys![
    ("Space", Space, 0x20, 0x20, 0x31),
    ("A", A, 0x41, 0x61, 0x00),
    ("B", B, 0x42, 0x62, 0x0B),
    ("C", C, 0x43, 0x63, 0x08),
    ("D", D, 0x44, 0x64, 0x02),
    ("E", E, 0x45, 0x65, 0x0E),
    ("F", F, 0x46, 0x66, 0x03),
    ("G", G, 0x47, 0x67, 0x05),
    ("H", H, 0x48, 0x68, 0x04),
    ("I", I, 0x49, 0x69, 0x22),
    ("J", J, 0x4A, 0x6a, 0x26),
    ("K", K, 0x4B, 0x6b, 0x28),
    ("L", L, 0x4C, 0x6c, 0x25),
    ("M", M, 0x4D, 0x6d, 0x2E),
    ("N", N, 0x4E, 0x6e, 0x2D),
    ("O", O, 0x4F, 0x6f, 0x1F),
    ("P", P, 0x50, 0x70, 0x23),
    ("Q", Q, 0x51, 0x71, 0x0C),
    ("R", R, 0x52, 0x72, 0x0F),
    ("S", S, 0x53, 0x73, 0x01),
    ("T", T, 0x54, 0x74, 0x11),
    ("U", U, 0x55, 0x75, 0x20),
    ("V", V, 0x56, 0x76, 0x09),
    ("W", W, 0x57, 0x77, 0x0D),
    ("X", X, 0x58, 0x78, 0x07),
    ("Y", Y, 0x59, 0x79, 0x10),
    ("Z", Z, 0x5A, 0x7a, 0x06),
    ("0", Num0, 0x30, 0x30, 0x1D),
    ("1", Num1, 0x31, 0x31, 0x12),
    ("2", Num2, 0x32, 0x32, 0x13),
    ("3", Num3, 0x33, 0x33, 0x14),
    ("4", Num4, 0x34, 0x34, 0x15),
    ("5", Num5, 0x35, 0x35, 0x17),
    ("6", Num6, 0x36, 0x36, 0x16),
    ("7", Num7, 0x37, 0x37, 0x1A),
    ("8", Num8, 0x38, 0x38, 0x1C),
    ("9", Num9, 0x39, 0x39, 0x19),
    ("F1", F1, 0x70, 0xffbe, 0x7A),
    ("F2", F2, 0x71, 0xffbf, 0x78),
    ("F3", F3, 0x72, 0xffc0, 0x63),
    ("F4", F4, 0x73, 0xffc1, 0x76),
    ("F5", F5, 0x74, 0xffc2, 0x60),
    ("F6", F6, 0x75, 0xffc3, 0x61),
    ("F7", F7, 0x76, 0xffc4, 0x62),
    ("F8", F8, 0x77, 0xffc5, 0x64),
    ("F9", F9, 0x78, 0xffc6, 0x65),
    ("F10", F10, 0x79, 0xffc7, 0x6D),
    ("F11", F11, 0x7A, 0xffc8, 0x67),
    ("F12", F12, 0x7B, 0xffc9, 0x6F),
];

/// What the key with the system's logo is called here.
pub const LOGO_KEY: &str = if cfg!(windows) {
    "Win"
} else if cfg!(target_os = "macos") {
    "Cmd"
} else {
    "Super"
};
/// What the Alt key is called here.
pub const ALT_KEY: &str = if cfg!(target_os = "macos") {
    "Option"
} else {
    "Alt"
};

impl Hotkey {
    /// Parse `Ctrl+Alt+Space`, in any letter case and order of modifiers.
    /// Returns an explanation when the text is not a usable shortcut.
    pub fn parse(text: &str) -> Result<Hotkey, String> {
        let mut hotkey = Hotkey {
            ctrl: false,
            alt: false,
            shift: false,
            logo: false,
            key: &KEYS[0],
        };
        let mut key = None;
        for part in text.split('+').map(str::trim) {
            match part.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => hotkey.ctrl = true,
                "alt" | "option" | "opt" => hotkey.alt = true,
                "shift" => hotkey.shift = true,
                "win" | "super" | "meta" | "logo" | "cmd" | "command" => hotkey.logo = true,
                name => {
                    let found = KEYS
                        .iter()
                        .find(|k| k.name.eq_ignore_ascii_case(name))
                        .ok_or_else(|| tf("\u{201c}{}\u{201d} is not a key name", &[part]))?;
                    if key.replace(found).is_some() {
                        return Err(tf(
                            "a shortcut has one key besides Ctrl, {}, Shift and {}",
                            &[ALT_KEY, LOGO_KEY],
                        ));
                    }
                }
            }
        }
        hotkey.key = key.ok_or_else(|| t("the shortcut has no key"))?;
        hotkey.check()?;
        Ok(hotkey)
    }

    /// A shortcut that would be triggered by ordinary typing is refused.
    fn check(&self) -> Result<(), String> {
        let function_key = self.key.name.len() > 1 && self.key.name.starts_with('F');
        // On a Mac the Option key is for typing: with a letter or a digit
        // it gives the characters that have no key of their own.
        let alt = self.alt && (!cfg!(target_os = "macos") || self.key.name.len() > 1);
        if self.ctrl || alt || self.logo || function_key {
            Ok(())
        } else if cfg!(target_os = "macos") {
            Err(tf(
                "add Ctrl or {}, or the shortcut would get in the way of typing",
                &[LOGO_KEY],
            ))
        } else {
            Err(tf(
                "add Ctrl, {} or {}, or the shortcut would get in the way of typing",
                &[ALT_KEY, LOGO_KEY],
            ))
        }
    }

    /// The shortcut for a key pressed in the window, if it is usable.
    pub fn from_press(key: egui::Key, modifiers: egui::Modifiers) -> Option<Hotkey> {
        let key = KEYS.iter().find(|k| k.egui == key)?;
        let hotkey = Hotkey {
            ctrl: modifiers.ctrl,
            alt: modifiers.alt,
            shift: modifiers.shift,
            // The window toolkit does not say whether the logo key is held
            // (except on a Mac): such shortcuts can only be written into
            // the preferences by hand.
            logo: modifiers.mac_cmd,
            key,
        };
        hotkey.check().ok().map(|()| hotkey)
    }

    /// Windows virtual key code of the key.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn vk(&self) -> u32 {
        self.key.vk
    }

    /// X11 keysym of the key.
    #[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
    pub fn keysym(&self) -> u32 {
        self.key.keysym
    }

    /// macOS virtual key code of the key: its place on a US keyboard.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn mac_key_code(&self) -> u32 {
        self.key.mac
    }

    /// The key's letter, in lower case, if it is one. Letters are in
    /// different places on different keyboards; the other keys are not.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn letter(&self) -> Option<char> {
        let mut letters = self.key.name.chars();
        match (letters.next(), letters.next()) {
            (Some(letter), None) if letter.is_ascii_alphabetic() => {
                Some(letter.to_ascii_lowercase())
            }
            _ => None,
        }
    }
}

impl fmt::Display for Hotkey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (held, name) in [
            (self.ctrl, "Ctrl"),
            (self.alt, ALT_KEY),
            (self.shift, "Shift"),
            (self.logo, LOGO_KEY),
        ] {
            if held {
                write!(f, "{name}+")?;
            }
        }
        f.write_str(self.key.name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcuts_are_parsed_and_written() {
        let hotkey = Hotkey::parse(DEFAULT).unwrap();
        assert!(hotkey.alt && hotkey.shift && !hotkey.ctrl && !hotkey.logo);
        assert_eq!(hotkey.vk(), 0x20);
        assert_eq!(hotkey.mac_key_code(), 0x31);
        assert_eq!(hotkey.letter(), None);
        assert_eq!(hotkey.to_string(), format!("{ALT_KEY}+Shift+Space"));
        // What is written is read again, whatever the keys are called here.
        assert_eq!(Hotkey::parse(&hotkey.to_string()), Ok(hotkey));
        assert_eq!(Hotkey::parse("Option+Shift+Space"), Ok(hotkey));

        let hotkey = Hotkey::parse(" super + CTRL+f ").unwrap();
        assert_eq!(hotkey.to_string(), format!("Ctrl+{LOGO_KEY}+F"));
        assert_eq!(Hotkey::parse("cmd+ctrl+F"), Ok(hotkey));
        assert_eq!(hotkey.keysym(), 0x66);
        assert_eq!(hotkey.letter(), Some('f'));
        assert_eq!(Hotkey::parse("Ctrl+5").unwrap().letter(), None);
        assert_eq!(Hotkey::parse("F5").unwrap().letter(), None);
        assert_eq!(Hotkey::parse("F12").unwrap().to_string(), "F12");
        assert_eq!(Hotkey::parse("ctrl+0").unwrap().vk(), 0x30);
    }

    #[test]
    fn unusable_shortcuts_are_explained() {
        for bad in [
            "",
            "Ctrl+",
            "Ctrl+Alt",
            "Shift+A",
            "A",
            "Ctrl+A+B",
            "Ctrl+Banana",
        ] {
            assert!(Hotkey::parse(bad).is_err(), "{bad}");
        }
        // F is a letter, not a function key.
        assert!(Hotkey::parse("F").is_err());
        assert!(Hotkey::parse("Shift+F5").is_ok());
        // Option with a letter is how a Mac types å and ø.
        assert_eq!(Hotkey::parse("Alt+A").is_err(), cfg!(target_os = "macos"));
        assert_eq!(
            Hotkey::parse("Alt+Shift+7").is_err(),
            cfg!(target_os = "macos")
        );
        assert!(Hotkey::parse("Alt+Space").is_ok());
        assert!(Hotkey::parse("Alt+F3").is_ok());
        assert!(Hotkey::parse("Cmd+Alt+A").is_ok());
    }

    #[test]
    fn key_presses_become_shortcuts() {
        let modifiers = egui::Modifiers {
            ctrl: true,
            shift: true,
            ..Default::default()
        };
        let hotkey = Hotkey::from_press(egui::Key::K, modifiers).unwrap();
        assert_eq!(hotkey.to_string(), "Ctrl+Shift+K");
        assert_eq!(Hotkey::parse(&hotkey.to_string()), Ok(hotkey));
        // Plain typing and keys without a name here are not shortcuts.
        assert!(Hotkey::from_press(egui::Key::K, egui::Modifiers::NONE).is_none());
        assert!(Hotkey::from_press(egui::Key::Enter, modifiers).is_none());
    }

    #[test]
    fn every_key_has_a_unique_name() {
        for (i, key) in KEYS.iter().enumerate() {
            assert!(KEYS[..i].iter().all(|other| other.name != key.name));
            assert!(KEYS[..i].iter().all(|other| other.mac != key.mac));
            assert_eq!(
                Hotkey::parse(&format!("Ctrl+{}", key.name)).unwrap().key,
                key
            );
        }
    }
}
