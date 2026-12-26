//! The eframe application: the root window is the full-screen click-through HUD; the control
//! panel and the settings window are child viewports of it.

use crate::model::*;
use crate::settings_ui::{Pane, SettingsWindow};
use crate::tray::{TrayAction, TrayHandle};
use crate::x11util::{self, ScreenInfo};
use crate::{UiCommand, UiEvent, UiOptions};
use eframe::egui::{
    self, epaint::Shadow, pos2, vec2, Align2, Color32, CornerRadius, FontId, Id, Rect, Sense, Shape,
    Stroke, StrokeKind, ViewportBuilder, ViewportCommand, ViewportId,
};
use std::collections::VecDeque;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const HUD_TITLE: &str = "Skydive HUD";
const PANEL_TITLE: &str = "Skydive";

enum Msg {
    Cmd(UiCommand),
    Tray(TrayAction),
}

type TraySlot = Arc<Mutex<Option<TrayHandle>>>;
type Queue = Arc<Mutex<VecDeque<Msg>>>;

#[allow(deprecated)]
fn id(s: &'static str) -> Id {
    Id::new(s)
}
fn field_id() -> Id {
    id("skydive-field")
}
fn panel_id() -> ViewportId {
    ViewportId::from_hash_of("skydive-panel")
}
fn settings_id() -> ViewportId {
    ViewportId::from_hash_of("skydive-settings")
}

struct SkydiveApp {
    events: Sender<UiEvent>,
    queue: Queue,
    screen: ScreenInfo,
    placed_ppp: f32,
    started: Instant,
    panel: PanelModel,
    hud: HudModel,
    countdown: Option<Countdown>,
    settings: SettingsWindow,
    tray: TraySlot,
    // panel window bookkeeping
    panel_created: bool,
    panel_wanted_last: bool,
    settle_frames: u8,
    panel_focused: bool,
    focus_pending: bool,
    quiet_show: bool,
    prev_active: Option<u32>,
    settings_created: bool,
}

pub fn run(opts: UiOptions, events: Sender<UiEvent>, commands: Receiver<UiCommand>) -> anyhow::Result<()> {
    let screen = x11util::primary_screen();
    let hud_builder = ViewportBuilder::default()
        .with_title(HUD_TITLE)
        .with_decorations(false)
        .with_transparent(true)
        .with_always_on_top()
        .with_resizable(false)
        .with_mouse_passthrough(true)
        // Override-redirect: no window-manager frame, so the empty input region really lets
        // every click through (a WM frame would catch them), and it always stays on top.
        .with_window_type(egui::viewport::X11WindowType::Dock)
        .with_override_redirect(true)
        .with_position(pos2(screen.monitor.x as f32, screen.monitor.y as f32))
        .with_inner_size(vec2(screen.monitor.w as f32, screen.monitor.h as f32));
    let options = eframe::NativeOptions {
        viewport: hud_builder,
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    let queue: Queue = Arc::new(Mutex::new(VecDeque::new()));
    let q2 = queue.clone();
    eframe::run_native(
        "Skydive",
        options,
        Box::new(move |cc| {
            let ctx = cc.egui_ctx.clone();
            style(&ctx);
            // Commands from the app thread -> queue, then wake the UI.
            {
                let (q, ctx) = (q2.clone(), ctx.clone());
                std::thread::spawn(move || {
                    while let Ok(c) = commands.recv() {
                        q.lock().unwrap().push_back(Msg::Cmd(c));
                        ctx.request_repaint();
                    }
                });
            }
            // The tray registers on D-Bus, which can take long or hang when there is no
            // session bus: never block the UI on it.
            let tray: TraySlot = Arc::new(Mutex::new(None));
            if opts.tray {
                let (tx, rx) = channel();
                {
                    let (q, ctx) = (q2.clone(), ctx.clone());
                    std::thread::spawn(move || {
                        while let Ok(a) = rx.recv() {
                            q.lock().unwrap().push_back(Msg::Tray(a));
                            ctx.request_repaint();
                        }
                    });
                }
                let slot = tray.clone();
                std::thread::spawn(move || {
                    // `spawn` can block for as long as the tray lives.
                    if let Some(h) = TrayHandle::spawn(tx) {
                        *slot.lock().unwrap() = Some(h);
                    }
                });
            }
            let mut panel = PanelModel::new(opts.live);
            panel.visible = opts.show_panel;
            Ok(Box::new(SkydiveApp {
                settings: SettingsWindow::new(events.clone()),
                events,
                queue: q2,
                screen,
                placed_ppp: 1.0,
                started: Instant::now(),
                panel,
                hud: HudModel::default(),
                countdown: None,
                tray,
                panel_created: false,
                panel_wanted_last: false,
                settle_frames: 0,
                panel_focused: false,
                focus_pending: false,
                quiet_show: true,
                prev_active: None,
                settings_created: false,
            }))
        }),
    )
    .map_err(|e| anyhow::anyhow!("ui failed: {e}"))
}

fn style(ctx: &egui::Context) {
    ctx.set_visuals(egui::Visuals::dark());
    ctx.global_style_mut(|s| {
        s.visuals.window_shadow = Shadow::NONE;
    });
}

fn c(rgb: [u8; 3], a: f32) -> Color32 {
    Color32::from_rgba_unmultiplied(rgb[0], rgb[1], rgb[2], (a.clamp(0.0, 1.0) * 255.0).round() as u8)
}

impl SkydiveApp {
    fn send(&self, e: UiEvent) {
        let _ = self.events.send(e);
    }

    fn drain(&mut self, ctx: &egui::Context) {
        loop {
            let m = self.queue.lock().unwrap().pop_front();
            match m {
                Some(Msg::Cmd(c)) => self.command(c, ctx),
                Some(Msg::Tray(a)) => self.tray_action(a, ctx),
                None => break,
            }
        }
    }

    fn tray_action(&mut self, a: TrayAction, ctx: &egui::Context) {
        match a {
            TrayAction::Show => self.show_panel(ctx),
            TrayAction::Pause => {
                self.cancel_countdown_by_user();
                self.send(UiEvent::TogglePause)
            }
            TrayAction::Stop => {
                self.cancel_countdown_by_user();
                self.send(UiEvent::Stop)
            }
            TrayAction::Settings => self.send(UiEvent::ShowSettings),
            TrayAction::Quit => self.send(UiEvent::Quit),
        }
    }

    fn cancel_countdown_by_user(&mut self) {
        if self.countdown.take().is_some() {
            self.hud.clear();
            self.send(UiEvent::CountdownCancelled);
        }
    }

    fn command(&mut self, cmd: UiCommand, ctx: &egui::Context) {
        let now = Instant::now();
        match cmd {
            UiCommand::Show => self.show_panel(ctx),
            UiCommand::Hide => self.hide_panel(ctx),
            UiCommand::Toggle => {
                if self.panel.visible && self.panel_focused {
                    self.hide_panel(ctx)
                } else {
                    self.show_panel(ctx)
                }
            }
            UiCommand::Present { status, points, telemetry, message, seconds } => {
                self.countdown = None;
                self.hud.present(&status, points, &telemetry, &message, seconds, now);
                self.panel.set_status(&status, now);
            }
            UiCommand::ClearHud => {
                self.countdown = None;
                self.hud.clear();
            }
            UiCommand::SetRunning { running, live } => {
                self.panel.set_running(running, live);
                if running {
                    self.release_focus(ctx);
                }
            }
            UiCommand::SetPaused(p) => {
                self.panel.set_paused(p);
                if let Some(t) = &*self.tray.lock().unwrap() {
                    t.set_paused(p);
                }
            }
            UiCommand::SetMic(on) => self.panel.set_mic(on),
            UiCommand::SetPlaceholder(s) => self.panel.placeholder = s,
            UiCommand::SetText(s) | UiCommand::RestoreDraft(s) => self.panel.text = s,
            UiCommand::SetLive(l) => self.panel.set_live(l),
            UiCommand::Countdown { reason, seconds } => {
                self.hud.clear();
                self.countdown = Some(Countdown::start(&reason, seconds, now));
                self.panel.set_status("need_input", now);
            }
            UiCommand::CancelCountdown => {
                self.countdown = None;
                self.hud.clear();
            }
            UiCommand::ShowSettings { pane } => {
                self.settings.show(pane.as_deref().and_then(Pane::parse));
                if self.settings_created {
                    ctx.send_viewport_cmd_to(settings_id(), ViewportCommand::Focus);
                }
            }
            UiCommand::Quit => {
                if let Some(t) = &*self.tray.lock().unwrap() {
                    t.shutdown();
                }
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
        }
        ctx.request_repaint();
    }

    fn show_panel(&mut self, ctx: &egui::Context) {
        self.panel.visible = true;
        // During a live run the agent types: the panel must not take the keys.
        if self.panel.running && self.panel.live {
            return;
        }
        if !self.panel_focused {
            self.prev_active = x11util::foreign_active_window();
        }
        self.quiet_show = false;
        self.focus_pending = true;
        if self.panel_created {
            ctx.send_viewport_cmd_to(panel_id(), ViewportCommand::Focus);
        }
    }

    fn hide_panel(&mut self, _ctx: &egui::Context) {
        if !self.panel.visible {
            return;
        }
        self.panel.visible = false;
        self.give_keys_back();
        self.send(UiEvent::Dismissed);
        // A hidden panel must not keep listening.
        if self.panel.mic_on {
            self.panel.set_mic(false);
            self.send(UiEvent::Mic(false));
        }
    }

    /// Hands the keyboard focus back to the app that had it before the panel took it.
    fn give_keys_back(&mut self) {
        self.panel_focused = false;
        self.focus_pending = false;
        if let Some(w) = self.prev_active.take() {
            std::thread::spawn(move || x11util::activate_window(w));
        }
    }

    fn release_focus(&mut self, ctx: &egui::Context) {
        ctx.memory_mut(|m| m.surrender_focus(field_id()));
        if self.panel_focused {
            self.give_keys_back();
        }
    }

    // ------------------------------------------------------------ HUD

    fn paint_hud(&mut self, ui: &mut egui::Ui, now: Instant) {
        let rect = ui.max_rect();
        let ppp = ui.ctx().pixels_per_point();
        let painter = ui.painter().clone();
        let (w, h) = (rect.width(), rect.height());

        // During a live run the panel window is gone (nothing may catch a click or the keys):
        // its status-only look is drawn here instead, in the click-through window.
        if self.panel.visible && self.panel.pass_through() {
            let origin = panel_origin(self.work_logical(ppp));
            let base = pos2(
                rect.min.x + origin[0] - self.screen.monitor.x as f32 / ppp,
                rect.min.y + origin[1] - self.screen.monitor.y as f32 / ppp,
            );
            let t = now.duration_since(self.started).as_secs_f64();
            draw_panel(&painter, None, base, &mut self.panel, t, false);
        }

        let (message, status_has) = match &self.countdown {
            Some(cd) => (cd.message(now).unwrap_or_default(), true),
            None => (self.hud.message.clone(), self.hud.has_content()),
        };
        let alpha = if self.countdown.is_some() { 1.0 } else { self.hud.alpha(now) };
        if !status_has || alpha <= 0.0 {
            return;
        }

        // Numbered target rings.
        let multi = self.hud.points.len() > 1;
        for (i, p) in self.hud.points.iter().enumerate() {
            let [x, y] = ring_center(*p, w, h);
            let ctr = pos2(rect.min.x + x, rect.min.y + y);
            let cyan = Accent::Cyan.rgb();
            painter.circle_filled(ctr, 30.0, c(cyan, 0.16 * alpha));
            painter.circle_stroke(ctr, 18.0, Stroke::new(3.5, c([255, 255, 255], 0.95 * alpha)));
            painter.circle_stroke(ctr, 18.0, Stroke::new(2.0, c(cyan, alpha)));
            painter.circle_filled(ctr, 3.5, c(cyan, alpha));
            if multi {
                let chip = ctr + vec2(25.0, -25.0);
                painter.circle_filled(chip, 11.0, c([0, 0, 0], 0.78 * alpha));
                painter.text(
                    chip,
                    Align2::CENTER_CENTER,
                    format!("{}", i + 1),
                    FontId::proportional(12.0),
                    c([255, 255, 255], alpha),
                );
            }
        }

        // Speech bubble under the pill.
        if !message.is_empty() {
            let galley = painter.layout(
                message,
                FontId::proportional(20.0),
                c([20, 20, 20], alpha),
                440.0,
            );
            let galley = {
                // Centre every line (NSTextAlignmentCenter).
                let mut job = egui::text::LayoutJob::single_section(
                    galley.text().to_string(),
                    egui::TextFormat::simple(FontId::proportional(20.0), c([20, 20, 20], alpha)),
                );
                job.wrap.max_width = 440.0;
                job.halign = egui::Align::Center;
                painter.layout_job(job)
            };
            let [bw, bh] = bubble_size([galley.size().x, galley.size().y]);
            let panel_y = self.panel_logical_y(ppp);
            let anchor = pill_bottom(panel_y, self.screen.monitor.y as f32 / ppp);
            let top = rect.min.y + anchor + 14.0;
            let bubble = Rect::from_min_size(pos2(rect.center().x - bw / 2.0, top), vec2(bw, bh));
            let r = CornerRadius::same(26);
            painter.add(
                Shadow { offset: [0, 5], blur: 22, spread: 0, color: c([0, 0, 0], 0.28 * alpha) }
                    .as_shape(bubble, r),
            );
            painter.rect_filled(bubble, r, c([255, 255, 255], 0.97 * alpha));
            // `halign = Center` positions the galley around the given x.
            painter.galley(pos2(bubble.center().x, bubble.min.y + 16.0), galley, c([20, 20, 20], alpha));
        }
    }

    fn panel_logical_y(&self, ppp: f32) -> f32 {
        panel_origin(self.work_logical(ppp))[1]
    }

    fn work_logical(&self, ppp: f32) -> [f32; 4] {
        let w = self.screen.work;
        [w.x as f32 / ppp, w.y as f32 / ppp, w.w as f32 / ppp, w.h as f32 / ppp]
    }

    // ------------------------------------------------------------ panel

    fn show_panel_viewport(&mut self, ctx: &egui::Context, now: Instant) {
        // The window exists only while it can be used: hidden, or during a live run (when the
        // HUD draws the status-only pill), egui destroys it and recreates it on the next show.
        if !self.panel.visible || self.panel.pass_through() {
            if self.panel_created {
                self.panel_created = false;
                self.panel_focused = false;
            }
            return;
        }
        let ppp = ctx.pixels_per_point();
        let origin = panel_origin(self.work_logical(ppp));
        let mut builder = ViewportBuilder::default()
            .with_title(PANEL_TITLE)
            .with_decorations(false)
            .with_transparent(true)
            .with_always_on_top()
            .with_resizable(false)
            .with_window_type(egui::viewport::X11WindowType::Utility)
            .with_position(pos2(origin[0], origin[1]))
            .with_inner_size(vec2(PANEL_SIZE[0], PANEL_SIZE[1]));
        if self.quiet_show {
            builder = builder.with_active(false);
        }
        let t = now.duration_since(self.started).as_secs_f64();
        let mut ev: Vec<UiEvent> = Vec::new();
        let mut hide = false;
        let mut focus_now = std::mem::take(&mut self.focus_pending);
        let mut focused = self.panel_focused;
        let mut cd_cancel = false;
        let ctx2 = ctx.clone();
        ctx.show_viewport_immediate(panel_id(), builder, |ui, _class| {
            focused = ctx2.input(|i| i.viewport().focused.unwrap_or(false));
            egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| {
                let painter = ui.painter().clone();
                let out = draw_panel(&painter, Some(ui), egui::Pos2::ZERO, &mut self.panel, t, focus_now);
                focus_now = false;
                ev.extend(out.events);
                hide |= out.hide;
                cd_cancel |= out.cancel_countdown;
            });
        });
        self.panel_focused = focused;
        if !self.panel_created {
            // (Re)created: the window manager hints belong to the window, so set them again.
            self.panel_created = true;
            x11util::apply_overlay_hints_soon(PANEL_TITLE);
            if !self.quiet_show {
                ctx.send_viewport_cmd_to(panel_id(), ViewportCommand::Focus);
            }
        }
        if cd_cancel {
            self.cancel_countdown_by_user();
        }
        // Publish before the events leave: the app reads the (now emptied) draft when it handles Submit.
        crate::shared::publish(self.panel.visible, self.settings.open, &self.panel.text);
        for e in ev {
            self.send(e);
        }
        if hide {
            self.hide_panel(ctx);
        }
    }

    fn show_settings_viewport(&mut self, ctx: &egui::Context, now: Instant) {
        if !self.settings.open {
            self.settings_created = false;
            return;
        }
        self.settings.tick(now);
        let builder = ViewportBuilder::default()
            .with_title("Qwen Skydive")
            .with_inner_size(vec2(crate::settings_ui::WINDOW_SIZE[0], crate::settings_ui::WINDOW_SIZE[1]))
            .with_resizable(false)
            .with_maximize_button(false);
        let mut close = false;
        let ctx2 = ctx.clone();
        ctx.show_viewport_immediate(settings_id(), builder, |ui, _| {
            self.settings.ui(ui);
            if ctx2.input(|i| i.viewport().close_requested()) {
                close = true;
            }
        });
        if !self.settings_created {
            self.settings_created = true;
            ctx.send_viewport_cmd_to(settings_id(), ViewportCommand::Focus);
        }
        if close {
            self.settings.close();
            self.settings_created = false;
        }
    }
}

impl eframe::App for SkydiveApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0; 4]
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain(ctx);
        crate::shared::publish(self.panel.visible, self.settings.open, &self.panel.text);
        let now = Instant::now();
        self.panel.tick(now);
        if self.hud.expire(now) {
            ctx.request_repaint();
        }
        if self.countdown.as_ref().is_some_and(|c| c.remaining(now).is_none()) {
            self.countdown = None;
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let now = Instant::now();
        let ppp = ctx.pixels_per_point();
        if (ppp - self.placed_ppp).abs() > f32::EPSILON {
            // First frame with the real scale: place the HUD on the primary monitor in points.
            self.placed_ppp = ppp;
            let m = self.screen.monitor;
            ctx.send_viewport_cmd(ViewportCommand::OuterPosition(pos2(m.x as f32 / ppp, m.y as f32 / ppp)));
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(vec2(m.w as f32 / ppp, m.h as f32 / ppp)));
        }

        self.paint_hud(ui, now);
        self.show_panel_viewport(&ctx, now);
        self.show_settings_viewport(&ctx, now);
        crate::shared::publish(self.panel.visible, self.settings.open, &self.panel.text);

        // Keep animating only while something is moving.
        let mut next: Option<Duration> = None;
        let mut want = |d: Duration| next = Some(next.map_or(d, |n| n.min(d)));
        // egui creates/destroys a window one pass after the request: run a few extra passes
        // whenever the panel window is added or removed.
        let wanted = self.panel.visible && !self.panel.pass_through();
        if wanted != self.panel_wanted_last {
            self.panel_wanted_last = wanted;
            self.settle_frames = 4;
        }
        if self.settle_frames > 0 {
            self.settle_frames -= 1;
            want(Duration::from_millis(30));
        }

        if let Some(d) = self.hud.wake_in(now) {
            want(d);
        }
        if let Some(d) = self.countdown.as_ref().and_then(|c| c.wake_in(now)) {
            want(d);
        }
        // The pulsing dot.
        if self.panel.visible && self.panel.accent == Accent::Cyan {
            want(Duration::from_millis(50));
        }
        if let Some(dl) = self.panel.next_deadline() {
            want(dl.saturating_duration_since(now));
        }
        if let Some(dl) = self.settings.next_deadline() {
            want(dl.saturating_duration_since(now));
        }
        if let Some(d) = next {
            ctx.request_repaint_after(d);
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if let Some(t) = &*self.tray.lock().unwrap() {
            t.shutdown();
        }
        self.settings.close();
    }
}

// ---------------------------------------------------------------- panel drawing

struct PanelOut {
    events: Vec<UiEvent>,
    hide: bool,
    cancel_countdown: bool,
}

/// Position of a control inside the panel window: pill-relative x, size, vertically centred.
fn ctl_rect(pill: Rect, x: f32, size: f32) -> Rect {
    Rect::from_min_size(pos2(pill.min.x + x, pill.min.y + (PILL_SIZE[1] - size) / 2.0), vec2(size, size))
}

/// Draws the pill at `base` (the top-left of the panel window in `painter` coordinates).
/// With `ui == None` it is only painted (the status-only look drawn into the HUD during a
/// live run, when the panel window itself is gone so nothing can catch a click).
fn draw_panel(
    painter: &egui::Painter,
    mut ui: Option<&mut egui::Ui>,
    base: egui::Pos2,
    m: &mut PanelModel,
    t: f64,
    focus_now: bool,
) -> PanelOut {
    let mut out = PanelOut { events: vec![], hide: false, cancel_countdown: false };
    let l = m.layout();
    let pill = Rect::from_min_size(base + vec2(PILL_INSET, PILL_INSET), vec2(PILL_SIZE[0], PILL_SIZE[1]));
    let rounding = CornerRadius::same(18);
    let accent = m.accent;
    let ac = accent.rgb();

    // Shadow / glow.
    let shadow = if accent == Accent::Idle {
        Shadow { offset: [0, 4], blur: 14, spread: 0, color: c([0, 0, 0], 0.4) }
    } else {
        Shadow { offset: [0, 0], blur: 12, spread: 0, color: c(ac, 0.5) }
    };
    painter.add(shadow.as_shape(pill, rounding));
    painter.rect_filled(pill, rounding, c([23, 23, 23], 0.94));
    let border = if accent == Accent::Idle { c([255, 255, 255], 0.14) } else { c(ac, 0.85) };
    painter.rect_stroke(pill, rounding, Stroke::new(1.0, border), StrokeKind::Inside);

    // Status dot.
    let dot_c = pill.min + vec2(14.0 + 4.0, 18.0);
    let op = m.dot_opacity(t);
    if accent == Accent::Idle {
        painter.circle_filled(dot_c, 4.0, c([255, 255, 255], 0.38));
    } else {
        painter.add(
            Shadow { offset: [0, 0], blur: 6, spread: 1, color: c(ac, 0.9 * op) }
                .as_shape(Rect::from_center_size(dot_c, vec2(8.0, 8.0)), CornerRadius::same(4)),
        );
        painter.circle_filled(dot_c, 4.0, c(ac, op));
    }

    // Text field (placeholder drawn by hand so it truncates with an ellipsis like AppKit).
    let field = Rect::from_min_size(pill.min + vec2(30.0, 7.0), vec2(l.field_width, 22.0));
    let fid = field_id();
    let font = FontId::proportional(13.0);
    let resp = ui.as_deref_mut().map(|ui| {
        ui.put(
            field,
            egui::TextEdit::singleline(&mut m.text)
                .id(fid)
                .frame(egui::Frame::NONE)
                .font(font.clone())
                .text_color(Color32::WHITE)
                .align(Align2::LEFT_CENTER)
                .margin(egui::Margin::ZERO)
                .interactive(l.field_editable),
        )
    });
    if resp.is_none() && !m.text.is_empty() {
        painter.text(
            pos2(field.min.x, field.center().y),
            Align2::LEFT_CENTER,
            &m.text,
            font.clone(),
            Color32::WHITE,
        );
    }
    if m.text.is_empty() {
        let mut job = egui::text::LayoutJob::single_section(
            m.placeholder.clone(),
            egui::TextFormat::simple(font, c([255, 255, 255], 0.5)),
        );
        job.wrap.max_width = l.field_width;
        job.wrap.max_rows = 1;
        job.wrap.break_anywhere = true;
        job.wrap.overflow_character = Some('…');
        let g = painter.layout_job(job);
        let pos = pos2(field.min.x, field.center().y - g.size().y / 2.0);
        painter.galley(pos, g, Color32::WHITE);
    }
    if let (Some(ui), Some(resp)) = (ui.as_deref_mut(), resp.as_ref()) {
        if focus_now && l.field_editable {
            ui.ctx().memory_mut(|mem| mem.request_focus(fid));
        }
        if l.field_editable {
            let (enter, esc) = ui.ctx().input(|i| (i.key_pressed(egui::Key::Enter), i.key_pressed(egui::Key::Escape)));
            if resp.has_focus() || resp.lost_focus() {
                if enter {
                    if let Some(text) = m.take_submit() {
                        out.events.push(UiEvent::Submit(text));
                        ui.ctx().memory_mut(|mem| mem.surrender_focus(fid));
                    }
                } else if esc && !m.running {
                    // Single Esc closes an idle panel; double Esc is the kill switch.
                    out.hide = true;
                }
            }
        }
    }

    // PREVIEW tag.
    if l.preview_visible {
        let tag = Rect::from_min_size(pill.min + vec2(134.0, 10.0), vec2(56.0, 16.0));
        painter.rect_stroke(tag, CornerRadius::same(8), Stroke::new(1.0, c([255, 255, 255], 0.2)), StrokeKind::Inside);
        painter.text(
            tag.center(),
            Align2::CENTER_CENTER,
            "PREVIEW",
            FontId::proportional(9.0),
            c([255, 255, 255], 0.55),
        );
    }

    // Pause / resume.
    if l.pause_visible {
        let r = ctl_rect(pill, 196.0, 24.0);
        let resp = ui.as_deref_mut().map(|ui| ui.interact(r, id("pause"), Sense::click()));
        white_disc(painter, r, resp.as_ref().is_some_and(|r| r.is_pointer_button_down_on()));
        if m.paused {
            icon_play(painter, r.center(), Color32::BLACK);
        } else {
            icon_pause(painter, r.center(), Color32::BLACK);
        }
        if resp.as_ref().is_some_and(|r| r.clicked()) {
            out.cancel_countdown = true;
            out.events.push(UiEvent::TogglePause);
        }
    }
    // Mic.
    if l.mic_visible {
        let r = ctl_rect(pill, 224.0, 24.0);
        let tint = if m.mic_on { c(MIC_RED, 1.0) } else { c([255, 255, 255], 0.8) };
        icon_mic(painter, r.center(), tint);
        if let (true, Some(ui)) = (l.mic_enabled, ui.as_deref_mut()) {
            let resp = ui.interact(r, id("mic"), Sense::click());
            if resp.clicked() {
                m.mic_on = !m.mic_on;
                out.events.push(UiEvent::Mic(m.mic_on));
            }
        }
    }
    // Stop.
    if l.stop_visible {
        let r = ctl_rect(pill, 252.0, 24.0);
        let resp = ui.as_deref_mut().map(|ui| ui.interact(r, id("stop"), Sense::click()));
        white_disc(painter, r, resp.as_ref().is_some_and(|r| r.is_pointer_button_down_on()));
        icon_stop(painter, r.center(), Color32::BLACK);
        if resp.as_ref().is_some_and(|r| r.clicked()) {
            out.cancel_countdown = true;
            out.events.push(UiEvent::Stop);
        }
    }
    // Close.
    if l.close_visible {
        let r = ctl_rect(pill, 254.0, 20.0);
        let resp = ui.as_deref_mut().map(|ui| ui.interact(r, id("close"), Sense::click()));
        icon_xmark(painter, r.center(), c([255, 255, 255], 0.55));
        if resp.as_ref().is_some_and(|r| r.clicked()) {
            out.hide = true;
        }
    }
    out
}

fn white_disc(p: &egui::Painter, r: Rect, pressed: bool) {
    p.circle_filled(r.center(), 12.0, c([255, 255, 255], if pressed { 0.7 } else { 1.0 }));
}

fn icon_stop(p: &egui::Painter, ctr: egui::Pos2, col: Color32) {
    p.rect_filled(Rect::from_center_size(ctr, vec2(9.0, 9.0)), CornerRadius::same(2), col);
}

fn icon_pause(p: &egui::Painter, ctr: egui::Pos2, col: Color32) {
    for dx in [-2.9, 2.9] {
        p.rect_filled(Rect::from_center_size(ctr + vec2(dx, 0.0), vec2(3.2, 10.0)), CornerRadius::same(1), col);
    }
}

fn icon_play(p: &egui::Painter, ctr: egui::Pos2, col: Color32) {
    p.add(Shape::convex_polygon(
        vec![ctr + vec2(-3.5, -5.5), ctr + vec2(-3.5, 5.5), ctr + vec2(5.5, 0.0)],
        col,
        Stroke::new(1.0, col),
    ));
}

fn icon_xmark(p: &egui::Painter, ctr: egui::Pos2, col: Color32) {
    let s = Stroke::new(1.6, col);
    p.line_segment([ctr + vec2(-4.0, -4.0), ctr + vec2(4.0, 4.0)], s);
    p.line_segment([ctr + vec2(-4.0, 4.0), ctr + vec2(4.0, -4.0)], s);
}

fn icon_mic(p: &egui::Painter, ctr: egui::Pos2, col: Color32) {
    // Capsule.
    p.rect_filled(Rect::from_center_size(ctr + vec2(0.0, -2.0), vec2(5.6, 9.5)), CornerRadius::same(3), col);
    // Cradle arc below it.
    let s = Stroke::new(1.3, col);
    let centre = ctr + vec2(0.0, -1.0);
    let pts: Vec<_> = (0..=16)
        .map(|i| {
            let a = std::f32::consts::PI * i as f32 / 16.0;
            centre + vec2(4.4 * a.cos(), 3.2 * a.sin() + 0.5)
        })
        .collect();
    p.add(Shape::line(pts, s));
    p.line_segment([ctr + vec2(0.0, 2.7), ctr + vec2(0.0, 5.6)], s);
    p.line_segment([ctr + vec2(-2.4, 5.6), ctr + vec2(2.4, 5.6)], s);
}

