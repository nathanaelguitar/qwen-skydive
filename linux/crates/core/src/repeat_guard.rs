//! The repeat guard from main.swift: the model sometimes cannot tell that a click worked and
//! plans the very same click again and again. Let a retry or two through, then refuse and
//! tell it to move on; after six, ask the user.
use crate::types::{ActionKind, AgentAction};

/// What to do with the actions just received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepeatVerdict {
    /// Run them.
    Proceed,
    /// Do not run them; log `ActionLog::note(log_note)` and send `steering` to the model
    /// via `inject_user_text`, then plan again.
    Skip { count: usize, log_note: String, steering: String },
    /// Stop the run as `need_input` with this message.
    Stop { message: String },
}

/// Counts consecutive identical click/type/open_app batches.
#[derive(Debug, Default, Clone)]
pub struct RepeatGuard {
    last: Option<String>,
    count: usize,
}

/// Message shown when the guard stops a run.
pub const STOP_MESSAGE: &str = "I keep repeating the same step and nothing changes. Tell me what to do next.";

/// A fingerprint of a batch; `None` for batches that may legitimately repeat (scrolling, key
/// presses, waiting) so only clicks, typing and app opening are counted.
pub fn repeat_signature(actions: &[AgentAction]) -> Option<String> {
    use ActionKind::*;
    let counted = actions.iter().any(|a| matches!(a.kind, Some(Click | DoubleClick | RightClick | Type | OpenApp)));
    if !counted || actions.iter().any(|a| a.kind == Some(Scroll)) {
        return None;
    }
    Some(
        actions
            .iter()
            .map(|a| {
                let pt = a
                    .point_2d
                    .as_deref()
                    .unwrap_or(&[])
                    .iter()
                    .map(|v| {
                        let c = if v.is_finite() { v.clamp(0.0, 1000.0) } else { 0.0 };
                        ((c / 20.0) as i64).to_string()
                    })
                    .collect::<Vec<_>>()
                    .join(",");
                format!(
                    "{}|{}|{}|{}",
                    a.kind.map(|k| k.as_str()).unwrap_or(""),
                    pt,
                    a.text.as_deref().unwrap_or(""),
                    a.key.as_deref().unwrap_or("")
                )
            })
            .collect::<Vec<_>>()
            .join(";"),
    )
}

impl RepeatGuard {
    pub fn new() -> Self {
        Self::default()
    }

    /// Forget everything (a new run).
    pub fn reset(&mut self) {
        self.last = None;
        self.count = 0;
    }

    /// How many times in a row the latest batch has been seen.
    pub fn count(&self) -> usize {
        self.count
    }

    /// Feed the actions of an `acting` reply; returns what the loop must do.
    pub fn observe(&mut self, actions: &[AgentAction]) -> RepeatVerdict {
        match repeat_signature(actions) {
            Some(sig) => {
                if self.last.as_deref() == Some(sig.as_str()) {
                    self.count += 1;
                } else {
                    self.last = Some(sig);
                    self.count = 1;
                }
            }
            None => {
                self.last = None;
                self.count = 0;
            }
        }
        if self.count >= 6 {
            return RepeatVerdict::Stop { message: STOP_MESSAGE.into() };
        }
        if self.count >= 3 {
            let n = self.count;
            return RepeatVerdict::Skip {
                count: n,
                log_note: format!("REPEAT x{n}: same actions again, not run"),
                steering: format!("(You have sent the exact same actions {n} times in a row, so they were not run again. If the clip shows they worked, take the NEXT step toward the goal. If they did not work, try something different, or return need_input.)"),
            };
        }
        RepeatVerdict::Proceed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn click(x: f64, y: f64) -> AgentAction {
        AgentAction { kind: Some(ActionKind::Click), point_2d: Some(vec![x, y]), ..Default::default() }
    }
    fn key(k: &str) -> AgentAction {
        AgentAction { kind: Some(ActionKind::KeyPress), key: Some(k.into()), ..Default::default() }
    }

    #[test]
    fn three_skips_six_stops() {
        let mut g = RepeatGuard::new();
        let a = vec![click(500.0, 500.0)];
        assert_eq!(g.observe(&a), RepeatVerdict::Proceed);
        assert_eq!(g.observe(&a), RepeatVerdict::Proceed);
        match g.observe(&a) {
            RepeatVerdict::Skip { count, log_note, steering } => {
                assert_eq!(count, 3);
                assert_eq!(log_note, "REPEAT x3: same actions again, not run");
                assert!(steering.starts_with("(You have sent the exact same actions 3 times in a row"));
            }
            v => panic!("{v:?}"),
        }
        assert!(matches!(g.observe(&a), RepeatVerdict::Skip { count: 4, .. }));
        assert!(matches!(g.observe(&a), RepeatVerdict::Skip { count: 5, .. }));
        assert_eq!(g.observe(&a), RepeatVerdict::Stop { message: STOP_MESSAGE.into() });
    }

    #[test]
    fn nearby_points_share_a_bucket_far_ones_do_not() {
        let mut g = RepeatGuard::new();
        g.observe(&[click(501.0, 500.0)]);
        g.observe(&[click(515.0, 519.0)]);
        assert_eq!(g.count(), 2);
        g.observe(&[click(560.0, 500.0)]);
        assert_eq!(g.count(), 1);
    }

    #[test]
    fn uncounted_batches_reset() {
        let mut g = RepeatGuard::new();
        let a = vec![click(10.0, 10.0)];
        g.observe(&a);
        g.observe(&a);
        assert_eq!(g.observe(&[key("return")]), RepeatVerdict::Proceed);
        assert_eq!(g.count(), 0);
        g.observe(&a);
        assert_eq!(g.count(), 1);
        // scroll in the batch -> not counted even with a click
        let mixed = vec![click(1.0, 1.0), AgentAction { kind: Some(ActionKind::Scroll), amount: Some(3.0), ..Default::default() }];
        assert_eq!(repeat_signature(&mixed), None);
        assert_eq!(repeat_signature(&[]), None);
        assert_eq!(repeat_signature(&[AgentAction::new(ActionKind::Wait)]), None);
    }

    #[test]
    fn signature_text_and_hostile_numbers() {
        let t = AgentAction { kind: Some(ActionKind::Type), text: Some("hi".into()), ..Default::default() };
        assert_eq!(repeat_signature(&[t]).unwrap(), "type||hi|");
        let c = AgentAction { kind: Some(ActionKind::Click), point_2d: Some(vec![f64::NAN, 1e12, -5.0]), ..Default::default() };
        assert_eq!(repeat_signature(&[c]).unwrap(), "click|0,50,0||");
        let o = AgentAction { kind: Some(ActionKind::OpenApp), text: Some("Calc".into()), ..Default::default() };
        assert_eq!(repeat_signature(&[click(40.0, 60.0), o]).unwrap(), "click|2,3||;open_app||Calc|");
    }

    #[test]
    fn different_text_resets_and_reset_clears() {
        let mut g = RepeatGuard::new();
        let mk = |s: &str| vec![AgentAction { kind: Some(ActionKind::Type), text: Some(s.into()), ..Default::default() }];
        g.observe(&mk("a"));
        g.observe(&mk("a"));
        g.observe(&mk("b"));
        assert_eq!(g.count(), 1);
        g.reset();
        assert_eq!(g.count(), 0);
    }
}
