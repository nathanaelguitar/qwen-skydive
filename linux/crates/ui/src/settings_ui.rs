//! The settings window (port of SetupWindow.swift), bound to `skydive_core::settings`.
//! Panes: General, Model, How to use, About. The Mac-only Permissions pane has no Linux
//! counterpart (X11 needs no grants), so it is not shown; asking for it opens General.

use crate::UiEvent;
use eframe::egui::{self, Color32, RichText};
use skydive_core::settings::{HotkeyChoice, Settings};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};

/// Window size, like the Swift window.
pub const WINDOW_SIZE: [f32; 2] = [780.0, 540.0];
/// How long typing in the key field must pause before the key is written.
pub const KEY_WRITE_DELAY: Duration = Duration::from_millis(600);

/// Settings panes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pane {
    /// Live toggle, shortcut, open at login.
    General,
    /// Server address, model, API key, connection test.
    Model,
    /// The "How to use" help.
    HowTo,
    /// About / CanopyChat.
    About,
}

impl Pane {
    /// All panes in sidebar order.
    pub const ALL: [Pane; 4] = [Pane::General, Pane::Model, Pane::HowTo, Pane::About];

    /// Sidebar title.
    pub fn title(self) -> &'static str {
        match self {
            Pane::General => "General",
            Pane::Model => "Model",
            Pane::HowTo => "How to use",
            Pane::About => "About",
        }
    }

    /// Parses the pane names of `UiCommand::ShowSettings` (Swift raw values included:
    /// `permissions` has no Linux pane and opens General, `about` is "How to use").
    pub fn parse(s: &str) -> Option<Pane> {
        match s.trim().to_ascii_lowercase().as_str() {
            "general" | "permissions" | "shortcut" | "hotkey" => Some(Pane::General),
            "model" | "server" => Some(Pane::Model),
            "about" | "howto" | "how to use" | "help" => Some(Pane::HowTo),
            "canopychat" | "credits" | "info" => Some(Pane::About),
            _ => None,
        }
    }
}

/// State of the connection test line.
#[derive(Clone, Debug, PartialEq)]
pub enum ConnState {
    /// Not tested yet.
    Unknown,
    /// Request in flight.
    Testing,
    /// Server answered like a model server.
    Ok,
    /// Failure with a user-facing reason.
    Failed(String),
}

/// True when a key would travel over plain http.
pub fn key_over_plain_http(endpoint: &str, key: &str) -> bool {
    !key.trim().is_empty() && endpoint.trim().to_ascii_lowercase().starts_with("http://")
}

/// Footer under the Live toggle.
pub fn live_footer(live: bool) -> &'static str {
    if live {
        "It will act on your computer. Press Esc twice at any time to stop."
    } else {
        "Preview mode: it shows what it would do without touching anything."
    }
}

/// Checks run before a connection test (the order of `testConnection` in Swift).
pub fn precheck(typed: &str, saved: &str, url: Option<&str>, problem: Option<String>) -> Result<(), String> {
    if url.is_none() {
        return Err("That address isn’t a valid http(s) URL.".into());
    }
    if has_credentials(typed) {
        return Err("Remove the username and password from the address and use the API key field instead.".into());
    }
    if let Some(p) = problem {
        return Err(p);
    }
    if typed.trim() != saved.trim() {
        return Err("The server address was changed elsewhere. Close and reopen Settings.".into());
    }
    Ok(())
}

/// A `user:pass@` part in the authority of an http(s) address.
pub fn has_credentials(addr: &str) -> bool {
    let t = addr.trim();
    let rest = t.split_once("://").map(|x| x.1).unwrap_or(t);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    authority.contains('@')
}

/// `.desktop` entry that starts the app at login.
pub fn autostart_entry(exe: &str) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName=Qwen Skydive\nComment=Talk or type a task and Qwen Skydive does it\nExec=\"{}\"\nX-GNOME-Autostart-enabled=true\nTerminal=false\n",
        exe.replace('"', "\\\"")
    )
}

fn autostart_path() -> Option<std::path::PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config")))?;
    Some(base.join("autostart").join("qwen-skydive.desktop"))
}

/// Is "Open at login" on?
pub fn autostart_enabled() -> bool {
    autostart_path().is_some_and(|p| p.exists())
}

/// Turns "Open at login" on or off; false when the file could not be changed.
pub fn set_autostart(on: bool) -> bool {
    let Some(p) = autostart_path() else { return false };
    if on {
        let Ok(exe) = std::env::current_exe() else { return false };
        if let Some(d) = p.parent() {
            if std::fs::create_dir_all(d).is_err() {
                return false;
            }
        }
        std::fs::write(&p, autostart_entry(&exe.to_string_lossy())).is_ok()
    } else {
        !p.exists() || std::fs::remove_file(&p).is_ok()
    }
}

/// The settings window state (`SetupModel` + `SetupView`).
pub struct SettingsWindow {
    /// Window is open.
    pub open: bool,
    /// Selected pane.
    pub pane: Pane,
    endpoint: String,
    model: String,
    api_key: String,
    loading_key: bool,
    key_write_at: Option<Instant>,
    key_save_failed: bool,
    live: bool,
    hotkey: HotkeyChoice,
    launch_at_login: bool,
    login_note: Option<String>,
    conn: ConnState,
    generation: u64,
    result_tx: Sender<(u64, ConnState)>,
    result_rx: Receiver<(u64, ConnState)>,
    events: Sender<UiEvent>,
}

impl SettingsWindow {
    /// A closed window.
    pub fn new(events: Sender<UiEvent>) -> Self {
        let (result_tx, result_rx) = channel();
        let s = Settings::shared();
        SettingsWindow {
            open: false,
            pane: Pane::General,
            endpoint: s.endpoint(),
            model: s.model(),
            api_key: s.api_key(),
            loading_key: false,
            key_write_at: None,
            key_save_failed: false,
            live: s.live(),
            hotkey: s.hotkey(),
            launch_at_login: autostart_enabled(),
            login_note: None,
            conn: ConnState::Unknown,
            generation: 0,
            result_tx,
            result_rx,
            events,
        }
    }

    /// Opens (or re-selects a pane of) the window and reloads the saved values.
    pub fn show(&mut self, pane: Option<Pane>) {
        if !self.open {
            let s = Settings::shared();
            s.reset_rejected_address();
            self.endpoint = s.endpoint();
            self.model = s.model();
            self.api_key = s.api_key();
            self.live = s.live();
            self.hotkey = s.hotkey();
            self.launch_at_login = autostart_enabled();
            self.login_note = None;
            self.conn = ConnState::Unknown;
            self.key_save_failed = false;
            self.pane = pane.unwrap_or(Pane::General);
        } else if let Some(p) = pane {
            self.pane = p;
        }
        self.open = true;
    }

    /// Closes the window, writing any pending key first (`windowWillClose`).
    pub fn close(&mut self) {
        self.flush_key();
        if self.open {
            Settings::shared().set_onboarded(true);
        }
        self.open = false;
    }

    fn changed(&self) {
        let _ = self.events.send(UiEvent::SettingsChanged);
    }

    fn flush_key(&mut self) {
        if self.key_write_at.take().is_some() {
            let ok = Settings::shared().set_api_key(&self.api_key);
            self.key_save_failed = !ok;
            self.changed();
        }
    }

    fn on_endpoint_edited(&mut self) {
        let s = Settings::shared();
        s.set_endpoint(&self.endpoint);
        self.conn = ConnState::Unknown;
        self.generation += 1;
        // The key belongs to the address: show the one saved for this server. Loading is not
        // typing, so it is never written back.
        let scoped = s.api_key();
        if scoped != self.api_key {
            self.loading_key = true;
            self.api_key = scoped;
            self.loading_key = false;
        }
        self.key_write_at = None;
        self.changed();
    }

    fn on_key_edited(&mut self) {
        self.conn = ConnState::Unknown;
        self.generation += 1;
        if self.loading_key {
            return;
        }
        if Settings::shared().endpoint().trim() != self.endpoint.trim() {
            self.conn = ConnState::Failed("The server address was changed elsewhere. Close and reopen Settings.".into());
            return;
        }
        self.key_write_at = Some(Instant::now() + KEY_WRITE_DELAY);
    }

    /// Starts a connection test on a worker thread.
    pub fn test_connection(&mut self, ctx: &egui::Context) {
        let s = Settings::shared();
        let url = s.endpoint_url();
        if let Err(e) = precheck(&self.endpoint, &s.endpoint(), url.as_deref(), s.endpoint_problem()) {
            self.conn = ConnState::Failed(e);
            return;
        }
        // The key tested must be the one shown here.
        self.flush_key();
        self.conn = ConnState::Testing;
        self.generation += 1;
        let gen = self.generation;
        let tx = self.result_tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let r = match Settings::shared().verify_server() {
                Ok(()) => ConnState::Ok,
                Err(m) => ConnState::Failed(m),
            };
            let _ = tx.send((gen, r));
            ctx.request_repaint();
        });
    }

    /// Next time the window needs a wake-up (pending key write).
    pub fn next_deadline(&self) -> Option<Instant> {
        self.key_write_at
    }

    /// Drives timers and test results; call every frame while open.
    pub fn tick(&mut self, now: Instant) {
        while let Ok((gen, state)) = self.result_rx.try_recv() {
            // An older test must never overwrite a newer state.
            if gen == self.generation {
                self.conn = state;
                self.changed();
            }
        }
        if self.key_write_at.is_some_and(|t| now >= t) {
            self.flush_key();
        }
    }

    /// Draws the whole window contents.
    pub fn ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        egui::Panel::left("sidebar").exact_size(190.0).show(ui, |ui| {
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.add_space(14.0);
                paperplane_badge(ui);
                ui.label(RichText::new("Qwen Skydive").heading().strong());
            });
            ui.add_space(10.0);
            for p in Pane::ALL {
                let sel = self.pane == p;
                let r = ui.add_sized([ui.available_width() - 8.0, 28.0], egui::Button::selectable(sel, p.title()));
                if r.clicked() {
                    self.pane = p;
                }
            }
        });
        egui::CentralPanel::default().show(ui, |ui| {
            ui.add_space(6.0);
            ui.heading(self.pane.title());
            ui.add_space(8.0);
            egui::ScrollArea::vertical().show(ui, |ui| match self.pane {
                Pane::General => self.general(ui),
                Pane::Model => self.model_pane(ui, &ctx),
                Pane::HowTo => how_to(ui),
                Pane::About => about(ui),
            });
        });
    }

    fn general(&mut self, ui: &mut egui::Ui) {
        section(ui, |ui| {
            if ui.checkbox(&mut self.live, "Let Qwen Skydive click and type for me").changed() {
                Settings::shared().set_live(self.live);
                self.changed();
            }
        });
        footer(ui, live_footer(self.live));
        section(ui, |ui| {
            let before = self.hotkey;
            ui.horizontal(|ui| {
                ui.label("Shortcut");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    egui::ComboBox::from_id_salt("hotkey")
                        .selected_text(self.hotkey.label())
                        .show_ui(ui, |ui| {
                            for c in HotkeyChoice::ALL {
                                ui.selectable_value(&mut self.hotkey, c, c.label());
                            }
                        });
                });
            });
            if before != self.hotkey {
                Settings::shared().set_hotkey(self.hotkey);
                self.changed();
            }
        });
        footer(ui, self.hotkey.hint());
        section(ui, |ui| {
            if ui.checkbox(&mut self.launch_at_login, "Open at login").changed() {
                if set_autostart(self.launch_at_login) {
                    self.login_note = None;
                } else {
                    self.launch_at_login = autostart_enabled();
                    self.login_note = Some("Couldn’t change Open at login. The autostart folder in ~/.config may not be writable.".into());
                }
            }
            if let Some(n) = &self.login_note {
                ui.label(RichText::new(n).small().color(Color32::from_rgb(255, 159, 10)));
            }
        });
    }

    fn model_pane(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let s = Settings::shared();
        let key_enabled = s.endpoint_url().is_some() && !s.incomplete_address() && !s.address_has_credentials();
        section(ui, |ui| {
            let w = ui.available_width();
            ui.label("Server address");
            if ui.add(egui::TextEdit::singleline(&mut self.endpoint).desired_width(w)).changed() {
                self.on_endpoint_edited();
            }
            ui.add_space(6.0);
            ui.label("Model");
            if ui.add(egui::TextEdit::singleline(&mut self.model).desired_width(w)).changed() {
                s.set_model(&self.model);
                self.changed();
            }
            ui.add_space(6.0);
            ui.label("API key (optional)");
            let r = ui.add_enabled(
                key_enabled,
                egui::TextEdit::singleline(&mut self.api_key).password(true).desired_width(w),
            );
            if r.changed() {
                self.on_key_edited();
            }
        });
        if self.key_save_failed {
            warn_line(ui, "The key file couldn’t be written. Check the permissions of ~/.config/qwen-skydive, or the old key may come back after a restart.", Color32::from_rgb(255, 69, 58));
        }
        if key_over_plain_http(&self.endpoint, &self.api_key) {
            warn_line(ui, "This address uses plain http, so the key is sent unencrypted. Fine on a private network like Tailscale; avoid it otherwise.", Color32::from_rgb(255, 159, 10));
        }
        footer(ui, "The Basalt server on your DGX Spark or any Blackwell box.");
        section(ui, |ui| {
            ui.horizontal(|ui| {
                match &self.conn {
                    ConnState::Unknown => {
                        ui.label(RichText::new("Not tested yet").color(ui.visuals().weak_text_color()));
                    }
                    ConnState::Testing => {
                        ui.spinner();
                        ui.label(RichText::new("Testing…").color(ui.visuals().weak_text_color()));
                    }
                    ConnState::Ok => {
                        status_dot(ui, Color32::from_rgb(48, 209, 88));
                        ui.label(RichText::new("Connected").color(Color32::from_rgb(48, 209, 88)));
                    }
                    ConnState::Failed(m) => {
                        status_dot(ui, Color32::from_rgb(255, 159, 10));
                        ui.add(egui::Label::new(
                            RichText::new(m).color(Color32::from_rgb(255, 159, 10)),
                        ).wrap());
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Test connection").clicked() {
                        self.test_connection(ctx);
                    }
                });
            });
            ui.add_space(4.0);
            ui.label(RichText::new("A successful test also approves this address to receive clips of your screen while a task runs. Only test servers you own or trust.").small().color(ui.visuals().weak_text_color()));
        });
    }
}

fn how_to(ui: &mut egui::Ui) {
    heading(ui, "Start");
    section(ui, |ui| {
        row(ui, "Summon", "Tap your shortcut, or use the tray icon.");
        row(ui, "Ask", "Type a task and press Return, or tap the mic and say it.");
        row(ui, "Steer", "In preview, type or talk while it works. In live mode, talk (mic on before you start); Esc twice stops.");
    });
    heading(ui, "Take back control");
    section(ui, |ui| {
        row(ui, "Stop", "Press the stop button, your shortcut, or Esc twice.");
        row(ui, "Mouse", "Your mouse and keyboard never interrupt it. Press Esc twice to stop.");
    });
}

fn about(ui: &mut egui::Ui) {
    section(ui, |ui| {
        ui.horizontal(|ui| {
            paperplane_badge(ui);
            ui.vertical(|ui| {
                ui.label(RichText::new("Qwen Skydive").strong());
                ui.label(RichText::new(format!("Version {}", env!("CARGO_PKG_VERSION"))).small().weak());
            });
        });
        ui.add_space(6.0);
        ui.label("Open source (Apache-2.0). Talk or type a task and a Qwen model drives your desktop, on a server you own.");
    });
    section(ui, |ui| {
        ui.label("Coming to CanopyChat, where the rest of the story lives: chat, agents and tools in one app.");
        ui.add_space(4.0);
        if ui.link("canopychat.app").clicked() {
            let _ = std::process::Command::new("xdg-open").arg("https://canopychat.app").spawn();
        }
    });
}

fn row(ui: &mut egui::Ui, title: &str, detail: &str) {
    ui.horizontal_top(|ui| {
        ui.add_sized([70.0, 18.0], egui::Label::new(RichText::new(title).strong()));
        ui.add(egui::Label::new(RichText::new(detail).color(ui.visuals().weak_text_color())).wrap());
    });
    ui.add_space(2.0);
}

fn heading(ui: &mut egui::Ui, t: &str) {
    ui.label(RichText::new(t).small().color(ui.visuals().weak_text_color()));
    ui.add_space(2.0);
}

fn section(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::group(ui.style())
        .fill(Color32::from_white_alpha(10))
        .corner_radius(10.0)
        .inner_margin(12.0)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui);
        });
    ui.add_space(4.0);
}

fn footer(ui: &mut egui::Ui, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).small().color(ui.visuals().weak_text_color())).wrap());
    ui.add_space(10.0);
}

fn warn_line(ui: &mut egui::Ui, text: &str, c: Color32) {
    ui.horizontal_top(|ui| {
        status_dot(ui, c);
        ui.add(egui::Label::new(RichText::new(text).small().color(c)).wrap());
    });
    ui.add_space(4.0);
}

/// A small filled circle in front of a status line (the default font has no check/warning glyphs).
fn status_dot(ui: &mut egui::Ui, c: Color32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(10.0, 14.0), egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), 4.0, c);
}

fn paperplane_badge(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(26.0, 26.0), egui::Sense::hover());
    ui.painter().rect_filled(rect, 6.0, Color32::from_rgb(10, 132, 255));
    let p = |x: f32, y: f32| rect.min + egui::vec2(x, y) * 26.0;
    ui.painter().add(egui::Shape::convex_polygon(
        vec![p(0.82, 0.18), p(0.2, 0.5), p(0.45, 0.58)],
        Color32::WHITE,
        egui::Stroke::NONE,
    ));
    ui.painter().add(egui::Shape::convex_polygon(
        vec![p(0.82, 0.18), p(0.45, 0.58), p(0.52, 0.82)],
        Color32::from_white_alpha(220),
        egui::Stroke::NONE,
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pane_names() {
        assert_eq!(Pane::parse("model"), Some(Pane::Model));
        assert_eq!(Pane::parse("Permissions"), Some(Pane::General));
        assert_eq!(Pane::parse("about"), Some(Pane::HowTo));
        assert_eq!(Pane::parse("nope"), None);
        assert_eq!(Pane::ALL.map(|p| p.title()), ["General", "Model", "How to use", "About"]);
    }

    #[test]
    fn plain_http_key_warning() {
        assert!(key_over_plain_http("http://x/v1/chat/completions", "k"));
        assert!(!key_over_plain_http("https://x", "k"));
        assert!(!key_over_plain_http("http://x", "  "));
    }

    #[test]
    fn footers() {
        assert!(live_footer(true).contains("Esc twice"));
        assert!(live_footer(false).starts_with("Preview mode"));
    }

    #[test]
    fn credentials_detection() {
        assert!(has_credentials("http://user:pw@host/v1"));
        assert!(has_credentials("https://user@host"));
        assert!(!has_credentials("https://host/path@x"));
        assert!(!has_credentials("http://host:80/v1"));
    }

    #[test]
    fn precheck_order() {
        let ok = "http://h/v1/chat/completions";
        assert!(precheck(ok, ok, Some(ok), None).is_ok());
        assert!(precheck(ok, ok, None, None).unwrap_err().contains("valid http(s)"));
        assert!(precheck("http://u:p@h/x", ok, Some(ok), None).unwrap_err().contains("username"));
        assert_eq!(precheck(ok, ok, Some(ok), Some("bad".into())).unwrap_err(), "bad");
        assert!(precheck(" http://other ", ok, Some(ok), None).unwrap_err().contains("changed elsewhere"));
    }

    #[test]
    fn autostart_content() {
        let e = autostart_entry("/opt/qwen skydive/app");
        assert!(e.starts_with("[Desktop Entry]"));
        assert!(e.contains("Exec=\"/opt/qwen skydive/app\""));
    }
}
