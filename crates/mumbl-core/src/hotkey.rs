//! A global shortcut such as `Ctrl+Super`, `Shift+F9` or `Mouse 4`, saved as that text.

use serde::{Deserialize, Serialize};
use std::{fmt, str::FromStr};

pub const CTRL: u8 = 1;
pub const ALT: u8 = 2;
pub const SHIFT: u8 = 4;
pub const SUPER: u8 = 8;
const MODIFIERS: [(u8, &str); 4] = [
    (CTRL, "Ctrl"),
    (ALT, "Alt"),
    (SHIFT, "Shift"),
    (SUPER, "Super"),
];

const ESCAPE: u16 = 1;
/// The thumb buttons most systems call 4 and 5; X11 numbers them 8 and 9.
pub const MOUSE_4: u16 = 0x113;
pub const MOUSE_5: u16 = 0x114;

/// Evdev code, name, and whether the key works without Ctrl, Alt or Super.
/// Keys that type or move the cursor don't: every use would start a take.
/// shortcut: on Wayland letters are key positions on a US layout, so AZERTY's
/// A key is named Q; map them through the active layout when users report it.
const KEYS: &[(u16, &str, bool)] = &[
    (ESCAPE, "Escape", true),
    (2, "1", false),
    (3, "2", false),
    (4, "3", false),
    (5, "4", false),
    (6, "5", false),
    (7, "6", false),
    (8, "7", false),
    (9, "8", false),
    (10, "9", false),
    (11, "0", false),
    (12, "Minus", false),
    (13, "Equal", false),
    (14, "Backspace", false),
    (15, "Tab", false),
    (16, "Q", false),
    (17, "W", false),
    (18, "E", false),
    (19, "R", false),
    (20, "T", false),
    (21, "Y", false),
    (22, "U", false),
    (23, "I", false),
    (24, "O", false),
    (25, "P", false),
    (26, "[", false),
    (27, "]", false),
    (28, "Enter", false),
    (30, "A", false),
    (31, "S", false),
    (32, "D", false),
    (33, "F", false),
    (34, "G", false),
    (35, "H", false),
    (36, "J", false),
    (37, "K", false),
    (38, "L", false),
    (39, ";", false),
    (40, "'", false),
    (41, "`", false),
    (43, "\\", false),
    (44, "Z", false),
    (45, "X", false),
    (46, "C", false),
    (47, "V", false),
    (48, "B", false),
    (49, "N", false),
    (50, "M", false),
    (51, "Comma", false),
    (52, "Period", false),
    (53, "/", false),
    (57, "Space", false),
    (59, "F1", true),
    (60, "F2", true),
    (61, "F3", true),
    (62, "F4", true),
    (63, "F5", true),
    (64, "F6", true),
    (65, "F7", true),
    (66, "F8", true),
    (67, "F9", true),
    (68, "F10", true),
    (70, "Scroll Lock", true),
    (87, "F11", true),
    (88, "F12", true),
    (99, "Print Screen", true),
    (102, "Home", false),
    (103, "Up", false),
    (104, "Page Up", false),
    (105, "Left", false),
    (106, "Right", false),
    (107, "End", false),
    (108, "Down", false),
    (109, "Page Down", false),
    (110, "Insert", true),
    (111, "Delete", false),
    (119, "Pause", true),
    (127, "Menu", true),
    (183, "F13", true),
    (184, "F14", true),
    (185, "F15", true),
    (186, "F16", true),
    (187, "F17", true),
    (188, "F18", true),
    (189, "F19", true),
    (190, "F20", true),
    (191, "F21", true),
    (192, "F22", true),
    (193, "F23", true),
    (194, "F24", true),
    (MOUSE_4, "Mouse 4", true),
    (MOUSE_5, "Mouse 5", true),
];

/// The code this module uses for a letter, whatever key the layout puts it on.
pub fn letter_code(letter: char) -> Option<u16> {
    let name = letter.to_ascii_uppercase().to_string();
    let is_letter = letter.is_ascii_alphabetic();
    let (code, ..) = KEYS
        .iter()
        .find(|(_, known, _)| is_letter && *known == name)?;
    Some(*code)
}

/// The names of keys held together, in the order people write them.
pub fn names(modifiers: u8, key: Option<u16>) -> impl Iterator<Item = &'static str> {
    let key = key.map(|key| {
        let known = KEYS.iter().find(|(code, ..)| *code == key);
        known.map_or("Unknown key", |(_, name, _)| *name)
    });
    MODIFIERS
        .into_iter()
        .filter(move |(bit, _)| modifiers & bit != 0)
        .map(|(_, name)| name)
        .chain(key)
}

/// Two or more modifiers, or one key or mouse button with any modifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Hotkey {
    modifiers: u8,
    key: Option<u16>,
}

/// The hold-to-talk chord Mumbl has always used.
impl Default for Hotkey {
    fn default() -> Self {
        Self {
            modifiers: CTRL | SUPER,
            key: None,
        }
    }
}

impl Hotkey {
    pub const ESCAPE: Self = Self {
        modifiers: 0,
        key: Some(ESCAPE),
    };

    /// `key` is an evdev code; `modifiers` combines [`CTRL`], [`ALT`], [`SHIFT`] and [`SUPER`].
    pub fn new(modifiers: u8, key: Option<u16>) -> Result<Self, String> {
        let hotkey = Self { modifiers, key };
        match key {
            None if modifiers.count_ones() < 2 => Err("Add a second key.".into()),
            None => Ok(hotkey),
            Some(code) => match KEYS.iter().find(|(known, ..)| *known == code) {
                None => Err("Mumbl can't use that key in a shortcut.".into()),
                Some((_, name, false)) if modifiers & !SHIFT == 0 => {
                    Err(format!("{name} needs Super or Ctrl + Alt with it."))
                }
                Some(_) => Ok(hotkey),
            },
        }
    }

    pub fn modifiers(self) -> u8 {
        self.modifiers
    }

    pub fn key(self) -> Option<u16> {
        self.key
    }

    pub fn is_mouse(self) -> bool {
        matches!(self.key, Some(MOUSE_4 | MOUSE_5))
    }

    /// The names of its keys, in the order people write them.
    pub fn parts(self) -> impl Iterator<Item = &'static str> {
        names(self.modifiers, self.key)
    }

    /// For display, such as `Ctrl + Super`.
    pub fn label(self) -> String {
        self.parts().collect::<Vec<_>>().join(" + ")
    }

    /// Whether pressing `other` also presses this one on the way. A key with
    /// `exact` modifiers doesn't fire while others are held.
    fn fires_within(self, exact: bool, other: Self) -> bool {
        self == other
            || ((self.key.is_none() || (!exact && self.key == other.key))
                && self.modifiers & other.modifiers == self.modifiers)
    }
}

impl fmt::Display for Hotkey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.parts().collect::<Vec<_>>().join("+"))
    }
}

/// Reads names in any order and case, with or without spaces.
impl FromStr for Hotkey {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        if text.trim().is_empty() {
            return Err("Name the keys, like Ctrl+Super, Ctrl+Alt+J, F9 or Mouse 4.".into());
        }
        let plain = |name: &str| name.replace(' ', "").to_lowercase();
        let (mut modifiers, mut key) = (0, None);
        for part in text.split('+').map(plain) {
            if let Some((bit, _)) = MODIFIERS.iter().find(|(_, name)| plain(name) == part) {
                modifiers |= bit;
                continue;
            }
            let part = match part.as_str() {
                // X11's numbers for the same buttons.
                "mouse8" => "mouse4",
                "mouse9" => "mouse5",
                "esc" => "escape",
                other => other,
            };
            let (code, ..) = KEYS
                .iter()
                .find(|(_, name, _)| plain(name) == part)
                .ok_or_else(|| {
                    format!("Unknown key in {text:?}. Write it like Ctrl+Super, Ctrl+Alt+J, F9 or Mouse 4.")
                })?;
            if key.replace(*code).is_some() {
                return Err(format!("{text} has two keys. Use modifiers and one key."));
            }
        }
        Self::new(modifiers, key)
    }
}

impl TryFrom<String> for Hotkey {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        text.parse()
    }
}

impl From<Hotkey> for String {
    fn from(hotkey: Hotkey) -> Self {
        hotkey.to_string()
    }
}

/// Keys Mumbl presses itself to paste, and to copy a field it transforms. The
/// listeners see those too, so a take would start on its own.
const PRESSED_BY_MUMBL: [(&str, u8, u16); 4] = [
    ("pasting", CTRL, 47),
    ("pasting", CTRL | SHIFT, 47),
    ("copying", CTRL, 46),
    ("selecting text", CTRL, 30),
];

/// The keys `mumblctl bind-gnome` gives Mumbl's other commands, as GNOME
/// writes them, and what they are for.
pub const GNOME_TOGGLE: &str = "<Super>t";
pub const GNOME_TRANSFORM: &str = "<Super>r";
pub const GNOME_TRANSFORM_FIELD: &str = "<Shift><Super>r";
pub const GNOME_PASTE_LAST: &str = "<Ctrl><Alt>v";
const GNOME: [(&str, &str); 4] = [
    ("toggling dictation", GNOME_TOGGLE),
    ("transforming a selection", GNOME_TRANSFORM),
    ("transforming a field", GNOME_TRANSFORM_FIELD),
    ("pasting again", GNOME_PASTE_LAST),
];

/// Shortcuts most Linux desktops use themselves, and what for. Taking one would
/// start a take on every use, or never reach Mumbl.
/// shortcut: the defaults only; read the desktop's own settings if people
/// report clashes with shortcuts they changed there.
const DESKTOP: &[(&str, &[&str])] = &[
    (
        "switching windows",
        &[
            "Alt+Tab",
            "Alt+Shift+Tab",
            "Super+Tab",
            "Shift+Super+Tab",
            "Ctrl+Alt+Tab",
            "Alt+`",
            "Alt+Shift+`",
            "Super+`",
            "Shift+Super+`",
            "Alt+Escape",
            "Alt+Shift+Escape",
        ],
    ),
    ("closing windows", &["Alt+F4"]),
    (
        "moving windows",
        &[
            "Alt+F7",
            "Super+Up",
            "Super+Down",
            "Super+Left",
            "Super+Right",
        ],
    ),
    ("resizing windows", &["Alt+F5", "Alt+F8", "Alt+F10"]),
    ("showing the desktop", &["Super+D"]),
    ("opening a menu", &["Alt+Space", "Alt+F1"]),
    ("running a command", &["Alt+F2"]),
    ("opening a terminal", &["Ctrl+Alt+T"]),
    ("locking the screen", &["Super+L"]),
    ("logging out", &["Ctrl+Alt+Delete"]),
    ("switching displays", &["Super+P"]),
    (
        "screenshots",
        &[
            "Print Screen",
            "Ctrl+Print Screen",
            "Alt+Print Screen",
            "Shift+Print Screen",
        ],
    ),
    (
        "switching workspaces",
        &[
            "Ctrl+Alt+Up",
            "Ctrl+Alt+Down",
            "Ctrl+Alt+Left",
            "Ctrl+Alt+Right",
            "Super+Page Up",
            "Super+Page Down",
        ],
    ),
    (
        "switching consoles",
        &[
            "Ctrl+Alt+F1",
            "Ctrl+Alt+F2",
            "Ctrl+Alt+F3",
            "Ctrl+Alt+F4",
            "Ctrl+Alt+F5",
            "Ctrl+Alt+F6",
            "Ctrl+Alt+F7",
            "Ctrl+Alt+F8",
            "Ctrl+Alt+F9",
            "Ctrl+Alt+F10",
            "Ctrl+Alt+F11",
            "Ctrl+Alt+F12",
        ],
    ),
];

/// Keys most apps use. Those that type or move the cursor are left to
/// [`Hotkey::check_taken`].
const APPS: &[(&str, &[&str])] = &[
    ("opening help", &["F1"]),
    ("renaming", &["F2"]),
    ("finding the next match", &["F3"]),
    ("reloading", &["F5", "Ctrl+F5", "Shift+F5"]),
    ("opening a menu", &["F10", "Shift+F10", "Menu"]),
    ("full screen", &["F11"]),
    ("developer tools", &["F12"]),
    ("closing tabs", &["Ctrl+F4"]),
    ("copying", &["Ctrl+Insert"]),
    ("pasting", &["Shift+Insert"]),
];

/// The same as [`DESKTOP`] for those only GNOME has.
const GNOME_DESKTOP: &[(&str, &[&str])] = &[
    ("showing apps", &["Super+A"]),
    ("showing open windows", &["Super+S"]),
    ("minimizing windows", &["Super+H"]),
    ("notifications", &["Super+V", "Super+M", "Super+N"]),
    ("showing the desktop", &["Ctrl+Alt+D", "Ctrl+Super+D"]),
    ("switching languages", &["Super+Space", "Shift+Super+Space"]),
    ("switching windows", &["Alt+F6", "Alt+Shift+F6"]),
    ("recording the screen", &["Ctrl+Alt+Shift+R"]),
    ("the screen reader", &["Alt+Super+S"]),
    (
        "opening apps",
        &[
            "Super+1", "Super+2", "Super+3", "Super+4", "Super+5", "Super+6", "Super+7", "Super+8",
            "Super+9",
        ],
    ),
    (
        "moving windows",
        &[
            "Shift+Super+Up",
            "Shift+Super+Down",
            "Shift+Super+Left",
            "Shift+Super+Right",
            "Shift+Super+Page Up",
            "Shift+Super+Page Down",
            "Shift+Super+Home",
            "Shift+Super+End",
            "Ctrl+Alt+Shift+Up",
            "Ctrl+Alt+Shift+Down",
            "Ctrl+Alt+Shift+Left",
            "Ctrl+Alt+Shift+Right",
        ],
    ),
    (
        "switching workspaces",
        &[
            "Super+Home",
            "Super+End",
            "Alt+Super+Up",
            "Alt+Super+Down",
            "Alt+Super+Left",
            "Alt+Super+Right",
        ],
    ),
];

impl Hotkey {
    /// Refuses this exact shortcut if the desktop or most apps use it. Two
    /// modifiers on their own stay free, or few would be left.
    pub fn check_taken(self, gnome: bool) -> Result<(), String> {
        let text = self.to_string();
        let gnome = GNOME_DESKTOP.iter().filter(|_| gnome);
        let mut used = DESKTOP.iter().chain(APPS).chain(gnome);
        if let Some((name, _)) = used.find(|(_, keys)| keys.contains(&&*text)) {
            return Err(format!("Already used for {name}."));
        }
        // Ctrl+Z, Ctrl+Shift+T, Alt+F: some app has nearly every one.
        let types = KEYS
            .iter()
            .any(|(code, _, alone)| Some(*code) == self.key && !alone);
        let free = self.modifiers & SUPER != 0 || self.modifiers & (CTRL | ALT) == CTRL | ALT;
        if types && !free {
            return Err("Apps use this. Add Super or Ctrl + Alt.".into());
        }
        Ok(())
    }
}

impl crate::UserConfig {
    /// Refuses a shortcut that differs from `previous` and would set off
    /// another, or be set off by it. Older clashes stay, so they can be fixed
    /// one at a time. So do ones the desktop or apps use. `gnome` also checks
    /// GNOME's own and those `mumblctl bind-gnome` adds.
    pub fn check_hotkeys(&self, previous: &Self, gnome: bool) -> Result<(), String> {
        let raw = self.raw_dictation_hotkey;
        // What it is for, shortcut, whether extra modifiers stop it, whether it is new.
        // Cancel works with the dictation keys still held, so not exactly.
        let mut all = vec![
            (
                "dictation",
                self.dictation_hotkey,
                true,
                self.dictation_hotkey != previous.dictation_hotkey,
            ),
            (
                "cancelling",
                self.cancel_hotkey,
                false,
                self.cancel_hotkey != previous.cancel_hotkey,
            ),
        ];
        all.extend(raw.map(|h| {
            (
                "raw dictation",
                h,
                true,
                raw != previous.raw_dictation_hotkey,
            )
        }));
        for &(name, hotkey, exact, new) in &all {
            if new && exact && hotkey == Hotkey::ESCAPE {
                return Err(format!("Escape alone can't be the {name} shortcut."));
            }
        }
        let ours = all.len();
        all.extend(PRESSED_BY_MUMBL.iter().map(|&(name, modifiers, key)| {
            let key = Some(key);
            (name, Hotkey { modifiers, key }, true, false)
        }));
        let added = GNOME.iter().filter(|_| gnome);
        all.extend(added.filter_map(|&(name, keys)| {
            let hotkey = keys.replace('<', "").replace('>', "+").parse().ok()?;
            Some((name, hotkey, true, false))
        }));
        for (i, &(name, a, a_exact, a_new)) in all.iter().enumerate().take(ours) {
            for &(other, b, b_exact, b_new) in &all[i + 1..] {
                if (a_new || b_new) && (a.fires_within(a_exact, b) || b.fires_within(b_exact, a)) {
                    let (new, exact, old, used) = if a_new {
                        (a, a_exact, b, other)
                    } else {
                        (b, b_exact, a, name)
                    };
                    let old_label = old.label();
                    return Err(if new == old {
                        format!("Already used for {used}.")
                    } else if new.fires_within(exact, old) {
                        format!("Part of {old_label}, used for {used}.")
                    } else {
                        format!("Includes {old_label}, used for {used}.")
                    });
                }
            }
        }
        // Last, so a clash with Mumbl's own names what it is for.
        for (_, hotkey, _, new) in all {
            if new {
                hotkey.check_taken(gnome)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::UserConfig;

    fn hotkey(text: &str) -> Hotkey {
        text.parse().unwrap()
    }

    #[test]
    fn hotkeys_round_trip_as_text() {
        assert_eq!(Hotkey::default().to_string(), "Ctrl+Super");
        assert_eq!(Hotkey::default().label(), "Ctrl + Super");
        assert_eq!(hotkey("super + CTRL"), Hotkey::default());
        assert_eq!(hotkey("esc"), Hotkey::ESCAPE);
        assert_eq!(hotkey("mouse8"), hotkey("Mouse 4"));
        assert_eq!(hotkey("Mouse9").key(), Some(MOUSE_5));
        for (code, name, _) in KEYS {
            let hotkey = Hotkey::new(CTRL | SHIFT, Some(*code)).unwrap();
            assert_eq!(hotkey.to_string(), format!("Ctrl+Shift+{name}"));
            assert_eq!(hotkey.to_string().parse(), Ok(hotkey));
        }
    }

    #[test]
    fn hotkeys_that_ordinary_typing_or_clicking_would_press_are_refused() {
        for alone in [
            "F9",
            "Shift+F9",
            "Pause",
            "Mouse 4",
            "Ctrl+Alt+J",
            "Alt+Shift",
        ] {
            assert!(alone.parse::<Hotkey>().is_ok(), "{alone}");
        }
        for text in [
            "",
            "Ctrl",
            "D",
            "Shift+D",
            "Space",
            "Left",
            "Mouse 1",
            "Mouse 2",
            "Ctrl+D+F",
            "Ctrl+Nope",
        ] {
            assert!(text.parse::<Hotkey>().is_err(), "{text}");
        }
    }

    #[test]
    fn old_configs_get_the_default_shortcuts_and_new_ones_round_trip() {
        let old: UserConfig =
            serde_json::from_str(r#"{"model":"tiny.en","tap_to_toggle":true}"#).unwrap();
        assert_eq!(old.dictation_hotkey.to_string(), "Ctrl+Super");
        assert_eq!(old.cancel_hotkey, Hotkey::ESCAPE);
        assert_eq!(old.raw_dictation_hotkey, None);
        assert_eq!(old.shortcut_mode(), crate::ShortcutMode::Tap);
        let new = old.with_setting("dictation_hotkey", "mouse 4").unwrap();
        let new = new
            .with_setting("raw_dictation_hotkey", "Shift+F9")
            .unwrap();
        let saved = serde_json::to_value(&new).unwrap();
        assert_eq!(saved["dictation_hotkey"], "Mouse 4");
        let loaded: UserConfig = serde_json::from_value(saved).unwrap();
        assert_eq!(loaded.dictation_hotkey, hotkey("Mouse 4"));
        assert_eq!(loaded.raw_dictation_hotkey, Some(hotkey("Shift+F9")));
        let cleared = loaded.with_setting("raw_dictation_hotkey", "null").unwrap();
        assert_eq!(cleared.raw_dictation_hotkey, None);
        let error = loaded.with_setting("dictation_hotkey", "1").unwrap_err();
        assert!(error.contains("needs Super"), "{error}");
        let error = loaded.with_setting("dictation_hotkey", "").unwrap_err();
        assert!(error.contains("Name the keys"), "{error}");
        let error = loaded.with_setting("dictation_hotkey", "D").unwrap_err();
        assert!(error.contains("needs Super or Ctrl + Alt"), "{error}");
    }

    #[test]
    fn overlapping_shortcuts_are_refused() {
        let check = |dictation: &str, raw: &str, cancel: &str, gnome| {
            UserConfig {
                dictation_hotkey: hotkey(dictation),
                raw_dictation_hotkey: (!raw.is_empty()).then(|| hotkey(raw)),
                cancel_hotkey: hotkey(cancel),
                ..Default::default()
            }
            .check_hotkeys(&UserConfig::default(), gnome)
        };
        for (dictation, raw, cancel) in [
            ("Ctrl+Super", "", "Escape"),
            ("F9", "Shift+F9", "Escape"),
            ("Ctrl+Super", "Ctrl+Alt+J", "F8"),
            // Extra modifiers keep F9 from firing.
            ("F9", "", "Shift+F9"),
        ] {
            assert_eq!(check(dictation, raw, cancel, true), Ok(()));
        }
        for (dictation, raw, cancel) in [
            ("F9", "F9", "Escape"),
            // The two modifiers start a take before the third key arrives.
            ("Ctrl+Super", "Ctrl+Super+D", "Escape"),
            ("Ctrl+Super", "Ctrl+Shift+Super", "Escape"),
            ("Ctrl+Super", "", "Ctrl+Super+X"),
            // Cancel ignores extra modifiers, so it would eat this.
            ("Ctrl+Escape", "", "Escape"),
            ("Escape", "", "F8"),
            ("F9", "Escape", "F8"),
        ] {
            assert!(
                check(dictation, raw, cancel, false).is_err(),
                "{dictation} {raw} {cancel}"
            );
        }
        // Mumbl presses these itself, on every desktop.
        for dictation in ["Ctrl+V", "Ctrl+Shift+V", "Ctrl+Shift", "Ctrl+C", "Ctrl+A"] {
            let checked = check(dictation, "", "Escape", false);
            assert!(checked.is_err(), "{dictation}");
        }
        for dictation in ["Super+T", "Shift+Super", "Ctrl+Alt"] {
            assert_eq!(check(dictation, "", "Escape", false), Ok(()));
            assert!(check(dictation, "", "Escape", true).is_err());
        }
    }

    #[test]
    fn shortcuts_the_desktop_or_apps_use_are_refused() {
        let check = |text: &str, gnome| {
            UserConfig {
                dictation_hotkey: hotkey(text),
                ..Default::default()
            }
            .check_hotkeys(&UserConfig::default(), gnome)
        };
        let error = check("tab + ALT", false).unwrap_err();
        assert_eq!(error, "Already used for switching windows.");
        for (list, everywhere) in [(DESKTOP, true), (APPS, true), (GNOME_DESKTOP, false)] {
            for keys in list.iter().flat_map(|(_, keys)| *keys) {
                // Written as they are compared.
                assert_eq!(hotkey(keys).to_string(), *keys);
                assert!(check(keys, true).is_err(), "{keys}");
                assert_eq!(check(keys, false).is_err(), everywhere, "{keys}");
            }
        }
        for app in [
            "Ctrl+Z",
            "Ctrl+Q",
            "Ctrl+Shift+T",
            "Alt+F",
            "Alt+Left",
            "Alt+Shift+N",
            "Ctrl+Space",
        ] {
            let error = check(app, false).unwrap_err();
            assert_eq!(error, "Apps use this. Add Super or Ctrl + Alt.", "{app}");
        }
        for free in [
            "Super+Z",
            "Ctrl+Alt+Shift+Z",
            "Shift+F9",
            "Alt+Super",
            "Alt+Shift",
            "F9",
            "Ctrl+Alt+J",
            "Ctrl+Alt+Space",
        ] {
            assert_eq!(check(free, true), Ok(()), "{free}");
        }
    }

    #[test]
    fn clashes_from_another_desktop_can_be_fixed_one_at_a_time() {
        // Chosen on KDE, now on GNOME.
        let old = UserConfig {
            dictation_hotkey: hotkey("Super+T"),
            raw_dictation_hotkey: Some(hotkey("Super+R")),
            ..Default::default()
        };
        let mut next = old.clone();
        next.dictation_hotkey = hotkey("F9");
        assert_eq!(next.check_hotkeys(&old, true), Ok(()));
        next.dictation_hotkey = hotkey("Super+R");
        assert!(next.check_hotkeys(&old, true).is_err());
    }
}
