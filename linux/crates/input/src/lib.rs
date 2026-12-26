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

#[cfg(all(feature = "test-xtest-input", not(debug_assertions)))]
compile_error!("the `test-xtest-input` feature of skydive-input is for test builds only (it makes the kill switch accept XTEST input from other programs); never build it in release mode");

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

/// The Executor's own injection window, used ONLY by the `test-xtest-input` feature.
///
/// Production treats every XTEST event as ours. With the feature on, XTEST events from other X
/// clients count as real user input, so the only thing that still marks an event "ours" is that
/// it arrives while the Executor is injecting (or within 150 ms after it last did). Kept apart
/// from [`synthetic`] on purpose: the hotkey reads that one, and its behaviour must not change.
pub(crate) mod own_window {
    #[cfg(feature = "test-xtest-input")]
    mod imp {
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::sync::OnceLock;
        use std::time::Instant;
        static UNTIL_MS: AtomicU64 = AtomicU64::new(0);
        fn now_ms() -> u64 {
            static BASE: OnceLock<Instant> = OnceLock::new();
            BASE.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
        }
        pub fn mark() {
            UNTIL_MS.fetch_max(now_ms() + crate::own_window::WINDOW_MS, Ordering::SeqCst);
        }
        pub fn recent() -> bool {
            now_ms() <= UNTIL_MS.load(Ordering::SeqCst)
        }
    }
    #[cfg(not(feature = "test-xtest-input"))]
    mod imp {
        pub fn mark() {}
        pub fn recent() -> bool {
            false
        }
    }
    /// How long after its last XTEST request the Executor still counts as "injecting".
    #[cfg(feature = "test-xtest-input")]
    pub const WINDOW_MS: u64 = 150;
    /// Called for every XTEST request and flush the Executor makes.
    pub fn mark() {
        imp::mark()
    }
    /// True while the Executor's own input may still be arriving.
    pub fn recent() -> bool {
        imp::recent()
    }
}

/// True when the test feature is compiled in (the e2e binary prints a banner then).
pub const TEST_XTEST_INPUT: bool = cfg!(feature = "test-xtest-input");

/// Writes a loud line into the action log that this process is a test build (used by the e2e binary).
pub fn actionlog_banner() {
    if TEST_XTEST_INPUT {
        skydive_core::actionlog::note("TEST BUILD test-xtest-input: XTEST input from other programs is treated as the user");
    }
}
