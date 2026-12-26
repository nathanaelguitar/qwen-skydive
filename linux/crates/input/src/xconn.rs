//! X connection helpers: connecting, the keyboard map (pure lookups + fetch), the main display
//! rectangle (RandR primary output) and the typing plan for a character.

use crate::keys::char_keysym;
use x11rb::connection::Connection;
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::xproto::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;

/// A rectangle on the X root window, in pixels (top-left origin, y down).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DisplayRect {
    /// Left edge.
    pub x: i32,
    /// Top edge.
    pub y: i32,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

/// Opens a connection to `$DISPLAY`. Returns the connection and the default screen number.
pub fn connect() -> Result<(RustConnection, usize), String> {
    if std::env::var_os("DISPLAY").map(|d| d.is_empty()).unwrap_or(true) {
        return Err("no X display: DISPLAY is not set (Wayland-only session?)".into());
    }
    RustConnection::connect(None).map_err(|e| format!("cannot connect to the X server: {e}"))
}

/// The primary output's rectangle (RandR), else the first active output, else the whole root.
pub fn main_display(conn: &RustConnection, screen_num: usize) -> DisplayRect {
    let screen = &conn.setup().roots[screen_num];
    let fallback = DisplayRect { x: 0, y: 0, width: screen.width_in_pixels as u32, height: screen.height_in_pixels as u32 };
    let query = || -> Option<DisplayRect> {
        let res = conn.randr_get_screen_resources_current(screen.root).ok()?.reply().ok()?;
        let ts = res.config_timestamp;
        let rect_of = |output: u32| -> Option<DisplayRect> {
            let info = conn.randr_get_output_info(output, ts).ok()?.reply().ok()?;
            if info.crtc == 0 {
                return None;
            }
            let crtc = conn.randr_get_crtc_info(info.crtc, ts).ok()?.reply().ok()?;
            if crtc.width == 0 || crtc.height == 0 {
                return None;
            }
            Some(DisplayRect { x: crtc.x as i32, y: crtc.y as i32, width: crtc.width as u32, height: crtc.height as u32 })
        };
        let primary = conn.randr_get_output_primary(screen.root).ok()?.reply().ok()?.output;
        if primary != 0 {
            if let Some(r) = rect_of(primary) {
                return Some(r);
            }
        }
        res.outputs.iter().find_map(|o| rect_of(*o))
    };
    query().unwrap_or(fallback)
}

/// Where a keysym lives in the keyboard map.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct KeyLoc {
    /// The keycode.
    pub keycode: u8,
    /// True when Shift must be held (the keysym is in the second column).
    pub shift: bool,
}

/// A snapshot of the server's keyboard mapping.
#[derive(Clone, Debug)]
pub struct Keymap {
    /// First keycode in `syms`.
    pub min: u8,
    /// Keysyms per keycode.
    pub per: usize,
    /// `per` keysyms for each keycode starting at `min`.
    pub syms: Vec<u32>,
}

impl Keymap {
    /// Reads the current mapping from the server.
    pub fn fetch(conn: &RustConnection) -> Result<Keymap, String> {
        let setup = conn.setup();
        let (min, max) = (setup.min_keycode, setup.max_keycode);
        let r = conn
            .get_keyboard_mapping(min, max - min + 1)
            .map_err(|e| e.to_string())?
            .reply()
            .map_err(|e| e.to_string())?;
        Ok(Keymap { min, per: r.keysyms_per_keycode as usize, syms: r.keysyms })
    }

    /// Last keycode covered.
    pub fn max(&self) -> u8 {
        if self.per == 0 {
            return self.min;
        }
        (self.min as usize + self.syms.len() / self.per).saturating_sub(1).min(255) as u8
    }

    /// Keysym at `(keycode, column)`; 0 (NoSymbol) when out of range.
    pub fn sym(&self, keycode: u8, col: usize) -> u32 {
        if keycode < self.min || col >= self.per {
            return 0;
        }
        self.syms.get((keycode - self.min) as usize * self.per + col).copied().unwrap_or(0)
    }

    /// Finds `keysym` in the unshifted column (preferred) or the shifted one.
    pub fn lookup(&self, keysym: u32) -> Option<KeyLoc> {
        if keysym == 0 || self.per == 0 {
            return None;
        }
        (self.min..=self.max())
            .find(|k| self.sym(*k, 0) == keysym)
            .map(|keycode| KeyLoc { keycode, shift: false })
            .or_else(|| {
                (self.min..=self.max())
                    .find(|k| self.per > 1 && self.sym(*k, 1) == keysym)
                    .map(|keycode| KeyLoc { keycode, shift: true })
            })
    }

    /// Keycodes whose unshifted keysym is `keysym` (a hotkey is grabbed on all of them).
    pub fn keycodes_for(&self, keysym: u32) -> Vec<u8> {
        if keysym == 0 || self.per == 0 {
            return vec![];
        }
        (self.min..=self.max()).filter(|k| self.sym(*k, 0) == keysym).collect()
    }

    /// An unused keycode (every column NoSymbol), highest first: the scratch key for characters
    /// that are not on the keyboard.
    pub fn spare_keycode(&self) -> Option<u8> {
        if self.per == 0 {
            return None;
        }
        (self.min..=self.max()).rev().find(|k| (0..self.per).all(|c| self.sym(*k, c) == 0))
    }
}

/// How to produce one character.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TypeStep {
    /// Press a key that already exists (with Shift when `shift`).
    Key {
        /// The key.
        keycode: u8,
        /// Hold Shift.
        shift: bool,
    },
    /// Bind the keysym to the spare keycode, press it, restore.
    Remap {
        /// The keysym to bind.
        keysym: u32,
    },
    /// The character cannot be typed (control character).
    Skip,
}

/// Plans one character against a keymap.
pub fn plan_char(km: &Keymap, c: char) -> TypeStep {
    let Some(sym) = char_keysym(c) else { return TypeStep::Skip };
    match km.lookup(sym) {
        Some(KeyLoc { keycode, shift }) => TypeStep::Key { keycode, shift },
        None => TypeStep::Remap { keysym: sym },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::ks;

    /// keycodes 8..=15, 2 columns: a/A, b/B, 1/!, space, Return, Shift_L, (empty), (empty)
    fn km() -> Keymap {
        let s = |c: char| c as u32;
        Keymap {
            min: 8,
            per: 2,
            syms: vec![
                s('a'), s('A'),
                s('b'), s('B'),
                s('1'), s('!'),
                ks::SPACE, 0,
                ks::RETURN, 0,
                ks::SHIFT_L, 0,
                0, 0,
                0, 0,
            ],
        }
    }

    #[test]
    fn lookup_prefers_unshifted() {
        let m = km();
        assert_eq!(m.lookup('a' as u32), Some(KeyLoc { keycode: 8, shift: false }));
        assert_eq!(m.lookup('A' as u32), Some(KeyLoc { keycode: 8, shift: true }));
        assert_eq!(m.lookup('!' as u32), Some(KeyLoc { keycode: 10, shift: true }));
        assert_eq!(m.lookup(ks::RETURN), Some(KeyLoc { keycode: 12, shift: false }));
        assert_eq!(m.lookup('z' as u32), None);
        assert_eq!(m.lookup(0), None);
    }

    #[test]
    fn bounds_and_spare() {
        let m = km();
        assert_eq!(m.max(), 15);
        assert_eq!(m.sym(8, 0), 'a' as u32);
        assert_eq!(m.sym(7, 0), 0);
        assert_eq!(m.sym(8, 5), 0);
        assert_eq!(m.sym(200, 0), 0);
        assert_eq!(m.spare_keycode(), Some(15));
        assert_eq!(m.keycodes_for(ks::SPACE), vec![11]);
        let full = Keymap { min: 8, per: 1, syms: vec![1, 2, 3] };
        assert_eq!(full.spare_keycode(), None);
        let empty = Keymap { min: 8, per: 0, syms: vec![] };
        assert_eq!(empty.spare_keycode(), None);
        assert_eq!(empty.lookup(5), None);
    }

    #[test]
    fn typing_plan() {
        let m = km();
        assert_eq!(plan_char(&m, 'a'), TypeStep::Key { keycode: 8, shift: false });
        assert_eq!(plan_char(&m, 'B'), TypeStep::Key { keycode: 9, shift: true });
        assert_eq!(plan_char(&m, '\n'), TypeStep::Key { keycode: 12, shift: false });
        assert_eq!(plan_char(&m, 'é'), TypeStep::Remap { keysym: 0xe9 });
        assert_eq!(plan_char(&m, 'Ω'), TypeStep::Remap { keysym: 0x0100_03a9 });
        assert_eq!(plan_char(&m, '\u{1b}'), TypeStep::Skip);
    }
}
