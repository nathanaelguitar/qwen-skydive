//! OpenAI-compatible `/v1/chat/completions` client for Basalt (port of BasaltClient.swift).
//!
//! User turns carry a `video_url` content block with a base64 H.264 MP4 micro-clip;
//! conversation state is pruned so the server-side prefix cache (and VRAM) stays lean.
use crate::http;
use crate::prompt;
use crate::types::{ActionKind, AgentResponse, Clip, Config, ReasoningEffort};
use crate::urlparse;
use base64::Engine;
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

/// Why a request produced no reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientError {
    /// The request was cancelled with [`CancelHandle::cancel`]; not a failure.
    Cancelled,
    /// Transport, HTTP or schema failure; the text is meant for the log/UI.
    Failed(String),
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClientError::Cancelled => write!(f, "cancelled"),
            ClientError::Failed(s) => write!(f, "{s}"),
        }
    }
}
impl std::error::Error for ClientError {}

/// Result of [`BasaltClient::next`].
pub type Result<T> = std::result::Result<T, ClientError>;

/// A parsed model reply plus telemetry.
#[derive(Debug, Clone)]
pub struct Reply {
    pub response: AgentResponse,
    /// Wall-clock time of the HTTP request.
    pub latency_ms: u64,
    /// `usage.completion_tokens` when the server reports it.
    pub completion_tokens: Option<u64>,
}

/// Aborts the request in flight. Cheap to clone and send to other threads.
#[derive(Clone)]
pub struct CancelHandle(Arc<AtomicBool>);

impl CancelHandle {
    /// Makes the in-flight [`BasaltClient::next`] return [`ClientError::Cancelled`] promptly
    /// (within ~50 ms) without touching the history. Has no effect when nothing is in flight.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// Chat roles.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    System,
    User,
    Assistant,
}

impl Role {
    fn as_str(&self) -> &'static str {
        match self {
            Role::System => "system",
            Role::User => "user",
            Role::Assistant => "assistant",
        }
    }
}

/// One history entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatMessage {
    pub role: Role,
    pub text: Option<String>,
    /// Base64 MP4, only ever kept on the newest clip turn.
    pub video_base64: Option<String>,
}

impl ChatMessage {
    fn text(role: Role, t: impl Into<String>) -> Self {
        Self { role, text: Some(t.into()), video_base64: None }
    }
}

const OMITTED: &str = "(earlier screen clip omitted)";
/// The reply recorded for a turn the model answered with something that was not the schema.
pub const MALFORMED_PLACEHOLDER: &str =
    "{\"thought\": \"(my last reply was not valid JSON)\", \"status\": \"acting\", \"actions\": []}";

struct State {
    history: Vec<ChatMessage>,
    steering: Vec<String>,
    default_browser: Option<String>,
}

/// The model client. All methods take `&self` and are thread-safe.
pub struct BasaltClient {
    config: Config,
    state: Mutex<State>,
    cancelled: Arc<AtomicBool>,
}

impl BasaltClient {
    /// Creates a client for `config` (endpoint, key, model, history length, ...).
    pub fn new(config: Config) -> Self {
        Self {
            config,
            state: Mutex::new(State { history: Vec::new(), steering: Vec::new(), default_browser: None }),
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }

    /// The default web browser's name for the prompt (call before [`BasaltClient::seed`]).
    pub fn set_default_browser(&self, name: Option<String>) {
        self.state.lock().unwrap().default_browser = name;
    }

    /// A handle that cancels the in-flight request from any thread.
    pub fn cancel_handle(&self) -> CancelHandle {
        CancelHandle(self.cancelled.clone())
    }

    // ---- conversation state ----

    /// Seeds history with the system prompt and the goal; afterwards only the last
    /// `history_exchanges` user/assistant pairs are kept.
    pub fn seed(&self, goal: &str) {
        let mut st = self.state.lock().unwrap();
        st.steering.clear(); // corrections belong to the conversation they were given in
        let sys = prompt::system_prompt(st.default_browser.as_deref());
        st.history = vec![ChatMessage::text(Role::System, sys), ChatMessage::text(Role::User, format!("GOAL: {goal}"))];
    }

    /// Injects a mid-task user turn (used by the repeat guard, pause/resume, voice interrupts).
    pub fn inject_user_text(&self, text: &str) {
        let mut st = self.state.lock().unwrap();
        st.history.push(ChatMessage::text(Role::User, text));
        self.prune(&mut st);
    }

    /// The user's own corrections stay in every request, even after the rolling history has
    /// dropped the turn they were typed in (newest six).
    pub fn inject_steering(&self, text: &str) {
        let mut st = self.state.lock().unwrap();
        st.steering.push(text.to_string());
        if st.steering.len() > 6 {
            st.steering.remove(0);
        }
        st.history.push(ChatMessage::text(Role::User, text));
        self.prune(&mut st);
    }

    /// A copy of the current history (diagnostics and tests).
    pub fn history(&self) -> Vec<ChatMessage> {
        self.state.lock().unwrap().history.clone()
    }

    fn prune(&self, st: &mut State) {
        st.history = prune_history(&st.history, &st.steering, self.config.history_exchanges);
    }

    // ---- request building ----

    fn request_body(&self, st: &State, user: &ChatMessage) -> Value {
        // Built from history plus this turn without committing it: the user/assistant pair is
        // appended together only after a reply arrives, so a failed or cancelled request leaves
        // no dangling user message and never puts two user turns in a row.
        let mut messages: Vec<Value> = Vec::with_capacity(st.history.len() + 1);
        for m in &st.history {
            messages.push(message_json(m, true));
        }
        messages.push(message_json(user, false));
        json!({
            "model": self.config.model,
            "messages": messages,
            "temperature": 0.1,
            "reasoning_effort": match self.config.reasoning { ReasoningEffort::None => "none", ReasoningEffort::Low => "low" },
            "max_tokens": self.config.max_tokens,
            "stream": false,
            // Qwen's thinking mode writes its chain of thought into the reply, which is not the
            // JSON this app needs: ask the server's template to skip it.
            "chat_template_kwargs": { "enable_thinking": self.config.reasoning != ReasoningEffort::None },
        })
    }

    fn commit(&self, user: ChatMessage, reply: &str) {
        let mut st = self.state.lock().unwrap();
        st.history.push(user);
        st.history.push(ChatMessage::text(Role::Assistant, reply));
        self.prune(&mut st);
    }

    // ---- send ----

    /// Sends one turn: the screen `clip` (if any) plus an optional text `note`, and returns the
    /// parsed reply. Blocks; use [`BasaltClient::cancel_handle`] to abort from another thread.
    /// With neither clip nor note the turn is a short text placeholder.
    pub fn next(&self, clip: Option<&Clip>, note: Option<&str>) -> Result<Reply> {
        self.cancelled.store(false, Ordering::SeqCst);
        let video = clip.map(|c| base64::engine::general_purpose::STANDARD.encode(&c.mp4));
        let text = match (note, &video) {
            (Some(n), _) => Some(n.to_string()),
            (None, None) => Some("(no screen clip this turn)".to_string()),
            _ => None,
        };
        let user = ChatMessage { role: Role::User, text, video_base64: video };
        let body = {
            let st = self.state.lock().unwrap();
            serde_json::to_vec(&self.request_body(&st, &user)).map_err(|e| ClientError::Failed(e.to_string()))?
        };

        let mut headers = vec![("Content-Type".to_string(), "application/json".to_string())];
        if let Some(k) = self.config.api_key.as_deref().filter(|k| !k.is_empty()) {
            headers.push(("Authorization".into(), format!("Bearer {k}")));
        }
        let url = self.config.endpoint.clone();
        let started = Instant::now();
        let (tx, rx) = mpsc::channel();
        {
            let url = url.clone();
            std::thread::spawn(move || {
                let r = http::request("POST", &url, &headers, Some(&body), Duration::from_secs(120), Duration::from_secs(180));
                let _ = tx.send(r);
            });
        }
        // The worker thread cannot be interrupted mid-read, so poll the cancel flag and walk
        // away from it; its late result is dropped with the channel.
        let result = loop {
            match rx.recv_timeout(Duration::from_millis(40)) {
                Ok(r) => break r,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if self.cancelled.load(Ordering::SeqCst) {
                        return Err(ClientError::Cancelled);
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err(ClientError::Failed("request thread died".into())),
            }
        };
        if self.cancelled.load(Ordering::SeqCst) {
            return Err(ClientError::Cancelled);
        }
        let latency_ms = started.elapsed().as_millis() as u64;
        let host = urlparse::parse(&url).and_then(|p| p.host).unwrap_or_else(|| "basalt".into());
        let (status, data) = result.map_err(|e| ClientError::Failed(format!("request to {host}: {e}")))?;
        if !(200..300).contains(&status) {
            let snippet = String::from_utf8_lossy(&data[..data.len().min(400)]).to_string();
            return Err(ClientError::Failed(format!("HTTP {status}: {snippet}")));
        }
        let completion: ChatCompletion =
            serde_json::from_slice(&data).map_err(|e| ClientError::Failed(format!("could not decode the server reply: {e}")))?;
        let tokens = completion.usage.and_then(|u| u.completion_tokens);
        let raw = completion.choices.into_iter().next().and_then(|c| c.message.content).unwrap_or_default();
        if debug_enabled() {
            eprintln!("skydive-debug raw ({} tokens): {raw}", tokens.map(|t| t as i64).unwrap_or(-1));
        }
        match interpret_reply(&raw) {
            Interpreted::Bare(resp) => {
                self.commit(user, &raw);
                Ok(Reply { response: resp, latency_ms, completion_tokens: tokens })
            }
            Interpreted::Parsed(resp) => {
                self.commit(user, &raw);
                Ok(Reply { response: resp, latency_ms, completion_tokens: tokens })
            }
            Interpreted::Malformed => {
                // Remember that the turn failed, but not the rambling itself: keeping it would
                // teach the model to keep rambling.
                self.commit(user, MALFORMED_PLACEHOLDER);
                Err(ClientError::Failed(format!(
                    "model did not return the JSON schema: {}",
                    raw.chars().take(200).collect::<String>()
                )))
            }
        }
    }
}

fn debug_enabled() -> bool {
    std::env::var("SKYDIVE_DEBUG").map(|v| !matches!(v.trim(), "" | "0" | "false")).unwrap_or(false)
}

fn message_json(m: &ChatMessage, allow_old_video_strip: bool) -> Value {
    // Only the clip captured for this turn travels as video. Anything older would double the
    // vision tokens per request.
    let (text, video) = if allow_old_video_strip && m.video_base64.is_some() {
        (Some(m.text.clone().unwrap_or_else(|| OMITTED.into())), None)
    } else {
        (m.text.clone(), m.video_base64.clone())
    };
    let mut blocks: Vec<Value> = Vec::new();
    if let Some(t) = text {
        blocks.push(json!({"type": "text", "text": t}));
    }
    if let Some(v) = video {
        blocks.push(json!({"type": "video_url", "video_url": {"url": format!("data:video/mp4;base64,{v}")}}));
    }
    json!({"role": m.role.as_str(), "content": blocks})
}

/// Keeps the system prompt, the goal, the user's steering notes and the last `keep` exchanges;
/// only the newest clip stays as video.
pub fn prune_history(history: &[ChatMessage], steering: &[String], keep: usize) -> Vec<ChatMessage> {
    if history.len() <= 2 + keep * 2 {
        return history.to_vec();
    }
    let tail_start = history.len() - keep * 2;
    let tail = &history[tail_start..];
    let mut pruned: Vec<ChatMessage> = history.iter().take_while(|m| m.role == Role::System).cloned().collect();
    if let Some(goal) = history.iter().find(|m| m.text.as_deref().is_some_and(|t| t.starts_with("GOAL:"))) {
        if !tail.iter().any(|m| m.text == goal.text) {
            pruned.push(goal.clone());
        }
    }
    for note in steering {
        if !tail.iter().any(|m| m.text.as_deref() == Some(note.as_str())) {
            pruned.push(ChatMessage::text(Role::User, note.clone()));
        }
    }
    // Only the newest clip stays as video; older turns become a short placeholder.
    let newest_video = tail.iter().rposition(|m| m.video_base64.is_some());
    for (i, m) in tail.iter().enumerate() {
        let mut m = m.clone();
        if m.video_base64.is_some() && Some(i) != newest_video {
            m.video_base64 = None;
            m.text = m.text.or_else(|| Some(OMITTED.into()));
        }
        pruned.push(m);
    }
    pruned
}

#[derive(Deserialize)]
struct ChatCompletion {
    choices: Vec<Choice>,
    usage: Option<Usage>,
}
#[derive(Deserialize)]
struct Choice {
    message: Msg,
}
#[derive(Deserialize)]
struct Msg {
    content: Option<String>,
}
#[derive(Deserialize)]
struct Usage {
    completion_tokens: Option<u64>,
}

/// How a raw model reply was understood.
#[derive(Debug)]
pub enum Interpreted {
    /// A bare "Done!" with no JSON: the model announcing it finished.
    Bare(AgentResponse),
    /// A valid reply (clicks without a 2-number `point_2d` already removed).
    Parsed(AgentResponse),
    /// Not the JSON schema.
    Malformed,
}

/// Turns the raw assistant text into a response (pure; used by `next` and the tests).
pub fn interpret_reply(raw: &str) -> Interpreted {
    // A bare "Done!" (no JSON) is the model announcing it finished: take it as done.
    let bare = raw.trim();
    if bare.chars().count() <= 24 && !bare.contains('{') && !bare.contains('?') && bare.to_lowercase().starts_with("done") {
        return Interpreted::Bare(AgentResponse {
            thought: bare.to_string(),
            message: Some("Done!".into()),
            status: crate::types::Status::Done,
            actions: vec![],
        });
    }
    let Some(json) = extract_json_object(raw) else { return Interpreted::Malformed };
    let Ok(mut parsed) = serde_json::from_str::<AgentResponse>(&json) else { return Interpreted::Malformed };
    // An action without a kind is not part of the schema (Swift fails the whole decode).
    if parsed.actions.iter().any(|a| a.kind.is_none()) {
        return Interpreted::Malformed;
    }
    parsed.actions.retain(|a| match a.kind {
        Some(ActionKind::Click | ActionKind::DoubleClick | ActionKind::RightClick) => a.point_2d.as_ref().map(|p| p.len()) == Some(2),
        _ => true,
    });
    Interpreted::Parsed(parsed)
}

/// Strips `<think>` blocks, code fences and any prose around the JSON object.
pub fn extract_json_object(raw: &str) -> Option<String> {
    let text = strip_think(raw);
    let mut text = text.trim().to_string();
    if text.starts_with("```") {
        text = text.replace("```json", "").replace("```", "").trim().to_string();
    }
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    if end < start {
        return None;
    }
    Some(text[start..=end].to_string())
}

/// Removes complete `<think>…</think>` blocks, and everything up to a stray `</think>`.
pub fn strip_think(raw: &str) -> String {
    let mut text = raw.to_string();
    while let Some(open) = text.find("<think>") {
        let after = open + "<think>".len();
        match text[after..].find("</think>") {
            Some(c) => text.replace_range(open..after + c + "</think>".len(), ""),
            None => break,
        }
    }
    if let Some(c) = text.find("</think>") {
        text = text[c + "</think>".len()..].to_string();
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Status;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};

    // ---- extraction ----

    #[test]
    fn extracts_plain_fenced_and_prose() {
        assert_eq!(extract_json_object("{\"a\":1}").unwrap(), "{\"a\":1}");
        assert_eq!(extract_json_object("```json\n{\"a\":1}\n```").unwrap(), "{\"a\":1}");
        assert_eq!(extract_json_object("```\n{\"a\":1}\n```").unwrap(), "{\"a\":1}");
        assert_eq!(extract_json_object("Sure! Here: {\"a\":{\"b\":2}} hope it helps").unwrap(), "{\"a\":{\"b\":2}}");
        assert_eq!(extract_json_object("  \n {\"a\":1}\n\n").unwrap(), "{\"a\":1}");
    }

    #[test]
    fn extraction_failures() {
        assert!(extract_json_object("no json here").is_none());
        assert!(extract_json_object("").is_none());
        assert!(extract_json_object("} backwards {").is_none());
        assert!(extract_json_object("only open {").is_none());
        assert!(extract_json_object("<think>{\"a\":1}</think>").is_none());
    }

    #[test]
    fn think_blocks_are_stripped() {
        assert_eq!(extract_json_object("<think>hmm {x}</think>{\"a\":1}").unwrap(), "{\"a\":1}");
        assert_eq!(extract_json_object("<think>a</think> x <think>b {y}</think>{\"a\":1}").unwrap(), "{\"a\":1}");
        // chat template already consumed the opening tag
        assert_eq!(extract_json_object("reasoning {not json} </think>\n{\"a\":2}").unwrap(), "{\"a\":2}");
        assert_eq!(strip_think("<think>\n</think>ok"), "ok");
        // unclosed open tag is left alone (nothing to strip safely)
        assert_eq!(strip_think("<think>abc"), "<think>abc");
        assert_eq!(strip_think("plain"), "plain");
    }

    #[test]
    fn unicode_is_safe() {
        let r = extract_json_object("é€ {\"message\":\"héllo 🙂\"} ünï").unwrap();
        assert_eq!(r, "{\"message\":\"héllo 🙂\"}");
        match interpret_reply("é {\"status\":\"done\",\"message\":\"🙂\"}") {
            Interpreted::Parsed(p) => assert_eq!(p.message.as_deref(), Some("🙂")),
            o => panic!("{o:?}"),
        }
    }

    // ---- interpretation ----

    #[test]
    fn bare_done_shortcut() {
        for raw in ["Done", "done!", "  Done.\n", "Done! All set."] {
            match interpret_reply(raw) {
                Interpreted::Bare(r) => {
                    assert_eq!(r.status, Status::Done);
                    assert_eq!(r.message.as_deref(), Some("Done!"));
                    assert!(r.actions.is_empty());
                }
                o => panic!("{raw}: {o:?}"),
            }
        }
        // too long, has a question, has a brace, or does not start with done
        for raw in ["Done with everything you asked me today", "Done?", "Done {", "I am done", ""] {
            assert!(matches!(interpret_reply(raw), Interpreted::Malformed), "{raw}");
        }
    }

    #[test]
    fn parses_and_filters_bad_clicks() {
        let raw = r#"{"thought":"t","status":"acting","actions":[
            {"kind":"click","point_2d":[1,2]},
            {"kind":"click","point_2d":[1]},
            {"kind":"double_click"},
            {"kind":"right_click","point_2d":[1,2,3]},
            {"kind":"type","text":"hi"},
            {"kind":"scroll","amount":3}]}"#;
        match interpret_reply(raw) {
            Interpreted::Parsed(p) => {
                let kinds: Vec<_> = p.actions.iter().map(|a| a.kind.unwrap()).collect();
                assert_eq!(kinds, vec![ActionKind::Click, ActionKind::Type, ActionKind::Scroll]);
            }
            o => panic!("{o:?}"),
        }
    }

    #[test]
    fn schema_violations_are_malformed() {
        for raw in [
            r#"{"thought":"t","status":"maybe","actions":[]}"#,
            r#"{"thought":"t","actions":[]}"#,
            r#"{"status":"acting","actions":[{"kind":"teleport"}]}"#,
            r#"{"status":"acting","actions":[{"text":"no kind"}]}"#,
            "not json at all",
        ] {
            assert!(matches!(interpret_reply(raw), Interpreted::Malformed), "{raw}");
        }
        // missing thought/message/actions are fine
        assert!(matches!(interpret_reply(r#"{"status":"need_input"}"#), Interpreted::Parsed(_)));
    }

    // ---- history ----

    fn user(t: &str) -> ChatMessage {
        ChatMessage::text(Role::User, t)
    }
    fn clip_msg(v: &str) -> ChatMessage {
        ChatMessage { role: Role::User, text: None, video_base64: Some(v.into()) }
    }
    fn asst(t: &str) -> ChatMessage {
        ChatMessage::text(Role::Assistant, t)
    }

    #[test]
    fn short_history_untouched() {
        let h = vec![ChatMessage::text(Role::System, "s"), user("GOAL: g"), clip_msg("v1"), asst("a1")];
        assert_eq!(prune_history(&h, &[], 2), h);
    }

    #[test]
    fn prune_keeps_system_goal_and_tail_with_one_video() {
        let mut h = vec![ChatMessage::text(Role::System, "s"), user("GOAL: g")];
        for i in 1..=4 {
            h.push(clip_msg(&format!("v{i}")));
            h.push(asst(&format!("a{i}")));
        }
        let p = prune_history(&h, &[], 2);
        assert_eq!(p.len(), 2 + 4);
        assert_eq!(p[0].role, Role::System);
        assert_eq!(p[1].text.as_deref(), Some("GOAL: g"));
        // tail = clip3, a3, clip4, a4 : older clip becomes placeholder, newest stays
        assert_eq!(p[2], ChatMessage { role: Role::User, text: Some(OMITTED.into()), video_base64: None });
        assert_eq!(p[3].text.as_deref(), Some("a3"));
        assert_eq!(p[4].video_base64.as_deref(), Some("v4"));
        assert_eq!(p[5].text.as_deref(), Some("a4"));
    }

    #[test]
    fn prune_keeps_steering_and_does_not_duplicate() {
        let mut h = vec![ChatMessage::text(Role::System, "s"), user("GOAL: g"), user("use Firefox")];
        for i in 1..=3 {
            h.push(clip_msg(&format!("v{i}")));
            h.push(asst(&format!("a{i}")));
        }
        let steer = vec!["use Firefox".to_string()];
        let p = prune_history(&h, &steer, 2);
        assert_eq!(p.iter().filter(|m| m.text.as_deref() == Some("use Firefox")).count(), 1);
        assert_eq!(p[2].text.as_deref(), Some("use Firefox"));
        // when the steering note is still inside the tail it is not repeated
        let mut h2 = vec![ChatMessage::text(Role::System, "s"), user("GOAL: g"), clip_msg("v1"), asst("a1"), clip_msg("v2"), asst("a2")];
        h2.push(user("use Firefox"));
        h2.push(asst("a3"));
        let p2 = prune_history(&h2, &steer, 2);
        assert_eq!(p2.iter().filter(|m| m.text.as_deref() == Some("use Firefox")).count(), 1);
    }

    #[test]
    fn goal_in_tail_is_not_duplicated() {
        let h = vec![ChatMessage::text(Role::System, "s"), user("GOAL: g"), asst("a"), user("x"), asst("b")];
        let p = prune_history(&h, &[], 1);
        // tail is the last 2 messages; goal is re-added at the head
        assert_eq!(p.len(), 4);
        assert_eq!(p[1].text.as_deref(), Some("GOAL: g"));
    }

    #[test]
    fn steering_is_capped_at_six_and_cleared_on_seed() {
        let c = BasaltClient::new(Config::default());
        c.seed("g");
        for i in 0..8 {
            c.inject_steering(&format!("s{i}"));
        }
        {
            let st = c.state.lock().unwrap();
            assert_eq!(st.steering, vec!["s2", "s3", "s4", "s5", "s6", "s7"]);
        }
        c.seed("g2");
        assert!(c.state.lock().unwrap().steering.is_empty());
        let h = c.history();
        assert_eq!(h.len(), 2);
        assert_eq!(h[1].text.as_deref(), Some("GOAL: g2"));
        assert!(h[0].text.as_deref().unwrap().starts_with("You are qwen-skydive"));
    }

    #[test]
    fn default_browser_reaches_system_prompt() {
        let c = BasaltClient::new(Config::default());
        c.set_default_browser(Some("Firefox".into()));
        c.seed("g");
        assert!(c.history()[0].text.as_deref().unwrap().contains("default web browser is Firefox"));
    }

    // ---- mock server ----

    struct Mock {
        url: String,
        reqs: Arc<Mutex<Vec<(String, String)>>>, // (headers, body)
    }

    fn read_request(s: &mut TcpStream) -> Option<(String, String)> {
        let mut buf = Vec::new();
        let mut tmp = [0u8; 8192];
        loop {
            let n = s.read(&mut tmp).ok()?;
            if n == 0 {
                return None;
            }
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&buf[..pos]).to_string();
                let len = head
                    .lines()
                    .find_map(|l| l.to_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap()))
                    .unwrap_or(0);
                while buf.len() < pos + 4 + len {
                    let n = s.read(&mut tmp).ok()?;
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                return Some((head, String::from_utf8_lossy(&buf[pos + 4..]).to_string()));
            }
        }
    }

    /// Serves one canned `(status, body, delay)` per connection, in order.
    fn mock(script: Vec<(u16, String, u64)>) -> Mock {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}/v1/chat/completions", l.local_addr().unwrap().port());
        let reqs = Arc::new(Mutex::new(Vec::new()));
        let r2 = reqs.clone();
        std::thread::spawn(move || {
            for (status, body, delay) in script {
                let Ok((mut s, _)) = l.accept() else { return };
                let Some(req) = read_request(&mut s) else { continue };
                r2.lock().unwrap().push(req);
                std::thread::sleep(Duration::from_millis(delay));
                let resp = format!("HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                let _ = s.write_all(resp.as_bytes());
            }
        });
        Mock { url, reqs }
    }

    fn completion(content: &str) -> String {
        json!({"choices":[{"message":{"role":"assistant","content":content}}],"usage":{"completion_tokens":42}}).to_string()
    }

    fn client_for(m: &Mock) -> BasaltClient {
        let c = BasaltClient::new(Config { endpoint: m.url.clone(), api_key: Some("k123".into()), goal: "g".into(), ..Config::default() });
        c.seed("open calculator");
        c
    }

    fn clip(n: u8) -> Clip {
        Clip { mp4: vec![n; 10], duration_ms: 1000, significant_changes: 1 }
    }

    #[test]
    fn round_trip_sends_video_and_commits_history() {
        let m = mock(vec![(200, completion("<think>x</think>```json\n{\"thought\":\"t\",\"message\":\"Opening\",\"status\":\"acting\",\"actions\":[{\"kind\":\"open_app\",\"text\":\"Calculator\"}]}\n```"), 0)]);
        let c = client_for(&m);
        let r = c.next(Some(&clip(7)), None).unwrap();
        assert_eq!(r.response.status, Status::Acting);
        assert_eq!(r.response.actions[0].kind, Some(ActionKind::OpenApp));
        assert_eq!(r.completion_tokens, Some(42));
        let (head, body) = m.reqs.lock().unwrap()[0].clone();
        assert!(head.starts_with("POST /v1/chat/completions "));
        assert!(head.to_lowercase().contains("authorization: bearer k123"));
        assert!(head.to_lowercase().contains("content-type: application/json"));
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["model"], Config::DEFAULT_MODEL);
        assert_eq!(v["stream"], false);
        assert_eq!(v["temperature"], 0.1);
        assert_eq!(v["max_tokens"], 1024);
        assert_eq!(v["reasoning_effort"], "none");
        assert_eq!(v["chat_template_kwargs"]["enable_thinking"], false);
        let msgs = v["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 3);
        assert_eq!(msgs[0]["role"], "system");
        assert_eq!(msgs[1]["content"][0]["text"], "GOAL: open calculator");
        let last = &msgs[2]["content"][0];
        assert_eq!(last["type"], "video_url");
        let url = last["video_url"]["url"].as_str().unwrap();
        assert_eq!(url, format!("data:video/mp4;base64,{}", base64::engine::general_purpose::STANDARD.encode([7u8; 10])));
        // committed: system, goal, clip, assistant
        let h = c.history();
        assert_eq!(h.len(), 4);
        assert_eq!(h[2].role, Role::User);
        assert!(h[2].video_base64.is_some());
        assert_eq!(h[3].role, Role::Assistant);
    }

    #[test]
    fn thinking_effort_sets_enable_thinking() {
        let m = mock(vec![(200, completion("{\"status\":\"done\"}"), 0)]);
        let c = BasaltClient::new(Config { endpoint: m.url.clone(), reasoning: ReasoningEffort::Low, ..Config::default() });
        c.seed("g");
        c.next(None, Some("hello")).unwrap();
        let body: Value = serde_json::from_str(&m.reqs.lock().unwrap()[0].1).unwrap();
        assert_eq!(body["chat_template_kwargs"]["enable_thinking"], true);
        assert_eq!(body["reasoning_effort"], "low");
        assert_eq!(body["messages"][2]["content"][0]["text"], "hello");
        assert!(!m.reqs.lock().unwrap()[0].0.to_lowercase().contains("authorization"));
    }

    #[test]
    fn older_clips_are_not_resent_and_history_stays_pruned() {
        let ok = completion("{\"status\":\"acting\",\"actions\":[]}");
        let m = mock(vec![(200, ok.clone(), 0), (200, ok.clone(), 0), (200, ok.clone(), 0), (200, ok, 0)]);
        let c = client_for(&m);
        for i in 1..=4 {
            c.next(Some(&clip(i)), None).unwrap();
        }
        let h = c.history();
        assert!(h.len() <= 2 + 4);
        assert_eq!(h.iter().filter(|x| x.video_base64.is_some()).count(), 1);
        // the 4th request had only its own clip as video
        let body: Value = serde_json::from_str(&m.reqs.lock().unwrap()[3].1).unwrap();
        let videos = body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|m| m["content"].as_array().unwrap().clone())
            .filter(|b| b["type"] == "video_url")
            .count();
        assert_eq!(videos, 1);
    }

    #[test]
    fn malformed_reply_commits_placeholder_and_errors() {
        let m = mock(vec![(200, completion("I will now click the button and then"), 0)]);
        let c = client_for(&m);
        let e = c.next(Some(&clip(1)), None).unwrap_err();
        match e {
            ClientError::Failed(s) => assert!(s.starts_with("model did not return the JSON schema: I will now click"), "{s}"),
            e => panic!("{e:?}"),
        }
        let h = c.history();
        assert_eq!(h.last().unwrap().text.as_deref(), Some(MALFORMED_PLACEHOLDER));
        assert_eq!(h.len(), 4);
        // the placeholder is itself valid schema JSON
        assert!(matches!(interpret_reply(MALFORMED_PLACEHOLDER), Interpreted::Parsed(_)));
    }

    #[test]
    fn bare_done_commits_raw() {
        let m = mock(vec![(200, completion("Done!"), 0)]);
        let c = client_for(&m);
        let r = c.next(Some(&clip(1)), None).unwrap();
        assert_eq!(r.response.status, Status::Done);
        assert_eq!(r.response.shown(), "Done!");
        assert_eq!(c.history().last().unwrap().text.as_deref(), Some("Done!"));
    }

    #[test]
    fn http_error_leaves_history_untouched() {
        let m = mock(vec![(500, "boom".into(), 0)]);
        let c = client_for(&m);
        let before = c.history();
        let e = c.next(Some(&clip(1)), None).unwrap_err();
        assert_eq!(e, ClientError::Failed("HTTP 500: boom".into()));
        assert_eq!(c.history(), before);
    }

    #[test]
    fn connection_refused_names_the_host() {
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let c = BasaltClient::new(Config { endpoint: format!("http://127.0.0.1:{port}/v1/chat/completions"), ..Config::default() });
        c.seed("g");
        match c.next(None, Some("x")).unwrap_err() {
            ClientError::Failed(s) => assert!(s.starts_with("request to 127.0.0.1: "), "{s}"),
            e => panic!("{e:?}"),
        }
    }

    #[test]
    fn undecodable_body_is_an_error() {
        let m = mock(vec![(200, "<html>nope</html>".into(), 0)]);
        let c = client_for(&m);
        assert!(matches!(c.next(None, Some("x")), Err(ClientError::Failed(_))));
    }

    #[test]
    fn cancel_returns_promptly_and_keeps_history() {
        let m = mock(vec![(200, completion("{\"status\":\"done\"}"), 5000)]);
        let c = Arc::new(client_for(&m));
        let before = c.history();
        let h = c.cancel_handle();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            h.cancel();
        });
        let t = Instant::now();
        let e = c.next(Some(&clip(1)), None).unwrap_err();
        assert_eq!(e, ClientError::Cancelled);
        assert!(t.elapsed() < Duration::from_millis(1500), "{:?}", t.elapsed());
        assert_eq!(c.history(), before);
    }

    #[test]
    fn cancel_with_nothing_in_flight_does_not_poison_next_call() {
        let m = mock(vec![(200, completion("{\"status\":\"done\"}"), 0)]);
        let c = client_for(&m);
        c.cancel_handle().cancel();
        assert!(c.next(None, Some("x")).is_ok());
    }

    #[test]
    fn cross_origin_redirect_is_refused() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}/v1/chat/completions", l.local_addr().unwrap().port());
        std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let _ = read_request(&mut s);
            let _ = s.write_all(b"HTTP/1.1 307 T\r\nLocation: http://localhost:1/steal\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        });
        let c = BasaltClient::new(Config { endpoint: url, ..Config::default() });
        c.seed("g");
        match c.next(Some(&clip(1)), None).unwrap_err() {
            ClientError::Failed(s) => assert!(s.contains("redirect"), "{s}"),
            e => panic!("{e:?}"),
        }
    }

    #[test]
    fn same_origin_redirect_is_followed() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let url = format!("http://127.0.0.1:{port}/v1/chat/completions");
        std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let _ = read_request(&mut s);
            let _ = s.write_all(b"HTTP/1.1 307 T\r\nLocation: /v2/chat/completions\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            let (mut s, _) = l.accept().unwrap();
            let (head, _) = read_request(&mut s).unwrap();
            assert!(head.starts_with("POST /v2/chat/completions"));
            let body = completion("{\"status\":\"done\"}");
            let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes());
        });
        let c = BasaltClient::new(Config { endpoint: url, ..Config::default() });
        c.seed("g");
        assert!(c.next(None, Some("x")).is_ok());
    }
}
