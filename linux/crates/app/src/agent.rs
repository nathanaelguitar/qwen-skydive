//! The agent loop and the app shell: port of `AgentLoop` (main.swift 169–1428).
//!
//! Threading: the UI owns the main thread (`skydive_ui::run`); events from it, the shortcut, the
//! kill switch, the input monitor, the settings observer and the voice thread call methods on
//! [`App`] from their own threads; each session (one goal) runs on its own thread, doing the
//! blocking capture / model request / action execution. Shared state lives in one mutex that is
//! never held across a blocking call; cancelling uses the client's cancel handle and the
//! executor's flag.

use crate::cli::CliOptions;
use crate::logic::{self, *};
use crate::voice::{Failure, Voice, VoiceDeps};
use skydive_capture::{DisplayInfo, Recorder};
use skydive_core::actionlog;
use skydive_core::client::{BasaltClient, CancelHandle, ClientError};
use skydive_core::repeat_guard::{RepeatGuard, RepeatVerdict};
use skydive_core::settings::Settings;
use skydive_core::{AgentAction, Config, Status};
use skydive_input::{desktop, permissions, DefaultHooks, ExecHooks, Executor, GlobalHotkey, InputMonitor, KillSwitch};
use skydive_input::AppInfo;
use skydive_ui::{UiCommand, UiEvent};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const TICK: Duration = Duration::from_millis(100);

/// The state of the app and of the current run (Swift's private vars of `AgentLoop`).
struct State {
    config: Config,
    client: Arc<BasaltClient>,
    cancel: CancelHandle,
    executor: Executor,
    recorder: Option<Arc<Recorder>>,
    running: bool,
    interrupted: bool,
    last_status: String,
    latency_telemetry: Option<String>,
    paused_until: Option<Instant>,
    stop_reason: Option<String>,
    failed_requests: u32,
    /// Bumped whenever the user takes over; a reply planned before that is dropped.
    plan_epoch: u64,
    session_ready: bool,
    pending_steering: Vec<String>,
    submitted_live: bool,
    submitted_endpoint: Option<String>,
    observed_live: bool,
    observed_endpoint: Option<String>,
    planned_front: String,
    planned_at: Instant,
    planned_interruptions: u64,
    clip_failures: u32,
    verifying_server: bool,
    verify_generation: u64,
    restarting_capture: bool,
    restart_task: Option<JoinHandle<()>>,
    capture_plan_invalid: bool,
    capture_restarts: u32,
    stale_replans: u32,
    planned_changes: u64,
    front_dropped_at: Option<Instant>,
    front_handled_at: Option<Instant>,
    stalled_switch_retries: u32,
    front_changed_at: Option<Instant>,
    /// Identity (WM_CLASS) of the app in front as last observed.
    front_seen: Option<String>,
    current_goal: String,
    user_paused: bool,
    run_display: Option<DisplayInfo>,
    repeat: RepeatGuard,
    /// Batches that really ran this run, whether the done check was asked, typed-text counts.
    ran_batches: usize,
    done_checked: bool,
    typed_counts: std::collections::HashMap<String, usize>,
    /// A batch is executing (Swift `currentActions != nil`).
    actions_running: bool,
    /// Set whenever the running batch is cancelled; read by the countdown (Swift `Task.isCancelled`).
    batch_cancelled: bool,
    /// Rings held back until the first live action has passed its screen check.
    pending_rings: Option<Rings>,
    rings_visible: bool,
    last_message: String,
    session_thread: Option<JoinHandle<()>>,
}

#[derive(Clone)]
struct Rings {
    status: String,
    points: Vec<[f64; 2]>,
    telemetry: String,
    message: String,
}

/// The application: owns the run state and everything it talks to.
pub struct App {
    panel_mode: bool,
    ui_tx: Mutex<Sender<UiCommand>>,
    st: Mutex<State>,
    voice: OnceLock<Voice>,
    kill: Mutex<Option<KillSwitch>>,
    kill_switch_on: AtomicBool,
    monitor: Mutex<Option<InputMonitor>>,
    hotkey: Mutex<Option<GlobalHotkey>>,
    /// The 3 s countdown is showing (read by the input monitor on every event: no mutex).
    countdown_active: AtomicBool,
    mic_on: AtomicBool,
    /// Weak self for callbacks created after construction.
    me: OnceLock<std::sync::Weak<App>>,
}

struct Hooks {
    app: Arc<App>,
}

impl ExecHooks for Hooks {
    fn may_continue(&self, follows_own_input: bool, after_confirm: bool, point: Option<[f64; 2]>) -> bool {
        self.app.may_continue(follows_own_input, after_confirm, point)
    }
    fn confirm(&self, reason: &str) -> bool {
        self.app.confirm_countdown(reason)
    }
    fn front_app(&self) -> Option<AppInfo> {
        DefaultHooks.front_app()
    }
}

/// Our own windows (panel, HUD, settings): never counted as "the app in front".
fn is_own_class(class: &str) -> bool {
    let c = class.to_ascii_lowercase();
    c == "skydive" || c == "qwen-skydive" || c == "qwen_skydive"
}

/// The `stt_command` setting (settings.json in the settings directory).
pub fn stt_command_from(dir: &std::path::Path) -> String {
    std::fs::read(dir.join("settings.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .and_then(|v| v.get("stt_command").and_then(|s| s.as_str()).map(str::to_string))
        .unwrap_or_default()
}

fn settings() -> &'static Settings {
    Settings::shared()
}

fn lt(frame: Option<Instant>, anchor: Instant) -> bool {
    frame.map_or(true, |f| f < anchor)
}

enum LoopEnd {
    /// The session already concluded (done / need_input / failed requests / repeat stop).
    Concluded,
    /// The loop ended on its own (stop, interrupt, stop reason).
    Broke,
}

impl App {
    /// Builds the app. `options.goal` empty means panel mode.
    pub fn new(options: CliOptions, ui_tx: Sender<UiCommand>) -> Arc<App> {
        let panel_mode = options.goal.is_empty();
        let config = if panel_mode {
            settings().make_config("")
        } else {
            Config {
                endpoint: options.endpoint.clone(),
                api_key: options.api_key.clone(),
                model: options.model.clone(),
                goal: options.goal.clone(),
                fps: options.fps,
                reasoning: options.reasoning,
                live: options.live,
                ..Config::default()
            }
        };
        let client = Arc::new(BasaltClient::new(config.clone()));
        let st = State {
            cancel: client.cancel_handle(),
            client,
            executor: Executor::new(config.live),
            config,
            recorder: None,
            running: false,
            interrupted: false,
            last_status: "acting".into(),
            latency_telemetry: None,
            paused_until: None,
            stop_reason: None,
            failed_requests: 0,
            plan_epoch: 0,
            session_ready: false,
            pending_steering: Vec::new(),
            submitted_live: false,
            submitted_endpoint: None,
            observed_live: settings().live(),
            observed_endpoint: settings().endpoint_url(),
            planned_front: String::new(),
            planned_at: Instant::now(),
            planned_interruptions: 0,
            clip_failures: 0,
            verifying_server: false,
            verify_generation: 0,
            restarting_capture: false,
            restart_task: None,
            capture_plan_invalid: false,
            capture_restarts: 0,
            stale_replans: 0,
            planned_changes: 0,
            front_dropped_at: None,
            front_handled_at: None,
            stalled_switch_retries: 0,
            front_changed_at: None,
            front_seen: None,
            current_goal: options.goal.clone(),
            user_paused: false,
            run_display: None,
            repeat: RepeatGuard::new(),
            ran_batches: 0,
            done_checked: false,
            typed_counts: Default::default(),
            actions_running: false,
            batch_cancelled: false,
            pending_rings: None,
            rings_visible: false,
            last_message: String::new(),
            session_thread: None,
        };
        let app = Arc::new(App {
            panel_mode,
            ui_tx: Mutex::new(ui_tx),
            st: Mutex::new(st),
            voice: OnceLock::new(),
            kill: Mutex::new(None),
            kill_switch_on: AtomicBool::new(false),
            monitor: Mutex::new(None),
            hotkey: Mutex::new(None),
            countdown_active: AtomicBool::new(false),
            mic_on: AtomicBool::new(false),
            me: OnceLock::new(),
        });
        let _ = app.me.set(Arc::downgrade(&app));
        if options.voice || panel_mode {
            let (w1, w2) = (Arc::downgrade(&app), Arc::downgrade(&app));
            let dir = settings().dir().to_path_buf();
            let deps = VoiceDeps::real(Arc::new(move || stt_command_from(&dir)));
            let voice = Voice::new(
                deps,
                Box::new(move |phrase, token| {
                    if let Some(a) = w1.upgrade() {
                        a.heard(&phrase, token);
                    }
                }),
                Box::new(move |f| {
                    if let Some(a) = w2.upgrade() {
                        a.voice_failed(f);
                    }
                }),
            );
            let _ = app.voice.set(voice);
        }
        app
    }

    fn s(&self) -> MutexGuard<'_, State> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn ui(&self, c: UiCommand) {
        let _ = self.ui_tx.lock().unwrap_or_else(|e| e.into_inner()).send(c);
    }

    fn arc(&self) -> Arc<App> {
        self.me.get().and_then(|w| w.upgrade()).expect("app alive")
    }

    /// Whether this is panel (app) mode rather than a one-shot `--goal` run.
    pub fn is_panel_mode(&self) -> bool {
        self.panel_mode
    }

    /// Keeps the panel's dot and placeholder in step with what the HUD shows.
    fn present(&self, status: &str, points: Vec<[f64; 2]>, telemetry: &str, message: &str, seconds: f64) {
        self.ui(UiCommand::Present { status: status.into(), points, telemetry: telemetry.into(), message: message.into(), seconds });
    }

    fn present_msg(&self, status: &str, message: &str, seconds: f64) {
        self.present(status, vec![], "", message, seconds);
    }

    fn voice_stop(&self) {
        if let Some(v) = self.voice.get() {
            v.stop();
        }
    }

    fn set_mic_off(&self) {
        self.voice_stop();
        self.mic_on.store(false, Ordering::SeqCst);
        self.ui(UiCommand::SetMic(false));
    }

    // ---------------------------------------------------------------------------------------
    // startup
    // ---------------------------------------------------------------------------------------

    fn kill_switch_healthy(&self) -> bool {
        self.kill_switch_on.load(Ordering::SeqCst) && self.kill.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|k| k.healthy())
    }

    fn start_kill_switch(&self) {
        let weak = self.me.get().cloned();
        let ks = KillSwitch::start(Box::new(move || {
            if let Some(a) = weak.as_ref().and_then(|w| w.upgrade()) {
                a.interrupt();
            }
        }));
        *self.kill.lock().unwrap_or_else(|e| e.into_inner()) = Some(ks);
    }

    /// Esc-twice is armed only once the raw-event connection is up; give it a moment.
    fn wait_kill_switch(&self, secs: f64) -> bool {
        let end = Instant::now() + Duration::from_secs_f64(secs);
        loop {
            let ok = self.kill.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|k| k.healthy());
            if ok || Instant::now() >= end {
                return ok;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Moving the physical mouse or typing is the user taking over: only the 3 s countdown reacts.
    fn install_takeover_monitor(&self) {
        let weak = self.me.get().cloned();
        let m = InputMonitor::start(Box::new(move || {
            let Some(a) = weak.as_ref().and_then(|w| w.upgrade()) else { return };
            if !a.countdown_active.load(Ordering::Relaxed) {
                return;
            }
            a.user_took_over();
        }));
        *self.monitor.lock().unwrap_or_else(|e| e.into_inner()) = Some(m);
    }

    /// Prints the banner and wires everything for panel mode, or begins the single session of a
    /// `--goal` run (main.swift `run()`). Returns the exit code when the run must end right away.
    pub fn start(self: &Arc<Self>) -> Option<i32> {
        let (live, endpoint, model, goal) = {
            let s = self.s();
            (s.config.live, s.config.endpoint.clone(), s.config.model.clone(), s.config.goal.clone())
        };
        let mode = if live { "LIVE" } else { "DRY-RUN (pass --live to act)" };
        if self.panel_mode {
            println!("skydive: panel mode — {mode}");
        } else {
            println!("skydive: goal \"{goal}\" — {mode}");
        }
        println!("skydive: endpoint {endpoint} model {model}");
        let me = self.clone();
        std::thread::Builder::new().name("skydive-monitor".into()).spawn(move || me.monitor_loop()).ok();

        if self.panel_mode {
            self.set_up_panel_mode();
            return None;
        }
        self.start_kill_switch();
        let installed = permissions::check_input().can_monitor() && self.wait_kill_switch(3.0);
        if !installed {
            if live {
                // Acting without a working stop button is not allowed. Dry run is still useful.
                eprintln!(
                    "skydive: refusing to run --live without the double-Esc kill switch.\nThe X server must provide XInput2 (and DISPLAY must be set);\nor run without --live to preview the plan.\n"
                );
                return Some(2);
            }
            println!("skydive: kill switch unavailable (no XInput2 on this display). Dry run continues.");
        }
        if live && !permissions::check_input().can_inject() {
            eprintln!("skydive: --live needs the XTEST extension to post events.");
            return Some(2);
        }
        self.kill_switch_on.store(installed, Ordering::SeqCst);
        if live {
            self.install_takeover_monitor();
        }
        {
            // The Swift CLI path never records the display it started on, so its display-change
            // stop could not fire; record it here.
            let mut s = self.s();
            s.running = true;
            s.interrupted = false;
            s.run_display = Some(skydive_capture::main_display());
        }
        self.spawn_session(None);
        None
    }

    fn set_up_panel_mode(self: &Arc<Self>) {
        self.start_kill_switch();
        self.kill_switch_on.store(true, Ordering::SeqCst);
        // The shortcut shows the panel, or stops a running session.
        let weak = Arc::downgrade(self);
        let hk = GlobalHotkey::start(
            settings().hotkey(),
            Box::new(move || {
                if let Some(a) = weak.upgrade() {
                    a.hotkey();
                }
            }),
        );
        if !hk.healthy() {
            eprintln!("skydive: shortcut {} is not available: {}", settings().hotkey().label(), hk.last_error().unwrap_or_else(|| "unknown".into()));
        }
        *self.hotkey.lock().unwrap_or_else(|e| e.into_inner()) = Some(hk);
        self.install_takeover_monitor();
        let weak = Arc::downgrade(self);
        settings().on_change(Box::new(move || {
            if let Some(a) = weak.upgrade() {
                a.settings_changed();
            }
        }));
        if !settings().onboarded() || !permissions::check_input().can_inject() {
            self.ui(UiCommand::ShowSettings { pane: None });
        }
        println!("skydive: panel ready — type or talk a task. {} shows/hides it, Esc twice stops.", settings().hotkey().label());
    }

    /// Polls what Swift gets from notifications: the app in front (activation notices) and the
    /// main display (screen-parameters notices, which stop a run only when it really changed).
    fn monitor_loop(self: Arc<Self>) {
        let mut tick = 0u64;
        loop {
            std::thread::sleep(Duration::from_millis(200));
            tick += 1;
            self.observe_front();
            if tick % 5 == 0 {
                self.check_display();
            }
        }
    }

    /// Reads the app in front and records when it changed (Swift `frontChangedAt`). Our own
    /// windows keep the previous identity: the panel is not "another app".
    fn observe_front(&self) -> String {
        let class = desktop::frontmost_app().map(|a| a.class).unwrap_or_default();
        let mut s = self.s();
        if !is_own_class(&class) && s.front_seen.as_deref() != Some(class.as_str()) {
            // The first observation is a baseline, not a switch.
            if s.front_seen.is_some() {
                s.front_changed_at = Some(Instant::now());
            }
            s.front_seen = Some(class);
        }
        s.front_seen.clone().unwrap_or_default()
    }

    fn check_display(&self) {
        let start = {
            let s = self.s();
            if !s.running {
                return;
            }
            match s.run_display.clone() {
                Some(d) => d,
                None => return,
            }
        };
        if skydive_capture::display_changed_since(&start) {
            actionlog::note("DISPLAY changed: main display id/bounds differ from the run's start");
            let mut s = self.s();
            s.stop_reason = Some(if self.panel_mode { "The main display changed, so I stopped. Start the task again." } else { "The main display changed, so I stopped." }.into());
            drop(s);
            self.interrupt();
        }
    }

    // ---------------------------------------------------------------------------------------
    // UI events
    // ---------------------------------------------------------------------------------------

    /// Entry point for everything the UI reports.
    pub fn handle_ui_event(self: &Arc<Self>, ev: UiEvent) {
        match ev {
            UiEvent::Submit(text) => self.submit(&text),
            UiEvent::Stop => self.interrupt(),
            UiEvent::TogglePause => self.toggle_pause(),
            UiEvent::Mic(on) => self.mic_toggled(on),
            UiEvent::ShowSettings => {
                self.show_setup(None);
            }
            UiEvent::Dismissed => {
                // Closing the panel withdraws a goal that is still waiting on the server check.
                let mut s = self.s();
                if s.verifying_server {
                    s.verify_generation += 1;
                }
            }
            UiEvent::CountdownCancelled => {} // the same click also sent Stop or TogglePause
            UiEvent::Quit => {
                self.interrupt();
                self.ui(UiCommand::Quit);
            }
            UiEvent::SettingsChanged => self.settings_changed(),
        }
    }

    fn mic_toggled(self: &Arc<Self>, on: bool) {
        self.mic_on.store(on, Ordering::SeqCst);
        if let Some(v) = self.voice.get() {
            if on {
                v.start();
            } else {
                v.stop();
            }
        }
    }

    fn voice_failed(&self, f: Failure) {
        self.mic_on.store(false, Ordering::SeqCst);
        self.ui(UiCommand::SetMic(false));
        if self.panel_mode {
            self.present_msg("need_input", &f.panel_message(), 8.0);
        }
    }

    fn hotkey(&self) {
        if self.s().running {
            self.interrupt();
        } else {
            self.ui(UiCommand::Toggle);
        }
    }

    /// Every way of opening Settings stops a live run first: the model cannot see this app's
    /// windows, so the agent must never be able to click while Settings is open.
    fn show_setup(&self, pane: Option<&str>) {
        let live_run = {
            let s = self.s();
            s.running && s.config.live
        };
        if live_run {
            self.interrupt();
        }
        self.ui(UiCommand::ShowSettings { pane: pane.map(str::to_string) });
    }

    /// `Settings.changed` observer.
    fn settings_changed(&self) {
        let st = settings();
        if let Some(h) = self.hotkey.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            h.set_choice(st.hotkey());
        }
        let live_now = st.live();
        let url_now = st.endpoint_url();
        let (running, config_live, ready, drift, observed_live, observed_endpoint) = {
            let s = self.s();
            (s.running, s.config.live, s.session_ready, self.drift_inputs(&s), s.observed_live, s.observed_endpoint.clone())
        };
        // Turning live off must stop a live run, not just relabel it.
        if running && config_live && !live_now {
            self.interrupt();
        }
        // Screen clips must never keep flowing to a server the user just replaced.
        if running && ready && drift.server_changed() {
            self.s().stop_reason = Some(SERVER_CHANGED_REASON.into());
            self.interrupt();
        }
        // Switching preview/live while the mic is listening idle would let a phrase spoken under
        // the old mode start a task under the new one; a task typed under the old mode must not
        // run under the new one.
        if !running && live_now != observed_live {
            self.set_mic_off();
            self.ui(UiCommand::SetText(String::new()));
        }
        // A phrase spoken for the old server must not start work on a new one.
        if !running && url_now != observed_endpoint {
            self.set_mic_off();
            self.ui(UiCommand::SetText(String::new()));
        }
        let mut s = self.s();
        s.observed_endpoint = url_now;
        s.observed_live = live_now;
        let shown = if s.running { s.config.live } else { live_now };
        drop(s);
        self.ui(UiCommand::SetLive(shown));
    }

    fn drift_inputs(&self, s: &State) -> DriftInputs {
        let st = settings();
        DriftInputs {
            panel_mode: self.panel_mode,
            running: s.running,
            session_ready: s.session_ready,
            config_live: s.config.live,
            settings_live: st.live(),
            settings_endpoint: st.endpoint_url(),
            config_endpoint: s.config.endpoint.clone(),
            endpoint_problem: st.endpoint_problem().is_some(),
            endpoint_confirmed: st.endpoint_confirmed(),
            settings_key: st.api_key().trim().to_string(),
            config_key: s.config.api_key.clone(),
        }
    }

    // ---------------------------------------------------------------------------------------
    // submit
    // ---------------------------------------------------------------------------------------

    /// Typed or spoken text from the panel: starts a session when idle, steers the running one
    /// otherwise.
    pub fn submit(self: &Arc<Self>, text: &str) {
        let was_running = self.s().running;
        self.submit_checked(text);
        // A task refused before it started (setup missing, Settings open…) must not leave the
        // mic listening, or later chatter could start one.
        if !was_running && !self.s().running {
            self.set_mic_off();
        }
    }

    fn restore_draft(&self, text: &str) {
        self.ui(UiCommand::RestoreDraft(text.to_string()));
    }

    fn submit_checked(self: &Arc<Self>, text: &str) {
        if self.s().running {
            self.inject_steering(text);
            return;
        }
        if !self.panel_mode {
            return;
        }
        let started = self.submit_gate(text);
        // Any rejection gives the typed task back instead of losing it.
        if !started && !self.s().running {
            self.restore_draft(text);
        }
    }

    /// Returns `started` (Swift's local of the same name).
    fn submit_gate(self: &Arc<Self>, text: &str) -> bool {
        let st = settings();
        let live_now = st.live();
        let url_now = st.endpoint_url();
        let (observed_endpoint, observed_live, verifying) = {
            let s = self.s();
            (s.observed_endpoint.clone(), s.observed_live, s.verifying_server)
        };
        let inputs = SubmitInputs {
            endpoint_changed_elsewhere: url_now != observed_endpoint,
            live_changed_elsewhere: live_now != observed_live,
            live_now,
            endpoint_problem: st.endpoint_problem(),
            endpoint_confirmed: st.endpoint_confirmed(),
            verifying_server: verifying,
            settings_open: skydive_ui::shared::settings_open(),
            can_inject: !live_now || permissions::check_input().can_inject(),
            kill_switch_healthy: self.kill_switch_healthy(),
        };
        match decide_submit(&inputs) {
            SubmitDecision::EndpointChangedElsewhere => {
                self.s().observed_endpoint = url_now;
                self.restore_draft(text);
                self.ui(UiCommand::Show);
                self.present_msg("need_input", "The server address was changed elsewhere. Check Settings → Model, then press Return again.", 6.0);
                false
            }
            SubmitDecision::LiveChangedElsewhere { live } => {
                self.s().observed_live = live;
                self.ui(UiCommand::SetLive(live));
                self.restore_draft(text);
                self.ui(UiCommand::Show);
                self.present_msg("need_input", live_changed_message(live), 6.0);
                false
            }
            SubmitDecision::EndpointProblem(p) => {
                self.present_msg("need_input", &p, 6.0);
                self.show_setup(Some("model"));
                false
            }
            SubmitDecision::StillChecking => {
                // The goal already waiting keeps its place; a second phrase must not replace it.
                // A typed second Return empties the field first: give that text back, so the
                // user's latest words are never lost (a non-empty field is left alone).
                if skydive_ui::shared::draft().is_empty() {
                    self.restore_draft(text);
                }
                self.present_msg("starting", "Still checking the model server…", 3.0);
                true
            }
            SubmitDecision::VerifyServerFirst => {
                self.begin_verify(text, live_now);
                false
            }
            SubmitDecision::CloseSettings => {
                self.present_msg("need_input", "Close Settings first, then I can act on your screen.", 6.0);
                false
            }
            SubmitDecision::NoInputControl => {
                let why = permissions::check_input().problems.first().cloned().unwrap_or_default();
                self.present_msg("need_input", &format!("I can’t click or type on this display. {why}"), 6.0);
                self.show_setup(None);
                false
            }
            SubmitDecision::NoKillSwitch => {
                self.present_msg("need_input", "Esc twice can’t stop me on this display (no XInput2 key events), so I won’t act. Try again once that works.", 6.0);
                self.show_setup(None);
                false
            }
            SubmitDecision::Start => {
                self.start_session(text);
                true
            }
        }
    }

    /// Checks the server for the user (the same request as Test connection, no screen content),
    /// then carries on with their goal; only a real problem opens Settings.
    fn begin_verify(self: &Arc<Self>, text: &str, live_at_start: bool) {
        let generation = {
            let mut s = self.s();
            s.verifying_server = true;
            s.verify_generation
        };
        self.present_msg("starting", "Checking the model server…", 6.0);
        let me = self.clone();
        let text = text.to_string();
        std::thread::Builder::new()
            .name("skydive-verify".into())
            .spawn(move || {
                let problem = settings().verify_server().err();
                let generation_changed = {
                    let mut s = me.s();
                    s.verifying_server = false;
                    generation != s.verify_generation
                };
                let draft_now = skydive_ui::shared::draft();
                let live_now = settings().live();
                let outcome = decide_after_verify(&VerifyInputs {
                    generation_changed,
                    problem,
                    running: me.s().running,
                    draft_now,
                    text: text.clone(),
                    live_changed: live_now != live_at_start,
                });
                match outcome {
                    VerifyOutcome::Stopped { restore } => {
                        if restore {
                            me.restore_draft(&text);
                        }
                        me.present_msg("need_input", "Stopped.", 3.0);
                    }
                    VerifyOutcome::Problem(p) => {
                        // The field already holds the task (the user's edits, if any, are theirs to keep).
                        me.present_msg("need_input", &p, 8.0);
                        me.show_setup(Some("model"));
                    }
                    VerifyOutcome::Ignore | VerifyOutcome::Withdrawn => {
                        me.s().observed_endpoint = settings().endpoint_url();
                    }
                    VerifyOutcome::Edited => {
                        me.s().observed_endpoint = settings().endpoint_url();
                        me.present_msg("need_input", "Server confirmed. Press Return to run your edited task.", 6.0);
                    }
                    VerifyOutcome::LiveChanged => {
                        {
                            let mut s = me.s();
                            s.observed_endpoint = settings().endpoint_url();
                            s.observed_live = live_now;
                        }
                        me.ui(UiCommand::SetLive(live_now));
                        me.restore_draft(&text);
                        me.ui(UiCommand::Show);
                        me.present_msg("need_input", live_changed_message(live_now), 6.0);
                    }
                    VerifyOutcome::Go => {
                        me.s().observed_endpoint = settings().endpoint_url();
                        me.ui(UiCommand::SetText(String::new())); // the task is going ahead
                        me.submit_checked(&text);
                    }
                }
            })
            .ok();
    }

    /// The part of `submitChecked` after every gate passed.
    fn start_session(self: &Arc<Self>, text: &str) {
        let st = settings();
        actionlog::note(&format!(
            "GOAL \"{text}\" {} front={}",
            if st.live() { "LIVE" } else { "preview" },
            desktop::frontmost_app().map(|a| a.name).unwrap_or_else(|| "?".into())
        ));
        let live = st.live();
        let prev = {
            let mut s = self.s();
            s.current_goal = text.to_string();
            s.submitted_live = live;
            s.submitted_endpoint = st.endpoint_url();
            s.stop_reason = None; // a reason left by an earlier session must not leak into this one
            s.front_dropped_at = None;
            s.clip_failures = 0;
            s.stalled_switch_retries = 0;
            s.stale_replans = 0;
            s.capture_restarts = 0;
            s.capture_plan_invalid = false;
            s.user_paused = false;
            s.repeat.reset();
            s.ran_batches = 0;
            s.done_checked = false;
            s.typed_counts.clear();
            s.run_display = Some(skydive_capture::main_display());
            s.session_ready = false;
            s.pending_steering.clear();
            // Set up front so a Stop pressed while the session is still starting is kept, not
            // wiped by the session's own initialisation.
            s.running = true;
            s.interrupted = false;
            s.session_thread.take()
        };
        self.ui(UiCommand::SetPaused(false));
        self.ui(UiCommand::SetLive(live));
        self.ui(UiCommand::SetRunning { running: true, live });
        self.spawn_session(prev);
    }

    fn spawn_session(self: &Arc<Self>, prev: Option<JoinHandle<()>>) {
        let me = self.clone();
        let h = std::thread::Builder::new().name("skydive-session".into()).spawn(move || me.run_session(prev)).expect("spawn session thread");
        self.s().session_thread = Some(h);
    }

    // ---------------------------------------------------------------------------------------
    // the session
    // ---------------------------------------------------------------------------------------

    fn run_session(self: Arc<Self>, prev: Option<JoinHandle<()>>) {
        // The previous session's capture must be fully stopped first.
        if let Some(p) = prev {
            let _ = p.join();
        }
        self.session_main();
        self.teardown_capture();
    }

    fn teardown_capture(&self) {
        let (restart, rec) = {
            let mut s = self.s();
            (s.restart_task.take(), s.recorder.take())
        };
        if let Some(r) = restart {
            let _ = r.join(); // a restart still in flight must finish before the final stop
        }
        if let Some(rec) = rec {
            rec.stop();
        }
    }

    fn session_main(self: &Arc<Self>) {
        if self.panel_mode {
            if self.s().interrupted {
                self.conclude(0, "done", "Stopped.");
                return;
            }
            let st = settings();
            if let Some(problem) = st.endpoint_problem() {
                self.conclude(1, "need_input", &problem);
                return;
            }
            if !st.endpoint_confirmed() {
                self.conclude(1, "need_input", "The model server address changed. Press Test connection in Settings → Model to confirm it.");
                return;
            }
            // Pick up whatever the user changed in Settings since last time.
            let goal = self.s().current_goal.clone();
            let config = st.make_config(&goal);
            let client = Arc::new(BasaltClient::new(config.clone()));
            {
                let mut s = self.s();
                s.cancel = client.cancel_handle();
                s.client = client;
                s.executor = Executor::new(config.live);
                s.config = config.clone();
            }
            let (submitted_live, submitted_endpoint) = {
                let s = self.s();
                (s.submitted_live, s.submitted_endpoint.clone())
            };
            if config.live != submitted_live || Some(config.endpoint.clone()) != submitted_endpoint {
                self.conclude(1, "need_input", "Settings changed while I was starting. Try again.");
                return;
            }
            if config.live && skydive_ui::shared::settings_open() {
                self.conclude(1, "need_input", "Close Settings first, then I can act on your screen.");
                return;
            }
            if config.live && (!permissions::check_input().can_inject() || !self.kill_switch_healthy()) {
                self.conclude(1, "need_input", "I can’t act until input control and the Esc-twice stop work on this display.");
                return;
            }
        }
        let (client, executor, config, goal, pending) = {
            let mut s = self.s();
            s.failed_requests = 0;
            s.last_status = "acting".into();
            (s.client.clone(), s.executor.clone(), s.config.clone(), s.current_goal.clone(), std::mem::take(&mut s.pending_steering))
        };
        executor.rearm();
        client.set_default_browser(desktop::default_browser());
        client.seed(&goal);
        for phrase in pending {
            client.inject_steering(&phrase);
        }
        self.s().session_ready = true;
        let armed = self.kill_switch_on.load(Ordering::SeqCst);
        self.present("starting", vec![], if armed { "kill switch armed (Esc ×2)" } else { "kill switch OFF" }, "", 4.0);
        if !self.panel_mode {
            if let Some(v) = self.voice.get() {
                v.start();
            }
        }
        let rec = match Recorder::start_with(config.clone()) {
            Ok(r) => Arc::new(r),
            Err(e) => {
                println!("skydive: {e}");
                self.conclude(1, "need_input", &format!("I couldn’t start screen capture ({e}). Check your display, then try again."));
                return;
            }
        };
        self.s().recorder = Some(rec.clone());
        match self.agent_loop(&rec) {
            LoopEnd::Concluded => {}
            LoopEnd::Broke => {
                let why = self.s().stop_reason.take();
                match why {
                    Some(w) => self.conclude(1, "need_input", &w),
                    None => self.finish("done", "Stopped."),
                }
            }
        }
    }

    fn active(&self) -> bool {
        let s = self.s();
        s.running && !s.interrupted
    }

    fn is_interrupted(&self) -> bool {
        self.s().interrupted
    }

    fn sleep(&self, d: Duration) {
        std::thread::sleep(d);
    }

    fn agent_loop(self: &Arc<Self>, rec: &Arc<Recorder>) -> LoopEnd {
        while self.active() {
            // Acting without a working Esc-twice stop is not allowed, even if it was lost mid-run.
            if self.kill_switch_lost() {
                break;
            }
            if self.settings_drifted() {
                break;
            }
            let _ = self.capture_stalled(Instant::now());
            while {
                let s = self.s();
                s.user_paused && s.running && !s.interrupted
            } {
                self.sleep(TICK);
            }
            while {
                let s = self.s();
                s.restarting_capture && s.running && !s.interrupted
            } {
                self.sleep(TICK);
            }
            if within_pause(self.s().paused_until, Instant::now()) {
                self.sleep(TICK);
                continue;
            }
            // Read before capturing: a takeover while the clip is being encoded must invalidate it.
            let epoch = self.s().plan_epoch;
            let front = self.observe_front();
            {
                let mut s = self.s();
                s.planned_front = front;
                s.planned_at = Instant::now();
                s.planned_interruptions = rec.interruption_count();
            }
            if !rec.consume_trigger() {
                self.sleep(TICK);
                continue;
            }
            // Whenever another app was activated since the last plan (a batch's own click, a
            // dialog, Alt+Tab), wait until a frame with new pixels from after the switch exists
            // before trusting the new front app. No such frame within 2 s means the screen did
            // not change, so the frames already held are current.
            let (live, dropped_now, changed, handled) = {
                let s = self.s();
                (s.config.live, s.front_dropped_at.is_some(), s.front_changed_at, s.front_handled_at)
            };
            if needs_front_wait(live, dropped_now, changed, handled) {
                let dropped = self.s().front_dropped_at.take();
                if let Some(d) = dropped {
                    let wait = 0.9 - d.elapsed().as_secs_f64();
                    if wait > 0.0 {
                        self.sleep(Duration::from_secs_f64(wait));
                    }
                }
                if self.is_interrupted() {
                    break;
                }
                // Another app may take over while we wait: always wait for the NEWEST switch. A
                // mismatch noticed without an activation notice counts from when it was noticed.
                let anchor = |this: &Self| -> Option<Instant> {
                    let c = this.s().front_changed_at;
                    match (c, dropped) {
                        (Some(a), Some(b)) => Some(a.max(b)),
                        (a, b) => a.or(b),
                    }
                };
                let mut waited = 0;
                while let Some(ch) = anchor(&**self) {
                    if waited >= 20 || !lt(rec.latest_frame_instant(), ch) {
                        break;
                    }
                    self.sleep(TICK);
                    waited += 1;
                }
                if let Some(ch) = anchor(&**self) {
                    if lt(rec.latest_frame_instant(), ch) && lt(rec.latest_stream_signal_instant(), ch) {
                        // No new pixels and no signal at all since the switch: capture has stalled.
                        let stop = stalled_switch_step(&mut self.s().stalled_switch_retries);
                        if stop {
                            self.s().stop_reason = Some("Screen capture stopped updating, so I stopped.".into());
                            self.interrupt();
                            break;
                        }
                        self.s().front_dropped_at = Some(Instant::now());
                        continue;
                    }
                }
                {
                    let mut s = self.s();
                    s.stalled_switch_retries = 0;
                    s.front_handled_at = s.front_changed_at.or(s.front_handled_at);
                }
                if self.is_interrupted() {
                    break;
                }
                let front = self.observe_front();
                let mut s = self.s();
                s.planned_front = front;
                s.planned_at = Instant::now();
                s.planned_interruptions = rec.interruption_count();
            }
            if !rec.is_capture_alive() {
                self.s().stop_reason = Some("Screen capture stopped, so I stopped. Check your display, then try again.".into());
                self.interrupt();
                break;
            }
            // Rings from the last batch must not be in the clip, or they look like screen changes.
            self.clear_rings();
            let clip = match rec.capture_clip() {
                Ok(c) => {
                    let mut s = self.s();
                    s.planned_changes = rec.snapshot_change_count();
                    s.capture_plan_invalid = false; // this plan comes from the restarted stream
                    s.clip_failures = 0;
                    c
                }
                Err(e) => {
                    println!("skydive: clip failed — {e}");
                    let stop = clip_failure_step(&mut self.s().clip_failures);
                    // Capture that never yields a usable clip must end the run, not spin.
                    if stop {
                        self.s().stop_reason = Some("I can’t get a usable view of the screen, so I stopped. Check your display, then try again.".into());
                        self.interrupt();
                        break;
                    }
                    self.sleep(Duration::from_millis(500));
                    continue;
                }
            };
            // A kill switch that arrived while the clip was encoding has nothing to cancel yet.
            if self.is_interrupted() {
                break;
            }
            if epoch != self.s().plan_epoch || within_pause(self.s().paused_until, Instant::now()) {
                continue;
            }
            // The shared settings may have moved (another running copy) during the waits and the
            // encode above: check right before the clip leaves this computer.
            if self.settings_drifted() {
                break;
            }

            let client = self.s().client.clone();
            let reply = client.next(Some(&clip), None);
            let reply = match reply {
                Err(ClientError::Cancelled) => continue,
                Err(ClientError::Failed(detail)) => {
                    if self.is_interrupted() {
                        continue;
                    }
                    println!("skydive: request failed — {detail}");
                    let failed = {
                        let mut s = self.s();
                        s.failed_requests += 1;
                        s.failed_requests
                    };
                    if self.panel_mode && failed >= 3 {
                        let host = skydive_core::urlparse::parse(&self.s().config.endpoint).and_then(|u| u.host).unwrap_or_else(|| "the server".into());
                        self.finish("need_input", &request_failure_message(&detail, &host));
                        return LoopEnd::Concluded;
                    }
                    self.present_msg("starting", "Reconnecting to the model server…", 4.0);
                    self.sleep(Duration::from_secs(1));
                    continue;
                }
                Ok(r) => r,
            };
            let telemetry = latency_telemetry(reply.latency_ms, reply.completion_tokens);
            self.s().latency_telemetry = Some(telemetry.clone());
            let response = reply.response;
            if self.is_interrupted() {
                continue;
            }
            // The user took over while this was being planned: it describes a screen that may be
            // gone. Tell the model, then plan again fresh.
            if epoch != self.s().plan_epoch {
                client.inject_user_text("(The user took control of the computer. Ignore your last plan and plan again from the new screen.)");
                continue;
            }
            self.s().failed_requests = 0;

            let status = response.status.as_str();
            let shown = response.shown();
            let points: Vec<[f64; 2]> = response.actions.iter().filter_map(point_of).collect();
            {
                let mut s = self.s();
                s.last_status = status.to_string();
                s.last_message = shown.clone();
            }
            // Live rings are drawn over the target and the capture cannot exclude our overlay:
            // they appear once the first action has passed its screen check (see `may_continue`).
            if live && !points.is_empty() {
                self.s().pending_rings = Some(Rings { status: status.into(), points: points.clone(), telemetry: telemetry.clone(), message: shown.clone() });
                self.present(status, vec![], &telemetry, &shown, 4.0);
            } else {
                self.s().rings_visible = !points.is_empty();
                self.present(status, points, &telemetry, &shown, 4.0);
            }
            println!("[{status}] {}", response.thought);
            actionlog::note(&format!(
                "MODEL {status} says=\"{shown}\" thought=\"{}\" actions={}",
                response.thought,
                response.actions.iter().map(|a| a.kind.map(|k| k.as_str()).unwrap_or("?")).collect::<Vec<_>>().join(",")
            ));

            match response.status {
                Status::Done => {
                    // After acting, ask once for a look at the newest frames before accepting.
                    let ask = {
                        let mut s = self.s();
                        if s.ran_batches > 0 && !s.done_checked {
                            s.done_checked = true;
                            Some(s.ran_batches)
                        } else {
                            None
                        }
                    };
                    if let Some(n) = ask {
                        actionlog::note(&format!("VERIFY: done after {n} batches, asking for a check"));
                        client.inject_user_text("(Before finishing: look at the newest frames and check that the goal is really visible on screen, for example the right page or the exact text. If it is, answer done again. If not, keep going or return need_input.)");
                        continue;
                    }
                    println!("skydive: goal reported done.");
                    self.finish("done", &shown);
                    return LoopEnd::Concluded;
                }
                Status::NeedInput => {
                    println!("skydive: blocked on user input — stopping. Re-run with more context in --goal.");
                    self.finish("need_input", &shown);
                    return LoopEnd::Concluded;
                }
                Status::Acting => {
                    // The model sometimes cannot tell that a click worked and plans the very same
                    // click again and again. Let a retry or two through, then refuse and tell it to
                    // move on; after six, ask the user.
                    let verdict = self.s().repeat.observe(&response.actions);
                    match verdict {
                        RepeatVerdict::Stop { message } => {
                            self.finish("need_input", &message);
                            return LoopEnd::Concluded;
                        }
                        RepeatVerdict::Skip { log_note, steering, .. } => {
                            actionlog::note(&log_note);
                            client.inject_user_text(&steering);
                            continue;
                        }
                        RepeatVerdict::Proceed => {}
                    }
                    // The user grabbed the mouse while this answer was in flight: drop it and
                    // re-plan from fresh video once they let go.
                    if within_pause(self.s().paused_until, Instant::now()) {
                        continue;
                    }
                    // Seconds may have passed since the last check (model reply, countdown):
                    // re-validate right before acting.
                    if self.kill_switch_lost() || self.is_interrupted() {
                        break;
                    }
                    if self.live_action_blocked() {
                        if self.is_interrupted() {
                            break;
                        }
                        continue;
                    }
                    // A run that keeps acting without finishing is fighting something it cannot
                    // fix (autocorrect, a dialog): stop and ask. Each distinct text of 3+
                    // characters counts once per batch.
                    let stuck = {
                        let mut s = self.s();
                        s.ran_batches += 1;
                        let texts: std::collections::HashSet<String> = response
                            .actions
                            .iter()
                            .filter(|a| a.kind == Some(skydive_core::types::ActionKind::Type))
                            .map(|a| a.text.clone().unwrap_or_default().to_lowercase())
                            .filter(|t| t.chars().count() >= 3)
                            .collect();
                        for t in texts {
                            *s.typed_counts.entry(t).or_insert(0) += 1;
                        }
                        s.typed_counts.values().any(|&c| c >= 4) || s.ran_batches > 80
                    };
                    if stuck {
                        actionlog::note("NO_PROGRESS: going around in circles");
                        self.finish("need_input", "I am going around in circles on this step. Tell me what to do next.");
                        return LoopEnd::Concluded;
                    }
                    // The batch runs with the kill switch able to cancel it mid-action.
                    let executor = {
                        let mut s = self.s();
                        s.actions_running = true;
                        s.batch_cancelled = false;
                        s.executor.clone()
                    };
                    executor.rearm();
                    if epoch != self.s().plan_epoch || self.is_interrupted() {
                        self.s().actions_running = false;
                        continue;
                    }
                    executor.execute(&response.actions, &Hooks { app: self.clone() });
                    self.s().actions_running = false;
                    self.rings_done();
                }
            }
        }
        LoopEnd::Broke
    }

    /// Rings are only shown while acting: re-present the same bubble without them.
    fn rings_done(&self) {
        let (visible, status, telemetry, message) = {
            let mut s = self.s();
            s.pending_rings = None;
            let v = s.rings_visible;
            s.rings_visible = false;
            (v, s.last_status.clone(), s.latency_telemetry.clone().unwrap_or_default(), s.last_message.clone())
        };
        if visible {
            self.present(&status, vec![], &telemetry, &message, 3.0);
        }
    }

    fn clear_rings(&self) {
        let visible = {
            let mut s = self.s();
            s.pending_rings = None;
            std::mem::replace(&mut s.rings_visible, false)
        };
        if visible {
            self.ui(UiCommand::ClearHud);
            std::thread::sleep(Duration::from_millis(120));
        }
    }

    // ---------------------------------------------------------------------------------------
    // guards
    // ---------------------------------------------------------------------------------------

    /// True (and the run is ended with an explanation) when a live run has lost its Esc-twice stop.
    fn kill_switch_lost(&self) -> bool {
        if !self.s().config.live {
            return false;
        }
        if self.kill_switch_healthy() {
            return false;
        }
        self.s().stop_reason = Some("Esc ×2 stopped working, so I stopped. Check that the display still provides XInput2, then try again.".into());
        self.interrupt();
        true
    }

    /// The shared preferences moved under a running session (another running copy turned live
    /// off or changed the server): this session was started for the old ones.
    fn settings_drifted(&self) -> bool {
        let inputs = {
            let s = self.s();
            if !(self.panel_mode && s.running && s.session_ready) {
                return false;
            }
            self.drift_inputs(&s)
        };
        if !logic::settings_drifted(&inputs) {
            return false;
        }
        self.s().stop_reason = Some(DRIFT_REASON.into());
        self.interrupt();
        true
    }

    /// Live actions need evidence that the screen is still being captured. X delivers a frame on
    /// every poll, so silence means a real stall: after a long one capture is restarted and the
    /// plan is dropped; only repeated restarts stop the run. `at` is when the plan being acted on
    /// was made.
    fn capture_stalled(self: &Arc<Self>, at: Instant) -> bool {
        let (rec, client) = {
            let s = self.s();
            if !s.config.live || !s.session_ready || s.restarting_capture {
                return false;
            }
            match &s.recorder {
                Some(r) => (r.clone(), s.client.clone()),
                None => return false,
            }
        };
        let last = [rec.latest_frame_instant(), rec.latest_stream_signal_instant()].into_iter().flatten().max();
        if !stalled_since(last, at, skydive_capture::stall_seconds()) {
            return false;
        }
        let action = {
            let mut s = self.s();
            let a = stall_step(&mut s.capture_restarts, true);
            if a == StallAction::Restart {
                s.restarting_capture = true;
                s.capture_plan_invalid = true;
            }
            a
        };
        if action == StallAction::Stop {
            self.s().stop_reason = Some("I stopped seeing your screen, so I stopped. Check your display, then try again.".into());
            self.interrupt();
            return true;
        }
        let attempt = self.s().capture_restarts;
        println!("skydive: capture stalled — restarting capture ({attempt} of 3)");
        actionlog::note(&format!("CAPTURE stalled: restart {attempt} of 3"));
        client.inject_user_text("(Screen capture was restarted, so your remaining actions were not run. Plan again from the new screen.)");
        let restarted_at = Instant::now();
        let me = self.clone();
        let h = std::thread::Builder::new()
            .name("skydive-restart".into())
            .spawn(move || {
                let failed = rec.restart().is_err();
                me.s().restarting_capture = false;
                // The session may have ended meanwhile: its teardown waits for this thread and
                // then stops capture, so a late start can never leave the screen being recorded.
                if !me.active() {
                    return;
                }
                if failed {
                    me.s().stop_reason = Some("I can’t see your screen any more, so I stopped. Check your display, then try again.".into());
                    me.interrupt();
                    return;
                }
                // A restart that brings a frame back means capture was healthy: it must not
                // count towards the limit.
                for _ in 0..30 {
                    if !me.active() {
                        return;
                    }
                    let seen = [rec.latest_frame_instant(), rec.latest_stream_signal_instant()].into_iter().flatten().max();
                    if restart_proved_healthy(rec.frames_captured(), seen, restarted_at) {
                        me.s().capture_restarts = 0;
                        return;
                    }
                    std::thread::sleep(TICK);
                }
            })
            .ok();
        self.s().restart_task = h;
        true
    }

    /// Checked before the batch and before every live action: the plan is only valid while the
    /// kill switch works, the screen it was made from is still being captured, and the same app
    /// is still in front.
    fn live_action_blocked(&self) -> bool {
        if self.kill_switch_lost() {
            return true;
        }
        if self.settings_drifted() {
            return true;
        }
        if self.s().user_paused {
            return true;
        }
        let planned_at = self.s().planned_at;
        let arc = self.arc();
        let restarting_or_invalid = {
            let stalled = arc.capture_stalled(planned_at);
            let s = self.s();
            stalled || s.restarting_capture || s.capture_plan_invalid
        };
        if restarting_or_invalid {
            return true;
        }
        let (live, rec, client) = {
            let s = self.s();
            (s.config.live, s.recorder.clone(), s.client.clone())
        };
        if !live {
            return false;
        }
        if let Some(rec) = &rec {
            let planned_int = self.s().planned_interruptions;
            if rec.interruption_count() != planned_int {
                // Capture was interrupted (locked, asleep, blank) after this plan began.
                client.inject_user_text("(The screen was interrupted, so your remaining actions were not run. Plan again from the new screen.)");
                self.s().planned_interruptions = rec.interruption_count();
                return true;
            }
            if !rec.is_capture_alive() {
                self.s().stop_reason = Some("Screen capture stopped, so I stopped. Check your display, then try again.".into());
                self.interrupt();
                return true;
            }
        }
        let current = self.observe_front();
        let (changed_after_plan, planned_front) = {
            let s = self.s();
            (s.front_changed_at.is_some_and(|c| c > s.planned_at), s.planned_front.clone())
        };
        // An app that took focus and gave it back (a transient window) also ends the plan.
        if changed_after_plan || planned_front != current {
            // The model's history already lists these actions as sent: say they were not run.
            client.inject_user_text("(Another app came to the front, so your remaining actions were not run. Plan again from the new screen.)");
            self.s().front_dropped_at = Some(Instant::now());
            return true;
        }
        false
    }

    fn may_continue(&self, follows_own_input: bool, after_confirm: bool, point: Option<[f64; 2]>) -> bool {
        if self.live_action_blocked() {
            return false;
        }
        let (rec, live, client) = {
            let s = self.s();
            (s.recorder.clone(), s.config.live, s.client.clone())
        };
        let Some(rec) = rec else { return true };
        // Later actions follow the agent's own earlier ones, which change the screen on purpose:
        // re-baseline there. The first action (and the check after a countdown) must still match
        // the screen the plan was made from.
        if follows_own_input && !after_confirm {
            self.s().planned_changes = rec.significant_change_count();
        }
        // A click is judged by the screen around its target, so unrelated motion elsewhere cannot
        // stop the agent. Actions with no target point still use the whole-screen count.
        let screen_changed = match point {
            Some(p) => rec.target_changed_around(p[0], p[1]),
            None => rec.significant_change_count() != self.s().planned_changes,
        };
        if live && (!follows_own_input || after_confirm) && screen_changed {
            client.inject_user_text("(The screen changed while you were planning, so your remaining actions were not run. Plan again from the new screen.)");
            let stop = stale_replan_step(&mut self.s().stale_replans);
            if stop {
                self.s().stop_reason = Some("The screen keeps changing, so I stopped rather than act on a moving target. Try again when it settles.".into());
                self.interrupt();
            }
            return false;
        }
        self.s().stale_replans = 0;
        // The first action passed its check: now the target rings may be drawn.
        let rings = self.s().pending_rings.take();
        if let Some(r) = rings {
            self.s().rings_visible = true;
            self.present(&r.status, r.points, &r.telemetry, &r.message, 4.0);
        }
        true
    }

    /// A three-second heads-up before a send/delete/buy/post. Esc twice, the stop button, the
    /// shortcut, or touching the mouse cancels it.
    fn confirm_countdown(&self, reason: &str) -> bool {
        struct Active<'a>(&'a AtomicBool);
        impl Drop for Active<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::SeqCst);
            }
        }
        self.countdown_active.store(true, Ordering::SeqCst);
        let _active = Active(&self.countdown_active);
        let clean = countdown_reason(reason);
        // The step was planned for this app: if another one comes to the front while the
        // countdown runs, the answer no longer applies.
        let front_at_start = self.s().planned_front.clone();
        self.clear_rings();
        self.ui(UiCommand::Countdown { reason: clean, seconds: 3.0 });
        let rec = self.s().recorder.clone();
        for _remaining in (1..=3).rev() {
            for _ in 0..4 {
                std::thread::sleep(Duration::from_millis(250));
                let (running, interrupted, paused, cancelled, planned_changes) = {
                    let s = self.s();
                    (s.running, s.interrupted, within_pause(s.paused_until, Instant::now()), s.batch_cancelled, s.planned_changes)
                };
                // The user took over during the countdown: that is a "no", and retrying the same
                // step would ignore it. End the task.
                if running && !interrupted && paused {
                    self.interrupt();
                    return false;
                }
                if interrupted || !running || cancelled {
                    return false;
                }
                if self.observe_front() != front_at_start {
                    self.interrupt();
                    return false;
                }
                if let Some(rec) = &rec {
                    if rec.significant_change_count() != planned_changes {
                        let client = self.s().client.clone();
                        client.inject_user_text("(The screen changed while waiting for confirmation, so the step was not run. Plan again from the new screen.)");
                        return false;
                    }
                }
            }
        }
        if self.kill_switch_lost() {
            return false;
        }
        self.present_msg("acting", reason, 4.0);
        true
    }

    // ---------------------------------------------------------------------------------------
    // pause, takeover, interrupt, steering
    // ---------------------------------------------------------------------------------------

    /// Cancels what is in flight (request and batch) and bumps the plan epoch; returns whether a
    /// batch was cut short. The executor stays cancelled until the next batch re-arms it.
    fn drop_plan(&self) -> bool {
        let (cancel, executor, cut) = {
            let mut s = self.s();
            s.plan_epoch += 1;
            let cut = s.actions_running;
            s.batch_cancelled = true;
            (s.cancel.clone(), s.executor.clone(), cut)
        };
        cancel.cancel();
        executor.flush_and_cancel();
        cut
    }

    /// Pause/Resume: only the user's own button pauses, never their input.
    pub fn toggle_pause(&self) {
        let (change, client) = {
            let mut s = self.s();
            let (running, interrupted) = (s.running, s.interrupted);
            let mut paused = s.user_paused;
            let c = toggle_pause(running, interrupted, &mut paused);
            s.user_paused = paused;
            (c.map(|c| (c, paused)), s.client.clone())
        };
        let Some((change, paused)) = change else { return };
        self.ui(UiCommand::SetPaused(paused));
        match change {
            PauseChange::Paused => {
                self.drop_plan();
                self.present_msg("paused", "Paused. Press Resume (tray menu or the play button) to continue.", 4.0);
            }
            PauseChange::Resumed => {
                client.inject_user_text("(The user paused you and has resumed. Plan again from the current screen.)");
                self.present_msg("starting", "Resuming…", 4.0);
            }
        }
    }

    /// The user touched the mouse or keyboard while the countdown was showing.
    fn user_took_over(&self) {
        let (decision, client) = {
            let mut s = self.s();
            let (r, i, l) = (s.running, s.interrupted, s.config.live);
            let mut until = s.paused_until;
            let d = takeover_step(r, i, l, self.countdown_active.load(Ordering::SeqCst), &mut until, Instant::now());
            s.paused_until = until;
            (d, s.client.clone())
        };
        if decision != Takeover::Pause {
            return;
        }
        let cut = self.drop_plan();
        if cut {
            client.inject_user_text("(The user took control mid-action: some of your last actions did not run. Plan again from the new screen.)");
        }
        println!("skydive: you moved the mouse — paused; resuming when you stop.");
        self.present_msg("paused", "You have control. I'll continue when you stop.", 4.0);
    }

    /// Kill switch: cancels the in-flight request and flushes queued actions.
    pub fn interrupt(&self) {
        let (cancel, executor, reason) = {
            let mut s = self.s();
            if self.panel_mode && !s.running {
                // Stop during "Checking the model server…" cancels the goal waiting on it.
                if s.verifying_server {
                    s.verify_generation += 1;
                }
                drop(s);
                self.set_mic_off();
                return;
            }
            if !s.running || s.interrupted {
                return;
            }
            s.interrupted = true;
            s.batch_cancelled = true;
            s.actions_running = false;
            (s.cancel.clone(), s.executor.clone(), s.stop_reason.clone())
        };
        // Stopping stops recording right now, not whenever the loop notices.
        if self.panel_mode {
            self.set_mic_off();
        }
        cancel.cancel();
        executor.flush_and_cancel();
        skydive_capture::cancel_encode(); // a wedged ffmpeg must not hold the stop hostage
        self.ui(UiCommand::ClearHud);
        println!("skydive: interrupt — in-flight request cancelled, action queue flushed.");
        actionlog::note(&format!("STOP (Esc twice, Stop, or shortcut) reason={}", reason.as_deref().unwrap_or("user")));
    }

    /// Voice steering: a spoken phrase interrupts the current task and becomes the next
    /// instruction, rather than being queued behind it.
    pub fn inject_steering(&self, phrase: &str) {
        {
            let mut s = self.s();
            if !s.running || s.interrupted {
                return;
            }
            if self.panel_mode && !s.session_ready {
                s.pending_steering.push(phrase.to_string()); // delivered once the new conversation exists
                return;
            }
        }
        println!("[voice] steering — {phrase}");
        let (client, was_running_batch) = {
            let s = self.s();
            (s.client.clone(), s.actions_running)
        };
        // A batch that was cut short did not all happen: the model's history lists it whole.
        if was_running_batch {
            client.inject_user_text("(The user interrupted: actions from your last plan that had not run yet were cancelled.)");
        }
        // A reply already on its way describes the old instruction.
        self.drop_plan();
        client.inject_steering(phrase);
    }

    /// A spoken phrase (final result) from the voice thread.
    fn heard(self: &Arc<Self>, phrase: &str, token: u64) {
        // A phrase from an earlier on/off cycle of the mic is stale.
        if let Some(v) = self.voice.get() {
            if v.generation_token() != token {
                return;
            }
        }
        if self.panel_mode {
            // A phrase finished after the mic was switched off must be ignored.
            if !self.mic_on.load(Ordering::SeqCst) || !skydive_ui::shared::panel_visible() {
                return;
            }
            self.submit(phrase);
            // Rejected before it started (setup missing, Settings open…): stop listening so later
            // chatter cannot start a task on its own.
            if !self.s().running {
                self.set_mic_off();
            }
        } else {
            self.inject_steering(phrase);
        }
    }

    // ---------------------------------------------------------------------------------------
    // finishing
    // ---------------------------------------------------------------------------------------

    fn finish(&self, status: &str, message: &str) {
        self.conclude(0, status, message);
    }

    /// CLI runs exit; panel sessions go back to idle and keep the app alive.
    fn conclude(&self, status: i32, hud_status: &str, message: &str) {
        {
            let mut s = self.s();
            s.user_paused = false;
        }
        actionlog::note(&format!("END status={hud_status} \"{message}\""));
        if !self.panel_mode {
            // Say why a safety stop ended the run before the process exits.
            if !message.is_empty() && status != 0 {
                eprintln!("skydive: {message}");
            }
            self.terminate(status);
            return;
        }
        let (live_cfg, submitted_endpoint) = {
            let mut s = self.s();
            s.running = false;
            s.interrupted = false;
            s.actions_running = false;
            s.restarting_capture = false;
            s.pending_rings = None;
            s.rings_visible = false;
            // Drop the conversation, and the screen clips in it, while idle.
            let client = Arc::new(BasaltClient::new(s.config.clone()));
            s.cancel = client.cancel_handle();
            s.client = client;
            (s.config.live, s.submitted_endpoint.clone())
        };
        self.ui(UiCommand::ClearHud);
        self.ui(UiCommand::SetPaused(false));
        // Stopping must also stop listening, or the next spoken phrase would start a new task.
        self.set_mic_off();
        // Text drafted as preview steering must not become a live task when the mode was
        // switched during the run.
        if live_cfg != settings().live() || submitted_endpoint != settings().endpoint_url() {
            self.ui(UiCommand::SetText(String::new()));
        }
        let live_now = settings().live();
        self.ui(UiCommand::SetLive(live_now));
        self.ui(UiCommand::SetRunning { running: false, live: live_now });
        self.present(hud_status, vec![], "", message, 6.0);
    }

    fn terminate(&self, status: i32) {
        let rec = {
            let mut s = self.s();
            s.running = false;
            s.recorder.take()
        };
        *self.monitor.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.voice_stop();
        self.ui(UiCommand::ClearHud);
        if let Some(r) = rec {
            r.stop();
        }
        use std::io::Write;
        let _ = std::io::stdout().flush();
        let _ = std::io::stderr().flush();
        // `process::exit` runs atexit handlers and static destructors while the UI thread is still
        // drawing; that raced and segfaulted in about half of the benchmark's short runs. Logs are
        // written synchronously, so skipping the handlers loses nothing.
        // SAFETY: `_exit` only ends the process; no Rust state is touched afterwards.
        unsafe { libc::_exit(status) }
    }
}

fn point_of(a: &AgentAction) -> Option<[f64; 2]> {
    match a.point_2d.as_deref() {
        Some([x, y]) => Some([*x, *y]),
        _ => None,
    }
}
