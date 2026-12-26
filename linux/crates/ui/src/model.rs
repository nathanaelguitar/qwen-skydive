//! Pure state and layout logic of the control panel, the HUD and the countdown.
//! Nothing in here touches egui or X11, so it is unit-tested directly.
//! Port of the state handling in ControlPanel.swift and OverlayHUD.swift.

use std::time::{Duration, Instant};

/// Panel window size (a 280x36 pill plus room for the glow).
pub const PANEL_SIZE: [f32; 2] = [312.0, 68.0];
/// Inset of the pill inside the panel window.
pub const PILL_INSET: f32 = 16.0;
/// Pill size.
pub const PILL_SIZE: [f32; 2] = [280.0, 36.0];
/// Seconds a finished/blocked status stays before the panel returns to its resting look.
pub const REVERT_AFTER: Duration = Duration::from_secs(6);

/// Accent colours of the status dot and glow (macOS dark-appearance system colours).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Accent {
    /// Resting look: neutral dot, hairline border, no glow.
    Idle,
    /// systemCyan: working / connecting (the dot pulses).
    Cyan,
    /// systemGreen: done.
    Green,
    /// systemOrange: needs input.
    Orange,
    /// systemYellow: paused.
    Yellow,
}

impl Accent {
    /// RGB of the accent (not meaningful for `Idle`).
    pub fn rgb(self) -> [u8; 3] {
        match self {
            Accent::Idle => [255, 255, 255],
            Accent::Cyan => [100, 210, 255],
            Accent::Green => [48, 209, 88],
            Accent::Orange => [255, 159, 10],
            Accent::Yellow => [255, 214, 10],
        }
    }
}

/// systemRed, used for the mic button while listening.
pub const MIC_RED: [u8; 3] = [255, 69, 58];

/// What is visible/enabled on the pill for a given state.
#[derive(Clone, Debug, PartialEq)]
pub struct PanelLayout {
    /// Stop button shown.
    pub stop_visible: bool,
    /// Pause/resume button shown.
    pub pause_visible: bool,
    /// Mic button shown.
    pub mic_visible: bool,
    /// Mic button reacts to clicks (otherwise it is only a recording indicator).
    pub mic_enabled: bool,
    /// Close (x) button shown.
    pub close_visible: bool,
    /// The PREVIEW tag shown.
    pub preview_visible: bool,
    /// Width of the text field in points.
    pub field_width: f32,
    /// The user may type into the field.
    pub field_editable: bool,
}

/// State of the control panel, mirroring `ControlPanel` + `PanelView`.
#[derive(Clone, Debug)]
pub struct PanelModel {
    /// The panel window is shown.
    pub visible: bool,
    /// A run is in progress.
    pub running: bool,
    /// Live (acts) rather than preview.
    pub live: bool,
    /// The run is paused by the user.
    pub paused: bool,
    /// The mic is listening.
    pub mic_on: bool,
    /// Placeholder line shown in the empty field (doubles as the status text).
    pub placeholder: String,
    /// Current dot/glow accent.
    pub accent: Accent,
    /// Text in the field.
    pub text: String,
    /// When a finished/blocked status falls back to resting.
    revert_at: Option<Instant>,
}

impl PanelModel {
    /// A resting panel.
    pub fn new(live: bool) -> Self {
        PanelModel {
            visible: false,
            running: false,
            live,
            paused: false,
            mic_on: false,
            placeholder: "Talk or type".into(),
            accent: Accent::Idle,
            text: String::new(),
            revert_at: None,
        }
    }

    /// While the agent can click, the panel is invisible to input and shows status only.
    pub fn pass_through(&self) -> bool {
        self.running && self.live
    }

    /// Derives what is shown (port of `setRunning`/`setLive`/`setMic`).
    pub fn layout(&self) -> PanelLayout {
        let pt = self.pass_through();
        PanelLayout {
            stop_visible: self.running && !pt,
            pause_visible: self.running && !pt,
            // Kept visible (red) while listening, so recording is never hidden.
            mic_visible: !pt || self.mic_on,
            mic_enabled: !pt,
            close_visible: !self.running,
            preview_visible: !self.live,
            // 160 live, 100 with the PREVIEW tag; the status-only click-through run gets 190
            // (Swift sets 190 but setLive() then resets it to 160; the wider Linux font needs it).
            field_width: if pt { 190.0 } else if self.live { 160.0 } else { 100.0 },
            field_editable: !pt,
        }
    }

    /// `setLive`.
    pub fn set_live(&mut self, live: bool) {
        self.live = live;
    }

    /// `setRunning` (with the live flag set first, as `setLive` + `setRunning` in main.swift).
    pub fn set_running(&mut self, running: bool, live: bool) {
        self.live = live;
        self.running = running;
        if !running {
            self.paused = false;
        }
        let pt = self.pass_through();
        self.placeholder = if pt {
            if self.mic_on { "Listening… Esc twice to stop" } else { "Working… Esc twice to stop" }
        } else if running {
            "Type to steer"
        } else {
            "Talk or type"
        }
        .into();
        self.accent = if running { Accent::Cyan } else { Accent::Idle };
        self.revert_at = None;
    }

    /// `setPaused` on the pause button (play icon when true).
    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
    }

    /// `setMic` (the mic state pushed by the app).
    pub fn set_mic(&mut self, on: bool) {
        self.mic_on = on;
    }

    /// Mirrors the agent's state: dot colour and the placeholder line (`setStatus`).
    pub fn set_status(&mut self, status: &str, now: Instant) {
        match status {
            "acting" => {
                self.accent = Accent::Cyan;
                self.placeholder =
                    if self.live { "Working… Esc twice to stop" } else { "Working… type to steer" }.into();
            }
            "done" => {
                self.accent = Accent::Green;
                self.placeholder = "Done".into();
            }
            "need_input" => {
                self.accent = Accent::Orange;
                self.placeholder = "Needs your input".into();
            }
            "paused" => {
                self.accent = Accent::Yellow;
                self.placeholder = "Paused — you have control".into();
            }
            "starting" => {
                self.accent = Accent::Cyan;
                self.placeholder = "Connecting…".into();
            }
            _ => {}
        }
        // A finished or blocked state fades back to the quiet resting look.
        self.revert_at = None;
        if !self.running && (status == "done" || status == "need_input") {
            self.revert_at = Some(now + REVERT_AFTER);
        }
    }

    /// Applies the delayed return to the resting look. Returns true when it changed.
    pub fn tick(&mut self, now: Instant) -> bool {
        match self.revert_at {
            Some(t) if now >= t && !self.running => {
                self.revert_at = None;
                self.placeholder = "Talk or type".into();
                self.accent = Accent::Idle;
                true
            }
            Some(t) if now >= t => {
                self.revert_at = None;
                false
            }
            _ => false,
        }
    }

    /// Next instant `tick` has something to do.
    pub fn next_deadline(&self) -> Option<Instant> {
        self.revert_at
    }

    /// The draft, trimmed.
    pub fn draft(&self) -> String {
        self.text.trim().to_string()
    }

    /// Return pressed: yields the text to submit (and empties the field), or `None` if blank.
    pub fn take_submit(&mut self) -> Option<String> {
        let t = self.draft();
        if t.is_empty() {
            return None;
        }
        self.text.clear();
        Some(t)
    }

    /// Opacity of the pulsing dot at `secs` since start (cyan only: 1 ↔ 0.35 over 0.9 s, autoreverse).
    pub fn dot_opacity(&self, secs: f64) -> f32 {
        if self.accent != Accent::Cyan {
            return 1.0;
        }
        pulse_opacity(secs)
    }
}

/// Triangle wave 1 → 0.35 → 1 with a half period of 0.9 s.
pub fn pulse_opacity(secs: f64) -> f32 {
    let period = 1.8;
    let t = secs.rem_euclid(period);
    let k = if t < 0.9 { t / 0.9 } else { (period - t) / 0.9 };
    (1.0 - 0.65 * k) as f32
}

/// Position of the panel window: top centre of the work area, 4 pt above it like the Swift app.
pub fn panel_origin(area: [f32; 4]) -> [f32; 2] {
    // area = x, y, w, h of the visible area of the primary display (logical pixels).
    [area[0] + area[2] / 2.0 - PANEL_SIZE[0] / 2.0, area[1] - 4.0]
}

/// Screen y (relative to the monitor top) of the pill's bottom edge, where the bubble hangs.
pub fn pill_bottom(panel_y: f32, monitor_y: f32) -> f32 {
    panel_y - monitor_y + PILL_INSET + PILL_SIZE[1]
}

// ---------------------------------------------------------------- HUD

/// Seconds the HUD content fades out over.
pub const HUD_FADE: f64 = 0.35;

/// One HUD frame content (`HUDCanvas` state plus the auto-hide timeline of `present`).
#[derive(Clone, Debug, Default)]
pub struct HudModel {
    /// Agent status (acting, done, need_input...).
    pub status: String,
    /// Target points on the 0..1000 grid, top-left origin.
    pub points: Vec<[f64; 2]>,
    /// Token/latency line (not drawn in panel mode, kept for parity).
    pub telemetry: String,
    /// The model's one-sentence thought.
    pub message: String,
    shown_at: Option<Instant>,
    seconds: f64,
}

impl HudModel {
    /// `present`: replaces the content and restarts the auto-hide timer.
    pub fn present(&mut self, status: &str, points: Vec<[f64; 2]>, telemetry: &str, message: &str, seconds: f64, now: Instant) {
        self.status = status.into();
        self.points = points;
        self.telemetry = telemetry.into();
        self.message = message.into();
        self.shown_at = Some(now);
        self.seconds = if seconds.is_finite() { seconds.max(0.0) } else { 4.0 };
    }

    /// `clear`: immediately.
    pub fn clear(&mut self) {
        *self = HudModel::default();
    }

    /// True when there is something to draw.
    pub fn has_content(&self) -> bool {
        !self.status.is_empty() || !self.points.is_empty() || !self.telemetry.is_empty() || !self.message.is_empty()
    }

    /// Opacity at `now`: 1 until `seconds`, then fading to 0 over [`HUD_FADE`].
    pub fn alpha(&self, now: Instant) -> f32 {
        let Some(t0) = self.shown_at else { return 0.0 };
        if !self.has_content() {
            return 0.0;
        }
        let e = now.saturating_duration_since(t0).as_secs_f64();
        if e <= self.seconds {
            1.0
        } else {
            (1.0 - (e - self.seconds) / HUD_FADE).clamp(0.0, 1.0) as f32
        }
    }

    /// Drops the content once the fade has finished. Returns true when it did.
    pub fn expire(&mut self, now: Instant) -> bool {
        if self.has_content() && self.shown_at.is_some() && self.alpha(now) <= 0.0 {
            self.clear();
            return true;
        }
        false
    }

    /// When the HUD next needs a repaint: at the start of the fade, every frame during it.
    pub fn wake_in(&self, now: Instant) -> Option<Duration> {
        let t0 = self.shown_at?;
        if !self.has_content() {
            return None;
        }
        let e = now.saturating_duration_since(t0).as_secs_f64();
        if e < self.seconds {
            Some(Duration::from_secs_f64(self.seconds - e).max(Duration::from_millis(1)))
        } else {
            Some(Duration::from_millis(16))
        }
    }
}

/// Maps a 0..1000 grid point to pixels in a `w` x `h` area (top-left origin), clamped.
pub fn ring_center(p: [f64; 2], w: f32, h: f32) -> [f32; 2] {
    let c = |v: f64| if v.is_finite() { v.clamp(0.0, 1000.0) } else { 0.0 };
    [w * (c(p[0]) / 1000.0) as f32, h * (c(p[1]) / 1000.0) as f32]
}

/// Dot colour of the HUD state (idle grey otherwise).
pub fn hud_state_rgb(status: &str) -> [u8; 3] {
    match status {
        "acting" => Accent::Cyan.rgb(),
        "done" => Accent::Green.rgb(),
        "need_input" => Accent::Orange.rgb(),
        _ => [179, 179, 179],
    }
}

/// The status label of the (non-panel) HUD pill: "Skydive  ·  need input".
pub fn hud_label(status: &str) -> String {
    if status.is_empty() { "Skydive".into() } else { format!("Skydive  ·  {}", status.replace('_', " ")) }
}

// ---------------------------------------------------------------- countdown

/// The "about to do something irreversible" countdown bubble.
#[derive(Clone, Debug)]
pub struct Countdown {
    reason: String,
    seconds: f64,
    started: Instant,
}

impl Countdown {
    /// Starts a countdown; the reason is flattened and bounded to 70 characters.
    pub fn start(reason: &str, seconds: f64, now: Instant) -> Self {
        let clean: String = reason.replace('\n', " ").chars().take(70).collect();
        Countdown { reason: clean, seconds: if seconds.is_finite() { seconds.max(0.0) } else { 3.0 }, started: now }
    }

    /// Whole seconds left (3, 2, 1) or `None` once it ran out.
    pub fn remaining(&self, now: Instant) -> Option<u32> {
        let e = now.saturating_duration_since(self.started).as_secs_f64();
        let left = self.seconds - e;
        if left <= 0.0 { None } else { Some(left.ceil() as u32) }
    }

    /// Time until the shown number changes (or the countdown ends).
    pub fn wake_in(&self, now: Instant) -> Option<Duration> {
        let n = self.remaining(now)?;
        let e = now.saturating_duration_since(self.started).as_secs_f64();
        let left = self.seconds - e;
        Some(Duration::from_secs_f64((left - (n as f64 - 1.0)).max(0.001)))
    }

    /// The bubble text for `now`, e.g. "About to send the message in 3… move the mouse or press Esc twice to cancel."
    pub fn message(&self, now: Instant) -> Option<String> {
        let n = self.remaining(now)?;
        let mut chars = self.reason.chars();
        let reason = match chars.next() {
            Some(c) => c.to_lowercase().collect::<String>() + chars.as_str(),
            None => String::new(),
        };
        Some(format!("About to {reason} in {n}… move the mouse or press Esc twice to cancel."))
    }
}

/// Size of the speech bubble for measured text size `(w, h)`: padding 22 / 16, rounding 26.
pub fn bubble_size(text: [f32; 2]) -> [f32; 2] {
    [text[0].ceil() + 44.0, text[1].ceil() + 32.0]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t0() -> Instant {
        Instant::now()
    }

    #[test]
    fn idle_layout() {
        let m = PanelModel::new(true);
        let l = m.layout();
        assert!(l.mic_visible && l.mic_enabled && l.close_visible);
        assert!(!l.stop_visible && !l.pause_visible && !l.preview_visible);
        assert_eq!(l.field_width, 160.0);
        assert_eq!(m.placeholder, "Talk or type");
    }

    #[test]
    fn preview_shows_tag_and_narrow_field() {
        let l = PanelModel::new(false).layout();
        assert!(l.preview_visible);
        assert_eq!(l.field_width, 100.0);
    }

    #[test]
    fn live_run_is_click_through_status_only() {
        let mut m = PanelModel::new(true);
        m.set_running(true, true);
        assert!(m.pass_through());
        let l = m.layout();
        assert!(!l.stop_visible && !l.pause_visible && !l.close_visible && !l.mic_visible);
        assert!(!l.mic_enabled && !l.field_editable);
        assert_eq!(l.field_width, 190.0);
        assert_eq!(m.placeholder, "Working… Esc twice to stop");
        assert_eq!(m.accent, Accent::Cyan);
        // The mic stays visible, as a recording indicator, while listening.
        m.set_mic(true);
        assert!(m.layout().mic_visible);
    }

    #[test]
    fn listening_placeholder() {
        let mut m = PanelModel::new(true);
        m.set_mic(true);
        m.set_running(true, true);
        assert_eq!(m.placeholder, "Listening… Esc twice to stop");
    }

    #[test]
    fn preview_run_has_buttons() {
        let mut m = PanelModel::new(false);
        m.set_running(true, false);
        let l = m.layout();
        assert!(l.stop_visible && l.pause_visible && l.mic_visible && l.mic_enabled && l.field_editable);
        assert!(!l.close_visible);
        assert_eq!(m.placeholder, "Type to steer");
    }

    #[test]
    fn stopping_clears_pause_and_accent() {
        let mut m = PanelModel::new(false);
        m.set_running(true, false);
        m.set_paused(true);
        m.set_running(false, false);
        assert!(!m.paused);
        assert_eq!(m.accent, Accent::Idle);
    }

    #[test]
    fn status_texts() {
        let mut m = PanelModel::new(true);
        let now = t0();
        for (s, p, a) in [
            ("acting", "Working… Esc twice to stop", Accent::Cyan),
            ("done", "Done", Accent::Green),
            ("need_input", "Needs your input", Accent::Orange),
            ("paused", "Paused — you have control", Accent::Yellow),
            ("starting", "Connecting…", Accent::Cyan),
        ] {
            m.set_status(s, now);
            assert_eq!((m.placeholder.as_str(), m.accent), (p, a), "{s}");
        }
        m.set_live_for_test(false);
        m.set_status("acting", now);
        assert_eq!(m.placeholder, "Working… type to steer");
        // Unknown statuses change nothing.
        m.set_status("weird", now);
        assert_eq!(m.placeholder, "Working… type to steer");
    }

    impl PanelModel {
        fn set_live_for_test(&mut self, l: bool) {
            self.live = l;
        }
    }

    #[test]
    fn done_reverts_after_six_seconds_only_when_idle() {
        let mut m = PanelModel::new(true);
        let now = t0();
        m.set_status("done", now);
        assert!(!m.tick(now + Duration::from_secs(5)));
        assert_eq!(m.placeholder, "Done");
        assert!(m.tick(now + Duration::from_secs(6)));
        assert_eq!(m.placeholder, "Talk or type");
        assert_eq!(m.accent, Accent::Idle);
        // A run that started meanwhile keeps its look.
        m.set_status("need_input", now);
        m.set_running(true, true);
        assert!(!m.tick(now + Duration::from_secs(60)));
        assert_eq!(m.accent, Accent::Cyan);
    }

    #[test]
    fn submit_trims_and_ignores_blank() {
        let mut m = PanelModel::new(true);
        m.text = "   ".into();
        assert_eq!(m.take_submit(), None);
        m.text = "  open the browser \n".into();
        assert_eq!(m.take_submit().as_deref(), Some("open the browser"));
        assert!(m.text.is_empty());
    }

    #[test]
    fn pulse_wave() {
        assert!((pulse_opacity(0.0) - 1.0).abs() < 1e-6);
        assert!((pulse_opacity(0.9) - 0.35).abs() < 1e-6);
        assert!((pulse_opacity(1.8) - 1.0).abs() < 1e-6);
        let mut m = PanelModel::new(true);
        assert_eq!(m.dot_opacity(0.9), 1.0); // idle: no pulse
        m.accent = Accent::Cyan;
        assert!((m.dot_opacity(0.9) - 0.35).abs() < 1e-6);
    }

    #[test]
    fn origin_top_centre() {
        let o = panel_origin([0.0, 27.0, 1920.0, 1053.0]);
        assert_eq!(o, [1920.0 / 2.0 - 156.0, 23.0]);
        assert_eq!(pill_bottom(23.0, 0.0), 23.0 + 16.0 + 36.0);
    }

    #[test]
    fn ring_mapping_clamps() {
        assert_eq!(ring_center([500.0, 250.0], 1000.0, 800.0), [500.0, 200.0]);
        assert_eq!(ring_center([-5.0, 2000.0], 100.0, 100.0), [0.0, 100.0]);
        assert_eq!(ring_center([f64::NAN, 1.0], 100.0, 100.0)[0], 0.0);
    }

    #[test]
    fn hud_timeline() {
        let mut h = HudModel::default();
        let now = t0();
        assert_eq!(h.alpha(now), 0.0);
        h.present("acting", vec![[1.0, 2.0]], "", "hi", 4.0, now);
        assert_eq!(h.alpha(now + Duration::from_secs(3)), 1.0);
        let mid = h.alpha(now + Duration::from_millis(4175));
        assert!(mid > 0.4 && mid < 0.6, "{mid}");
        assert_eq!(h.alpha(now + Duration::from_secs(5)), 0.0);
        assert!(!h.expire(now + Duration::from_secs(1)));
        assert!(h.expire(now + Duration::from_secs(5)));
        assert!(!h.has_content());
        h.present("done", vec![], "", "", 1.0, now);
        h.clear();
        assert!(!h.has_content() && h.wake_in(now).is_none());
    }

    #[test]
    fn hud_labels_and_colours() {
        assert_eq!(hud_label(""), "Skydive");
        assert_eq!(hud_label("need_input"), "Skydive  ·  need input");
        assert_eq!(hud_state_rgb("done"), Accent::Green.rgb());
        assert_eq!(hud_state_rgb("x"), [179, 179, 179]);
    }

    #[test]
    fn countdown_text_and_ticks() {
        let now = t0();
        let c = Countdown::start("Send the message\nto Bob", 3.0, now);
        assert_eq!(c.remaining(now), Some(3));
        assert_eq!(c.remaining(now + Duration::from_millis(1100)), Some(2));
        assert_eq!(c.remaining(now + Duration::from_millis(2900)), Some(1));
        assert_eq!(c.remaining(now + Duration::from_secs(3)), None);
        assert_eq!(
            c.message(now).unwrap(),
            "About to send the message to Bob in 3… move the mouse or press Esc twice to cancel."
        );
        assert!(c.message(now + Duration::from_secs(4)).is_none());
    }

    #[test]
    fn wake_times() {
        let now = t0();
        let mut h = HudModel::default();
        assert!(h.wake_in(now).is_none());
        h.present("acting", vec![], "", "x", 4.0, now);
        let w = h.wake_in(now + Duration::from_secs(1)).unwrap();
        assert!(w > Duration::from_millis(2900) && w <= Duration::from_secs(3));
        assert_eq!(h.wake_in(now + Duration::from_millis(4100)), Some(Duration::from_millis(16)));
        let c = Countdown::start("x", 3.0, now);
        let w = c.wake_in(now + Duration::from_millis(500)).unwrap();
        assert!(w > Duration::from_millis(400) && w <= Duration::from_millis(500), "{w:?}");
        assert!(c.wake_in(now + Duration::from_secs(3)).is_none());
    }

    #[test]
    fn countdown_reason_is_bounded() {
        let long = "X".repeat(200);
        let c = Countdown::start(&long, 3.0, t0());
        let m = c.message(t0()).unwrap();
        assert_eq!(m.matches(['x', 'X']).count(), 70);
    }

    #[test]
    fn bubble_math() {
        assert_eq!(bubble_size([100.2, 24.0]), [145.0, 56.0]);
    }
}
