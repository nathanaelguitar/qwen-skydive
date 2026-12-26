//! Skydive UI for Linux (X11): the control panel pill, the click-through HUD overlay, the
//! settings window and the tray icon. Port of ControlPanel.swift, OverlayHUD.swift and
//! SetupWindow.swift on egui/eframe (glow renderer, X11 only: no extra system packages).
//!
//! The app owns the main thread through [`run`]; everything else talks to it with
//! [`UiCommand`]s (in) and [`UiEvent`]s (out).

mod app;
pub mod model;
pub mod settings_ui;
pub mod tray;
pub mod x11util;

/// Read-only mirrors of UI state that the app needs (Swift reads `panel.isVisible`, `panel.draft`
/// and `setupWindow.isOpen` directly). Updated by the UI thread once per frame.
pub mod shared {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;

    static PANEL_VISIBLE: AtomicBool = AtomicBool::new(false);
    static SETTINGS_OPEN: AtomicBool = AtomicBool::new(false);
    static DRAFT: Mutex<String> = Mutex::new(String::new());

    /// The panel is on screen.
    pub fn panel_visible() -> bool {
        PANEL_VISIBLE.load(Ordering::SeqCst)
    }
    /// The Settings window is open.
    pub fn settings_open() -> bool {
        SETTINGS_OPEN.load(Ordering::SeqCst)
    }
    /// The panel field's text, trimmed (`ControlPanel.draft`).
    pub fn draft() -> String {
        DRAFT.lock().unwrap_or_else(|e| e.into_inner()).trim().to_string()
    }
    pub(crate) fn publish(visible: bool, settings_open: bool, text: &str) {
        PANEL_VISIBLE.store(visible, Ordering::SeqCst);
        SETTINGS_OPEN.store(settings_open, Ordering::SeqCst);
        let mut d = DRAFT.lock().unwrap_or_else(|e| e.into_inner());
        if *d != text {
            *d = text.to_string();
        }
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn publish_is_readable_and_draft_trimmed() {
            super::publish(true, true, "  hi 
");
            assert!(super::panel_visible() && super::settings_open());
            assert_eq!(super::draft(), "hi");
            super::publish(false, false, "");
            assert!(!super::panel_visible() && !super::settings_open() && super::draft().is_empty());
        }
    }
}

use std::sync::mpsc::{Receiver, Sender};

/// Commands from the application to the UI.
#[derive(Clone, Debug, PartialEq)]
pub enum UiCommand {
    /// Show the panel and focus its field (not during a live run).
    Show,
    /// Hide the panel (turns the mic off).
    Hide,
    /// Focus a visible-but-unfocused panel, hide a focused one, show a hidden one.
    Toggle,
    /// Draw rings/bubble on the HUD and mirror `status` on the panel; auto-hides after `seconds`.
    Present {
        /// Agent status: `acting`, `done`, `need_input`, `paused`, `starting`.
        status: String,
        /// Targets on the 0..1000 grid (top-left origin).
        points: Vec<[f64; 2]>,
        /// Token/latency line (the panel mode HUD does not draw it).
        telemetry: String,
        /// The model's one-sentence thought, shown in the speech bubble.
        message: String,
        /// Seconds until the HUD fades out.
        seconds: f64,
    },
    /// Clear the HUD immediately.
    ClearHud,
    /// A run started/stopped; `live` makes the panel click-through while running.
    SetRunning {
        /// A run is in progress.
        running: bool,
        /// The run acts on the computer (otherwise preview).
        live: bool,
    },
    /// Pause button shows play (true) or pause (false); tray item reads Resume/Pause.
    SetPaused(bool),
    /// Mic is listening (red) or not.
    SetMic(bool),
    /// Change the empty-field text.
    SetPlaceholder(String),
    /// Replace the field text.
    SetText(String),
    /// Put a held-back task back into the field.
    RestoreDraft(String),
    /// Show the 3-2-1 bubble "About to … in N…" for `seconds`.
    Countdown {
        /// What is about to happen.
        reason: String,
        /// Length of the countdown.
        seconds: f64,
    },
    /// Remove the countdown bubble.
    CancelCountdown,
    /// Open the settings window, optionally on a pane (`general`, `model`, `about`, ...).
    ShowSettings {
        /// Pane name, see [`settings_ui::Pane::parse`].
        pane: Option<String>,
    },
    /// Close everything and make [`run`] return.
    Quit,
    /// Extra: preview/live flag of the idle panel (`ControlPanel.setLive`).
    SetLive(bool),
}

/// Events from the UI to the application.
#[derive(Clone, Debug, PartialEq)]
pub enum UiEvent {
    /// Return pressed with a non-empty task.
    Submit(String),
    /// Stop button or tray Stop.
    Stop,
    /// Pause/resume button or tray item.
    TogglePause,
    /// Mic button toggled to this state (also `Mic(false)` when a hidden panel stops listening).
    Mic(bool),
    /// Tray "Settings…" (the app answers with [`UiCommand::ShowSettings`] after stopping a live run).
    ShowSettings,
    /// The panel was dismissed (close button, Esc, toggle).
    Dismissed,
    /// The user cancelled a running countdown through the UI (stop/pause button or tray).
    CountdownCancelled,
    /// Tray "Quit".
    Quit,
    /// A value in the settings window was changed.
    SettingsChanged,
}

/// Start-up options.
#[derive(Clone, Debug)]
pub struct UiOptions {
    /// Live (acts) or preview mode at start.
    pub live: bool,
    /// Show the panel at start, without taking the keyboard.
    pub show_panel: bool,
    /// Create the tray icon.
    pub tray: bool,
}

impl Default for UiOptions {
    fn default() -> Self {
        UiOptions { live: false, show_panel: true, tray: true }
    }
}

/// Runs the UI on the calling (main) thread until [`UiCommand::Quit`] or the windows close.
pub fn run(opts: UiOptions, events: Sender<UiEvent>, commands: Receiver<UiCommand>) -> anyhow::Result<()> {
    app::run(opts, events, commands)
}
