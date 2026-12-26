//! Small X11 helpers: primary monitor / work area lookup and window-manager hints
//! (skip taskbar, above, sticky) for windows found by title.

use x11rb::connection::Connection;
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::xproto::{
    AtomEnum, ClientMessageEvent, ConnectionExt as _, EventMask, Window,
};
use x11rb::rust_connection::RustConnection;

/// Geometry of a monitor in physical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    /// Left.
    pub x: i32,
    /// Top.
    pub y: i32,
    /// Width.
    pub w: u32,
    /// Height.
    pub h: u32,
}

/// The primary monitor and its usable work area.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScreenInfo {
    /// Full primary monitor.
    pub monitor: Rect,
    /// Part of it not covered by panels (the visible frame).
    pub work: Rect,
}

impl ScreenInfo {
    /// Fallback when X cannot be queried (matches the Swift fallback size).
    pub fn fallback() -> Self {
        let r = Rect { x: 0, y: 0, w: 1440, h: 900 };
        ScreenInfo { monitor: r, work: Rect { y: 0, h: 860, ..r } }
    }
}

/// Intersects the `_NET_WORKAREA` (whole desktop) with the monitor.
pub fn intersect(a: Rect, b: Rect) -> Rect {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = (a.x + a.w as i32).min(b.x + b.w as i32);
    let y1 = (a.y + a.h as i32).min(b.y + b.h as i32);
    if x1 <= x0 || y1 <= y0 {
        return a;
    }
    Rect { x: x0, y: y0, w: (x1 - x0) as u32, h: (y1 - y0) as u32 }
}

/// Queries the primary monitor (RandR) and the work area. Never fails: falls back to a default.
pub fn primary_screen() -> ScreenInfo {
    query_screen().unwrap_or_else(ScreenInfo::fallback)
}

fn atom(conn: &RustConnection, name: &str) -> Option<u32> {
    Some(conn.intern_atom(false, name.as_bytes()).ok()?.reply().ok()?.atom)
}

fn query_screen() -> Option<ScreenInfo> {
    let (conn, num) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots[num].root;
    let mons = conn.randr_get_monitors(root, true).ok()?.reply().ok()?;
    let monitor = match mons.monitors.iter().find(|m| m.primary).or_else(|| mons.monitors.first()) {
        Some(m) => Rect { x: m.x as i32, y: m.y as i32, w: m.width as u32, h: m.height as u32 },
        // No RandR monitor (headless, or an output that is not connected): use the whole screen.
        None => {
            let s = &conn.setup().roots[num];
            Rect { x: 0, y: 0, w: s.width_in_pixels as u32, h: s.height_in_pixels as u32 }
        }
    };
    let mut work = monitor;
    if let Some(a) = atom(&conn, "_NET_WORKAREA") {
        if let Ok(r) = conn.get_property(false, root, a, AtomEnum::CARDINAL, 0, 4).ok()?.reply() {
            if let Some(v) = r.value32().map(|v| v.collect::<Vec<_>>()) {
                if v.len() >= 4 {
                    // The work area of the first desktop spans every monitor: clip it to ours.
                    let wa = Rect { x: v[0] as i32, y: v[1] as i32, w: v[2], h: v[3] };
                    work = intersect(monitor, wa);
                }
            }
        }
    }
    Some(ScreenInfo { monitor, work })
}

fn find_window_by_title(conn: &RustConnection, root: Window, title: &str) -> Option<Window> {
    let list = atom(conn, "_NET_CLIENT_LIST")?;
    let name = atom(conn, "_NET_WM_NAME")?;
    let utf8 = atom(conn, "UTF8_STRING")?;
    let r = conn.get_property(false, root, list, AtomEnum::WINDOW, 0, 4096).ok()?.reply().ok()?;
    for w in r.value32()? {
        if let Ok(Ok(p)) = conn.get_property(false, w, name, utf8, 0, 256).map(|c| c.reply()) {
            if p.value == title.as_bytes() {
                return Some(w);
            }
        }
    }
    None
}

/// Asks the window manager to keep the window above others, off the taskbar/pager and on
/// every workspace. Returns false when no managed window with this title exists (yet).
pub fn apply_overlay_hints(title: &str) -> bool {
    let Ok((conn, num)) = x11rb::connect(None) else { return false };
    let root = conn.setup().roots[num].root;
    let Some(win) = find_window_by_title(&conn, root, title) else { return false };
    let (Some(state), Some(skip_t), Some(skip_p), Some(above), Some(sticky)) = (
        atom(&conn, "_NET_WM_STATE"),
        atom(&conn, "_NET_WM_STATE_SKIP_TASKBAR"),
        atom(&conn, "_NET_WM_STATE_SKIP_PAGER"),
        atom(&conn, "_NET_WM_STATE_ABOVE"),
        atom(&conn, "_NET_WM_STATE_STICKY"),
    ) else {
        return false;
    };
    for (a, b) in [(skip_t, skip_p), (above, sticky)] {
        let ev = ClientMessageEvent::new(32, win, state, [1u32, a, b, 1, 0]);
        let _ = conn.send_event(
            false,
            root,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            ev,
        );
    }
    let _ = conn.flush();
    true
}

/// The `_NET_WM_STATE` atoms currently set on the managed window titled `title`.
pub fn window_states(title: &str) -> Option<Vec<String>> {
    let (conn, num) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots[num].root;
    let win = find_window_by_title(&conn, root, title)?;
    let st = atom(&conn, "_NET_WM_STATE")?;
    let r = conn.get_property(false, win, st, AtomEnum::ATOM, 0, 32).ok()?.reply().ok()?;
    let atoms: Vec<u32> = r.value32().map(|v| v.collect()).unwrap_or_default();
    Some(
        atoms
            .into_iter()
            .filter_map(|a| conn.get_atom_name(a).ok()?.reply().ok())
            .map(|n| String::from_utf8_lossy(&n.name).into_owned())
            .collect(),
    )
}

/// Applies [`apply_overlay_hints`] on a short-lived thread and re-sends them until the window
/// manager reports skip-taskbar and above (some ignore requests that arrive too early).
pub fn apply_overlay_hints_soon(title: &'static str) {
    std::thread::spawn(move || {
        for _ in 0..40 {
            if apply_overlay_hints(title) {
                std::thread::sleep(std::time::Duration::from_millis(120));
                let have = window_states(title).unwrap_or_default();
                if have.iter().any(|s| s == "_NET_WM_STATE_SKIP_TASKBAR") && have.iter().any(|s| s == "_NET_WM_STATE_ABOVE") {
                    return;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(150));
        }
        log::warn!("skydive-ui: window {title:?} not found or hints not accepted");
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intersect_clips_to_monitor() {
        let mon = Rect { x: 0, y: 0, w: 1920, h: 1080 };
        let wa = Rect { x: 0, y: 27, w: 3840, h: 1053 };
        assert_eq!(intersect(mon, wa), Rect { x: 0, y: 27, w: 1920, h: 1053 });
    }

    #[test]
    fn disjoint_keeps_monitor() {
        let mon = Rect { x: 0, y: 0, w: 10, h: 10 };
        let wa = Rect { x: 50, y: 50, w: 10, h: 10 };
        assert_eq!(intersect(mon, wa), mon);
    }

    #[test]
    fn fallback_is_sane() {
        let f = ScreenInfo::fallback();
        assert_eq!((f.monitor.w, f.work.h), (1440, 860));
    }
}

/// The currently active (focused) managed window, if any.
pub fn active_window() -> Option<u32> {
    let (conn, num) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots[num].root;
    let a = atom(&conn, "_NET_ACTIVE_WINDOW")?;
    let r = conn.get_property(false, root, a, AtomEnum::WINDOW, 0, 1).ok()?.reply().ok()?;
    let w = r.value32()?.next();
    w.filter(|w| *w != 0)
}

/// Process id owning a window (`_NET_WM_PID`).
pub fn window_pid(win: u32) -> Option<u32> {
    let (conn, _) = x11rb::connect(None).ok()?;
    let a = atom(&conn, "_NET_WM_PID")?;
    let r = conn.get_property(false, win, a, AtomEnum::CARDINAL, 0, 1).ok()?.reply().ok()?;
    let v = r.value32()?.next();
    v
}

/// Window that has the keyboard focus and is not one of ours: remembered when the panel
/// takes the keys, so they can be handed back (the Swift panel never stole them at all).
pub fn foreign_active_window() -> Option<u32> {
    let w = active_window()?;
    if window_pid(w) == Some(std::process::id()) { None } else { Some(w) }
}

/// Gives the keyboard focus to `win` through the window manager (`_NET_ACTIVE_WINDOW`).
pub fn activate_window(win: u32) {
    let Ok((conn, num)) = x11rb::connect(None) else { return };
    let root = conn.setup().roots[num].root;
    let Some(a) = atom(&conn, "_NET_ACTIVE_WINDOW") else { return };
    // source indication 2 = pager/tool: honoured without a focus-stealing prompt.
    let ev = ClientMessageEvent::new(32, win, a, [2u32, 0, 0, 0, 0]);
    let _ = conn.send_event(
        false,
        root,
        EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
        ev,
    );
    let _ = conn.flush();
}
