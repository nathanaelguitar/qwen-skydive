//! The global shortcut that summons the panel (Hotkey.swift), via `XGrabKey` on the root window.
//! Grabs every Caps-Lock / Num-Lock combination, ignores auto-repeat and the agent's own key
//! presses, and rebuilds the grab when the keyboard map changes or a grab was refused.

use crate::keys::ks;
use crate::xconn::{self, Keymap};
use skydive_core::settings::HotkeyChoice;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{self, ConnectionExt as _, GrabMode};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;

const LOCK: u16 = 0x02;
const MOD2: u16 = 0x10; // Num Lock

/// Modifier mask and keysym of a shortcut.
pub fn binding(choice: HotkeyChoice) -> (u16, u32) {
    match choice {
        HotkeyChoice::CtrlSpace => (0x04, ks::SPACE),
        HotkeyChoice::SuperSpace => (0x40, ks::SPACE),
        HotkeyChoice::AltSpace => (0x08, ks::SPACE),
        HotkeyChoice::F13 => (0, ks::F1 + 12),
    }
}

/// The four lock-mask variants a grab must cover (none, Caps, Num, both).
pub fn lock_variants() -> [u16; 4] {
    [0, LOCK, MOD2, LOCK | MOD2]
}

/// Does an event's modifier `state` match the wanted modifiers, ignoring Caps/Num Lock and
/// pointer-button bits?
pub fn state_matches(state: u16, want: u16) -> bool {
    (state & 0xff & !(LOCK | MOD2)) == want
}

struct Shared {
    choice: Mutex<HotkeyChoice>,
    generation: AtomicU64,
    healthy: AtomicBool,
    attempted: AtomicBool,
    stop: AtomicBool,
    last_error: Mutex<Option<String>>,
}

/// The panel shortcut. Calls `on_trigger` (from a background thread) once per key press.
pub struct GlobalHotkey {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl GlobalHotkey {
    /// Grabs `choice`. If another program already owns the combination (GNOME owns Super+Space
    /// for input sources), [`GlobalHotkey::healthy`] is false and [`GlobalHotkey::last_error`]
    /// says why; it retries every 2 s.
    pub fn start(choice: HotkeyChoice, on_trigger: Box<dyn Fn() + Send + Sync>) -> GlobalHotkey {
        let shared = Arc::new(Shared {
            choice: Mutex::new(choice),
            generation: AtomicU64::new(0),
            healthy: AtomicBool::new(false),
            attempted: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            last_error: Mutex::new(None),
        });
        let s = shared.clone();
        let thread = std::thread::Builder::new()
            .name("skydive-hotkey".into())
            .spawn(move || {
                while !s.stop.load(Ordering::SeqCst) {
                    let seen_generation = s.generation.load(Ordering::SeqCst);
                    let r = run_once(&s, &*on_trigger);
                    s.healthy.store(false, Ordering::SeqCst);
                    s.attempted.store(true, Ordering::SeqCst);
                    if let Err(e) = r {
                        *s.last_error.lock().unwrap_or_else(|e| e.into_inner()) = Some(e);
                        for _ in 0..100 {
                            if s.stop.load(Ordering::SeqCst) || s.generation.load(Ordering::SeqCst) != seen_generation {
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(20));
                        }
                    }
                }
            })
            .expect("spawn hotkey thread");
        let t0 = Instant::now();
        while !shared.attempted.load(Ordering::SeqCst) && t0.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(5));
        }
        GlobalHotkey { shared, thread: Some(thread) }
    }

    /// Switches to another shortcut (the settings pane changed it).
    pub fn set_choice(&self, choice: HotkeyChoice) {
        *self.shared.choice.lock().unwrap_or_else(|e| e.into_inner()) = choice;
        self.shared.generation.fetch_add(1, Ordering::SeqCst);
    }

    /// The shortcut currently requested.
    pub fn choice(&self) -> HotkeyChoice {
        *self.shared.choice.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// True while the grab is in place.
    pub fn healthy(&self) -> bool {
        self.shared.healthy.load(Ordering::SeqCst)
    }

    /// Why the grab is not in place, if it is not.
    pub fn last_error(&self) -> Option<String> {
        self.shared.last_error.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl Drop for GlobalHotkey {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn ungrab(conn: &RustConnection, root: u32, codes: &[u8]) {
    for c in codes {
        let _ = conn.ungrab_key(*c, root, xproto::ModMask::ANY);
    }
    let _ = conn.flush();
}

/// One grab session. Returns `Ok` when it should be rebuilt at once (choice or keymap changed),
/// `Err` when the grab could not be made or the connection died (retried after a pause).
fn run_once(s: &Shared, on_trigger: &(dyn Fn() + Send + Sync)) -> Result<(), String> {
    let (conn, sn) = xconn::connect()?;
    let root = conn.setup().roots[sn].root;
    let generation = s.generation.load(Ordering::SeqCst);
    let choice = *s.choice.lock().unwrap_or_else(|e| e.into_inner());
    let (mods, keysym) = binding(choice);
    let km = Keymap::fetch(&conn)?;
    let codes = km.keycodes_for(keysym);
    if codes.is_empty() {
        return Err(format!("{} is not on this keyboard", choice.label()));
    }
    for code in &codes {
        for lock in lock_variants() {
            let r = conn
                .grab_key(false, root, xproto::ModMask::from(mods | lock), *code, GrabMode::ASYNC, GrabMode::ASYNC)
                .map_err(|e| e.to_string())?
                .check();
            if let Err(e) = r {
                ungrab(&conn, root, &codes);
                return Err(format!("{} is taken by another program ({e})", choice.label()));
            }
        }
    }
    *s.last_error.lock().unwrap_or_else(|e| e.into_inner()) = None;
    s.healthy.store(true, Ordering::SeqCst);
    s.attempted.store(true, Ordering::SeqCst);

    let mut last_release: Option<(u8, u32)> = None;
    let mut down = false;
    let mut last_fire: Option<Instant> = None;
    let mut last_ping = Instant::now();
    let result = loop {
        if s.stop.load(Ordering::SeqCst) || s.generation.load(Ordering::SeqCst) != generation {
            break Ok(());
        }
        let ev = match conn.poll_for_event() {
            Ok(e) => e,
            Err(e) => break Err(e.to_string()),
        };
        let Some(ev) = ev else {
            std::thread::sleep(Duration::from_millis(8));
            if last_ping.elapsed() > Duration::from_secs(3) {
                if conn.get_input_focus().map_err(|e| e.to_string()).and_then(|c| c.reply().map_err(|e| e.to_string())).is_err() {
                    break Err("lost the X connection".into());
                }
                last_ping = Instant::now();
            }
            continue;
        };
        match ev {
            Event::KeyRelease(e) => {
                last_release = Some((e.detail, e.time));
                if codes.contains(&e.detail) {
                    down = false;
                }
            }
            Event::KeyPress(e) if codes.contains(&e.detail) && state_matches(u16::from(e.state), mods) => {
                // Auto-repeat without detectable-repeat arrives as release+press with equal time.
                let repeat = down || last_release == Some((e.detail, e.time));
                down = true;
                let debounced = last_fire.map(|t| t.elapsed() < Duration::from_millis(150)).unwrap_or(false);
                if !repeat && !debounced && !crate::synthetic::recent() {
                    last_fire = Some(Instant::now());
                    on_trigger();
                }
            }
            Event::MappingNotify(_) => break Ok(()), // keycodes may have moved: grab again
            _ => {}
        }
    };
    ungrab(&conn, root, &codes);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bindings() {
        assert_eq!(binding(HotkeyChoice::CtrlSpace), (0x04, 0x20));
        assert_eq!(binding(HotkeyChoice::SuperSpace), (0x40, 0x20));
        assert_eq!(binding(HotkeyChoice::AltSpace), (0x08, 0x20));
        assert_eq!(binding(HotkeyChoice::F13), (0, 0xffca));
    }

    #[test]
    fn lock_bits_are_ignored() {
        let want = 0x04; // ctrl
        for lock in lock_variants() {
            assert!(state_matches(want | lock, want));
        }
        assert!(state_matches(want | 0x100, want)); // a pointer button held
        assert!(!state_matches(0x04 | 0x01, want)); // ctrl+shift is another combo
        assert!(!state_matches(0, want));
        assert!(state_matches(0x02, 0)); // F13 with caps lock on
        assert!(!state_matches(0x08, 0));
    }

    #[test]
    fn four_lock_variants() {
        let v = lock_variants();
        assert_eq!(v.len(), 4);
        assert!(v.contains(&0) && v.contains(&(LOCK | MOD2)));
    }
}
