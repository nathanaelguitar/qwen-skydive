//! The kill switch (Esc twice) and the real-input monitor, both from XInput2 *raw* events.
//!
//! Raw events carry the id of the physical (slave) device that produced them. Everything we
//! inject goes through XTEST, whose slave devices are named "Virtual core XTEST keyboard /
//! pointer", so "is this ours?" is simply "did it come from an XTEST device?" — the same purpose
//! as `SyntheticEvent.marker` in the Swift app. (Input from other XTEST users, e.g. a remote
//! desktop tool, is treated as ours too: it cannot be told apart.)

use crate::keys::ks;
use crate::xconn::{self, Keymap};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use x11rb::connection::Connection;
use x11rb::protocol::xinput::{self, ConnectionExt as _, XIEventMask};
use x11rb::protocol::xproto::ConnectionExt as _;
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;

/// Double-Esc detection (Swift `handleEsc`): a second Esc within 400 ms of the first fires once.
#[derive(Clone, Debug, Default)]
pub struct DoubleEsc {
    last: Option<f64>,
}

impl DoubleEsc {
    /// The window between the two presses, seconds (inclusive).
    pub const WINDOW_SECS: f64 = 0.4;

    /// A fresh detector.
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds one Esc key-down at monotonic time `now` (seconds). Returns true exactly when this
    /// press completes a double press; the detector then resets, so a third press starts over.
    pub fn press(&mut self, now: f64) -> bool {
        match self.last {
            Some(prev) if now >= prev && now - prev <= Self::WINDOW_SECS => {
                self.last = None;
                true
            }
            _ => {
                self.last = Some(now);
                false
            }
        }
    }
}

/// Ids of devices whose name says XTEST (case-insensitive).
pub fn xtest_ids(devices: &[(u16, String)]) -> HashSet<u16> {
    devices.iter().filter(|(_, n)| n.to_lowercase().contains("xtest")).map(|(id, _)| *id).collect()
}

/// True when an event came from one of our XTEST devices (checks source and device id).
pub fn is_synthetic(xtest: &HashSet<u16>, deviceid: u16, sourceid: u16) -> bool {
    xtest.contains(&sourceid) || xtest.contains(&deviceid)
}

/// Whether an event counts as ours (and is ignored). Production: every XTEST event is ours. With
/// the `test-xtest-input` feature (`accept_foreign_xtest`), an XTEST event is ours only while the
/// Executor is injecting (`injected_recently`), so a test harness' xdotool input is "a person".
pub fn counts_as_ours(device_is_xtest: bool, injected_recently: bool, accept_foreign_xtest: bool) -> bool {
    device_is_xtest && (!accept_foreign_xtest || injected_recently)
}

/// One raw input event, already classified.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RawKind {
    Key { keysym: u32, repeat: bool },
    Button,
    Motion,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct RawInput {
    pub kind: RawKind,
    pub synthetic: bool,
}

#[derive(Default)]
struct Shared {
    healthy: AtomicBool,
    attempted: AtomicBool,
    stop: AtomicBool,
    synthetic_seen: AtomicU64,
    real_seen: AtomicU64,
    last_error: Mutex<Option<String>>,
}

struct Devices {
    xtest: HashSet<u16>,
    all: HashSet<u16>,
}

fn query_devices(conn: &RustConnection) -> Result<Devices, String> {
    let r = conn.xinput_xi_query_device(0u16).map_err(|e| e.to_string())?.reply().map_err(|e| e.to_string())?;
    let list: Vec<(u16, String)> =
        r.infos.iter().map(|i| (i.deviceid, String::from_utf8_lossy(&i.name).into_owned())).collect();
    Ok(Devices { xtest: xtest_ids(&list), all: list.iter().map(|(i, _)| *i).collect() })
}

struct Pump {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Pump {
    fn start(mask: XIEventMask, mut handler: Box<dyn FnMut(RawInput) + Send>) -> Pump {
        let shared = Arc::new(Shared::default());
        let s = shared.clone();
        let thread = std::thread::Builder::new()
            .name("skydive-raw-input".into())
            .spawn(move || {
                while !s.stop.load(Ordering::SeqCst) {
                    let r = run_once(mask, &s, &mut *handler);
                    s.healthy.store(false, Ordering::SeqCst);
                    if let Err(e) = r {
                        *s.last_error.lock().unwrap_or_else(|e| e.into_inner()) = Some(e);
                    }
                    s.attempted.store(true, Ordering::SeqCst);
                    // Back off 1 s (in slices, so Drop is prompt), then rebuild the connection.
                    for _ in 0..50 {
                        if s.stop.load(Ordering::SeqCst) {
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(20));
                    }
                }
            })
            .expect("spawn raw input thread");
        // Report an honest healthy() right after start: wait for the first connection attempt.
        let t0 = Instant::now();
        while !shared.attempted.load(Ordering::SeqCst) && t0.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(5));
        }
        Pump { shared, thread: Some(thread) }
    }
}

impl Drop for Pump {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn run_once(mask: XIEventMask, s: &Shared, handler: &mut dyn FnMut(RawInput)) -> Result<(), String> {
    let (conn, sn) = xconn::connect()?;
    let root = conn.setup().roots[sn].root;
    let v = conn.xinput_xi_query_version(2, 2).map_err(|e| e.to_string())?.reply().map_err(|_| "the X server has no XInput extension".to_string())?;
    if v.major_version < 2 {
        return Err("XInput2 is not available (needed for the kill switch)".into());
    }
    let mut devs = query_devices(&conn)?;
    let mut km = Keymap::fetch(&conn)?;
    let masks = [
        xinput::EventMask { deviceid: 1, mask: vec![mask] },                   // all master devices: raw events
        xinput::EventMask { deviceid: 0, mask: vec![XIEventMask::HIERARCHY] }, // devices coming and going
    ];
    conn.xinput_xi_select_events(root, &masks).map_err(|e| e.to_string())?.check().map_err(|e| e.to_string())?;
    *s.last_error.lock().unwrap_or_else(|e| e.into_inner()) = None;
    s.healthy.store(true, Ordering::SeqCst);
    s.attempted.store(true, Ordering::SeqCst);
    let mut last_ping = Instant::now();
    while !s.stop.load(Ordering::SeqCst) {
        let Some(ev) = conn.poll_for_event().map_err(|e| e.to_string())? else {
            std::thread::sleep(Duration::from_millis(8));
            if last_ping.elapsed() > Duration::from_secs(3) {
                conn.get_input_focus().map_err(|e| e.to_string())?.reply().map_err(|e| e.to_string())?;
                last_ping = Instant::now();
            }
            continue;
        };
        let classify = |devs: &mut Devices, deviceid: u16, sourceid: u16| -> bool {
            if !devs.all.contains(&sourceid) {
                if let Ok(d) = query_devices(&conn) {
                    *devs = d; // a device we have not seen: it may be new (e.g. a hot-plugged one)
                }
            }
            counts_as_ours(
                is_synthetic(&devs.xtest, deviceid, sourceid),
                crate::own_window::recent(),
                crate::TEST_XTEST_INPUT,
            )
        };
        let raw = match ev {
            Event::XinputRawKeyPress(e) => {
                let synthetic = classify(&mut devs, e.deviceid, e.sourceid);
                let repeat = u32::from(e.flags) & u32::from(xinput::KeyEventFlags::KEY_REPEAT) != 0;
                let keysym = km.sym(e.detail.min(255) as u8, 0);
                Some(RawInput { kind: RawKind::Key { keysym, repeat }, synthetic })
            }
            Event::XinputRawButtonPress(e) => {
                Some(RawInput { kind: RawKind::Button, synthetic: classify(&mut devs, e.deviceid, e.sourceid) })
            }
            Event::XinputRawMotion(e) => {
                Some(RawInput { kind: RawKind::Motion, synthetic: classify(&mut devs, e.deviceid, e.sourceid) })
            }
            Event::XinputHierarchy(_) => {
                devs = query_devices(&conn)?;
                None
            }
            Event::MappingNotify(_) => {
                km = Keymap::fetch(&conn)?;
                None
            }
            _ => None,
        };
        if let Some(raw) = raw {
            if raw.synthetic {
                s.synthetic_seen.fetch_add(1, Ordering::SeqCst);
            } else {
                s.real_seen.fetch_add(1, Ordering::SeqCst);
            }
            handler(raw);
        }
    }
    Ok(())
}

/// Esc twice within 400 ms anywhere on the screen calls `on_trigger` (from a background
/// thread). Our own injected Esc never counts. Rebuilds itself if the X connection dies.
pub struct KillSwitch {
    pump: Pump,
}

impl KillSwitch {
    /// Starts watching. Check [`KillSwitch::healthy`]: without XInput2 (or a display) the run
    /// continues without a kill switch and the app should say so.
    pub fn start(on_trigger: Box<dyn Fn() + Send + Sync>) -> KillSwitch {
        let base = Instant::now();
        let mut detector = DoubleEsc::new();
        let handler = Box::new(move |r: RawInput| {
            if let RawKind::Key { keysym, repeat: false } = r.kind {
                if keysym == ks::ESCAPE && !r.synthetic && detector.press(base.elapsed().as_secs_f64()) {
                    on_trigger();
                }
            }
        });
        KillSwitch { pump: Pump::start(XIEventMask::RAW_KEY_PRESS, handler) }
    }

    /// True while the raw-event connection is up and selected.
    pub fn healthy(&self) -> bool {
        self.pump.shared.healthy.load(Ordering::SeqCst)
    }

    /// There is no secure-input mode on Linux, so this is always false (API parity with Swift).
    pub fn is_secure_input_blocked(&self) -> bool {
        false
    }

    /// Why the last connection attempt failed, if it did.
    pub fn last_error(&self) -> Option<String> {
        self.pump.shared.last_error.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Key presses seen from XTEST devices (ours) and therefore ignored.
    pub fn synthetic_events_seen(&self) -> u64 {
        self.pump.shared.synthetic_seen.load(Ordering::SeqCst)
    }

    /// Key presses seen from real devices.
    pub fn real_events_seen(&self) -> u64 {
        self.pump.shared.real_seen.load(Ordering::SeqCst)
    }
}

/// Calls `on_user_input` for every real (non-XTEST) key, button or pointer-motion event. The
/// app uses it to cancel only the single 3 s confirmation countdown. Motion events are frequent:
/// keep the callback cheap.
pub struct InputMonitor {
    pump: Pump,
}

impl InputMonitor {
    /// Starts watching.
    pub fn start(on_user_input: Box<dyn Fn() + Send + Sync>) -> InputMonitor {
        let handler = Box::new(move |r: RawInput| {
            if !r.synthetic {
                on_user_input();
            }
        });
        let mask = XIEventMask::RAW_KEY_PRESS | XIEventMask::RAW_BUTTON_PRESS | XIEventMask::RAW_MOTION;
        InputMonitor { pump: Pump::start(mask, handler) }
    }

    /// True while the raw-event connection is up.
    pub fn healthy(&self) -> bool {
        self.pump.shared.healthy.load(Ordering::SeqCst)
    }

    /// Events from XTEST devices (ours) that were ignored.
    pub fn synthetic_events_seen(&self) -> u64 {
        self.pump.shared.synthetic_seen.load(Ordering::SeqCst)
    }

    /// Events from real devices.
    pub fn real_events_seen(&self) -> u64 {
        self.pump.shared.real_seen.load(Ordering::SeqCst)
    }

    /// Why the last connection attempt failed, if it did.
    pub fn last_error(&self) -> Option<String> {
        self.pump.shared.last_error.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn double_esc_fires_on_second_press_within_window() {
        let mut d = DoubleEsc::new();
        assert!(!d.press(10.0));
        assert!(d.press(10.3));
    }

    #[test]
    fn window_is_inclusive_at_400ms() {
        let mut d = DoubleEsc::new();
        assert!(!d.press(1.0));
        assert!(d.press(1.4));
    }

    #[test]
    fn too_slow_restarts_the_window() {
        let mut d = DoubleEsc::new();
        assert!(!d.press(0.0));
        assert!(!d.press(0.401)); // too late: this one becomes the first press
        assert!(d.press(0.7)); // within 0.4 of 0.401
    }

    #[test]
    fn fires_once_then_resets() {
        let mut d = DoubleEsc::new();
        assert!(!d.press(0.0));
        assert!(d.press(0.1));
        assert!(!d.press(0.2)); // third press starts over, not a second trigger
        assert!(d.press(0.3));
    }

    #[test]
    fn first_ever_press_never_fires_even_at_time_zero() {
        let mut d = DoubleEsc::new();
        assert!(!d.press(0.0));
    }

    #[test]
    fn backwards_clock_is_not_a_double() {
        let mut d = DoubleEsc::new();
        assert!(!d.press(5.0));
        assert!(!d.press(4.9));
    }

    #[test]
    fn production_rule_ignores_every_xtest_event() {
        // feature off: any XTEST event is ours, injection window or not
        assert!(counts_as_ours(true, false, false));
        assert!(counts_as_ours(true, true, false));
        assert!(!counts_as_ours(false, false, false));
        assert!(!counts_as_ours(false, true, false));
    }

    #[test]
    fn test_rule_accepts_foreign_xtest_outside_the_injection_window() {
        assert!(!counts_as_ours(true, false, true)); // a harness' xdotool: counts as a person
        assert!(counts_as_ours(true, true, true)); // inside our own injection window: ours
        assert!(!counts_as_ours(false, true, true)); // a real device is never ours
    }

    #[test]
    fn the_compiled_default_matches_the_feature() {
        assert_eq!(crate::TEST_XTEST_INPUT, cfg!(feature = "test-xtest-input"));
        #[cfg(not(feature = "test-xtest-input"))]
        {
            crate::own_window::mark();
            assert!(!crate::own_window::recent());
        }
        #[cfg(feature = "test-xtest-input")]
        {
            crate::own_window::mark();
            assert!(crate::own_window::recent());
        }
    }

    #[test]
    fn xtest_devices_are_found_by_name() {
        let devs = vec![
            (2u16, "Virtual core pointer".to_string()),
            (3, "Virtual core keyboard".into()),
            (4, "Virtual core XTEST pointer".into()),
            (5, "Virtual core XTEST keyboard".into()),
            (9, "AT Translated Set 2 keyboard".into()),
        ];
        let set = xtest_ids(&devs);
        assert_eq!(set, HashSet::from([4, 5]));
        assert!(is_synthetic(&set, 3, 5)); // master 3, source XTEST keyboard
        assert!(is_synthetic(&set, 2, 4));
        assert!(!is_synthetic(&set, 3, 9)); // a real keyboard
        assert!(!is_synthetic(&HashSet::new(), 3, 5)); // nothing known: treated as real (safe: kill switch works)
    }
}
