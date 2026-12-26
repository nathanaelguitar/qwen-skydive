//! Pure decision logic extracted from the Swift `AgentLoop` so every rule can be unit-tested
//! without a display, a model server or a thread. `agent.rs` gathers the inputs and acts on the
//! answers; nothing here touches I/O.

use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------------------------
// submitChecked
// ---------------------------------------------------------------------------------------------

/// What `submitChecked` has to look at (main.swift 1067–1172), in the order it looks at it.
#[derive(Clone, Debug, Default)]
pub struct SubmitInputs {
    /// The shared server address differs from the one this panel last showed.
    pub endpoint_changed_elsewhere: bool,
    /// The shared live flag differs from the one this panel last showed.
    pub live_changed_elsewhere: bool,
    /// The shared live flag now.
    pub live_now: bool,
    /// `Settings::endpoint_problem()`.
    pub endpoint_problem: Option<String>,
    /// `Settings::endpoint_confirmed()`.
    pub endpoint_confirmed: bool,
    /// A server check is already running for an earlier goal.
    pub verifying_server: bool,
    /// Settings (an ordinary window the model cannot see) is open.
    pub settings_open: bool,
    /// X can inject input (the Accessibility permission on the Mac).
    pub can_inject: bool,
    /// The Esc-twice kill switch works.
    pub kill_switch_healthy: bool,
}

/// The outcome of [`decide_submit`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SubmitDecision {
    /// Another copy moved the address: give the text back, show the panel, say so.
    EndpointChangedElsewhere,
    /// Another copy flipped preview/live: give the text back, show the panel, say so.
    LiveChangedElsewhere {
        /// The new mode.
        live: bool,
    },
    /// The saved address is unusable: say why and open Settings → Model.
    EndpointProblem(String),
    /// A check for an earlier goal is still running; the new text keeps nothing but its place.
    StillChecking,
    /// Check the server first (the same request as Test connection), then carry on.
    VerifyServerFirst,
    /// Settings is open and the run would be live.
    CloseSettings,
    /// Live but no input control on this display.
    NoInputControl,
    /// Live but Esc twice cannot stop the agent.
    NoKillSwitch,
    /// All clear: start the session.
    Start,
}

/// The gate order of `submitChecked`.
pub fn decide_submit(i: &SubmitInputs) -> SubmitDecision {
    if i.endpoint_changed_elsewhere {
        return SubmitDecision::EndpointChangedElsewhere;
    }
    if i.live_changed_elsewhere {
        return SubmitDecision::LiveChangedElsewhere { live: i.live_now };
    }
    if let Some(p) = &i.endpoint_problem {
        return SubmitDecision::EndpointProblem(p.clone());
    }
    if !i.endpoint_confirmed {
        return if i.verifying_server { SubmitDecision::StillChecking } else { SubmitDecision::VerifyServerFirst };
    }
    if i.live_now && i.settings_open {
        return SubmitDecision::CloseSettings;
    }
    if i.live_now && !i.can_inject {
        return SubmitDecision::NoInputControl;
    }
    if i.live_now && !i.kill_switch_healthy {
        return SubmitDecision::NoKillSwitch;
    }
    SubmitDecision::Start
}

/// What happens when the server check started by a submit comes back.
#[derive(Clone, Debug, Default)]
pub struct VerifyInputs {
    /// The generation counter changed while checking (Stop, Esc twice, panel closed).
    pub generation_changed: bool,
    /// `Err` text of `verify_server`, if any.
    pub problem: Option<String>,
    /// A run is already going.
    pub running: bool,
    /// The panel field now (trimmed).
    pub draft_now: String,
    /// The text that was submitted.
    pub text: String,
    /// Live was flipped during the check.
    pub live_changed: bool,
}

/// The outcome of [`decide_after_verify`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VerifyOutcome {
    /// Stopped while checking: keep the text (when the field is empty), say "Stopped.".
    Stopped {
        /// Put the task back into the empty field.
        restore: bool,
    },
    /// The server is not usable: say why and open Settings → Model.
    Problem(String),
    /// A run started meanwhile: nothing to do.
    Ignore,
    /// The user cleared the field: the goal is withdrawn.
    Withdrawn,
    /// The user kept typing: ask for another Return.
    Edited,
    /// Live was flipped meanwhile: ask for another Return.
    LiveChanged,
    /// Run the task.
    Go,
}

/// The branches after `Settings.shared.verifyServer()` (main.swift 1114–1145).
pub fn decide_after_verify(v: &VerifyInputs) -> VerifyOutcome {
    if v.generation_changed {
        return VerifyOutcome::Stopped { restore: v.draft_now.is_empty() };
    }
    if let Some(p) = &v.problem {
        return VerifyOutcome::Problem(p.clone());
    }
    if v.running {
        return VerifyOutcome::Ignore;
    }
    if v.draft_now.is_empty() {
        VerifyOutcome::Withdrawn
    } else if v.draft_now != v.text {
        VerifyOutcome::Edited
    } else if v.live_changed {
        VerifyOutcome::LiveChanged
    } else {
        VerifyOutcome::Go
    }
}

/// Copy for a flipped live flag.
pub fn live_changed_message(live: bool) -> &'static str {
    if live {
        "Live mode was turned on elsewhere. Press Return again to let me act."
    } else {
        "Live mode was turned off elsewhere. Press Return again to run in preview."
    }
}

// ---------------------------------------------------------------------------------------------
// settingsDrifted and the Settings.changed observer
// ---------------------------------------------------------------------------------------------

/// The saved settings next to what the running session was started with.
#[derive(Clone, Debug, Default)]
pub struct DriftInputs {
    /// Panel mode (a `--goal` run never drifts).
    pub panel_mode: bool,
    /// A session is running.
    pub running: bool,
    /// The session's conversation exists.
    pub session_ready: bool,
    /// The session was started live.
    pub config_live: bool,
    /// Saved live flag.
    pub settings_live: bool,
    /// Saved address (`None` when it is not a usable URL).
    pub settings_endpoint: Option<String>,
    /// The session's address.
    pub config_endpoint: String,
    /// `endpoint_problem()` is set.
    pub endpoint_problem: bool,
    /// `endpoint_confirmed()`.
    pub endpoint_confirmed: bool,
    /// Saved key, trimmed.
    pub settings_key: String,
    /// The session's key.
    pub config_key: Option<String>,
}

impl DriftInputs {
    /// The server (address, approval or key) moved away from the session's.
    pub fn server_changed(&self) -> bool {
        self.endpoint_problem
            || !self.endpoint_confirmed
            || self.settings_endpoint.as_deref() != Some(self.config_endpoint.as_str())
            || self.settings_key != self.config_key.clone().unwrap_or_default()
    }
}

/// `settingsDrifted()`: the shared preferences moved under a running session.
pub fn settings_drifted(i: &DriftInputs) -> bool {
    if !(i.panel_mode && i.running && i.session_ready) {
        return false;
    }
    (i.config_live && !i.settings_live) || i.server_changed()
}

/// Reason shown by [`settings_drifted`].
pub const DRIFT_REASON: &str = "The settings changed elsewhere, so I stopped. Start the task again.";
/// Reason shown when the Settings observer sees a server change during a run.
pub const SERVER_CHANGED_REASON: &str = "The server settings changed, so I stopped. Start the task again.";

// ---------------------------------------------------------------------------------------------
// captureStalled
// ---------------------------------------------------------------------------------------------

/// What to do about a stalled capture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StallAction {
    /// Nothing is wrong (or there is nothing to judge).
    None,
    /// Restart capture and drop the plan.
    Restart,
    /// Too many restarts in a row: end the run.
    Stop,
}

/// Counts restarts; the 4th stall in a row stops the run (`captureRestarts > 3`).
pub fn stall_step(captures_restarts: &mut u32, stalled: bool) -> StallAction {
    if !stalled {
        return StallAction::None;
    }
    *captures_restarts += 1;
    if *captures_restarts > 3 {
        StallAction::Stop
    } else {
        StallAction::Restart
    }
}

/// True when `last` (the newest frame/signal) is more than `limit` seconds before `reference`.
pub fn stalled_since(last: Option<Instant>, reference: Instant, limit: f64) -> bool {
    match last {
        Some(l) => reference.saturating_duration_since(l).as_secs_f64() > limit,
        None => false,
    }
}

/// Whether a capture restart proved capture healthy (so the restart counter may reset). `restart()`
/// grabs the first frame itself, synchronously, which says nothing about a hung worker thread: only
/// a frame the worker delivered afterwards (`frames_since_restart` >= 2) taken at or after
/// `restarted_at` counts. Without this a capture that hangs again after every restart reset the
/// counter each time and was restarted forever instead of stopping on the 4th stall.
pub fn restart_proved_healthy(frames_since_restart: u64, newest: Option<Instant>, restarted_at: Instant) -> bool {
    frames_since_restart >= 2 && newest.is_some_and(|n| n >= restarted_at)
}

/// Counter for plans refused because the screen kept changing; returns true when the run must stop.
pub fn stale_replan_step(count: &mut u32) -> bool {
    *count += 1;
    *count >= 3
}

/// Consecutive clip failures; returns true at the 6th (capture that never yields a clip ends the run).
pub fn clip_failure_step(count: &mut u32) -> bool {
    *count += 1;
    *count >= 6
}

/// Retries of the "wait for new pixels after an app switch" step; true after the 3rd retry.
pub fn stalled_switch_step(retries: &mut u32) -> bool {
    *retries += 1;
    *retries > 3
}

// ---------------------------------------------------------------------------------------------
// pause / takeover
// ---------------------------------------------------------------------------------------------

/// What a press of Pause/Resume did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PauseChange {
    /// Now paused: the plan in flight is dropped.
    Paused,
    /// Resumed: the model replans from the screen.
    Resumed,
}

/// `togglePause()`: only a running, not-yet-interrupted task can be paused.
pub fn toggle_pause(running: bool, interrupted: bool, paused: &mut bool) -> Option<PauseChange> {
    if !running || interrupted {
        return None;
    }
    *paused = !*paused;
    Some(if *paused { PauseChange::Paused } else { PauseChange::Resumed })
}

/// What `userTookOver` decided.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Takeover {
    /// Not a takeover (idle, preview, no countdown running).
    Ignore,
    /// Already inside the 1.5 s calm window.
    AlreadyPaused,
    /// Drop the plan and the batch now.
    Pause,
}

/// `userTookOver`: only the 3-second confirmation countdown reacts to the user's own input
/// (owner, 2026-12-18); everything else is ignored. A decision of [`Takeover::Pause`] has set
/// `paused_until` to now + 1.5 s.
pub fn takeover_step(running: bool, interrupted: bool, live: bool, countdown_active: bool, paused_until: &mut Option<Instant>, now: Instant) -> Takeover {
    if !(running && !interrupted && live && countdown_active) {
        return Takeover::Ignore;
    }
    let already = paused_until.is_some_and(|p| now < p);
    *paused_until = Some(now + Duration::from_millis(1500));
    if already {
        Takeover::AlreadyPaused
    } else {
        Takeover::Pause
    }
}

/// True while the 1.5 s calm window after a takeover is still running.
pub fn within_pause(paused_until: Option<Instant>, now: Instant) -> bool {
    paused_until.is_some_and(|p| now < p)
}

// ---------------------------------------------------------------------------------------------
// request failures and the countdown copy
// ---------------------------------------------------------------------------------------------

/// The message for the 3rd failed request in panel mode (main.swift 527–533).
pub fn request_failure_message(detail: &str, host: &str) -> String {
    if detail.starts_with("request to") {
        format!("I can’t reach the model server at {host}. Check that it’s running, then try again.")
    } else if detail.contains("did not return the JSON schema") {
        "I couldn’t get a clear answer from the model. Tell me what to do on your screen and try again.".to_string()
    } else {
        let short: String = detail.chars().take(140).collect();
        format!("The model server at {host} answered with an error: {short}. Check the model name and API key in Settings.")
    }
}

/// The bounded, flattened reason shown in the countdown (70 characters, no newlines).
pub fn countdown_reason(reason: &str) -> String {
    reason.replace('\n', " ").chars().take(70).collect()
}

/// The telemetry line: `1.2s • 34 tok` or `1.2s • tok n/a`.
pub fn latency_telemetry(latency_ms: u64, tokens: Option<u64>) -> String {
    let t = tokens.map(|t| format!("{t} tok")).unwrap_or_else(|| "tok n/a".into());
    format!("{:.1}s • {}", latency_ms as f64 / 1000.0, t)
}

// ---------------------------------------------------------------------------------------------
// the loop's own pacing
// ---------------------------------------------------------------------------------------------

/// Whether a front-app switch has to be waited out before planning (main.swift 426).
pub fn needs_front_wait(live: bool, dropped: bool, changed: Option<Instant>, handled: Option<Instant>) -> bool {
    live && (dropped || match (changed, handled) {
        (Some(c), Some(h)) => c > h,
        (Some(_), None) => true,
        _ => false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok() -> SubmitInputs {
        SubmitInputs { endpoint_confirmed: true, can_inject: true, kill_switch_healthy: true, ..Default::default() }
    }

    #[test]
    fn submit_happy_path_starts() {
        assert_eq!(decide_submit(&ok()), SubmitDecision::Start);
        let live = SubmitInputs { live_now: true, ..ok() };
        assert_eq!(decide_submit(&live), SubmitDecision::Start);
    }

    #[test]
    fn submit_gate_order() {
        let all_bad = SubmitInputs {
            endpoint_changed_elsewhere: true,
            live_changed_elsewhere: true,
            live_now: true,
            endpoint_problem: Some("bad".into()),
            endpoint_confirmed: false,
            settings_open: true,
            ..Default::default()
        };
        assert_eq!(decide_submit(&all_bad), SubmitDecision::EndpointChangedElsewhere);
        let s = SubmitInputs { endpoint_changed_elsewhere: false, ..all_bad.clone() };
        assert_eq!(decide_submit(&s), SubmitDecision::LiveChangedElsewhere { live: true });
        let s = SubmitInputs { live_changed_elsewhere: false, ..s };
        assert_eq!(decide_submit(&s), SubmitDecision::EndpointProblem("bad".into()));
        let s = SubmitInputs { endpoint_problem: None, ..s };
        assert_eq!(decide_submit(&s), SubmitDecision::VerifyServerFirst);
        let s = SubmitInputs { verifying_server: true, ..s };
        assert_eq!(decide_submit(&s), SubmitDecision::StillChecking);
        let s = SubmitInputs { endpoint_confirmed: true, ..s };
        assert_eq!(decide_submit(&s), SubmitDecision::CloseSettings);
        let s = SubmitInputs { settings_open: false, ..s };
        assert_eq!(decide_submit(&s), SubmitDecision::NoInputControl);
        let s = SubmitInputs { can_inject: true, ..s };
        assert_eq!(decide_submit(&s), SubmitDecision::NoKillSwitch);
    }

    #[test]
    fn preview_ignores_live_only_gates() {
        let s = SubmitInputs { live_now: false, settings_open: true, can_inject: false, kill_switch_healthy: false, endpoint_confirmed: true, ..Default::default() };
        assert_eq!(decide_submit(&s), SubmitDecision::Start);
    }

    #[test]
    fn verify_outcomes() {
        let base = VerifyInputs { draft_now: "do it".into(), text: "do it".into(), ..Default::default() };
        assert_eq!(decide_after_verify(&base), VerifyOutcome::Go);
        assert_eq!(decide_after_verify(&VerifyInputs { generation_changed: true, draft_now: String::new(), ..base.clone() }), VerifyOutcome::Stopped { restore: true });
        assert_eq!(decide_after_verify(&VerifyInputs { generation_changed: true, ..base.clone() }), VerifyOutcome::Stopped { restore: false });
        assert_eq!(decide_after_verify(&VerifyInputs { problem: Some("x".into()), ..base.clone() }), VerifyOutcome::Problem("x".into()));
        assert_eq!(decide_after_verify(&VerifyInputs { running: true, ..base.clone() }), VerifyOutcome::Ignore);
        assert_eq!(decide_after_verify(&VerifyInputs { draft_now: String::new(), ..base.clone() }), VerifyOutcome::Withdrawn);
        assert_eq!(decide_after_verify(&VerifyInputs { draft_now: "do it now".into(), ..base.clone() }), VerifyOutcome::Edited);
        assert_eq!(decide_after_verify(&VerifyInputs { live_changed: true, ..base }), VerifyOutcome::LiveChanged);
    }

    fn drift_base() -> DriftInputs {
        DriftInputs {
            panel_mode: true,
            running: true,
            session_ready: true,
            config_live: true,
            settings_live: true,
            settings_endpoint: Some("http://h/v1/chat/completions".into()),
            config_endpoint: "http://h/v1/chat/completions".into(),
            endpoint_confirmed: true,
            settings_key: String::new(),
            config_key: None,
            ..Default::default()
        }
    }

    #[test]
    fn no_drift_when_equal() {
        assert!(!settings_drifted(&drift_base()));
    }

    #[test]
    fn drift_rules() {
        let b = drift_base();
        assert!(settings_drifted(&DriftInputs { settings_live: false, ..b.clone() }), "live turned off");
        assert!(!settings_drifted(&DriftInputs { config_live: false, settings_live: true, ..b.clone() }), "preview run stays preview");
        assert!(settings_drifted(&DriftInputs { settings_endpoint: Some("http://other/v1/chat/completions".into()), ..b.clone() }));
        assert!(settings_drifted(&DriftInputs { settings_endpoint: None, ..b.clone() }));
        assert!(settings_drifted(&DriftInputs { endpoint_problem: true, ..b.clone() }));
        assert!(settings_drifted(&DriftInputs { endpoint_confirmed: false, ..b.clone() }));
        assert!(settings_drifted(&DriftInputs { settings_key: "new".into(), ..b.clone() }));
        assert!(!settings_drifted(&DriftInputs { settings_key: String::new(), config_key: Some(String::new()), ..b.clone() }));
        assert!(settings_drifted(&DriftInputs { config_key: Some("old".into()), ..b }));
    }

    #[test]
    fn drift_only_in_panel_mode_with_a_ready_session() {
        let b = DriftInputs { settings_live: false, ..drift_base() };
        assert!(settings_drifted(&b));
        assert!(!settings_drifted(&DriftInputs { panel_mode: false, ..b.clone() }));
        assert!(!settings_drifted(&DriftInputs { running: false, ..b.clone() }));
        assert!(!settings_drifted(&DriftInputs { session_ready: false, ..b }));
    }

    #[test]
    fn stall_counts_restarts_then_stops() {
        let mut n = 0;
        assert_eq!(stall_step(&mut n, false), StallAction::None);
        assert_eq!(n, 0);
        assert_eq!(stall_step(&mut n, true), StallAction::Restart);
        assert_eq!(stall_step(&mut n, true), StallAction::Restart);
        assert_eq!(stall_step(&mut n, true), StallAction::Restart);
        assert_eq!(stall_step(&mut n, true), StallAction::Stop);
    }

    #[test]
    fn restart_is_healthy_only_when_the_worker_delivered_a_frame() {
        let t = Instant::now();
        let later = t + Duration::from_millis(300);
        // the synchronous first frame of restart() alone (frames == 1) proves nothing
        assert!(!restart_proved_healthy(1, Some(later), t));
        assert!(!restart_proved_healthy(0, None, t));
        // a worker frame after the restart does
        assert!(restart_proved_healthy(2, Some(later), t));
        // a frame from before the restart does not
        assert!(!restart_proved_healthy(5, Some(t), later));
    }

    #[test]
    fn stalled_since_needs_a_frame_and_30s() {
        let now = Instant::now();
        assert!(!stalled_since(None, now, 30.0));
        let later = now + Duration::from_secs(31);
        assert!(stalled_since(Some(now), later, 30.0));
        assert!(!stalled_since(Some(now), now + Duration::from_secs(30), 30.0));
        assert!(!stalled_since(Some(later), now, 30.0), "a frame after the reference is not a stall");
    }

    #[test]
    fn replan_and_clip_caps() {
        let mut s = 0;
        assert!(!stale_replan_step(&mut s));
        assert!(!stale_replan_step(&mut s));
        assert!(stale_replan_step(&mut s));
        let mut c = 0;
        for _ in 0..5 {
            assert!(!clip_failure_step(&mut c));
        }
        assert!(clip_failure_step(&mut c));
        let mut r = 0;
        assert!(!stalled_switch_step(&mut r) && !stalled_switch_step(&mut r) && !stalled_switch_step(&mut r));
        assert!(stalled_switch_step(&mut r));
    }

    #[test]
    fn pause_state_machine() {
        let mut p = false;
        assert_eq!(toggle_pause(false, false, &mut p), None, "idle");
        assert_eq!(toggle_pause(true, true, &mut p), None, "interrupted");
        assert!(!p);
        assert_eq!(toggle_pause(true, false, &mut p), Some(PauseChange::Paused));
        assert!(p);
        assert_eq!(toggle_pause(true, false, &mut p), Some(PauseChange::Resumed));
        assert!(!p);
    }

    #[test]
    fn takeover_only_during_a_live_countdown() {
        let now = Instant::now();
        let mut until = None;
        assert_eq!(takeover_step(true, false, true, false, &mut until, now), Takeover::Ignore, "no countdown");
        assert_eq!(takeover_step(true, false, false, true, &mut until, now), Takeover::Ignore, "preview");
        assert_eq!(takeover_step(false, false, true, true, &mut until, now), Takeover::Ignore, "idle");
        assert_eq!(takeover_step(true, true, true, true, &mut until, now), Takeover::Ignore, "interrupted");
        assert!(until.is_none());
        assert_eq!(takeover_step(true, false, true, true, &mut until, now), Takeover::Pause);
        assert!(within_pause(until, now + Duration::from_millis(1400)));
        assert!(!within_pause(until, now + Duration::from_millis(1600)));
        assert_eq!(takeover_step(true, false, true, true, &mut until, now + Duration::from_millis(500)), Takeover::AlreadyPaused);
        assert_eq!(takeover_step(true, false, true, true, &mut until, now + Duration::from_secs(5)), Takeover::Pause);
    }

    #[test]
    fn failure_messages() {
        assert!(request_failure_message("request to h: refused", "h").starts_with("I can’t reach the model server at h."));
        assert!(request_failure_message("model did not return the JSON schema: x", "h").starts_with("I couldn’t get a clear answer"));
        let m = request_failure_message(&"e".repeat(300), "h");
        assert!(m.starts_with("The model server at h answered with an error: ") && m.ends_with(". Check the model name and API key in Settings."));
        assert_eq!(m.matches('e').count() > 140, true);
        assert!(!m.contains(&"e".repeat(141)));
    }

    #[test]
    fn countdown_text() {
        assert_eq!(countdown_reason("Send\nit"), "Send it");
        assert_eq!(countdown_reason(&"x".repeat(100)).chars().count(), 70);
    }

    #[test]
    fn telemetry_format() {
        assert_eq!(latency_telemetry(1234, Some(34)), "1.2s • 34 tok");
        assert_eq!(latency_telemetry(500, None), "0.5s • tok n/a");
    }

    #[test]
    fn front_wait_rules() {
        let t = Instant::now();
        assert!(!needs_front_wait(false, true, Some(t), None), "dry run never waits");
        assert!(needs_front_wait(true, true, None, None));
        assert!(needs_front_wait(true, false, Some(t), None));
        assert!(needs_front_wait(true, false, Some(t + Duration::from_secs(1)), Some(t)));
        assert!(!needs_front_wait(true, false, Some(t), Some(t)));
        assert!(!needs_front_wait(true, false, None, None));
    }

    #[test]
    fn live_messages_differ() {
        assert!(live_changed_message(true).contains("on elsewhere"));
        assert!(live_changed_message(false).contains("off elsewhere"));
    }
}
