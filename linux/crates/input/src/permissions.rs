//! What `Permissions.swift` asked macOS for, as a Linux environment check. X11 needs no grants:
//! XTEST injection, XInput2 raw events and key grabs work for any client of the display. What can
//! go wrong is the display itself (no `DISPLAY`, a Wayland-only session, missing extensions).

use crate::xconn;
use x11rb::protocol::xinput::ConnectionExt as _;
use x11rb::protocol::xtest;

/// The state of the input environment.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InputStatus {
    /// We could connect to an X server.
    pub display: bool,
    /// XTEST (input injection) works.
    pub xtest: bool,
    /// XInput2 >= 2.0 (kill switch and takeover detection) works.
    pub xinput2: bool,
    /// The session is Wayland (input then reaches only XWayland windows).
    pub wayland_session: bool,
    /// Human-readable problems, empty when everything works.
    pub problems: Vec<String>,
}

impl InputStatus {
    /// True when the agent can click and type (the "Accessibility" permission on the Mac).
    pub fn can_inject(&self) -> bool {
        // A Wayland session is refused for live runs: see `can_monitor`.
        self.display && self.xtest && !self.wayland_session
    }

    /// True when Esc-twice and the shortcut can work (the "Input Monitoring" permission).
    pub fn can_monitor(&self) -> bool {
        // Under Wayland, XWayland delivers raw key events only while an X window has focus, so a
        // kill switch that looks armed would be blind while a native Wayland app is in front.
        // Live runs are therefore refused there; previews still work.
        self.display && self.xinput2 && !self.wayland_session
    }
}

/// Turns the probe results into the user-facing problem list (pure, tested).
pub fn describe(display: bool, xtest: bool, xinput2: bool, wayland: bool) -> Vec<String> {
    let mut p = Vec::new();
    if !display {
        p.push("No X display: set DISPLAY, or run a session that provides XWayland or X11.".to_string());
        return p;
    }
    if !xtest {
        p.push("The X server has no XTEST extension, so it cannot click or type for you.".to_string());
    }
    if !xinput2 {
        p.push("The X server has no XInput2, so Esc twice and your shortcut will not work from other apps.".to_string());
    }
    if wayland {
        p.push("This is a Wayland session: Esc twice and your shortcut cannot work there, so live runs are turned off (previews still work). Log in with \"Ubuntu on Xorg\" (or any X11 session) to let it act.".to_string());
    }
    p
}

/// Probes the X server. Never panics and never blocks for long.
pub fn check_input() -> InputStatus {
    let wayland = std::env::var("XDG_SESSION_TYPE").map(|v| v.eq_ignore_ascii_case("wayland")).unwrap_or(false)
        || std::env::var_os("WAYLAND_DISPLAY").map(|v| !v.is_empty()).unwrap_or(false);
    let Ok((conn, _)) = xconn::connect() else {
        return InputStatus { wayland_session: wayland, problems: describe(false, false, false, wayland), ..Default::default() };
    };
    let xtest_ok = xtest::get_version(&conn, 2, 2).ok().and_then(|c| c.reply().ok()).is_some();
    let xi_ok = conn.xinput_xi_query_version(2, 2).ok().and_then(|c| c.reply().ok()).map(|r| r.major_version >= 2).unwrap_or(false);
    InputStatus {
        display: true,
        xtest: xtest_ok,
        xinput2: xi_ok,
        wayland_session: wayland,
        problems: describe(true, xtest_ok, xi_ok, wayland),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn healthy_x11_has_no_problems() {
        assert!(describe(true, true, true, false).is_empty());
    }

    #[test]
    fn no_display_short_circuits() {
        let p = describe(false, true, true, true);
        assert_eq!(p.len(), 1);
        assert!(p[0].contains("DISPLAY"));
    }

    #[test]
    fn missing_extensions_and_wayland_are_reported() {
        let p = describe(true, false, false, true);
        assert_eq!(p.len(), 3);
        let s = InputStatus { display: true, xtest: false, xinput2: true, ..Default::default() };
        assert!(!s.can_inject() && s.can_monitor());
    }
}

#[cfg(test)]
mod wayland_gate_tests {
    use super::*;

    #[test]
    fn wayland_session_refuses_live_control_but_x11_allows_it() {
        let x11 = InputStatus { display: true, xtest: true, xinput2: true, wayland_session: false, problems: vec![] };
        assert!(x11.can_inject() && x11.can_monitor());
        let wl = InputStatus { wayland_session: true, ..x11 };
        assert!(!wl.can_inject() && !wl.can_monitor());
        assert!(describe(true, true, true, true).iter().any(|p| p.contains("live runs are turned off")));
    }
}
