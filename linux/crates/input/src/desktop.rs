//! App launching and the frontmost app, the Linux way: `.desktop` entries (XDG) for `open_app`
//! and the default browser, EWMH window properties for the frontmost app. Port of the
//! `openApp` / `appURL(named:)` part of ActionExecutor.swift.

use crate::xconn;
use std::collections::HashSet;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{self, AtomEnum, ConnectionExt as _};
use x11rb::rust_connection::RustConnection;

/// An application, as the agent loop wants to name it.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct AppInfo {
    /// Human name: the desktop entry's `Name` when one matches, else the window class.
    pub name: String,
    /// The `WM_CLASS` class (second field), e.g. `Gnome-calculator`.
    pub class: String,
}

/// One parsed `.desktop` application entry.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DesktopEntry {
    /// Desktop file id without `.desktop` (`org.gnome.Calculator`; subfolders joined with `-`).
    pub id: String,
    /// Where it was read from.
    pub path: PathBuf,
    /// `Name`.
    pub name: String,
    /// Every localized `Name[xx]`.
    pub localized_names: Vec<String>,
    /// `GenericName`.
    pub generic_name: Option<String>,
    /// `Exec` line, unparsed.
    pub exec: String,
    /// `TryExec`.
    pub try_exec: Option<String>,
    /// `StartupWMClass`.
    pub wm_class: Option<String>,
    /// `NoDisplay=true`: a helper, only matched exactly.
    pub no_display: bool,
    /// `Terminal=true`.
    pub terminal: bool,
}

fn truthy(v: &str) -> bool {
    v.trim().eq_ignore_ascii_case("true")
}

fn unescape(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    let mut it = v.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('s') => out.push(' '),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('\\') => out.push('\\'),
            Some(o) => {
                out.push('\\');
                out.push(o);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// Parses the `[Desktop Entry]` group of a desktop file. `None` for hidden entries, non-apps or
/// entries without `Name` / `Exec`. Other groups (`[Desktop Action ...]`) are ignored.
pub fn parse_desktop_entry(id: &str, path: &Path, text: &str) -> Option<DesktopEntry> {
    let mut in_main = false;
    let mut e = DesktopEntry { id: id.to_string(), path: path.to_path_buf(), ..Default::default() };
    let mut kind_ok = true;
    let mut hidden = false;
    let mut seen_main = false;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(group) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            in_main = group == "Desktop Entry";
            seen_main |= in_main;
            continue;
        }
        if !in_main {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        let (k, v) = (k.trim(), v.trim_start());
        match k {
            "Type" => kind_ok = v.trim() == "Application",
            "Name" => e.name = unescape(v),
            "GenericName" => e.generic_name = Some(unescape(v)),
            "Exec" => e.exec = v.trim().to_string(),
            "TryExec" => e.try_exec = Some(v.trim().to_string()),
            "StartupWMClass" => e.wm_class = Some(v.trim().to_string()),
            "NoDisplay" => e.no_display = truthy(v),
            "Hidden" => hidden = truthy(v),
            "Terminal" => e.terminal = truthy(v),
            _ if k.starts_with("Name[") && k.ends_with(']') => e.localized_names.push(unescape(v)),
            _ => {}
        }
    }
    if !seen_main || !kind_ok || hidden || e.name.is_empty() || e.exec.is_empty() {
        return None;
    }
    Some(e)
}

/// Splits an `Exec` line into argv per the Desktop Entry spec: double-quote quoting, field
/// codes removed (`%c` = the app name, `%k` = the file path, `%%` = a literal `%`).
pub fn exec_to_argv(exec: &str, name: &str, path: &Path) -> Vec<String> {
    let mut args: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut has_token = false;
    let mut in_quotes = false;
    let mut chars = exec.chars().peekable();
    let flush = |args: &mut Vec<String>, cur: &mut String, has: &mut bool| {
        if *has && !cur.is_empty() {
            args.push(std::mem::take(cur));
        }
        cur.clear();
        *has = false;
    };
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                in_quotes = !in_quotes;
                has_token = true;
            }
            '\\' if in_quotes => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            ' ' | '\t' if !in_quotes => flush(&mut args, &mut cur, &mut has_token),
            '%' => match chars.next() {
                Some('%') => {
                    cur.push('%');
                    has_token = true;
                }
                Some('c') => {
                    cur.push_str(name);
                    has_token = true;
                }
                Some('k') => {
                    cur.push_str(&path.to_string_lossy());
                    has_token = true;
                }
                Some(_) => {} // %f %F %u %U %d %D %n %N %i %v %m: no files to pass
                None => {}
            },
            c => {
                cur.push(c);
                has_token = true;
            }
        }
    }
    flush(&mut args, &mut cur, &mut has_token);
    args
}

/// `basename` of the program in an `Exec` line, skipping `env VAR=x` prefixes, lower-cased.
pub fn exec_basename(exec: &str) -> Option<String> {
    let argv = exec_to_argv(exec, "", Path::new(""));
    let mut it = argv.iter();
    let mut prog = it.next()?;
    if Path::new(prog).file_name().map(|f| f == "env").unwrap_or(false) {
        prog = it.find(|a| !a.contains('=') && !a.starts_with('-'))?;
    }
    Path::new(prog).file_name().map(|f| f.to_string_lossy().to_lowercase())
}

fn entry_id_lower(e: &DesktopEntry) -> String {
    e.id.to_lowercase()
}

fn id_last_segment(e: &DesktopEntry) -> String {
    e.id.rsplit('.').next().unwrap_or(&e.id).to_lowercase()
}

/// Normalizes what the model typed: trimmed, lower-case, no `.desktop` / `.app` suffix.
pub fn normalize_query(q: &str) -> String {
    let l = q.trim().to_lowercase();
    for suffix in [".desktop", ".app"] {
        if let Some(s) = l.strip_suffix(suffix) {
            return s.trim().to_string();
        }
    }
    l
}

/// True for the names that mean "the default browser".
pub fn is_browser_alias(q: &str) -> bool {
    ["browser", "web browser", "the browser", "internet"].contains(&normalize_query(q).as_str())
}

/// Finds the entry for an app name: exact matches first (id, last id segment, Name in any
/// language, program name, `StartupWMClass`, `GenericName`), then a *unique* "contains" match,
/// like the Swift `appURL(named:)`. Among equal matches a visible entry in an earlier XDG
/// directory wins. Returns an index into `entries`.
pub fn find_entry(entries: &[DesktopEntry], query: &str) -> Option<usize> {
    let q = normalize_query(query);
    if q.is_empty() {
        return None;
    }
    type Pred = Box<dyn Fn(&DesktopEntry) -> bool>;
    let qc = q.clone();
    let tiers: Vec<Pred> = vec![
        Box::new({
            let q = qc.clone();
            move |e| entry_id_lower(e) == q
        }),
        Box::new({
            let q = qc.clone();
            move |e| id_last_segment(e) == q
        }),
        Box::new({
            let q = qc.clone();
            move |e| e.name.to_lowercase() == q || e.localized_names.iter().any(|n| n.to_lowercase() == q)
        }),
        Box::new({
            let q = qc.clone();
            move |e| exec_basename(&e.exec).map(|b| b == q).unwrap_or(false)
        }),
        Box::new({
            let q = qc.clone();
            move |e| e.wm_class.as_ref().map(|c| c.to_lowercase() == q).unwrap_or(false)
        }),
        Box::new({
            let q = qc;
            move |e| e.generic_name.as_ref().map(|g| g.to_lowercase() == q).unwrap_or(false)
        }),
    ];
    for tier in &tiers {
        let best = entries.iter().enumerate().filter(|(_, e)| tier(e)).min_by_key(|(i, e)| (e.no_display, *i));
        if let Some((i, _)) = best {
            return Some(i);
        }
    }
    if q.chars().count() < 3 {
        return None;
    }
    let hits: Vec<usize> = entries
        .iter()
        .enumerate()
        .filter(|(_, e)| {
            !e.no_display
                && (e.name.to_lowercase().contains(&q)
                    || entry_id_lower(e).contains(&q)
                    || exec_basename(&e.exec).map(|b| b.contains(&q)).unwrap_or(false))
        })
        .map(|(i, _)| i)
        .collect();
    // Several files of the same app (system + flatpak) still count as one if they share a name.
    let names: HashSet<String> = hits.iter().map(|i| entries[*i].name.to_lowercase()).collect();
    if names.len() == 1 {
        hits.first().copied()
    } else {
        None
    }
}

/// Does a window of class (`instance`, `class`) belong to this entry?
pub fn class_matches(e: &DesktopEntry, instance: &str, class: &str) -> bool {
    let (i, c) = (instance.to_lowercase(), class.to_lowercase());
    if i.is_empty() && c.is_empty() {
        return false;
    }
    let hit = |want: &str| !want.is_empty() && (want == i || want == c);
    e.wm_class.as_ref().map(|w| hit(&w.to_lowercase())).unwrap_or(false)
        || hit(&entry_id_lower(e))
        || exec_basename(&e.exec).map(|b| hit(&b)).unwrap_or(false)
}

/// Drops the " Web Browser" suffix desktop files carry ("Firefox Web Browser" -> "Firefox").
pub fn friendly_browser_name(name: &str) -> String {
    let n = name.trim();
    for suffix in [" Web Browser", " web browser"] {
        if let Some(s) = n.strip_suffix(suffix) {
            if !s.trim().is_empty() {
                return s.trim().to_string();
            }
        }
    }
    n.to_string()
}

/// Splits `WM_CLASS` bytes (`instance\0class\0`) into (instance, class).
pub fn parse_wm_class(bytes: &[u8]) -> (String, String) {
    let mut parts = bytes.split(|b| *b == 0).map(|p| String::from_utf8_lossy(p).into_owned());
    let instance = parts.next().unwrap_or_default();
    let class = parts.next().unwrap_or_default();
    (instance, class)
}

// ---------------------------------------------------------------------------------------------
// Loading entries
// ---------------------------------------------------------------------------------------------

/// XDG application directories, highest priority first.
pub fn application_dirs() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut dirs = Vec::new();
    match std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        Some(d) => dirs.push(PathBuf::from(d)),
        None => dirs.extend(home.as_ref().map(|h| h.join(".local/share"))),
    }
    match std::env::var("XDG_DATA_DIRS").ok().filter(|v| !v.is_empty()) {
        Some(d) => dirs.extend(d.split(':').filter(|s| !s.is_empty()).map(PathBuf::from)),
        None => {
            dirs.push("/usr/local/share".into());
            dirs.push("/usr/share".into());
        }
    }
    dirs.extend(home.as_ref().map(|h| h.join(".local/share/flatpak/exports/share")));
    dirs.push("/var/lib/flatpak/exports/share".into());
    dirs.push("/var/lib/snapd/desktop".into());
    let mut seen = HashSet::new();
    dirs.into_iter().filter(|d| seen.insert(d.clone())).map(|d| d.join("applications")).collect()
}

fn walk(dir: &Path, prefix: &str, out: &mut Vec<(String, PathBuf)>, depth: usize) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut items: Vec<_> = rd.flatten().collect();
    items.sort_by_key(|e| e.file_name());
    for item in items {
        let p = item.path();
        let fname = item.file_name().to_string_lossy().into_owned();
        if p.is_dir() {
            if depth < 3 {
                walk(&p, &format!("{prefix}{fname}-"), out, depth + 1);
            }
        } else if let Some(stem) = fname.strip_suffix(".desktop") {
            out.push((format!("{prefix}{stem}"), p));
        }
    }
}

/// Reads every desktop entry in the XDG dirs; the first file for an id wins.
pub fn load_entries() -> Vec<DesktopEntry> {
    let mut seen = HashSet::new();
    let mut entries = Vec::new();
    for dir in application_dirs() {
        let mut files = Vec::new();
        walk(&dir, "", &mut files, 0);
        for (id, path) in files {
            if !seen.insert(id.clone()) {
                continue;
            }
            let Ok(bytes) = std::fs::read(&path) else { continue };
            if let Some(e) = parse_desktop_entry(&id, &path, &String::from_utf8_lossy(&bytes)) {
                if let Some(t) = &e.try_exec {
                    if !t.is_empty() && !program_exists(t) {
                        continue;
                    }
                }
                entries.push(e);
            }
        }
    }
    entries
}

fn cached_entries() -> Arc<Vec<DesktopEntry>> {
    static CACHE: Mutex<Option<(Instant, Arc<Vec<DesktopEntry>>)>> = Mutex::new(None);
    let mut g = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, v)) = g.as_ref() {
        if at.elapsed() < Duration::from_secs(60) {
            return v.clone();
        }
    }
    let v = Arc::new(load_entries());
    *g = Some((Instant::now(), v.clone()));
    v
}

fn program_exists(p: &str) -> bool {
    if p.contains('/') {
        return is_executable(Path::new(p));
    }
    which(p).is_some()
}

fn is_executable(p: &Path) -> bool {
    std::fs::metadata(p).map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0).unwrap_or(false)
}

/// Finds `cmd` on `$PATH`.
pub fn which(cmd: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d| d.join(cmd)).find(|p| is_executable(p))
}

// ---------------------------------------------------------------------------------------------
// Helper processes
// ---------------------------------------------------------------------------------------------

/// Runs a program and returns its stdout (trimmed) if it exits 0 within `timeout`.
fn run_capture(cmd: &str, args: &[&str], timeout: Duration) -> Option<String> {
    let child = Command::new(cmd).args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(child.wait_with_output());
    });
    let out = rx.recv_timeout(timeout).ok()?.ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!s.is_empty()).then_some(s)
}

/// Spawns a detached program. `Some(true)`: exited 0 or still running after `grace` (it launched
/// something and stays around); `Some(false)`: exited non-zero; `None`: could not start.
fn spawn_detached(cmd: &str, args: &[String], grace: Duration) -> Option<bool> {
    let mut child = Command::new(cmd)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .ok()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(child.wait().map(|s| s.success()).unwrap_or(false));
    });
    Some(rx.recv_timeout(grace).unwrap_or(true))
}

// ---------------------------------------------------------------------------------------------
// Default browser
// ---------------------------------------------------------------------------------------------

fn default_browser_id() -> Option<String> {
    let t = Duration::from_secs(3);
    run_capture("xdg-settings", &["get", "default-web-browser"], t)
        .or_else(|| run_capture("xdg-mime", &["query", "default", "x-scheme-handler/https"], t))
        .map(|s| s.lines().next().unwrap_or("").trim().to_string())
        .filter(|s| !s.is_empty())
}

fn default_browser_entry(entries: &[DesktopEntry]) -> Option<usize> {
    if let Some(id) = default_browser_id() {
        let q = id.trim_end_matches(".desktop").to_lowercase();
        if let Some(i) = entries.iter().position(|e| entry_id_lower(e) == q) {
            return Some(i);
        }
    }
    ["firefox", "chromium", "google-chrome", "brave-browser", "epiphany", "microsoft-edge"]
        .iter()
        .find_map(|n| find_entry(entries, n))
}

/// The default web browser's name ("Firefox", "Google Chrome"), for the system prompt.
pub fn default_browser() -> Option<String> {
    if let Some(id) = default_browser_id() {
        let q = id.trim_end_matches(".desktop").to_lowercase();
        let entries = cached_entries();
        if let Some(e) = entries.iter().find(|e| entry_id_lower(e) == q) {
            return Some(friendly_browser_name(&e.name));
        }
        let last = q.rsplit('.').next().unwrap_or(&q).to_string();
        let mut cs = last.chars();
        return cs.next().map(|f| f.to_uppercase().collect::<String>() + cs.as_str());
    }
    let entries = cached_entries();
    default_browser_entry(&entries).map(|i| friendly_browser_name(&entries[i].name))
}

// ---------------------------------------------------------------------------------------------
// X windows (EWMH)
// ---------------------------------------------------------------------------------------------

fn atom(conn: &RustConnection, name: &str) -> Option<u32> {
    conn.intern_atom(false, name.as_bytes()).ok()?.reply().ok().map(|r| r.atom)
}

fn prop_u32(conn: &RustConnection, win: u32, prop: u32, ty: impl Into<u32>, max: u32) -> Vec<u32> {
    conn.get_property(false, win, prop, ty, 0, max)
        .ok()
        .and_then(|c| c.reply().ok())
        .and_then(|r| r.value32().map(|v| v.collect()))
        .unwrap_or_default()
}

fn prop_bytes(conn: &RustConnection, win: u32, prop: u32, ty: impl Into<u32>) -> Vec<u8> {
    conn.get_property(false, win, prop, ty, 0, 1024).ok().and_then(|c| c.reply().ok()).map(|r| r.value).unwrap_or_default()
}

fn window_class(conn: &RustConnection, win: u32) -> (String, String) {
    parse_wm_class(&prop_bytes(conn, win, AtomEnum::WM_CLASS.into(), AtomEnum::STRING))
}

fn window_title(conn: &RustConnection, win: u32) -> String {
    if let (Some(n), Some(u)) = (atom(conn, "_NET_WM_NAME"), atom(conn, "UTF8_STRING")) {
        let b = prop_bytes(conn, win, n, u);
        if !b.is_empty() {
            return String::from_utf8_lossy(&b).into_owned();
        }
    }
    String::from_utf8_lossy(&prop_bytes(conn, win, AtomEnum::WM_NAME.into(), AtomEnum::STRING)).into_owned()
}

/// The window id of the active (focused, per the window manager) window, `_NET_ACTIVE_WINDOW`.
pub fn frontmost_window() -> Option<u32> {
    let (conn, sn) = xconn::connect().ok()?;
    let root = conn.setup().roots[sn].root;
    let a = atom(&conn, "_NET_ACTIVE_WINDOW")?;
    prop_u32(&conn, root, a, AtomEnum::WINDOW, 1).first().copied().filter(|w| *w != 0)
}

/// The app in front: its `.desktop` `Name` (else its window class) and `WM_CLASS` class.
pub fn frontmost_app() -> Option<AppInfo> {
    let (conn, sn) = xconn::connect().ok()?;
    let root = conn.setup().roots[sn].root;
    let a = atom(&conn, "_NET_ACTIVE_WINDOW")?;
    let win = prop_u32(&conn, root, a, AtomEnum::WINDOW, 1).first().copied().filter(|w| *w != 0)?;
    let (instance, class) = window_class(&conn, win);
    let entries = cached_entries();
    let name = entries
        .iter()
        .filter(|e| class_matches(e, &instance, &class))
        .min_by_key(|e| e.no_display)
        .map(|e| e.name.clone())
        .or_else(|| Some(class.clone()).filter(|c| !c.is_empty()))
        .or_else(|| Some(instance.clone()).filter(|c| !c.is_empty()))
        .unwrap_or_else(|| window_title(&conn, win));
    Some(AppInfo { name, class })
}

/// Windows of the app (top of the stacking order last), via `_NET_CLIENT_LIST_STACKING`.
fn windows_of(conn: &RustConnection, root: u32, e: &DesktopEntry) -> Vec<u32> {
    let list = atom(conn, "_NET_CLIENT_LIST_STACKING")
        .map(|a| prop_u32(conn, root, a, AtomEnum::WINDOW, 4096))
        .filter(|l| !l.is_empty())
        .or_else(|| atom(conn, "_NET_CLIENT_LIST").map(|a| prop_u32(conn, root, a, AtomEnum::WINDOW, 4096)))
        .unwrap_or_default();
    list.into_iter()
        .filter(|w| {
            let (i, c) = window_class(conn, *w);
            class_matches(e, &i, &c)
        })
        .collect()
}

/// Asks the window manager to activate `win` (as a pager would, so focus-stealing prevention
/// lets it through).
pub fn raise_window(win: u32) -> bool {
    let Ok((conn, sn)) = xconn::connect() else { return false };
    let root = conn.setup().roots[sn].root;
    let Some(active) = atom(&conn, "_NET_ACTIVE_WINDOW") else { return false };
    let ev = xproto::ClientMessageEvent::new(32, win, active, [2u32, 0, 0, 0, 0]);
    let mask = xproto::EventMask::SUBSTRUCTURE_REDIRECT | xproto::EventMask::SUBSTRUCTURE_NOTIFY;
    conn.send_event(false, root, mask, ev).is_ok() && conn.flush().is_ok() && conn.get_input_focus().ok().and_then(|c| c.reply().ok()).is_some()
}

fn raise_entry(entries: &[DesktopEntry], idx: usize) -> bool {
    let Ok((conn, sn)) = xconn::connect() else { return false };
    let root = conn.setup().roots[sn].root;
    match windows_of(&conn, root, &entries[idx]).last() {
        Some(w) => raise_window(*w),
        None => false,
    }
}

/// Brings an already-running app to the front (`name` as for [`open_app`]). `false` when it has
/// no window.
pub fn raise_app(name: &str) -> bool {
    let entries = load_entries();
    let idx = if is_browser_alias(name) { default_browser_entry(&entries) } else { find_entry(&entries, name) };
    idx.map(|i| raise_entry(&entries, i)).unwrap_or(false)
}

// ---------------------------------------------------------------------------------------------
// open_app
// ---------------------------------------------------------------------------------------------

fn launch(e: &DesktopEntry) -> bool {
    let grace = Duration::from_secs(3);
    if which("gtk-launch").is_some() {
        match spawn_detached("gtk-launch", &[format!("{}.desktop", e.id)], grace) {
            Some(true) => return true,
            _ => {}
        }
    }
    if which("gio").is_some() {
        match spawn_detached("gio", &["launch".into(), e.path.to_string_lossy().into_owned()], grace) {
            Some(true) => return true,
            _ => {}
        }
    }
    let mut argv = exec_to_argv(&e.exec, &e.name, &e.path);
    if argv.is_empty() {
        return false;
    }
    if e.terminal {
        let term = ["x-terminal-emulator", "gnome-terminal", "xterm"].iter().find(|t| which(t).is_some());
        match term {
            Some(t) => {
                let sep = if *t == "gnome-terminal" { "--" } else { "-e" };
                let mut v = vec![sep.to_string()];
                v.extend(argv);
                return spawn_detached(t, &v, Duration::from_millis(500)).unwrap_or(false);
            }
            None => return false,
        }
    }
    let prog = argv.remove(0);
    spawn_detached(&prog, &argv, Duration::from_millis(500)).unwrap_or(false)
}

/// Launches an app by name (case-insensitive; "browser" means the default browser) or, when it
/// is already running, raises its window. `true` when the app was started or raised.
pub fn open_app(name: &str) -> bool {
    let entries = load_entries();
    let idx = if is_browser_alias(name) { default_browser_entry(&entries) } else { find_entry(&entries, name) };
    let Some(idx) = idx else { return false };
    if raise_entry(&entries, idx) {
        return true;
    }
    launch(&entries[idx])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, name: &str, exec: &str) -> DesktopEntry {
        DesktopEntry { id: id.into(), name: name.into(), exec: exec.into(), ..Default::default() }
    }

    const SAMPLE: &str = "# comment\n[Desktop Entry]\nVersion=1.0\nType=Application\nName=Calculator\nName[de]=Rechner\nGenericName=Calculator\nExec=gnome-calculator %U\nStartupWMClass=gnome-calculator\nTerminal=false\n\n[Desktop Action new]\nName=New Window\nExec=other --new\n";

    #[test]
    fn parses_main_group_only() {
        let e = parse_desktop_entry("org.gnome.Calculator", Path::new("/x"), SAMPLE).unwrap();
        assert_eq!(e.name, "Calculator");
        assert_eq!(e.localized_names, vec!["Rechner"]);
        assert_eq!(e.exec, "gnome-calculator %U");
        assert_eq!(e.wm_class.as_deref(), Some("gnome-calculator"));
        assert_eq!(e.generic_name.as_deref(), Some("Calculator"));
        assert!(!e.no_display && !e.terminal);
    }

    #[test]
    fn rejects_unusable_entries() {
        assert!(parse_desktop_entry("a", Path::new("/x"), "[Desktop Entry]\nType=Application\nName=A\nExec=a\nHidden=true\n").is_none());
        assert!(parse_desktop_entry("a", Path::new("/x"), "[Desktop Entry]\nType=Link\nName=A\nURL=x\n").is_none());
        assert!(parse_desktop_entry("a", Path::new("/x"), "[Desktop Entry]\nType=Application\nName=A\n").is_none());
        assert!(parse_desktop_entry("a", Path::new("/x"), "[Desktop Action x]\nName=A\nExec=a\n").is_none());
        let nd = parse_desktop_entry("a", Path::new("/x"), "[Desktop Entry]\nType=Application\nName=A\nExec=a\nNoDisplay=true\nTerminal=true\n").unwrap();
        assert!(nd.no_display && nd.terminal);
    }

    #[test]
    fn exec_field_codes_and_quotes() {
        let p = Path::new("/a/b.desktop");
        assert_eq!(exec_to_argv("gnome-calculator %U", "n", p), vec!["gnome-calculator"]);
        assert_eq!(exec_to_argv("env FOO=1 /usr/bin/app --flag %F", "n", p), vec!["env", "FOO=1", "/usr/bin/app", "--flag"]);
        assert_eq!(exec_to_argv("\"/opt/My App/run\" --x=\"a b\" %f", "n", p), vec!["/opt/My App/run", "--x=a b"]);
        assert_eq!(exec_to_argv("app 100%% --title=%c %k", "My App", p), vec!["app", "100%", "--title=My App", "/a/b.desktop"]);
        assert_eq!(exec_to_argv("app --icon %i %u", "n", p), vec!["app", "--icon"]);
        assert_eq!(exec_to_argv("  ", "n", p), Vec::<String>::new());
        assert_eq!(exec_to_argv("\"a \\\"q\\\" b\"", "n", p), vec!["a \"q\" b"]);
    }

    #[test]
    fn exec_basenames() {
        assert_eq!(exec_basename("/usr/bin/Firefox %u").as_deref(), Some("firefox"));
        assert_eq!(exec_basename("env GDK_BACKEND=x11 /opt/app/Slack --x").as_deref(), Some("slack"));
        assert_eq!(exec_basename("").as_deref(), None);
    }

    #[test]
    fn matching_tiers() {
        let mut files = entry("org.gnome.Nautilus", "Files", "nautilus --new-window %U");
        files.generic_name = Some("File Manager".into());
        let es = vec![
            entry("org.gnome.Calculator", "Calculator", "gnome-calculator"),
            files,
            entry("firefox", "Firefox Web Browser", "/usr/lib/firefox/firefox %u"),
            entry("google-chrome", "Google Chrome", "/usr/bin/google-chrome-stable %U"),
            entry("chromium", "Chromium Web Browser", "chromium %U"),
        ];
        assert_eq!(find_entry(&es, "calculator"), Some(0)); // id last segment / name
        assert_eq!(find_entry(&es, "  CALCULATOR "), Some(0));
        assert_eq!(find_entry(&es, "Calculator.app"), Some(0));
        assert_eq!(find_entry(&es, "files"), Some(1));
        assert_eq!(find_entry(&es, "nautilus"), Some(1)); // exec basename
        assert_eq!(find_entry(&es, "file manager"), Some(1)); // generic name
        assert_eq!(find_entry(&es, "firefox"), Some(2));
        assert_eq!(find_entry(&es, "Firefox Web Browser"), Some(2));
        assert_eq!(find_entry(&es, "google chrome"), Some(3));
        assert_eq!(find_entry(&es, "chrome"), Some(3)); // unique contains
        assert_eq!(find_entry(&es, "web browser"), None); // ambiguous contains
        assert_eq!(find_entry(&es, "fi"), None); // too short to guess
        assert_eq!(find_entry(&es, "nope"), None);
        assert_eq!(find_entry(&es, "  "), None);
    }

    #[test]
    fn prefers_visible_then_earlier() {
        let mut helper = entry("calc-helper", "Calculator", "calc-helper");
        helper.no_display = true;
        let user = entry("calc-user", "Calculator", "calc-user");
        let system = entry("calc-sys", "Calculator", "calc-sys");
        // helper first in priority order, but hidden entries lose to a visible one
        let es = vec![helper, user, system];
        assert_eq!(find_entry(&es, "calculator"), Some(1));
    }

    #[test]
    fn localized_and_wmclass_match() {
        let mut e = entry("org.gnome.Calculator", "Calculator", "gnome-calculator");
        e.localized_names = vec!["Rechner".into()];
        e.wm_class = Some("Gnome-calculator".into());
        let es = vec![e.clone()];
        assert_eq!(find_entry(&es, "rechner"), Some(0));
        assert!(class_matches(&e, "gnome-calculator", "Gnome-calculator"));
        assert!(class_matches(&e, "x", "GNOME-CALCULATOR"));
        assert!(!class_matches(&e, "gedit", "Gedit"));
        assert!(!class_matches(&e, "", ""));
    }

    #[test]
    fn browser_aliases() {
        for a in ["browser", "Web Browser", "the browser", "INTERNET", " browser "] {
            assert!(is_browser_alias(a), "{a}");
        }
        assert!(!is_browser_alias("firefox"));
    }

    #[test]
    fn browser_names() {
        assert_eq!(friendly_browser_name("Firefox Web Browser"), "Firefox");
        assert_eq!(friendly_browser_name("Chromium Web Browser"), "Chromium");
        assert_eq!(friendly_browser_name("Google Chrome"), "Google Chrome");
        assert_eq!(friendly_browser_name("Web Browser"), "Web Browser");
        assert_eq!(friendly_browser_name("Brave"), "Brave");
    }

    #[test]
    fn wm_class_parsing() {
        assert_eq!(parse_wm_class(b"gnome-calculator\0Gnome-calculator\0"), ("gnome-calculator".into(), "Gnome-calculator".into()));
        assert_eq!(parse_wm_class(b"only\0"), ("only".into(), "".into()));
        assert_eq!(parse_wm_class(b""), ("".into(), "".into()));
    }

    #[test]
    fn unescapes() {
        assert_eq!(unescape("a\\sb\\\\c\\n"), "a b\\c\n");
        assert_eq!(unescape("x\\"), "x\\");
    }

    #[test]
    fn query_normalization() {
        assert_eq!(normalize_query(" Firefox.desktop "), "firefox");
        assert_eq!(normalize_query("Safari.app"), "safari");
    }
}
