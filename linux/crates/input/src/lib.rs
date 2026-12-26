//! Input and app-launch layer of the Linux port (X11 first).
//!
//! Port of `ActionExecutor.swift`, `InterruptMonitor.swift`, `Hotkey.swift` and the input /
//! app-launch parts of `Permissions.swift`:
//!
//! * [`Executor`] — runs the model's actions with real XTEST input (click, double, right, type
//!   with any Unicode, key combos, scroll, wait, `open_app`), with all the Swift guards.
//! * [`KillSwitch`] — Esc twice within 400 ms, from XInput2 raw events; our own XTEST input is
//!   ignored (the Swift `SyntheticEvent.marker` equivalent).
//! * [`InputMonitor`] — any real (non-XTEST) key / button / motion.
//! * [`GlobalHotkey`] — `XGrabKey` for the panel shortcut.
//! * [`desktop`] — `.desktop` parsing, `open_app`, default browser, frontmost app (EWMH).
//! * [`permissions`] — what the Mac asked permissions for, as a Linux environment check.
//!
//! Everything pure (combo parsing, point mapping, entry matching, the double-Esc state machine)
//! is unit-tested; the X11 parts have an `#[ignore]`d smoke test in `tests/smoke.rs`.

pub mod desktop;
pub mod executor;
pub mod hotkey;
pub mod inject;
pub mod keys;
pub mod monitor;
pub mod permissions;
pub mod xconn;

pub use desktop::AppInfo;
pub use executor::{map_point, DefaultHooks, ExecHooks, Executor};
pub use hotkey::GlobalHotkey;
pub use keys::{parse_combo, KeyCombo, Modifier};
pub use monitor::{DoubleEsc, InputMonitor, KillSwitch};
pub use skydive_core::settings::HotkeyChoice;
pub use xconn::DisplayRect;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::Instant;

/// Process-wide "we just injected a key" stamp. A core `XGrabKey` event carries no source
/// device, so the hotkey uses this to ignore the agent's own key presses (like the Swift
/// `SyntheticEvent.isOurs`).
pub(crate) mod synthetic {
    use super::*;
    static UNTIL_MS: AtomicU64 = AtomicU64::new(0);
    fn now_ms() -> u64 {
        static BASE: OnceLock<Instant> = OnceLock::new();
        BASE.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
    }
    /// Marks the next `window_ms` as "our own input is being delivered".
    pub fn mark(window_ms: u64) {
        UNTIL_MS.fetch_max(now_ms() + window_ms, Ordering::SeqCst);
    }
    /// True while our own input may still be arriving.
    pub fn recent() -> bool {
        now_ms() <= UNTIL_MS.load(Ordering::SeqCst)
    }
}
