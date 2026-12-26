//! Low-level XTEST injection: motion, buttons, keys, combos, typing, scrolling.
//! Every event goes out through the XTEST virtual devices, which is exactly what lets the kill
//! switch and the input monitor tell it from a person (source device = "Virtual core XTEST ...").

use crate::keys::{ks, normalize_newlines, KeyCombo, Modifier};
use crate::xconn::{self, plan_char, DisplayRect, Keymap, TypeStep};
use std::thread::sleep;
use std::time::Duration;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{self, ConnectionExt as _};
use x11rb::protocol::xtest;
use x11rb::rust_connection::RustConnection;

/// Characters per flushed chunk while typing (the Swift code sends 20 UTF-16 units per event).
pub const TYPE_CHUNK: usize = 20;
/// Wait that lets applications see a remapped keycode before and after we use it.
const REMAP_SETTLE: Duration = Duration::from_millis(12);

/// One XTEST connection.
pub struct Injector {
    conn: RustConnection,
    root: u32,
    screen_num: usize,
}

fn err<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

/// Number of wheel notches and the X button for a scroll `amount`
/// (positive scrolls down, as the prompt says). `None` for NaN, zero or sub-notch amounts.
pub fn scroll_clicks(amount: f64) -> Option<(u8, u32)> {
    if amount.is_nan() {
        return None;
    }
    let n = amount.clamp(-1_000.0, 1_000.0).trunc() as i32;
    match n {
        0 => None,
        n if n > 0 => Some((5, n as u32)),
        n => Some((4, n.unsigned_abs())),
    }
}

impl Injector {
    /// Connects and checks that XTEST is present.
    pub fn connect() -> Result<Injector, String> {
        let (conn, screen_num) = xconn::connect()?;
        xtest::get_version(&conn, 2, 2).map_err(err)?.reply().map_err(|_| "the X server has no XTEST extension".to_string())?;
        let root = conn.setup().roots[screen_num].root;
        Ok(Injector { conn, root, screen_num })
    }

    /// The main display's rectangle.
    pub fn display(&self) -> DisplayRect {
        xconn::main_display(&self.conn, self.screen_num)
    }

    fn fake(&self, type_: u8, detail: u8, x: i16, y: i16) -> Result<(), String> {
        crate::own_window::mark();
        xtest::fake_input(&self.conn, type_, detail, 0, self.root, x, y, 0).map_err(err)?;
        Ok(())
    }

    /// Flushes the request buffer.
    pub fn flush(&self) -> Result<(), String> {
        crate::own_window::mark();
        self.conn.flush().map_err(err)
    }

    /// A full round trip: everything sent so far has been processed by the server.
    pub fn roundtrip(&self) -> Result<(), String> {
        self.conn.get_input_focus().map_err(err)?.reply().map_err(err)?;
        Ok(())
    }

    /// Moves the pointer to an absolute root position (XTEST motion, so it counts as ours).
    pub fn motion(&self, x: i32, y: i32) -> Result<(), String> {
        self.fake(xproto::MOTION_NOTIFY_EVENT, 0, x.clamp(-32768, 32767) as i16, y.clamp(-32768, 32767) as i16)?;
        self.flush()
    }

    /// Presses or releases a pointer button (1 left, 2 middle, 3 right, 4/5 wheel).
    pub fn button(&self, button: u8, down: bool) -> Result<(), String> {
        let t = if down { xproto::BUTTON_PRESS_EVENT } else { xproto::BUTTON_RELEASE_EVENT };
        self.fake(t, button, 0, 0)?;
        self.flush()
    }

    fn key_raw(&self, keycode: u8, down: bool) -> Result<(), String> {
        let t = if down { xproto::KEY_PRESS_EVENT } else { xproto::KEY_RELEASE_EVENT };
        self.fake(t, keycode, 0, 0)
    }

    /// Fresh keyboard map.
    pub fn keymap(&self) -> Result<Keymap, String> {
        Keymap::fetch(&self.conn)
    }

    /// Presses a key combo: modifiers down, key down/up, modifiers up (always released).
    pub fn key_combo(&self, combo: &KeyCombo) -> Result<(), String> {
        let km = self.keymap()?;
        let mod_code = |m: Modifier| -> Option<u8> {
            km.lookup(m.keysym())
                .or_else(|| if m == Modifier::Alt { km.lookup(ks::META_L) } else { None })
                .map(|l| l.keycode)
        };
        let mut codes = Vec::new();
        for m in &combo.mods {
            codes.push(mod_code(*m).ok_or_else(|| format!("no key for modifier {m:?} on this keyboard"))?);
        }
        let loc = km.lookup(combo.keysym).ok_or_else(|| format!("key {:#x} is not on this keyboard", combo.keysym))?;
        if loc.shift && !combo.mods.contains(&Modifier::Shift) {
            codes.push(mod_code(Modifier::Shift).ok_or("no Shift key")?);
        }
        crate::synthetic::mark(150);
        let mut down = Vec::new();
        let mut result = Ok(());
        for c in &codes {
            if let Err(e) = self.key_raw(*c, true) {
                result = Err(e);
                break;
            }
            down.push(*c);
        }
        if result.is_ok() {
            result = self.flush();
        }
        if result.is_ok() {
            sleep(Duration::from_millis(5));
            result = self.key_raw(loc.keycode, true).and_then(|_| self.key_raw(loc.keycode, false));
        }
        for c in down.iter().rev() {
            let _ = self.key_raw(*c, false); // never leave a modifier stuck
        }
        self.flush()?;
        crate::synthetic::mark(150);
        result
    }

    /// Types `text` (any Unicode). Characters on the keyboard use their real key; others borrow a
    /// spare keycode, restored afterwards. `cancelled` is polled before every character.
    /// Returns how many characters could not be typed.
    pub fn type_text(&self, text: &str, cancelled: &dyn Fn() -> bool) -> Result<usize, String> {
        let km = self.keymap()?;
        let shift_code = km.lookup(ks::SHIFT_L).map(|l| l.keycode);
        let text = normalize_newlines(text);
        let mut skipped = 0usize;
        let spare = SpareKey { conn: &self.conn, keycode: km.spare_keycode(), bound: std::cell::Cell::new(None) };
        crate::synthetic::mark(150);
        for (i, c) in text.chars().enumerate() {
            if cancelled() {
                break;
            }
            match plan_char(&km, c) {
                TypeStep::Key { keycode, shift } => {
                    if shift {
                        match shift_code {
                            Some(s) => self.key_raw(s, true)?,
                            None => {
                                skipped += 1;
                                continue;
                            }
                        }
                    }
                    let r = self.key_raw(keycode, true).and_then(|_| self.key_raw(keycode, false));
                    if shift {
                        let _ = self.key_raw(shift_code.unwrap_or(keycode), false);
                    }
                    r?;
                }
                TypeStep::Remap { keysym } => {
                    let Some(code) = spare.bind(keysym)? else {
                        skipped += 1;
                        continue;
                    };
                    self.key_raw(code, true)?;
                    self.key_raw(code, false)?;
                    self.flush()?;
                    sleep(REMAP_SETTLE);
                }
                TypeStep::Skip => skipped += 1,
            }
            if (i + 1) % TYPE_CHUNK == 0 {
                self.flush()?;
                sleep(Duration::from_millis(4));
            }
        }
        self.flush()?;
        spare.restore();
        crate::synthetic::mark(150);
        Ok(skipped)
    }
}

/// The scratch keycode used for characters that are not on the keyboard. Restored on drop,
/// including when the run is cancelled mid-text or an error unwinds.
struct SpareKey<'a> {
    conn: &'a RustConnection,
    keycode: Option<u8>,
    bound: std::cell::Cell<Option<u32>>,
}

impl SpareKey<'_> {
    /// Makes sure `keysym` is bound to the spare keycode; returns that keycode.
    fn bind(&self, keysym: u32) -> Result<Option<u8>, String> {
        let Some(code) = self.keycode else { return Ok(None) };
        if self.bound.get() != Some(keysym) {
            self.conn.change_keyboard_mapping(1, code, 2, &[keysym, keysym]).map_err(err)?;
            self.conn.get_input_focus().map_err(err)?.reply().map_err(err)?;
            sleep(REMAP_SETTLE);
            self.bound.set(Some(keysym));
        }
        Ok(Some(code))
    }

    fn restore(&self) {
        if let (Some(code), Some(_)) = (self.keycode, self.bound.take()) {
            let _ = self.conn.change_keyboard_mapping(1, code, 2, &[0, 0]);
            let _ = self.conn.flush();
        }
    }
}

impl Drop for SpareKey<'_> {
    fn drop(&mut self) {
        self.restore();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scroll_amounts() {
        assert_eq!(scroll_clicks(3.0), Some((5, 3)));
        assert_eq!(scroll_clicks(-2.0), Some((4, 2)));
        assert_eq!(scroll_clicks(0.0), None);
        assert_eq!(scroll_clicks(0.9), None);
        assert_eq!(scroll_clicks(2.9), Some((5, 2)));
        assert_eq!(scroll_clicks(f64::NAN), None);
        assert_eq!(scroll_clicks(1e30), Some((5, 1000)));
        assert_eq!(scroll_clicks(-1e30), Some((4, 1000)));
        assert_eq!(scroll_clicks(f64::INFINITY), Some((5, 1000)));
    }
}
