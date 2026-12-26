//! Screen capture for Qwen Skydive on Linux/X11: port of `ScreenRecorder.swift`.
//!
//! A worker thread grabs the **primary RandR output** from the X root window at `Config.fps`
//! (clamped to 3..4 Hz like the Swift stream), stretches each frame to
//! `capture_width x capture_height` (even dims), keeps the newest 16 frames in a ring, and tracks
//! a 160x90 luma grid so large on-screen changes can be counted. [`Recorder::capture_clip`] encodes
//! the last 1.0–1.5 s as an H.264 MP4 through an `ffmpeg` subprocess.
//!
//! Differences from macOS: X has no "unchanged" notice, so every poll is a real frame and the
//! stream-signal time equals the frame time; our own windows cannot be excluded from the grab
//! (the UI crate's overlay is click-through but visible); MIT-SHM is not used (plain `GetImage`).
mod encode;
mod pure;
mod x11;

pub use encode::{cancel_encode, encode as encode_clip, ffmpeg_available, ffmpeg_path};
pub use pure::{is_stalled, GRID_H, GRID_W};
pub use x11::DisplayInfo;

use anyhow::{anyhow, bail, Result};
use pure::*;
use skydive_core::types::{Clip, Config};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Seconds of capture silence after which the app should restart capture (Swift: 30 s).
pub const STALL_SECONDS: f64 = 30.0;

/// The stall limit in seconds: [`STALL_SECONDS`], except in a `test-hooks` build where the
/// environment variable `SKYDIVE_TEST_STALL_SECONDS` may shorten it for end-to-end tests.
pub fn stall_seconds() -> f64 {
    #[cfg(feature = "test-hooks")]
    if let Some(v) = std::env::var("SKYDIVE_TEST_STALL_SECONDS").ok().and_then(|v| v.trim().parse::<f64>().ok()).filter(|v| *v > 0.0) {
        return v;
    }
    STALL_SECONDS
}

/// `test-hooks` only: true while the freeze file exists (the worker then grabs nothing).
#[cfg(feature = "test-hooks")]
fn test_frozen() -> bool {
    std::env::var_os("SKYDIVE_TEST_FREEZE_FILE").is_some_and(|p| std::path::Path::new(&p).exists())
}

const RING_CAPACITY: usize = 16;

#[derive(Clone)]
struct Entry {
    frame: Arc<Vec<u8>>,
    significant: bool,
}

#[derive(Default)]
struct State {
    previous_luma: Option<Vec<u8>>,
    snapshot_luma: Option<Vec<u8>>,
    significant_since_send: bool,
    last_send: Option<Instant>,
    significant_changes: u64,
    snapshot_changes: u64,
    real_frame: Option<Instant>,
    signal: Option<Instant>,
    screen_unavailable: bool,
    interruptions: u64,
    frames: u64,
    active: bool,
}

struct Shared {
    state: Mutex<State>,
    ring: Mutex<Ring<Entry>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shared {
    fn reset(&self) {
        lock(&self.ring).clear();
        *lock(&self.state) = State::default();
    }

    fn mark_unavailable(&self) {
        let mut s = lock(&self.state);
        if !s.screen_unavailable {
            s.screen_unavailable = true;
            s.interruptions += 1;
        }
    }

    /// Mirrors the Swift sample handler: delta check, ring append, then publish.
    fn ingest(&self, frame: Vec<u8>, cfg: &Config, w: usize, h: usize, now: Instant) {
        let grid = luma_grid(&frame, w, h);
        let significant = {
            let mut s = lock(&self.state);
            let sig = match (&grid, &s.previous_luma) {
                (Some(g), Some(p)) => is_significant(p, g, cfg.delta_threshold),
                _ => false,
            };
            if let Some(g) = grid {
                s.previous_luma = Some(g);
            }
            if sig {
                s.significant_since_send = true;
            }
            sig
        };
        lock(&self.ring).push(now, Entry { frame: Arc::new(frame), significant });
        // Published only after the pixels are in the ring.
        let mut s = lock(&self.state);
        s.real_frame = Some(now);
        s.signal = Some(now);
        s.screen_unavailable = false;
        s.frames += 1;
        if significant {
            s.significant_changes += 1;
        }
    }
}

struct Worker {
    stop: Arc<AtomicBool>,
    handle: JoinHandle<()>,
}

/// Captures the primary display into a ring buffer and assembles H.264 micro-clips.
pub struct Recorder {
    cfg: Config,
    shared: Arc<Shared>,
    worker: Mutex<Option<Worker>>,
}

impl Recorder {
    /// Starts capture with `Config::default()`.
    pub fn start() -> Result<Recorder> {
        Self::start_with(Config::default())
    }

    /// Starts capture of the primary display. Fails with a clear error if X cannot be opened or no
    /// frame can be grabbed.
    pub fn start_with(mut cfg: Config) -> Result<Recorder> {
        cfg.capture_width = even_dim(cfg.capture_width);
        cfg.capture_height = even_dim(cfg.capture_height);
        let rec = Recorder { cfg, shared: Arc::new(Shared { state: Mutex::new(State::default()), ring: Mutex::new(Ring::new(RING_CAPACITY)) }), worker: Mutex::new(None) };
        rec.spawn()?;
        Ok(rec)
    }

    fn spawn(&self) -> Result<()> {
        self.shared.reset();
        let conn = x11::Conn::open().map_err(|e| anyhow!("screen capture failed: {e}"))?;
        let display = conn.primary().map_err(|e| anyhow!("screen capture failed: {e}"))?;
        let (w, h) = (self.cfg.capture_width as usize, self.cfg.capture_height as usize);
        let first = grab_scaled(&conn, &display, w, h).map_err(|e| anyhow!("screen capture failed: {e}"))?;
        lock(&self.shared.state).active = true;
        self.shared.ingest(first, &self.cfg, w, h, Instant::now());
        let stop = Arc::new(AtomicBool::new(false));
        let (shared, cfg, flag) = (self.shared.clone(), self.cfg.clone(), stop.clone());
        let handle = std::thread::Builder::new()
            .name("skydive-capture".into())
            .spawn(move || run(shared, cfg, flag, Some(conn), display))
            .map_err(|e| anyhow!("screen capture failed: {e}"))?;
        *lock(&self.worker) = Some(Worker { stop, handle });
        Ok(())
    }

    /// Stops capture and forgets every frame (a new session never plans from the old screen).
    pub fn stop(&self) {
        let w = lock(&self.worker).take();
        if let Some(w) = w {
            w.stop.store(true, Ordering::SeqCst);
            let _ = w.handle.join();
        }
        self.shared.reset();
    }

    /// Stops and starts capture again (the app's answer to a stalled stream).
    pub fn restart(&self) -> Result<()> {
        self.stop();
        self.spawn()
    }

    /// Assembles the last 1.0–1.5 s of frames into an H.264 MP4. Also takes the change snapshot
    /// (`snapshot_luma`, `snapshot_change_count`) and marks the clip as sent.
    pub fn capture_clip(&self) -> Result<Clip> {
        let fps = if self.cfg.fps.is_finite() && self.cfg.fps > 0.0 { self.cfg.fps } else { 3.0 };
        let max_frames = ((self.cfg.clip_max_seconds * fps).round().max(2.0)) as usize;
        {
            let mut s = lock(&self.shared.state);
            s.snapshot_changes = s.significant_changes;
            s.snapshot_luma = s.previous_luma.clone();
        }
        let (frames, latest) = {
            let ring = lock(&self.shared.ring);
            (ring.snapshot(self.cfg.clip_max_seconds, max_frames, Instant::now()), ring.latest())
        };
        let significant: u64 = if frames.len() >= 2 { frames.iter().filter(|(_, e)| e.significant).count() as u64 } else { 0 };
        let plan = plan_frames(frames, latest, self.cfg.clip_min_seconds, fps)
            .ok_or_else(|| anyhow!("ring buffer is empty; no frames captured yet"))?;
        let offsets: Vec<f64> = plan.iter().map(|(o, _)| *o).collect();
        let (duration, rate) = clip_timing(&offsets, fps);
        let bufs: Vec<Arc<Vec<u8>>> = plan.into_iter().map(|(_, e)| e.frame).collect();
        self.mark_sent();
        let mp4 = encode::encode(&bufs, self.cfg.capture_width, self.cfg.capture_height, rate)?;
        Ok(Clip { mp4, duration_ms: (duration * 1000.0).round() as u32, significant_changes: significant })
    }

    /// Large on-screen changes seen since start (never reset by sending).
    pub fn significant_change_count(&self) -> u64 {
        lock(&self.shared.state).significant_changes
    }

    /// `significant_change_count()` at the moment the last clip's frames were snapshotted.
    pub fn snapshot_change_count(&self) -> u64 {
        lock(&self.shared.state).snapshot_changes
    }

    /// The newest 160x90 luma grid when the last clip was snapshotted: the screen the plan came from.
    pub fn snapshot_luma(&self) -> Option<Vec<u8>> {
        lock(&self.shared.state).snapshot_luma.clone()
    }

    /// Whether the screen around a click target (0..1000 coordinates) differs from the screen the
    /// plan was made from. Non-finite input -> false; input is clamped to 0..=1000.
    pub fn target_changed_around(&self, x: f64, y: f64) -> bool {
        let (before, now) = {
            let s = lock(&self.shared.state);
            (s.snapshot_luma.clone(), s.previous_luma.clone())
        };
        match (before, now) {
            (Some(b), Some(n)) => target_box_changed(&b, &n, x, y),
            _ => false,
        }
    }

    /// True when a clip should be sent now: a significant change since the last send, or the
    /// heartbeat elapsed.
    pub fn consume_trigger(&self) -> bool {
        let s = lock(&self.shared.state);
        s.significant_since_send || s.last_send.map_or(true, |t| t.elapsed().as_secs_f64() >= self.cfg.heartbeat_seconds)
    }

    /// Call after a clip has been captured and sent (or dropped). `capture_clip` already calls it.
    pub fn mark_sent(&self) {
        let mut s = lock(&self.shared.state);
        s.last_send = Some(Instant::now());
        s.significant_since_send = false;
    }

    /// Seconds since a frame with new pixels arrived (infinite if none yet).
    pub fn seconds_since_frame(&self) -> f64 {
        lock(&self.shared.state).real_frame.map_or(f64::INFINITY, |t| t.elapsed().as_secs_f64())
    }

    /// When the last frame with new pixels arrived.
    pub fn latest_frame_instant(&self) -> Option<Instant> {
        lock(&self.shared.state).real_frame
    }

    /// Last time the source delivered anything (on X identical to the frame time).
    pub fn latest_stream_signal_instant(&self) -> Option<Instant> {
        lock(&self.shared.state).signal
    }

    /// Swift `captureStalled` core: true when the newest frame/signal is older than
    /// [`STALL_SECONDS`] at `reference` (when the plan was made). Nothing seen yet -> false.
    pub fn stalled_at(&self, reference: Instant) -> bool {
        let s = lock(&self.shared.state);
        let last = [s.real_frame, s.signal].into_iter().flatten().max();
        is_stalled(last, reference, stall_seconds())
    }

    /// True while capture runs and the screen is available.
    pub fn is_capture_alive(&self) -> bool {
        let s = lock(&self.shared.state);
        s.active && !s.screen_unavailable
    }

    /// True while grabs are failing (display gone, locked, connection lost); frames in the ring are stale.
    pub fn screen_unavailable(&self) -> bool {
        lock(&self.shared.state).screen_unavailable
    }

    /// Counts capture interruptions; a plan made before one is stale even after recovery.
    pub fn interruption_count(&self) -> u64 {
        lock(&self.shared.state).interruptions
    }

    /// Total frames captured since start (for fps measurements).
    pub fn frames_captured(&self) -> u64 {
        lock(&self.shared.state).frames
    }

    /// The main display as X reports it right now.
    pub fn main_display(&self) -> DisplayInfo {
        main_display()
    }

    /// True when the main display's identity or geometry differs from `start`.
    pub fn display_changed_since(&self, start: &DisplayInfo) -> bool {
        display_changed_since(start)
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The primary display as X reports it now (all zeros if X cannot be reached).
pub fn main_display() -> DisplayInfo {
    try_main_display().unwrap_or_default()
}

/// Like [`main_display`] but reports why it failed.
pub fn try_main_display() -> Result<DisplayInfo> {
    x11::Conn::open()?.primary()
}

/// True when the primary display's id or geometry differs from `start`. If X cannot be queried
/// this is false (capture's own `screen_unavailable` covers a dead display).
pub fn display_changed_since(start: &DisplayInfo) -> bool {
    try_main_display().map_or(false, |now| now != *start)
}

fn grab_scaled(conn: &x11::Conn, d: &DisplayInfo, w: usize, h: usize) -> Result<Vec<u8>> {
    if d.width == 0 || d.height == 0 {
        bail!("no display found to capture");
    }
    let raw = conn.grab(d)?;
    scale_bgrx_to_bgr(&raw, d.width as usize, d.height as usize, w, h).ok_or_else(|| anyhow!("could not convert the captured frame"))
}

fn run(shared: Arc<Shared>, cfg: Config, stop: Arc<AtomicBool>, mut conn: Option<x11::Conn>, mut display: DisplayInfo) {
    let hz = if cfg.fps.is_finite() { cfg.fps.clamp(3.0, 4.0) } else { 3.0 };
    let period = Duration::from_secs_f64(1.0 / hz);
    let (w, h) = (cfg.capture_width as usize, cfg.capture_height as usize);
    let mut next = Instant::now() + period;
    let mut last_connect = Instant::now();
    while !stop.load(Ordering::SeqCst) {
        while Instant::now() < next && !stop.load(Ordering::SeqCst) {
            std::thread::sleep((next - Instant::now()).min(Duration::from_millis(20)));
        }
        if stop.load(Ordering::SeqCst) {
            break;
        }
        next += period;
        let now = Instant::now();
        if next < now {
            next = now + period;
        }
        #[cfg(feature = "test-hooks")]
        if test_frozen() {
            continue;
        }
        if conn.is_none() {
            if last_connect.elapsed() < Duration::from_secs(1) {
                continue;
            }
            last_connect = Instant::now();
            conn = x11::Conn::open().ok();
        }
        let Some(c) = conn.as_ref() else {
            shared.mark_unavailable();
            continue;
        };
        let res = c.primary().and_then(|d| grab_scaled(c, &d, w, h).map(|f| (d, f)));
        match res {
            Ok((d, frame)) => {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                if d != display {
                    // The main display changed shape: do not diff against the old geometry.
                    display = d;
                    lock(&shared.state).previous_luma = None;
                }
                shared.ingest(frame, &cfg, w, h, Instant::now());
            }
            Err(e) => {
                log::warn!("skydive-capture: grab failed: {e}");
                shared.mark_unavailable();
                conn = None; // reconnect (rate limited) next round
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake() -> Recorder {
        Recorder { cfg: Config::default(), shared: Arc::new(Shared { state: Mutex::new(State::default()), ring: Mutex::new(Ring::new(RING_CAPACITY)) }), worker: Mutex::new(None) }
    }

    #[test]
    fn ingest_counts_changes_and_triggers() {
        let r = fake();
        let cfg = Config::default();
        let (w, h) = (16usize, 9usize);
        r.shared.ingest(vec![0u8; w * h * 3], &cfg, w, h, Instant::now());
        assert_eq!(r.significant_change_count(), 0);
        assert!(r.consume_trigger()); // never sent -> heartbeat due
        r.mark_sent();
        assert!(!r.consume_trigger());
        r.shared.ingest(vec![255u8; w * h * 3], &cfg, w, h, Instant::now());
        assert_eq!(r.significant_change_count(), 1);
        assert!(r.consume_trigger()); // significant since last send
        r.mark_sent();
        r.shared.ingest(vec![255u8; w * h * 3], &cfg, w, h, Instant::now());
        assert_eq!(r.significant_change_count(), 1);
        assert!(!r.consume_trigger());
        assert_eq!(r.frames_captured(), 3);
    }

    #[test]
    fn target_changed_needs_snapshot_and_survives_nan() {
        let r = fake();
        let cfg = Config::default();
        assert!(!r.target_changed_around(500.0, 500.0)); // nothing yet
        r.shared.ingest(vec![0u8; 16 * 9 * 3], &cfg, 16, 9, Instant::now());
        {
            let mut s = lock(&r.shared.state);
            s.snapshot_luma = s.previous_luma.clone();
        }
        assert!(!r.target_changed_around(500.0, 500.0));
        r.shared.ingest(vec![255u8; 16 * 9 * 3], &cfg, 16, 9, Instant::now());
        assert!(r.target_changed_around(500.0, 500.0));
        assert!(!r.target_changed_around(f64::NAN, 1.0));
        assert!(r.target_changed_around(-5000.0, 5000.0));
    }

    #[test]
    fn stall_and_availability_helpers() {
        let r = fake();
        let t0 = Instant::now();
        assert!(!r.stalled_at(t0 + Duration::from_secs(100))); // nothing seen yet
        assert!(r.seconds_since_frame().is_infinite());
        assert!(!r.is_capture_alive());
        lock(&r.shared.state).active = true;
        assert!(r.is_capture_alive());
        r.shared.mark_unavailable();
        r.shared.mark_unavailable();
        assert!(r.screen_unavailable() && !r.is_capture_alive());
        assert_eq!(r.interruption_count(), 1); // counted on the transition only
        r.shared.ingest(vec![0u8; 16 * 9 * 3], &Config::default(), 16, 9, t0);
        assert!(!r.screen_unavailable());
        assert!(r.stalled_at(t0 + Duration::from_secs(31)));
        assert!(!r.stalled_at(t0 + Duration::from_secs(5)));
        r.stop();
        assert!(!r.is_capture_alive());
    }

    #[test]
    fn clip_from_empty_ring_is_an_error() {
        let e = fake().capture_clip().unwrap_err().to_string();
        assert!(e.contains("ring buffer is empty"), "{e}");
    }

    #[test]
    fn display_info_default_is_zero() {
        assert_eq!(DisplayInfo::default().width, 0);
    }
}
