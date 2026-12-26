//! Key names, combos and keysyms. Pure logic (no X connection); mirrors `keyCombo(for:)` and
//! `keycode(for:)` in ActionExecutor.swift, with Linux modifiers.

/// Keysym constants (X11 `keysymdef.h`).
pub mod ks {
    pub const SPACE: u32 = 0x20;
    pub const BACKSPACE: u32 = 0xff08;
    pub const TAB: u32 = 0xff09;
    pub const RETURN: u32 = 0xff0d;
    pub const ESCAPE: u32 = 0xff1b;
    pub const HOME: u32 = 0xff50;
    pub const LEFT: u32 = 0xff51;
    pub const UP: u32 = 0xff52;
    pub const RIGHT: u32 = 0xff53;
    pub const DOWN: u32 = 0xff54;
    pub const PAGE_UP: u32 = 0xff55;
    pub const PAGE_DOWN: u32 = 0xff56;
    pub const END: u32 = 0xff57;
    pub const INSERT: u32 = 0xff63;
    pub const F1: u32 = 0xffbe;
    pub const SHIFT_L: u32 = 0xffe1;
    pub const CONTROL_L: u32 = 0xffe3;
    pub const META_L: u32 = 0xffe7;
    pub const ALT_L: u32 = 0xffe9;
    pub const SUPER_L: u32 = 0xffeb;
    pub const DELETE: u32 = 0xffff;
}

/// A modifier in a key combo.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Modifier {
    /// Shift.
    Shift,
    /// Control (`cmd` / `command` / `⌘` also map here: the Mac shortcut habit).
    Ctrl,
    /// Alt / Option.
    Alt,
    /// The Super (Windows) key.
    Super,
}

impl Modifier {
    /// The left-hand keysym of this modifier.
    pub fn keysym(self) -> u32 {
        match self {
            Modifier::Shift => ks::SHIFT_L,
            Modifier::Ctrl => ks::CONTROL_L,
            Modifier::Alt => ks::ALT_L,
            Modifier::Super => ks::SUPER_L,
        }
    }

    /// Core-protocol modifier mask bit (Shift, Control, Mod1, Mod4).
    pub fn mask(self) -> u16 {
        match self {
            Modifier::Shift => 0x01,
            Modifier::Ctrl => 0x04,
            Modifier::Alt => 0x08,
            Modifier::Super => 0x40,
        }
    }

    fn parse(s: &str) -> Option<Modifier> {
        Some(match s {
            "cmd" | "command" | "⌘" | "ctrl" | "control" => Modifier::Ctrl,
            "shift" => Modifier::Shift,
            "option" | "opt" | "alt" => Modifier::Alt,
            "super" | "win" | "windows" | "meta" => Modifier::Super,
            _ => return None,
        })
    }
}

/// A parsed key name: modifiers (in the order given, de-duplicated) plus the final key.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct KeyCombo {
    /// Modifiers to hold, in press order.
    pub mods: Vec<Modifier>,
    /// Keysym of the final key.
    pub keysym: u32,
}

impl KeyCombo {
    /// True when the final key is Return/Enter (any modifiers): in a chat or mail app that sends.
    pub fn is_return(&self) -> bool {
        self.keysym == ks::RETURN
    }
}

/// Keysym of one named key (`"return"`, `"f5"`, `"a"`, `"7"`, `"super"` ...). Case-insensitive.
pub fn keysym_for_name(name: &str) -> Option<u32> {
    let lower = name.trim().to_lowercase();
    let mut chars = lower.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        if c.is_ascii_graphic() {
            return Some(c as u32); // letters, digits, punctuation: Latin-1 keysyms equal ASCII
        }
        if c == ' ' {
            return Some(ks::SPACE);
        }
        return char_keysym(c).filter(|k| *k < 0xff00 || *k >= 0x0100_0000);
    }
    if let Some(m) = Modifier::parse(&lower) {
        return Some(m.keysym());
    }
    if let Some(n) = lower.strip_prefix('f').and_then(|d| d.parse::<u32>().ok()) {
        if (1..=24).contains(&n) {
            return Some(ks::F1 + n - 1);
        }
    }
    Some(match lower.as_str() {
        "return" | "enter" => ks::RETURN,
        "tab" => ks::TAB,
        "space" | "spacebar" => ks::SPACE,
        "escape" | "esc" => ks::ESCAPE,
        // Swift maps "delete" to the Mac delete key (backspace).
        "backspace" | "delete" => ks::BACKSPACE,
        "forwarddelete" | "forward_delete" | "del" => ks::DELETE,
        "insert" => ks::INSERT,
        "up" => ks::UP,
        "down" => ks::DOWN,
        "left" => ks::LEFT,
        "right" => ks::RIGHT,
        "home" => ks::HOME,
        "end" => ks::END,
        "pageup" | "page_up" | "prior" => ks::PAGE_UP,
        "pagedown" | "page_down" | "next" => ks::PAGE_DOWN,
        "plus" => b'+' as u32,
        _ => return None,
    })
}

/// Parses `"return"`, `"ctrl+l"`, `"ctrl+shift+n"`, `"alt+tab"`, `"super+space"`, `"cmd+a"`
/// (cmd = ctrl) ... Returns `None` for an unknown key or modifier, or an empty key.
/// A trailing `+` is the plus key (`"ctrl++"`).
pub fn parse_combo(name: &str) -> Option<KeyCombo> {
    let lower = name.trim().to_lowercase();
    if lower.is_empty() {
        return None;
    }
    let (mod_part, key_part): (String, String) = if lower == "+" {
        (String::new(), "+".into())
    } else if let Some(head) = lower.strip_suffix('+') {
        // "ctrl++" -> modifiers "ctrl", key "+"; "ctrl+" -> malformed (empty key).
        match head.strip_suffix('+') {
            Some(mods) => (mods.to_string(), "+".into()),
            None => return None,
        }
    } else {
        match lower.rfind('+') {
            Some(0) => return None, // "+ctrl": a leading plus is not a combo
            Some(i) => (lower[..i].to_string(), lower[i + 1..].to_string()),
            None => (String::new(), lower.clone()),
        }
    };
    let key = key_part.trim();
    if key.is_empty() {
        return None;
    }
    let keysym = keysym_for_name(key)?;
    let mut mods = Vec::new();
    if !mod_part.trim().is_empty() {
        for m in mod_part.split('+') {
            let m = Modifier::parse(m.trim())?;
            if !mods.contains(&m) {
                mods.push(m);
            }
        }
    }
    // Never let the model leave the session: ctrl+alt+F1..F24 switches to a text console (the
    // screen goes away while the X connection stays up) and ctrl+alt+backspace/delete can kill
    // the X server or log out.
    if mods.contains(&Modifier::Ctrl)
        && mods.contains(&Modifier::Alt)
        && ((ks::F1..ks::F1 + 24).contains(&keysym) || keysym == ks::BACKSPACE || keysym == ks::DELETE)
    {
        return None;
    }
    Some(KeyCombo { mods, keysym })
}

#[cfg(test)]
mod session_escape_tests {
    use super::*;

    #[test]
    fn console_switch_and_server_kill_combos_are_refused() {
        for k in ["ctrl+alt+f1", "ctrl+alt+f3", "alt+ctrl+f12", "cmd+alt+f2", "ctrl+alt+backspace", "ctrl+alt+delete", "ctrl+alt+del"] {
            assert!(parse_combo(k).is_none(), "{k} must be refused");
        }
        for k in ["ctrl+f1", "alt+f4", "ctrl+alt+t", "ctrl+alt+left", "f5", "ctrl+shift+n"] {
            assert!(parse_combo(k).is_some(), "{k} must still work");
        }
    }
}

/// Keysym for one typed character; `None` for characters that cannot be typed
/// (other control characters, DEL, C1 controls, invalid).
pub fn char_keysym(c: char) -> Option<u32> {
    let cp = c as u32;
    match cp {
        0x0a | 0x0d => Some(ks::RETURN),
        0x09 => Some(ks::TAB),
        0x20..=0x7e | 0xa0..=0xff => Some(cp),
        0x00..=0x1f | 0x7f..=0x9f => None,
        _ => Some(0x0100_0000 | cp), // Unicode keysym
    }
}

/// Text with `\r\n` and lone `\r` folded into `\n`, so a Windows newline types one Return.
pub fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// Inverse of [`char_keysym`] for tests and the smoke test.
pub fn keysym_char(sym: u32) -> Option<char> {
    match sym {
        ks::RETURN => Some('\n'),
        ks::TAB => Some('\t'),
        0x20..=0x7e | 0xa0..=0xff => char::from_u32(sym),
        0x0100_0000..=0x0110_ffff => char::from_u32(sym & 0x00ff_ffff),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(s: &str) -> KeyCombo {
        parse_combo(s).unwrap_or_else(|| panic!("{s} should parse"))
    }

    #[test]
    fn plain_keys() {
        assert_eq!(c("return"), KeyCombo { mods: vec![], keysym: ks::RETURN });
        assert_eq!(c("Enter").keysym, ks::RETURN);
        assert_eq!(c("ESC").keysym, ks::ESCAPE);
        assert_eq!(c("tab").keysym, ks::TAB);
        assert_eq!(c("space").keysym, ks::SPACE);
        assert_eq!(c("delete").keysym, ks::BACKSPACE);
        assert_eq!(c("backspace").keysym, ks::BACKSPACE);
        assert_eq!(c("pagedown").keysym, ks::PAGE_DOWN);
        assert_eq!(c("a").keysym, b'a' as u32);
        assert_eq!(c("A").keysym, b'a' as u32);
        assert_eq!(c("7").keysym, b'7' as u32);
        assert_eq!(c("f5").keysym, ks::F1 + 4);
        assert_eq!(c("F13").keysym, ks::F1 + 12);
    }

    #[test]
    fn combos() {
        assert_eq!(c("ctrl+l"), KeyCombo { mods: vec![Modifier::Ctrl], keysym: b'l' as u32 });
        assert_eq!(
            c("ctrl+shift+n"),
            KeyCombo { mods: vec![Modifier::Ctrl, Modifier::Shift], keysym: b'n' as u32 }
        );
        assert_eq!(c("alt+tab").mods, vec![Modifier::Alt]);
        assert_eq!(c("option+tab").mods, vec![Modifier::Alt]);
        assert_eq!(c("super+space"), KeyCombo { mods: vec![Modifier::Super], keysym: ks::SPACE });
        assert_eq!(c("super").keysym, ks::SUPER_L);
        assert!(c("super").mods.is_empty());
        assert_eq!(c(" Ctrl + Shift + T ").mods, vec![Modifier::Ctrl, Modifier::Shift]);
    }

    #[test]
    fn cmd_maps_to_ctrl() {
        assert_eq!(c("cmd+space").mods, vec![Modifier::Ctrl]);
        assert_eq!(c("command+a").mods, vec![Modifier::Ctrl]);
        assert_eq!(c("⌘+c").mods, vec![Modifier::Ctrl]);
        // duplicates collapse: cmd+ctrl is just ctrl
        assert_eq!(c("cmd+ctrl+a").mods, vec![Modifier::Ctrl]);
    }

    #[test]
    fn plus_key() {
        assert_eq!(c("ctrl++"), KeyCombo { mods: vec![Modifier::Ctrl], keysym: b'+' as u32 });
        assert_eq!(c("+").keysym, b'+' as u32);
        assert_eq!(c("ctrl+-").keysym, b'-' as u32);
    }

    #[test]
    fn rejects_garbage() {
        for bad in ["", "   ", "ctrl+", "ctrl+foo", "foo+a", "ctrl+ +a", "+ctrl", "f25", "f0", "ctrl+shift+"] {
            assert!(parse_combo(bad).is_none(), "{bad:?} should be rejected");
        }
    }

    #[test]
    fn return_detection() {
        assert!(c("return").is_return());
        assert!(c("ctrl+enter").is_return());
        assert!(!c("tab").is_return());
    }

    #[test]
    fn char_keysyms() {
        assert_eq!(char_keysym('a'), Some(0x61));
        assert_eq!(char_keysym(' '), Some(0x20));
        assert_eq!(char_keysym('é'), Some(0xe9));
        assert_eq!(char_keysym('\n'), Some(ks::RETURN));
        assert_eq!(char_keysym('\t'), Some(ks::TAB));
        assert_eq!(char_keysym('Ω'), Some(0x0100_03a9));
        assert_eq!(char_keysym('😀'), Some(0x0101_f600));
        assert_eq!(char_keysym('\u{7f}'), None);
        assert_eq!(char_keysym('\u{1b}'), None);
        assert_eq!(char_keysym('\u{85}'), None);
        assert_eq!(keysym_char(0x0100_03a9), Some('Ω'));
        assert_eq!(keysym_char(ks::RETURN), Some('\n'));
        assert_eq!(keysym_char(ks::SHIFT_L), None);
    }

    #[test]
    fn newlines() {
        assert_eq!(normalize_newlines("a\r\nb\rc\nd"), "a\nb\nc\nd");
    }
}
