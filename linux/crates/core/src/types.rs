//! Wire types shared by every crate. Mirrors Sources/QwenSkydive/Config.swift one to one.
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum ActionKind {
    Click,
    DoubleClick,
    RightClick,
    Type,
    KeyPress,
    Scroll,
    Wait,
    /// Launches (or raises) an app by name; `text` is the name.
    OpenApp,
}

impl ActionKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            ActionKind::Click => "click",
            ActionKind::DoubleClick => "double_click",
            ActionKind::RightClick => "right_click",
            ActionKind::Type => "type",
            ActionKind::KeyPress => "key_press",
            ActionKind::Scroll => "scroll",
            ActionKind::Wait => "wait",
            ActionKind::OpenApp => "open_app",
        }
    }
}

/// One UI step. `point_2d` is the model's normalized 0..1000 grid (x right, y down).
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct AgentAction {
    pub kind: Option<ActionKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub point_2d: Option<Vec<f64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amount: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<f64>,
    /// Set on an irreversible step: what is about to happen. The app gives the user a few
    /// seconds to cancel before running it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm: Option<String>,
}

impl AgentAction {
    pub fn new(kind: ActionKind) -> Self {
        Self { kind: Some(kind), ..Default::default() }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Acting,
    Done,
    NeedInput,
}

impl Status {
    pub fn as_str(&self) -> &'static str {
        match self {
            Status::Acting => "acting",
            Status::Done => "done",
            Status::NeedInput => "need_input",
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct AgentResponse {
    /// The model's private reasoning: never shown to the person.
    #[serde(default)]
    pub thought: String,
    /// What the model says to the person.
    #[serde(default)]
    pub message: Option<String>,
    pub status: Status,
    #[serde(default)]
    pub actions: Vec<AgentAction>,
}

impl AgentResponse {
    /// The text for the person: `message`, else the thought only if it does not talk about
    /// "the user", else a generic line by status. (Same rule as the Swift `shown`.)
    pub fn shown(&self) -> String {
        let clean = |s: &Option<String>| s.as_ref().map(|t| t.trim().to_string()).filter(|t| !t.is_empty());
        if let Some(m) = clean(&self.message) {
            return m;
        }
        let thought = self.thought.trim().to_string();
        let low = thought.to_lowercase();
        if !thought.is_empty() && !low.starts_with("the user") && !low.contains("the user ") {
            return thought;
        }
        match self.status {
            Status::Acting => "Working on it…".into(),
            Status::Done => "Done.".into(),
            Status::NeedInput => "What would you like me to do on your screen?".into(),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningEffort {
    None,
    Low,
}

/// A short H.264 MP4 micro-clip of the screen plus how much changed in it.
#[derive(Clone, Debug)]
pub struct Clip {
    pub mp4: Vec<u8>,
    pub duration_ms: u32,
    /// Number of significant whole-screen changes seen while the clip was recorded.
    pub significant_changes: u64,
}

/// Everything a run needs. Mirrors the Swift `Config`.
#[derive(Clone, Debug)]
pub struct Config {
    pub endpoint: String,
    pub api_key: Option<String>,
    pub model: String,
    pub goal: String,
    pub fps: f64,
    pub reasoning: ReasoningEffort,
    /// false => dry run: no input events are fired.
    pub live: bool,
    pub capture_width: u32,
    pub capture_height: u32,
    pub delta_threshold: f64,
    pub heartbeat_seconds: f64,
    pub clip_min_seconds: f64,
    pub clip_max_seconds: f64,
    pub history_exchanges: usize,
    pub max_tokens: u32,
}

impl Config {
    pub const DEFAULT_MODEL: &'static str = "Qwen4-35B-A3B-local";
    pub const DEFAULT_ENDPOINT: &'static str = "http://100.80.87.25:8081/v1/chat/completions";
}

impl Default for Config {
    fn default() -> Self {
        Self {
            endpoint: Self::DEFAULT_ENDPOINT.into(),
            api_key: None,
            model: Self::DEFAULT_MODEL.into(),
            goal: String::new(),
            fps: 3.0,
            reasoning: ReasoningEffort::None,
            live: false,
            capture_width: 1280,
            capture_height: 720,
            delta_threshold: 6.0,
            heartbeat_seconds: 1.5,
            clip_min_seconds: 1.0,
            clip_max_seconds: 1.5,
            history_exchanges: 2,
            max_tokens: 1024,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shown_never_leaks_third_person_thought() {
        let r = AgentResponse { thought: "The user wants X".into(), message: None, status: Status::Acting, actions: vec![] };
        assert_eq!(r.shown(), "Working on it…");
        let r = AgentResponse { thought: "x".into(), message: Some(" Hi! ".into()), status: Status::Done, actions: vec![] };
        assert_eq!(r.shown(), "Hi!");
    }

    #[test]
    fn parses_model_json() {
        let j = r#"{"thought":"t","message":"m","status":"acting","actions":[{"kind":"open_app","text":"Calculator"},{"kind":"click","point_2d":[10,20]}]}"#;
        let r: AgentResponse = serde_json::from_str(j).unwrap();
        assert_eq!(r.actions[0].kind, Some(ActionKind::OpenApp));
        assert_eq!(r.actions[1].point_2d.as_ref().unwrap()[1], 20.0);
    }
}
