//! A plain-text record of every action the agent runs, so "what did it just do?" always has
//! an answer: `~/.local/state/qwen-skydive/actions.log` (owner-readable only, kept small).
//! Text typed into a secure field (a password) is never written.
use crate::types::{ActionKind, AgentAction};
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

static LOCK: Mutex<()> = Mutex::new(());
const MAX_BYTES: u64 = 1_000_000;

/// The log file path (honours `XDG_STATE_HOME`).
pub fn log_path() -> PathBuf {
    if let Some(x) = std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(x).join("qwen-skydive").join("actions.log");
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    home.join(".local/state/qwen-skydive/actions.log")
}

/// UTC time as `YYYY-MM-DDTHH:MM:SSZ` (ISO 8601).
pub fn iso8601_now() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    iso8601(secs)
}

/// Formats Unix seconds as ISO 8601 UTC.
pub fn iso8601(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // civil-from-days (Howard Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// Swift-style printing of a Double (`3` -> `3.0`).
fn swift_double(v: f64) -> String {
    if v.is_finite() && v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{v:.1}")
    } else {
        format!("{v}")
    }
}

fn first_chars(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// A free-form line: goals, what the model said, why a run stopped.
pub fn note(text: &str) {
    let flat = first_chars(&text.replace('\n', " "), 400);
    append(&format!("{} -- {}\n", iso8601_now(), flat));
}

/// The line for one action (no timestamp).
pub fn format_action(action: &AgentAction, live: bool, app: &str, secure: bool) -> String {
    let mut detail = String::new();
    match action.kind {
        Some(ActionKind::Click | ActionKind::DoubleClick | ActionKind::RightClick) => {
            if let Some(p) = action.point_2d.as_ref().filter(|p| p.len() == 2) {
                let clean = |v: f64| if v.is_finite() { v.clamp(-100_000.0, 100_000.0) as i64 } else { 0 };
                detail = format!("at {},{}", clean(p[0]), clean(p[1]));
            }
        }
        Some(ActionKind::Type) => {
            let text = action.text.as_deref().unwrap_or("");
            detail = if secure {
                format!("<{} characters, hidden: secure field>", text.chars().count())
            } else {
                format!("\"{}\"", first_chars(text, 120).replace('\n', "⏎"))
            };
        }
        Some(ActionKind::KeyPress) => detail = action.key.clone().unwrap_or_default(),
        Some(ActionKind::Scroll) => detail = format!("amount {}", swift_double(action.amount.unwrap_or(0.0))),
        Some(ActionKind::Wait) => detail = format!("{}s", swift_double(action.duration.unwrap_or(0.5))),
        Some(ActionKind::OpenApp) => detail = format!("\"{}\"", action.text.as_deref().unwrap_or("")),
        None => {}
    }
    let confirm = action.confirm.as_ref().map(|c| format!(" [confirm: {c}]")).unwrap_or_default();
    format!(
        "{} [{}] {} {}{}",
        if live { "LIVE" } else { "preview" },
        app,
        action.kind.map(|k| k.as_str()).unwrap_or(""),
        detail,
        confirm
    )
}

/// Records one action. `secure` = the focused field is secret: typed text is replaced by its
/// length.
pub fn record(action: &AgentAction, live: bool, app: &str, secure: bool) {
    append(&format!("{} {}\n", iso8601_now(), format_action(action, live, app, secure)));
}

fn append(line: &str) {
    append_to(&log_path(), line);
}

pub(crate) fn append_to(path: &std::path::Path, line: &str) {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    #[cfg(unix)]
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    if let Some(dir) = path.parent() {
        #[cfg(unix)]
        let _ = fs::DirBuilder::new().recursive(true).mode(0o700).create(dir);
        #[cfg(not(unix))]
        let _ = fs::create_dir_all(dir);
    }
    if fs::metadata(path).map(|m| m.len() > MAX_BYTES).unwrap_or(false) {
        let _ = fs::remove_file(path); // keep it small: one fresh file
    }
    let mut o = fs::OpenOptions::new();
    o.create(true).append(true);
    #[cfg(unix)]
    o.mode(0o600);
    if let Ok(mut f) = o.open(path) {
        let _ = f.write_all(line.as_bytes());
    }
}

/// Chat and mail apps (lower-case `WM_CLASS` names): pressing Return there usually SENDS
/// something. Match with [`is_messaging_class`].
pub fn messaging_classes() -> &'static [&'static str] {
    &[
        "thunderbird", "evolution", "geary", "kmail", "mailspring", "claws-mail", "sylpheed", "balsa",
        "slack", "discord", "telegram-desktop", "telegramdesktop", "signal", "signal-desktop", "whatsapp",
        "whatsdesk", "zapzap", "element", "teams", "teams-for-linux", "microsoft teams", "zoom", "skype",
        "hexchat", "pidgin", "polari", "fractal", "nheko", "wire", "viber", "outlook", "mattermost",
        "rocket.chat", "caprine", "franz", "ferdium", "gajim", "dino", "konversation", "irssi", "weechat",
    ]
}

/// True when a window class (e.g. from `WM_CLASS`) is a chat or mail app. Case-insensitive;
/// matches whole names and `Name.Suffix` / `org.vendor.Name` forms.
pub fn is_messaging_class(class: &str) -> bool {
    let c = class.trim().to_lowercase();
    if c.is_empty() {
        return false;
    }
    messaging_classes().iter().any(|m| {
        c == *m
            || c.split(|ch: char| ch == '.' || ch == ' ' || ch == '_').any(|part| part == *m)
            || c.ends_with(&format!(".{m}"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(kind: ActionKind) -> AgentAction {
        AgentAction::new(kind)
    }

    #[test]
    fn iso_dates() {
        assert_eq!(iso8601(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso8601(1_709_164_800 + 3661), "2024-02-29T01:01:01Z");
        assert_eq!(iso8601(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(iso8601(-1), "1969-12-31T23:59:59Z");
    }

    #[test]
    fn click_is_clamped() {
        let mut c = a(ActionKind::Click);
        c.point_2d = Some(vec![1e30, f64::NAN]);
        assert_eq!(format_action(&c, true, "firefox", false), "LIVE [firefox] click at 100000,0");
        c.point_2d = Some(vec![5.9, -3.2]);
        assert_eq!(format_action(&c, false, "x", false), "preview [x] click at 5,-3");
        c.point_2d = Some(vec![1.0]);
        assert_eq!(format_action(&c, false, "x", false), "preview [x] click ");
    }

    #[test]
    fn typed_text_hidden_when_secure() {
        let mut t = a(ActionKind::Type);
        t.text = Some("hunter2é".into());
        assert_eq!(format_action(&t, true, "app", true), "LIVE [app] type <8 characters, hidden: secure field>");
        assert!(!format_action(&t, true, "app", true).contains("hunter"));
        t.text = Some("a\nb".into());
        assert_eq!(format_action(&t, true, "app", false), "LIVE [app] type \"a⏎b\"");
        t.text = Some("x".repeat(300));
        assert_eq!(format_action(&t, true, "app", false).matches('x').count(), 120);
    }

    #[test]
    fn other_kinds_and_confirm() {
        let mut k = a(ActionKind::KeyPress);
        k.key = Some("ctrl+l".into());
        k.confirm = Some("Send the message".into());
        assert_eq!(format_action(&k, true, "a", false), "LIVE [a] key_press ctrl+l [confirm: Send the message]");
        let mut s = a(ActionKind::Scroll);
        s.amount = Some(3.0);
        assert_eq!(format_action(&s, true, "a", false), "LIVE [a] scroll amount 3.0");
        assert_eq!(format_action(&a(ActionKind::Wait), true, "a", false), "LIVE [a] wait 0.5s");
        let mut o = a(ActionKind::OpenApp);
        o.text = Some("Calculator".into());
        assert_eq!(format_action(&o, false, "a", false), "preview [a] open_app \"Calculator\"");
    }

    #[test]
    fn file_is_private_appends_and_rotates() {
        let dir = std::env::temp_dir().join(format!("skydive-log-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let p = dir.join("sub").join("actions.log");
        append_to(&p, "one\n");
        append_to(&p, "two\n");
        assert_eq!(fs::read_to_string(&p).unwrap(), "one\ntwo\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(fs::metadata(p.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);
        }
        fs::write(&p, vec![b'x'; 1_000_001]).unwrap();
        append_to(&p, "fresh\n");
        assert_eq!(fs::read_to_string(&p).unwrap(), "fresh\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn messaging_detection() {
        assert!(is_messaging_class("Slack"));
        assert!(is_messaging_class("Thunderbird"));
        assert!(is_messaging_class("org.gnome.Geary"));
        assert!(is_messaging_class("TelegramDesktop"));
        assert!(!is_messaging_class("firefox"));
        assert!(!is_messaging_class(""));
        assert!(!is_messaging_class("gnome-terminal-server"));
        assert!(messaging_classes().iter().all(|c| *c == c.to_lowercase()));
    }
}
