//! User preferences, saved between launches (port of Settings.swift).
//!
//! Everything except API keys lives in `~/.config/qwen-skydive/settings.json`; keys live per
//! server origin in `~/.config/qwen-skydive/keys.json` (mode 0600, written atomically). Every
//! getter reads the file again, so a second running copy's changes are honoured, like
//! `UserDefaults` on the Mac.
use crate::http;
use crate::types::{Config, ReasoningEffort};
use crate::urlparse;
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// Which key summons the panel.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HotkeyChoice {
    CtrlSpace,
    SuperSpace,
    AltSpace,
    F13,
}

impl HotkeyChoice {
    /// Every choice, in menu order.
    pub const ALL: [HotkeyChoice; 4] = [Self::CtrlSpace, Self::SuperSpace, Self::AltSpace, Self::F13];

    /// Name stored in the settings file.
    pub fn raw(&self) -> &'static str {
        match self {
            Self::CtrlSpace => "ctrlSpace",
            Self::SuperSpace => "superSpace",
            Self::AltSpace => "altSpace",
            Self::F13 => "f13",
        }
    }
    /// Inverse of [`HotkeyChoice::raw`].
    pub fn from_raw(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.raw() == s)
    }
    /// Menu label.
    pub fn label(&self) -> &'static str {
        match self {
            Self::CtrlSpace => "Ctrl Space",
            Self::SuperSpace => "Super Space",
            Self::AltSpace => "Alt Space",
            Self::F13 => "F13",
        }
    }
    /// Help text shown under the choice.
    pub fn hint(&self) -> &'static str {
        match self {
            Self::CtrlSpace => "Same shortcut ChatGPT’s Skydive uses; run only one of them.",
            Self::SuperSpace => "Many desktops use Super Space to switch the keyboard layout. Turn that shortcut off in Keyboard settings.",
            Self::AltSpace => "Some window managers open the window menu with Alt Space. Turn that shortcut off in Keyboard settings.",
            Self::F13 => "Needs a keyboard with an F13 key (or a remapped key).",
        }
    }
}

type Subscriber = Arc<dyn Fn() + Send + Sync>;

#[derive(Default)]
struct Volatile {
    /// The address being edited holds a username/password.
    address_has_credentials: bool,
    /// The address being typed is not a complete chat address yet.
    incomplete_address: bool,
}

/// The settings store. Use [`Settings::shared`] in the app.
pub struct Settings {
    dir: PathBuf,
    state: Mutex<Volatile>,
    subscribers: Mutex<Vec<Subscriber>>,
    /// Serialises file read-modify-write cycles inside this process.
    file_lock: Mutex<()>,
}

static SHARED: OnceLock<Settings> = OnceLock::new();

/// `~/.config/qwen-skydive` (honours `XDG_CONFIG_HOME`).
pub fn default_dir() -> PathBuf {
    if let Some(x) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(x).join("qwen-skydive");
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    home.join(".config").join("qwen-skydive")
}

const NOT_COMPLETE: &str = "The server address isn’t complete yet. It should look like http://host:8000/v1/chat/completions, with no ?query. Use the API key field for keys.";
const HAS_CREDENTIALS: &str = "Remove the username and password from the server address and use the API key field instead.";
const NOT_HTTP: &str = "The server address in Settings isn’t a valid http(s) address.";
const NOT_CHAT: &str = "The server address should end with /v1/chat/completions.";

impl Settings {
    /// The process-wide store in the default config directory.
    pub fn shared() -> &'static Settings {
        SHARED.get_or_init(|| Settings::with_dir(default_dir()))
    }

    /// A store rooted at `dir` (used by tests and tools).
    pub fn with_dir(dir: impl Into<PathBuf>) -> Settings {
        Settings {
            dir: dir.into(),
            state: Mutex::new(Volatile::default()),
            subscribers: Mutex::new(Vec::new()),
            file_lock: Mutex::new(()),
        }
    }

    /// The directory holding `settings.json` and `keys.json`.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    // ---- storage ----

    fn settings_path(&self) -> PathBuf {
        self.dir.join("settings.json")
    }
    fn keys_path(&self) -> PathBuf {
        self.dir.join("keys.json")
    }

    fn load(path: &Path) -> Map<String, Value> {
        fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .and_then(|v| match v {
                Value::Object(m) => Some(m),
                _ => None,
            })
            .unwrap_or_default()
    }

    fn store(&self, path: &Path, map: &Map<String, Value>) -> bool {
        let data = match serde_json::to_vec_pretty(&Value::Object(map.clone())) {
            Ok(d) => d,
            Err(_) => return false,
        };
        write_private(&self.dir, path, &data).is_ok()
    }

    fn read(&self) -> Map<String, Value> {
        let _g = self.file_lock.lock().unwrap();
        Self::load(&self.settings_path())
    }

    /// Read-modify-write of settings.json.
    fn update(&self, f: impl FnOnce(&mut Map<String, Value>)) {
        let _g = self.file_lock.lock().unwrap();
        let mut m = Self::load(&self.settings_path());
        f(&mut m);
        self.store(&self.settings_path(), &m);
    }

    fn get_str(&self, key: &str) -> Option<String> {
        self.read().get(key).and_then(|v| v.as_str()).map(|s| s.to_string())
    }

    /// Tells every subscriber that something changed.
    fn post(&self) {
        let subs: Vec<Subscriber> = self.subscribers.lock().unwrap().clone();
        for s in subs {
            s();
        }
    }

    /// Registers a callback run (on the changing thread) after every change.
    pub fn on_change(&self, f: Box<dyn Fn() + Send + Sync>) {
        self.subscribers.lock().unwrap().push(Arc::from(f));
    }

    // ---- endpoint ----

    /// The saved server address, or the built-in default.
    pub fn endpoint(&self) -> String {
        self.get_str("endpoint").unwrap_or_else(|| Config::DEFAULT_ENDPOINT.to_string())
    }

    /// Saves a new address if it is a complete chat address; otherwise records why it was
    /// refused (see [`Settings::endpoint_problem`]) and blocks use until it is fixed.
    pub fn set_endpoint(&self, new_value: &str) {
        let t = new_value.trim();
        if urlparse::parse(t).is_some_and(|u| u.has_userinfo) {
            // Keep nothing confirmed and refuse to run until the address is fixed, so the old
            // server can never receive clips under the new input. A password prefix typed
            // before the "@" is never kept: the last confirmed address (or the default) returns.
            {
                let mut st = self.state.lock().unwrap();
                st.address_has_credentials = true;
            }
            self.update(|m| {
                match m.get("confirmedEndpoint").cloned() {
                    Some(good) => {
                        m.insert("endpoint".into(), good);
                    }
                    None => {
                        m.remove("endpoint");
                    }
                }
                m.remove("confirmedEndpoint");
            });
            self.post();
            return;
        }
        self.state.lock().unwrap().address_has_credentials = false;
        if !t.is_empty() {
            let complete = urlparse::parse(t).is_some_and(|u| {
                (u.scheme == "http" || u.scheme == "https")
                    && u.host.is_some()
                    && u.path.ends_with("/chat/completions")
                    && u.query.is_none()
                    && u.fragment.is_none()
            });
            if !complete {
                // Unusable as typed and not saved: block use and testing until it is a
                // complete address, so the previous server is never used by mistake.
                self.state.lock().unwrap().incomplete_address = true;
                self.update(|m| {
                    m.remove("confirmedEndpoint");
                });
                self.post();
                return;
            }
        }
        self.state.lock().unwrap().incomplete_address = false;
        let v = new_value.to_string();
        self.update(|m| {
            m.insert("endpoint".into(), Value::String(v));
        });
        self.post();
    }

    /// The model name.
    pub fn model(&self) -> String {
        self.get_str("model").unwrap_or_else(|| Config::DEFAULT_MODEL.to_string())
    }
    /// Sets the model name.
    pub fn set_model(&self, m: &str) {
        let v = m.to_string();
        self.update(|s| {
            s.insert("model".into(), Value::String(v));
        });
        self.post();
    }

    /// Off = preview: shows what it would do without touching the computer.
    pub fn live(&self) -> bool {
        self.read().get("live").and_then(|v| v.as_bool()).unwrap_or(false)
    }
    /// Turns live mode on or off.
    pub fn set_live(&self, on: bool) {
        self.update(|s| {
            s.insert("live".into(), Value::Bool(on));
        });
        self.post();
    }

    /// The key that summons the panel (default Ctrl Space).
    pub fn hotkey(&self) -> HotkeyChoice {
        self.get_str("hotkey").and_then(|s| HotkeyChoice::from_raw(&s)).unwrap_or(HotkeyChoice::CtrlSpace)
    }
    /// Chooses the summon key.
    pub fn set_hotkey(&self, c: HotkeyChoice) {
        self.update(|s| {
            s.insert("hotkey".into(), Value::String(c.raw().into()));
        });
        self.post();
    }

    /// The user has finished first-run setup.
    pub fn onboarded(&self) -> bool {
        self.read().get("setupDone").and_then(|v| v.as_bool()).unwrap_or(false)
    }
    /// Marks first-run setup done (or not).
    pub fn set_onboarded(&self, v: bool) {
        self.update(|s| {
            s.insert("setupDone".into(), Value::Bool(v));
        });
    }

    // ---- confirmation ----

    /// The user has seen and accepted where screen clips are sent, tied to the exact address
    /// that was tested: any other address is unconfirmed. The built-in default is never used
    /// for uploads until the test has passed.
    pub fn endpoint_confirmed(&self) -> bool {
        self.get_str("confirmedEndpoint").is_some_and(|c| c == self.endpoint().trim())
    }

    /// A failed test: the address is no longer approved. Only the approval of the address that
    /// failed is removed; a late failure for server A never removes the approval of server B.
    pub fn revoke_confirmation(&self, tested: &str) {
        let t = tested.trim();
        let cur = self.get_str("confirmedEndpoint");
        if cur.as_deref() == Some(t) || cur.is_none() {
            self.update(|m| {
                m.remove("confirmedEndpoint");
            });
            self.post();
        }
    }

    /// Confirms `tested` only if it is still the saved address, so a slow test can never
    /// approve an address that was changed in the meantime.
    pub fn confirm_endpoint(&self, tested: &str) {
        let t = tested.trim().to_string();
        if t != self.endpoint().trim() {
            return;
        }
        self.update(|m| {
            m.insert("confirmedEndpoint".into(), Value::String(t));
        });
    }

    // ---- validation ----

    /// The saved address when it is a usable http(s) URL with a host.
    pub fn endpoint_url(&self) -> Option<String> {
        let e = self.endpoint();
        let t = e.trim();
        let u = urlparse::parse(t)?;
        if (u.scheme == "http" || u.scheme == "https") && u.host.is_some() {
            Some(t.to_string())
        } else {
            None
        }
    }

    /// True while the address being edited holds a username/password.
    pub fn address_has_credentials(&self) -> bool {
        self.state.lock().unwrap().address_has_credentials
    }
    /// True while the address being typed is not complete yet.
    pub fn incomplete_address(&self) -> bool {
        self.state.lock().unwrap().incomplete_address
    }
    /// A reopened Settings window shows the saved address again: forget the rejected draft.
    pub fn reset_rejected_address(&self) {
        let mut st = self.state.lock().unwrap();
        st.address_has_credentials = false;
        st.incomplete_address = false;
    }

    /// Why the saved server address can't be used, or `None` when it is fine.
    pub fn endpoint_problem(&self) -> Option<String> {
        {
            let st = self.state.lock().unwrap();
            if st.incomplete_address {
                return Some(NOT_COMPLETE.into());
            }
            if st.address_has_credentials {
                return Some(HAS_CREDENTIALS.into());
            }
        }
        let url = match self.endpoint_url() {
            Some(u) => u,
            None => return Some(NOT_HTTP.into()),
        };
        // Clips are posted to this exact address, so it must be the chat endpoint.
        let p = urlparse::parse(&url)?;
        if !p.path.to_lowercase().ends_with("/chat/completions") {
            return Some(NOT_CHAT.into());
        }
        None
    }

    // ---- API keys ----

    /// scheme://host:port of the saved address. A key belongs to one origin and is never
    /// offered to another server.
    pub fn origin(&self) -> String {
        match urlparse::parse(self.endpoint().trim()) {
            Some(u) if u.host.is_some() => u.origin(),
            _ => "invalid".into(),
        }
    }

    /// The API key for the saved server (empty when none).
    pub fn api_key(&self) -> String {
        let o = self.origin();
        let _g = self.file_lock.lock().unwrap();
        Self::load(&self.keys_path())
            .get(&format!("apiKey:{o}"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    }

    /// Saves the API key for the saved server's origin (0600 file). Ignored while the address
    /// is rejected, so a key is never filed under the previously saved server. An empty key
    /// removes the entry. Returns false when the file could not be written.
    pub fn set_api_key(&self, key: &str) -> bool {
        {
            let st = self.state.lock().unwrap();
            if st.address_has_credentials || st.incomplete_address {
                return true;
            }
        }
        let o = self.origin();
        if o == "invalid" {
            return true;
        }
        let ok = {
            let _g = self.file_lock.lock().unwrap();
            let mut m = Self::load(&self.keys_path());
            if key.is_empty() {
                m.remove(&format!("apiKey:{o}"));
            } else {
                m.insert(format!("apiKey:{o}"), Value::String(key.to_string()));
            }
            self.store(&self.keys_path(), &m)
        };
        if !ok {
            eprintln!("skydive: could not save the API key to {}.", self.keys_path().display());
        }
        self.post();
        ok
    }

    /// Settings → Test connection, run on the saved address and key: only a model-list request
    /// (never any screen content). Confirms the address on success. `Err` holds a message for
    /// the user.
    pub fn verify_server(&self) -> Result<(), String> {
        let url = match self.endpoint_url() {
            Some(u) if self.endpoint_problem().is_none() => u,
            _ => return Err(self.endpoint_problem().unwrap_or_else(|| "That address isn’t a valid http(s) URL.".into())),
        };
        let tested = self.endpoint();
        let p = urlparse::parse(&url).ok_or("Bad address.")?;
        let path = match p.path.strip_suffix("/chat/completions") {
            Some(base) => format!("{base}/models"),
            None => "/v1/models".to_string(),
        };
        let models_url = format!("{}://{}{}", p.scheme, p.hostport, path);
        let mut headers = vec![("Accept".to_string(), "application/json".to_string())];
        let key = self.api_key();
        let key = key.trim();
        if !key.is_empty() {
            headers.push(("Authorization".into(), format!("Bearer {key}")));
        }
        match http::request("GET", &models_url, &headers, None, Duration::from_secs(5), Duration::from_secs(5)) {
            Ok((code, body)) => {
                let is_model_list = serde_json::from_slice::<Value>(&body)
                    .ok()
                    .and_then(|v| v.get("data").and_then(|d| d.as_array()).cloned())
                    .is_some_and(|a| !a.is_empty() && a.iter().all(|e| e.get("id").is_some_and(|i| i.is_string())));
                if (200..300).contains(&code) && is_model_list {
                    // The address may have been changed by another copy while we waited.
                    if tested.trim() != self.endpoint().trim() {
                        return Err("The server address changed while I was checking it. Try again.".into());
                    }
                    self.confirm_endpoint(&tested);
                    self.post();
                    return Ok(());
                }
                self.revoke_confirmation(&tested);
                if (200..300).contains(&code) {
                    return Err("That address answered, but it doesn’t look like a model server.".into());
                }
                Err(if code == 401 || code == 403 {
                    "The server rejected the API key.".into()
                } else {
                    format!("The server answered with HTTP {code}.")
                })
            }
            Err(_) => {
                self.revoke_confirmation(&tested);
                Err(format!(
                    "Can’t reach {}. Is the Spark on and Tailscale connected?",
                    p.host.as_deref().unwrap_or("the server")
                ))
            }
        }
    }

    /// A [`Config`] for a run with `goal`, from the saved settings.
    pub fn make_config(&self, goal: &str) -> Config {
        let key = self.api_key();
        let key = key.trim();
        Config {
            endpoint: self.endpoint_url().unwrap_or_else(|| Config::DEFAULT_ENDPOINT.to_string()),
            api_key: if key.is_empty() { None } else { Some(key.to_string()) },
            model: self.model(),
            goal: goal.to_string(),
            fps: 4.0,
            reasoning: ReasoningEffort::None,
            live: self.live(),
            ..Config::default()
        }
    }
}

/// Writes `data` to `path` atomically with mode 0600 (directory 0700).
pub(crate) fn write_private(dir: &Path, path: &Path, data: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    #[cfg(unix)]
    {
        fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    }
    #[cfg(not(unix))]
    fs::create_dir_all(dir)?;
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    let mut o = fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    o.mode(0o600);
    {
        let mut f = o.open(&tmp)?;
        f.write_all(data)?;
        f.sync_all().ok();
    }
    fs::rename(&tmp, path)
}

/// Keys of origins the user has stored (for tests/diagnostics).
#[allow(dead_code)]
pub(crate) fn stored_origins(s: &Settings) -> HashSet<String> {
    let _g = s.file_lock.lock().unwrap();
    Settings::load(&s.keys_path()).keys().cloned().collect()
}

#[allow(dead_code)]
fn _unused() -> Value {
    json!(null)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn tmp() -> Settings {
        static N: AtomicUsize = AtomicUsize::new(0);
        let d = std::env::temp_dir().join(format!("skydive-settings-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        let _ = fs::remove_dir_all(&d);
        Settings::with_dir(d)
    }
    impl Drop for Settings {
        fn drop(&mut self) {
            if self.dir.starts_with(std::env::temp_dir()) {
                let _ = fs::remove_dir_all(&self.dir);
            }
        }
    }

    #[test]
    fn defaults() {
        let s = tmp();
        assert_eq!(s.endpoint(), Config::DEFAULT_ENDPOINT);
        assert_eq!(s.model(), Config::DEFAULT_MODEL);
        assert!(!s.live());
        assert!(!s.onboarded());
        assert_eq!(s.hotkey(), HotkeyChoice::CtrlSpace);
        assert!(!s.endpoint_confirmed(), "the default is never confirmed until tested");
        assert!(s.endpoint_problem().is_none());
        assert_eq!(s.api_key(), "");
    }

    #[test]
    fn roundtrip_and_subscribers() {
        let s = tmp();
        let n = Arc::new(AtomicUsize::new(0));
        let n2 = n.clone();
        s.on_change(Box::new(move || {
            n2.fetch_add(1, Ordering::SeqCst);
        }));
        s.set_live(true);
        s.set_hotkey(HotkeyChoice::F13);
        s.set_model("m");
        s.set_onboarded(true);
        assert!(s.live() && s.onboarded());
        assert_eq!(s.hotkey(), HotkeyChoice::F13);
        assert_eq!(s.model(), "m");
        assert_eq!(n.load(Ordering::SeqCst), 3);
        assert_eq!(HotkeyChoice::SuperSpace.label(), "Super Space");
        for c in HotkeyChoice::ALL {
            assert_eq!(HotkeyChoice::from_raw(c.raw()), Some(c));
        }
    }

    #[test]
    fn credentials_in_address_are_refused_and_not_saved() {
        let s = tmp();
        s.set_endpoint("http://good:1/v1/chat/completions");
        s.confirm_endpoint("http://good:1/v1/chat/completions");
        assert!(s.endpoint_confirmed());
        s.set_endpoint("https://user:pw@evil/v1/chat/completions");
        assert!(s.address_has_credentials());
        assert_eq!(s.endpoint_problem().unwrap(), HAS_CREDENTIALS);
        assert_eq!(s.endpoint(), "http://good:1/v1/chat/completions");
        assert!(!s.endpoint_confirmed());
        let raw = fs::read_to_string(s.settings_path()).unwrap();
        assert!(!raw.contains("evil") && !raw.contains("pw"));
        // fixed address clears the problem
        s.set_endpoint("https://ok.example/v1/chat/completions");
        assert!(s.endpoint_problem().is_none());
        assert_eq!(s.endpoint(), "https://ok.example/v1/chat/completions");
    }

    #[test]
    fn credentials_without_confirmed_fall_back_to_default() {
        let s = tmp();
        s.set_endpoint("http://a:2/v1/chat/completions");
        s.set_endpoint("https://u:p@h/v1/chat/completions");
        assert_eq!(s.endpoint(), Config::DEFAULT_ENDPOINT);
    }

    #[test]
    fn incomplete_addresses_are_not_saved() {
        let s = tmp();
        for bad in [
            "https://alice:1234",
            "https://user:secret",
            "http://h/v1/chat/completions?key=1",
            "http://h/v1/chat/completions#x",
            "http://h/v1",
            "ftp://h/v1/chat/completions",
            "garbage",
        ] {
            s.set_endpoint(bad);
            assert!(s.incomplete_address(), "{bad}");
            assert_eq!(s.endpoint_problem().unwrap(), NOT_COMPLETE);
            assert_eq!(s.endpoint(), Config::DEFAULT_ENDPOINT, "{bad} must not be saved");
        }
        s.reset_rejected_address();
        assert!(s.endpoint_problem().is_none());
        s.set_endpoint("");
        assert!(!s.incomplete_address());
    }

    #[test]
    fn incomplete_edit_drops_confirmation() {
        let s = tmp();
        s.set_endpoint("http://a:2/v1/chat/completions");
        s.confirm_endpoint("http://a:2/v1/chat/completions");
        assert!(s.endpoint_confirmed());
        s.set_endpoint("http://a:2/v1/chat");
        assert!(!s.endpoint_confirmed());
    }

    #[test]
    fn problem_for_wrong_path_and_scheme_in_file() {
        let s = tmp();
        fs::create_dir_all(&s.dir).unwrap();
        fs::write(s.settings_path(), r#"{"endpoint":"http://h:1/v1/models"}"#).unwrap();
        assert_eq!(s.endpoint_problem().unwrap(), NOT_CHAT);
        fs::write(s.settings_path(), r#"{"endpoint":"file:///x"}"#).unwrap();
        assert_eq!(s.endpoint_problem().unwrap(), NOT_HTTP);
        fs::write(s.settings_path(), r#"{"endpoint":"http://h:1/V1/Chat/Completions"}"#).unwrap();
        assert!(s.endpoint_problem().is_none());
    }

    #[test]
    fn confirmation_only_for_current_address() {
        let s = tmp();
        s.set_endpoint("http://a:1/v1/chat/completions");
        s.confirm_endpoint("http://b:1/v1/chat/completions");
        assert!(!s.endpoint_confirmed());
        s.confirm_endpoint(" http://a:1/v1/chat/completions ");
        assert!(s.endpoint_confirmed());
        // a late failure for another server keeps this approval
        s.revoke_confirmation("http://b:1/v1/chat/completions");
        assert!(s.endpoint_confirmed());
        s.revoke_confirmation("http://a:1/v1/chat/completions");
        assert!(!s.endpoint_confirmed());
        // nothing confirmed: revoke is a harmless no-op
        s.revoke_confirmation("http://zzz/v1/chat/completions");
        // changing the address unconfirms
        s.confirm_endpoint("http://a:1/v1/chat/completions");
        s.set_endpoint("http://c:1/v1/chat/completions");
        assert!(!s.endpoint_confirmed());
    }

    #[test]
    fn keys_are_per_origin_and_private() {
        let s = tmp();
        s.set_endpoint("http://a:1/v1/chat/completions");
        assert!(s.set_api_key("KEY-A"));
        assert_eq!(s.api_key(), "KEY-A");
        s.set_endpoint("http://b:1/v1/chat/completions");
        assert_eq!(s.api_key(), "", "key never offered to another origin");
        s.set_api_key("KEY-B");
        s.set_endpoint("http://a:1/other/chat/completions");
        assert_eq!(s.api_key(), "KEY-A", "same origin, different path");
        s.set_api_key("");
        assert_eq!(s.api_key(), "");
        s.set_endpoint("http://b:1/v1/chat/completions");
        assert_eq!(s.api_key(), "KEY-B");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(s.keys_path()).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
            let dmode = fs::metadata(&s.dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(dmode, 0o700);
        }
        assert!(!fs::read_to_string(s.settings_path()).unwrap().contains("KEY-"));
    }

    #[test]
    fn key_not_filed_while_address_rejected() {
        let s = tmp();
        s.set_endpoint("http://a:1/v1/chat/completions");
        s.set_endpoint("http://b:1/v1");
        s.set_api_key("LEAK");
        s.reset_rejected_address();
        assert_eq!(s.api_key(), "");
        assert!(stored_origins(&s).is_empty());
    }

    #[test]
    fn make_config_uses_saved_values() {
        let s = tmp();
        s.set_endpoint("http://h:9/v1/chat/completions");
        s.set_api_key("  k  ");
        s.set_live(true);
        let c = s.make_config("goal");
        assert_eq!(c.endpoint, "http://h:9/v1/chat/completions");
        assert_eq!(c.api_key.as_deref(), Some("k"));
        assert!(c.live);
        assert_eq!(c.goal, "goal");
        assert_eq!(c.fps, 4.0);
    }

    fn serve_once(status: &'static str, body: &'static str) -> (String, std::thread::JoinHandle<String>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let h = std::thread::spawn(move || {
            let (mut c, _) = l.accept().unwrap();
            let mut buf = [0u8; 4096];
            let n = c.read(&mut buf).unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let resp = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            c.write_all(resp.as_bytes()).unwrap();
            req
        });
        (format!("http://127.0.0.1:{port}/v1/chat/completions"), h)
    }

    #[test]
    fn verify_server_success_confirms_and_sends_key() {
        let s = tmp();
        let (url, h) = serve_once("200 OK", r#"{"data":[{"id":"m1"}]}"#);
        s.set_endpoint(&url);
        s.set_api_key("sekret");
        assert!(s.verify_server().is_ok());
        assert!(s.endpoint_confirmed());
        let req = h.join().unwrap();
        assert!(req.starts_with("GET /v1/models "), "{req}");
        assert!(req.to_lowercase().contains("authorization: bearer sekret"));
    }

    #[test]
    fn verify_server_failures() {
        let s = tmp();
        let (url, h) = serve_once("401 Unauthorized", "{}");
        s.set_endpoint(&url);
        s.confirm_endpoint(&url);
        assert_eq!(s.verify_server().unwrap_err(), "The server rejected the API key.");
        assert!(!s.endpoint_confirmed());
        h.join().unwrap();

        let (url, h) = serve_once("200 OK", r#"{"hello":1}"#);
        s.set_endpoint(&url);
        assert_eq!(s.verify_server().unwrap_err(), "That address answered, but it doesn’t look like a model server.");
        h.join().unwrap();

        let (url, h) = serve_once("500 Internal Server Error", "x");
        s.set_endpoint(&url);
        assert_eq!(s.verify_server().unwrap_err(), "The server answered with HTTP 500.");
        h.join().unwrap();

        // nothing listening
        let port = {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        s.set_endpoint(&format!("http://127.0.0.1:{port}/v1/chat/completions"));
        assert!(s.verify_server().unwrap_err().starts_with("Can’t reach 127.0.0.1."));

        // address problems are reported without any request
        s.set_endpoint("http://h/v1");
        assert_eq!(s.verify_server().unwrap_err(), NOT_COMPLETE);
    }

    #[test]
    fn verify_refuses_cross_origin_redirect() {
        let s = tmp();
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let h = std::thread::spawn(move || {
            let (mut c, _) = l.accept().unwrap();
            let mut buf = [0u8; 2048];
            let _ = c.read(&mut buf);
            c.write_all(b"HTTP/1.1 302 Found\r\nLocation: http://example.invalid/x\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
        });
        s.set_endpoint(&format!("http://127.0.0.1:{port}/v1/chat/completions"));
        assert!(s.verify_server().is_err());
        h.join().unwrap();
    }
}
