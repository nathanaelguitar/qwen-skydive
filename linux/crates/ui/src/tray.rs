//! StatusNotifierItem tray icon (works with GNOME's AppIndicator extension).
//! Menu, as in the Swift status item: Show Skydive / Pause|Resume / Stop / — / Settings… / Quit.

use ksni::blocking::{Handle, TrayMethods};
use ksni::menu::StandardItem;
use ksni::{Icon, MenuItem, Tray};
use std::sync::mpsc::Sender;

/// What a tray click asks of the UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayAction {
    /// "Show Skydive": show and focus the panel (handled inside the UI).
    Show,
    /// "Pause"/"Resume".
    Pause,
    /// "Stop".
    Stop,
    /// "Settings…".
    Settings,
    /// "Quit".
    Quit,
}

/// Menu title of the pause item.
pub fn pause_title(paused: bool) -> &'static str {
    if paused { "Resume" } else { "Pause" }
}

/// The tray model.
pub struct SkydiveTray {
    paused: bool,
    tx: Sender<TrayAction>,
}

impl SkydiveTray {
    fn item(&self, label: &str, action: TrayAction) -> MenuItem<Self> {
        let tx = self.tx.clone();
        StandardItem {
            label: label.into(),
            activate: Box::new(move |_: &mut Self, _| {
                let _ = tx.send(action);
            }),
            ..Default::default()
        }
        .into()
    }
}

impl Tray for SkydiveTray {
    fn id(&self) -> String {
        "qwen-skydive".into()
    }
    fn title(&self) -> String {
        "Skydive".into()
    }
    fn icon_name(&self) -> String {
        String::new()
    }
    fn icon_pixmap(&self) -> Vec<Icon> {
        vec![paperplane_icon(22), paperplane_icon(48)]
    }
    fn menu(&self) -> Vec<MenuItem<Self>> {
        vec![
            self.item("Show Skydive", TrayAction::Show),
            self.item(pause_title(self.paused), TrayAction::Pause),
            self.item("Stop", TrayAction::Stop),
            MenuItem::Separator,
            self.item("Settings…", TrayAction::Settings),
            self.item("Quit", TrayAction::Quit),
        ]
    }
}

/// Handle to a running tray.
pub struct TrayHandle(Handle<SkydiveTray>);

impl TrayHandle {
    /// Starts the tray; clicks arrive on `tx`. `None` when D-Bus is unavailable.
    pub fn spawn(tx: Sender<TrayAction>) -> Option<TrayHandle> {
        let tray = SkydiveTray { paused: false, tx };
        match tray.assume_sni_available(true).spawn() {
            Ok(h) => Some(TrayHandle(h)),
            Err(e) => {
                log::warn!("skydive-ui: tray unavailable: {e}");
                None
            }
        }
    }

    /// Relabels Pause/Resume.
    pub fn set_paused(&self, paused: bool) {
        let _ = self.0.update(|t: &mut SkydiveTray| t.paused = paused);
    }

    /// Removes the icon.
    pub fn shutdown(&self) {
        let _ = self.0.shutdown();
    }
}

/// A white paper plane on a transparent background, ARGB32 big-endian as SNI wants.
pub fn paperplane_icon(size: i32) -> Icon {
    let s = size as f32;
    // Triangle (nose, top-left corner, tail notch) in unit coordinates.
    let tri = [(0.92f32, 0.12f32), (0.10, 0.48), (0.42, 0.58), (0.52, 0.90)];
    let inside = |px: f32, py: f32| -> bool {
        let sign = |a: (f32, f32), b: (f32, f32)| (px - b.0) * (a.1 - b.1) - (a.0 - b.0) * (py - b.1);
        let in_tri = |a, b, c| {
            let d1 = sign(a, b);
            let d2 = sign(b, c);
            let d3 = sign(c, a);
            !((d1 < 0.0 || d2 < 0.0 || d3 < 0.0) && (d1 > 0.0 || d2 > 0.0 || d3 > 0.0))
        };
        in_tri(tri[0], tri[1], tri[2]) || in_tri(tri[0], tri[2], tri[3])
    };
    let mut data = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            // 2x2 supersampling for soft edges.
            let mut cov = 0;
            for sy in 0..2 {
                for sx in 0..2 {
                    let px = (x as f32 + 0.25 + 0.5 * sx as f32) / s;
                    let py = (y as f32 + 0.25 + 0.5 * sy as f32) / s;
                    if inside(px, py) {
                        cov += 1;
                    }
                }
            }
            let a = (cov * 255 / 4) as u8;
            data.extend_from_slice(&[a, 255, 255, 255]);
        }
    }
    Icon { width: size, height: size, data }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pause_label_flips() {
        assert_eq!(pause_title(false), "Pause");
        assert_eq!(pause_title(true), "Resume");
    }

    #[test]
    fn icon_has_pixels_and_right_size() {
        let i = paperplane_icon(22);
        assert_eq!(i.data.len(), 22 * 22 * 4);
        assert!(i.data.chunks(4).any(|p| p[0] == 255), "has opaque pixels");
        assert!(i.data.chunks(4).any(|p| p[0] == 0), "has transparent pixels");
    }

    #[test]
    fn menu_matches_swift_items() {
        let (tx, _rx) = std::sync::mpsc::channel();
        let t = SkydiveTray { paused: true, tx };
        let labels: Vec<String> = t
            .menu()
            .into_iter()
            .map(|m| match m {
                MenuItem::Standard(s) => s.label,
                MenuItem::Separator => "-".into(),
                _ => "?".into(),
            })
            .collect();
        assert_eq!(labels, ["Show Skydive", "Resume", "Stop", "-", "Settings…", "Quit"]);
    }
}
