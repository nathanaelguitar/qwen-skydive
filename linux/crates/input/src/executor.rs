//! Port of ActionExecutor.swift: runs one batch of the model's actions with the same guards,
//! timing and copy. Dry run (`live == false`) only logs.

use crate::desktop::{self, AppInfo};
use crate::inject::{scroll_clicks, Injector};
use crate::keys::{parse_combo, KeyCombo};
use crate::xconn::DisplayRect;
use skydive_core::actionlog;
use skydive_core::{ActionKind, AgentAction};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// What the agent loop gives the executor (the Swift `mayContinue` / `confirmHandler` closures
/// plus the frontmost-app lookup).
pub trait ExecHooks {
    /// Asked before every live action; `false` stops the batch now. `follows_own_input` = the
    /// previous action was one of our own inputs (the screen is expected to have changed);
    /// `after_confirm` = this is the re-check after a confirmation countdown; `point` = the
    /// action's 0..1000 target, when it has one.
    fn may_continue(&self, follows_own_input: bool, after_confirm: bool, point: Option<[f64; 2]>) -> bool;
    /// Runs the 3 s "about to ..." countdown UI. `false` = the user cancelled.
    fn confirm(&self, reason: &str) -> bool;
    /// The app in front right now.
    fn front_app(&self) -> Option<AppInfo>;
}

/// Hooks that allow everything (tests, dry runs).
pub struct DefaultHooks;

impl ExecHooks for DefaultHooks {
    fn may_continue(&self, _: bool, _: bool, _: Option<[f64; 2]>) -> bool {
        true
    }
    fn confirm(&self, _: &str) -> bool {
        true
    }
    fn front_app(&self) -> Option<AppInfo> {
        desktop::frontmost_app()
    }
}

/// Maps the model's 0..1000 grid (x right, y down) onto `display`. Out-of-range values clamp to
/// the edge (1000 maps to the last pixel, not one past it). `None` when the point does not have
/// exactly two values or any is non-finite (NaN must never become a click at (0,0)).
pub fn map_point(point: &[f64], display: &DisplayRect) -> Option<(i32, i32)> {
    if point.len() != 2 || display.width == 0 || display.height == 0 {
        return None;
    }
    if !point[0].is_finite() || !point[1].is_finite() {
        return None;
    }
    let nx = point[0].clamp(0.0, 1000.0) / 1000.0;
    let ny = point[1].clamp(0.0, 1000.0) / 1000.0;
    let x = (display.x as f64 + (display.width as f64 * nx).floor()).min(display.x as f64 + display.width as f64 - 1.0);
    let y = (display.y as f64 + (display.height as f64 * ny).floor()).min(display.y as f64 + display.height as f64 - 1.0);
    Some((x as i32, y as i32))
}

/// Clamps a model-provided number for logging (the Swift `clean`).
pub fn clamp_wait(duration: Option<f64>) -> f64 {
    let d = duration.filter(|d| !d.is_nan()).unwrap_or(0.5);
    d.clamp(0.05, 10.0)
}

struct Inner {
    live: bool,
    cancelled: AtomicBool,
    pending: AtomicUsize,
    injector: Mutex<Option<Injector>>,
}

/// Runs actions. Cheap to clone; clones share cancellation, so the kill switch thread can hold
/// one and call [`Executor::flush_and_cancel`].
#[derive(Clone)]
pub struct Executor {
    inner: Arc<Inner>,
}

impl Executor {
    /// `live == false` is a dry run: actions are logged, never fired.
    pub fn new(live: bool) -> Self {
        Executor {
            inner: Arc::new(Inner {
                live,
                cancelled: AtomicBool::new(false),
                pending: AtomicUsize::new(0),
                injector: Mutex::new(None),
            }),
        }
    }

    /// Whether this executor fires real input.
    pub fn is_live(&self) -> bool {
        self.inner.live
    }

    /// Cancels queued work; safe from any thread (the kill switch).
    pub fn cancel(&self) {
        self.inner.cancelled.store(true, Ordering::SeqCst);
    }

    /// Cancels queued work and forgets in-flight bookkeeping (Swift `flushAndCancel`).
    pub fn flush_and_cancel(&self) {
        self.inner.cancelled.store(true, Ordering::SeqCst);
        self.inner.pending.store(0, Ordering::SeqCst);
    }

    /// Re-arms after a cancel (a run restarts).
    pub fn rearm(&self) {
        self.inner.cancelled.store(false, Ordering::SeqCst);
    }

    /// True after `cancel` / `flush_and_cancel` until `rearm`.
    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::SeqCst)
    }

    /// Actions currently executing (0 or 1).
    pub fn pending(&self) -> usize {
        self.inner.pending.load(Ordering::SeqCst)
    }

    /// The main display as injection sees it; `None` without an X server.
    pub fn main_display(&self) -> Option<DisplayRect> {
        self.with_injector(|i| Ok(i.display()))
    }

    /// Sleeps `d`, waking early (returns false) when cancelled: a kill switch must cut a wait
    /// short.
    fn sleep(&self, d: Duration) -> bool {
        let end = Instant::now() + d;
        loop {
            if self.is_cancelled() {
                return false;
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return true;
            }
            std::thread::sleep(left.min(Duration::from_millis(20)));
        }
    }

    /// Runs `f` on the shared injector (connecting lazily). A failure drops the connection so the
    /// next action reconnects; it is noted in the action log, never panics.
    fn with_injector<R>(&self, f: impl FnOnce(&Injector) -> Result<R, String>) -> Option<R> {
        let mut guard = self.inner.injector.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            match Injector::connect() {
                Ok(i) => *guard = Some(i),
                Err(e) => {
                    eprintln!("skydive: input unavailable: {e}");
                    actionlog::note(&format!("INPUT unavailable: {e}"));
                    return None;
                }
            }
        }
        match f(guard.as_ref().expect("connected above")) {
            Ok(r) => Some(r),
            Err(e) => {
                eprintln!("skydive: input error: {e}");
                actionlog::note(&format!("INPUT error: {e}"));
                *guard = None;
                None
            }
        }
    }

    fn log(&self, kind: &str, detail: &str) {
        let mode = if self.inner.live { "LIVE" } else { "DRY-RUN" };
        if detail.is_empty() {
            println!("[action] {mode} {kind}");
        } else {
            println!("[action] {mode} {kind} — {detail}");
        }
    }

    /// Runs one batch of actions in order. Returns after the last action finishes or as soon as
    /// a cancel arrives.
    pub fn execute(&self, actions: &[AgentAction], hooks: &dyn ExecHooks) {
        for (index, action) in actions.iter().enumerate() {
            if self.is_cancelled() {
                return;
            }
            // A wait is passive: a screen change during it is NOT our own doing.
            let follows_own_input = index > 0 && actions[index - 1].kind != Some(ActionKind::Wait);
            let point = point_of(action);
            if self.inner.live && !hooks.may_continue(follows_own_input, false, point) {
                return;
            }
            // A Stop or takeover can arrive while that check was running.
            if self.is_cancelled() {
                return;
            }
            // A present `confirm` always means "ask first", even when blank. Return in a chat or
            // mail app sends, so it always asks, whatever the model said.
            let mut confirm = action.confirm.clone();
            if confirm.is_none() && self.inner.live && action.kind == Some(ActionKind::KeyPress) {
                let is_return = action.key.as_deref().and_then(parse_combo).map(|c| c.is_return()).unwrap_or(false);
                if is_return && hooks.front_app().map(|a| is_messaging(&a)).unwrap_or(false) {
                    confirm = Some("Send this message".into());
                }
            }
            if let (true, Some(raw)) = (self.inner.live, confirm) {
                let reason = raw.trim();
                let reason = if reason.is_empty() { "Do an irreversible step" } else { reason };
                if !hooks.confirm(reason) || self.is_cancelled() {
                    return;
                }
                // Three seconds passed: the whole guard applies again before the step fires.
                if !hooks.may_continue(follows_own_input, true, point) || self.is_cancelled() {
                    return;
                }
            }
            self.run(action, hooks);
        }
    }

    fn run(&self, action: &AgentAction, hooks: &dyn ExecHooks) {
        let Some(kind) = action.kind else { return };
        self.inner.pending.fetch_add(1, Ordering::SeqCst);
        let app = hooks.front_app().map(|a| a.name).unwrap_or_else(|| "?".into());
        // There is no reliable "password field" signal on X11, so typed text is logged by length
        // only unless the person opts in with SKYDIVE_LOG_TYPED=1 (for debugging their own runs).
        let hide_typed = std::env::var_os("SKYDIVE_LOG_TYPED").is_none();
        actionlog::record(action, self.inner.live, &app, hide_typed);
        match kind {
            ActionKind::Click => self.click(action, 1, 1),
            ActionKind::DoubleClick => self.click(action, 1, 2),
            ActionKind::RightClick => self.click(action, 3, 1),
            ActionKind::Type => {
                if let Some(text) = action.text.as_deref().filter(|t| !t.is_empty()) {
                    self.type_text(text);
                }
            }
            ActionKind::KeyPress => {
                if let Some(combo) = action.key.as_deref().and_then(parse_combo) {
                    self.key_combo(&combo, action.key.as_deref().unwrap_or(""));
                }
            }
            ActionKind::Scroll => self.scroll(action.amount.unwrap_or(0.0)),
            ActionKind::OpenApp => self.open_app(action.text.as_deref().unwrap_or("")),
            ActionKind::Wait => {
                self.sleep(Duration::from_secs_f64(clamp_wait(action.duration)));
            }
        }
        // saturating: flush_and_cancel may have zeroed it meanwhile
        let _ = self.inner.pending.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |p| Some(p.saturating_sub(1)));
    }

    fn click(&self, action: &AgentAction, button: u8, count: u32) {
        let kind = match (button, count) {
            (3, _) => "right_click",
            (_, 2) => "double_click",
            _ => "click",
        };
        let Some(point) = action.point_2d.as_deref().filter(|p| p.len() == 2) else { return };
        if !self.inner.live {
            match self.main_display().and_then(|d| map_point(point, &d)) {
                Some((x, y)) => self.log(kind, &format!("at ({x}, {y})")),
                None => self.log(kind, ""),
            }
            return;
        }
        let ok = self.with_injector(|inj| {
            let Some((x, y)) = map_point(point, &inj.display()) else { return Ok(false) };
            inj.motion(x, y)?;
            for _ in 0..count {
                // A kill switch during a double click must not send the second click.
                if self.is_cancelled() {
                    return Ok(true);
                }
                inj.button(button, true)?;
                let slept = self.sleep(Duration::from_millis(20));
                // Always release what we pressed, even if cancelled in between.
                inj.button(button, false)?;
                if !slept || !self.sleep(Duration::from_millis(40)) {
                    return Ok(true);
                }
            }
            Ok(true)
        });
        let _ = ok;
    }

    fn type_text(&self, text: &str) {
        if !self.inner.live {
            let shown: String = text.chars().take(40).collect();
            self.log("type", &format!("\"{shown}\""));
            return;
        }
        let cancelled = || self.is_cancelled();
        if let Some(skipped) = self.with_injector(|inj| inj.type_text(text, &cancelled)) {
            if skipped > 0 {
                actionlog::note(&format!("TYPE skipped {skipped} untypable character(s)"));
            }
        }
    }

    fn key_combo(&self, combo: &KeyCombo, name: &str) {
        if !self.inner.live {
            self.log("key_press", &format!("{name} (keysym {:#x}, {} modifier(s))", combo.keysym, combo.mods.len()));
            return;
        }
        self.with_injector(|inj| inj.key_combo(combo));
    }

    fn scroll(&self, amount: f64) {
        if !self.inner.live {
            self.log("scroll", &format!("amount {amount}"));
            return;
        }
        let Some((button, count)) = scroll_clicks(amount) else { return };
        self.with_injector(|inj| {
            for i in 0..count {
                if i % 25 == 0 && self.is_cancelled() {
                    break;
                }
                inj.button(button, true)?;
                inj.button(button, false)?;
            }
            Ok(())
        });
    }

    /// Launches (or raises) an app by name; the browser aliases mean the default browser.
    fn open_app(&self, raw: &str) {
        let name = raw.trim();
        if name.is_empty() || name.chars().count() >= 80 || name.contains('/') {
            return;
        }
        if !self.inner.live {
            self.log("open_app", name);
            return;
        }
        if !desktop::open_app(name) {
            actionlog::note(&format!("OPEN_APP \"{name}\" not found"));
            return;
        }
        self.sleep(Duration::from_millis(700)); // let the window come up
    }
}

fn point_of(action: &AgentAction) -> Option<[f64; 2]> {
    match action.point_2d.as_deref() {
        Some([x, y]) => Some([*x, *y]),
        _ => None,
    }
}

/// True for chat and mail apps, where Return usually sends something.
pub fn is_messaging(app: &AppInfo) -> bool {
    actionlog::is_messaging_class(&app.class) || actionlog::is_messaging_class(&app.name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    /// Tests must not write to the real action log.
    fn isolate() {
        std::env::set_var("XDG_STATE_HOME", "/dev/null");
    }

    const D: DisplayRect = DisplayRect { x: 0, y: 0, width: 1920, height: 1080 };

    #[test]
    fn maps_points() {
        assert_eq!(map_point(&[0.0, 0.0], &D), Some((0, 0)));
        assert_eq!(map_point(&[500.0, 500.0], &D), Some((960, 540)));
        assert_eq!(map_point(&[1000.0, 1000.0], &D), Some((1919, 1079)));
    }

    #[test]
    fn clamps_points() {
        assert_eq!(map_point(&[-5.0, 2000.0], &D), Some((0, 1079)));
        assert_eq!(map_point(&[1e30, -1e30], &D), Some((1919, 0)));
    }

    #[test]
    fn rejects_bad_points() {
        assert_eq!(map_point(&[f64::NAN, 5.0], &D), None);
        assert_eq!(map_point(&[5.0, f64::NAN], &D), None);
        assert_eq!(map_point(&[f64::INFINITY, 5.0], &D), None);
        assert_eq!(map_point(&[5.0], &D), None);
        assert_eq!(map_point(&[1.0, 2.0, 3.0], &D), None);
        assert_eq!(map_point(&[], &D), None);
        let zero = DisplayRect { x: 0, y: 0, width: 0, height: 10 };
        assert_eq!(map_point(&[1.0, 1.0], &zero), None);
    }

    #[test]
    fn offset_display() {
        let right = DisplayRect { x: 1920, y: -100, width: 2560, height: 1440 };
        assert_eq!(map_point(&[0.0, 0.0], &right), Some((1920, -100)));
        assert_eq!(map_point(&[1000.0, 1000.0], &right), Some((1920 + 2559, -100 + 1439)));
        assert_eq!(map_point(&[500.0, 500.0], &right), Some((1920 + 1280, -100 + 720)));
    }

    #[test]
    fn wait_is_clamped() {
        assert_eq!(clamp_wait(None), 0.5);
        assert_eq!(clamp_wait(Some(0.0)), 0.05);
        assert_eq!(clamp_wait(Some(99.0)), 10.0);
        assert_eq!(clamp_wait(Some(f64::NAN)), 0.5);
        assert_eq!(clamp_wait(Some(2.0)), 2.0);
    }

    /// Hooks that record the guard calls.
    struct Rec {
        calls: Mutex<Vec<(bool, bool)>>,
        confirms: Mutex<Vec<String>>,
        allow: bool,
        confirm_ok: bool,
        app: Option<AppInfo>,
        stop_after: AtomicUsize,
    }
    impl Rec {
        fn new() -> Rec {
            Rec {
                calls: Mutex::new(vec![]),
                confirms: Mutex::new(vec![]),
                allow: true,
                confirm_ok: true,
                app: None,
                stop_after: AtomicUsize::new(usize::MAX),
            }
        }
    }
    impl ExecHooks for Rec {
        fn may_continue(&self, follows: bool, after: bool, _: Option<[f64; 2]>) -> bool {
            let mut c = self.calls.lock().unwrap();
            c.push((follows, after));
            self.allow && c.len() <= self.stop_after.load(Ordering::SeqCst)
        }
        fn confirm(&self, reason: &str) -> bool {
            self.confirms.lock().unwrap().push(reason.to_string());
            self.confirm_ok
        }
        fn front_app(&self) -> Option<AppInfo> {
            self.app.clone()
        }
    }

    fn wait(d: f64) -> AgentAction {
        AgentAction { kind: Some(ActionKind::Wait), duration: Some(d), ..Default::default() }
    }
    fn key(k: &str) -> AgentAction {
        AgentAction { kind: Some(ActionKind::KeyPress), key: Some(k.into()), ..Default::default() }
    }

    #[test]
    fn dry_run_never_asks_the_guards() {
        isolate();
        let ex = Executor::new(false);
        let h = Rec::new();
        ex.execute(&[wait(0.05), wait(0.05)], &h);
        assert!(h.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn live_guard_follows_own_input_rules() {
        isolate();
        let ex = Executor::new(true);
        let h = Rec::new();
        // open_app with an empty name does nothing, so no X is needed.
        let blank = AgentAction { kind: Some(ActionKind::OpenApp), text: Some(" ".into()), ..Default::default() };
        ex.execute(&[blank.clone(), wait(0.05), blank.clone(), blank], &h);
        // index 0: not following; 1 (follows blank): true; 2 follows a wait: false; 3: true
        let calls = h.calls.lock().unwrap().clone();
        assert_eq!(calls, vec![(false, false), (true, false), (false, false), (true, false)]);
    }

    #[test]
    fn guard_refusal_stops_the_batch() {
        isolate();
        let ex = Executor::new(true);
        let mut h = Rec::new();
        h.stop_after = AtomicUsize::new(1);
        ex.execute(&[wait(0.05), wait(0.05), wait(0.05)], &h);
        assert_eq!(h.calls.lock().unwrap().len(), 2); // second call said no, third never made
    }

    #[test]
    fn blank_confirm_asks_with_default_reason_then_rechecks() {
        isolate();
        let ex = Executor::new(true);
        let h = Rec::new();
        let mut a = wait(0.05);
        a.confirm = Some("  ".into());
        ex.execute(&[a], &h);
        assert_eq!(h.confirms.lock().unwrap().clone(), vec!["Do an irreversible step".to_string()]);
        assert_eq!(h.calls.lock().unwrap().clone(), vec![(false, false), (false, true)]);
    }

    #[test]
    fn cancelled_confirm_stops() {
        isolate();
        let ex = Executor::new(true);
        let mut h = Rec::new();
        h.confirm_ok = false;
        let mut a = wait(0.05);
        a.confirm = Some("Send it".into());
        let t = Instant::now();
        ex.execute(&[a, wait(5.0)], &h);
        assert!(t.elapsed() < Duration::from_secs(1));
        assert_eq!(h.calls.lock().unwrap().len(), 1); // no re-check after a "no"
    }

    #[test]
    fn return_in_messaging_app_forces_confirm() {
        isolate();
        let ex = Executor::new(true);
        let mut h = Rec::new();
        h.app = Some(AppInfo { name: "Slack".into(), class: "Slack".into() });
        h.confirm_ok = false; // cancel so no X input is needed
        ex.execute(&[key("ctrl+enter")], &h);
        assert_eq!(h.confirms.lock().unwrap().clone(), vec!["Send this message".to_string()]);
        // not a messaging app: no confirm for Return
        let mut h2 = Rec::new();
        h2.app = Some(AppInfo { name: "Terminal".into(), class: "gnome-terminal-server".into() });
        h2.stop_after = AtomicUsize::new(0); // refuse at the guard so nothing is injected
        ex.execute(&[key("return")], &h2);
        assert!(h2.confirms.lock().unwrap().is_empty());
    }

    #[test]
    fn cancel_cuts_a_wait_short_and_rearm_resets() {
        isolate();
        let ex = Executor::new(false);
        let ex2 = ex.clone();
        let t = Instant::now();
        let th = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            ex2.flush_and_cancel();
        });
        ex.execute(&[wait(10.0), wait(10.0)], &DefaultHooks);
        th.join().unwrap();
        assert!(t.elapsed() < Duration::from_secs(2), "took {:?}", t.elapsed());
        assert!(ex.is_cancelled());
        ex.rearm();
        assert!(!ex.is_cancelled());
        assert_eq!(ex.pending(), 0);
    }

    #[test]
    fn open_app_guards() {
        isolate();
        let ex = Executor::new(true);
        for bad in ["", "   ", "a/b", &"x".repeat(80)] {
            // must return without touching X or launching anything
            ex.open_app(bad);
        }
    }

    #[test]
    fn messaging_matches_class_or_name() {
        assert!(is_messaging(&AppInfo { name: "x".into(), class: "discord".into() }));
        assert!(is_messaging(&AppInfo { name: "Thunderbird".into(), class: "".into() }));
        assert!(!is_messaging(&AppInfo { name: "Calculator".into(), class: "gnome-calculator".into() }));
    }
}
