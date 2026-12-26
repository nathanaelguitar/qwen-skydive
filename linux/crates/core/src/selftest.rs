//! Self-test helpers that are portable from the Swift SelfTest: each returns a list of failure
//! descriptions (empty = pass).
use crate::client::{extract_json_object, interpret_reply, BasaltClient, Interpreted};
use crate::repeat_guard::{RepeatGuard, RepeatVerdict};
use crate::types::{ActionKind, AgentAction, AgentResponse, Config};

/// The model's reply schema, including the optional irreversible-step flag.
pub fn schema_failures() -> Vec<String> {
    let json = r#"{"thought":"Sending it.","status":"acting","actions":[
      {"kind":"click","point_2d":[500,500]},
      {"kind":"key_press","key":"return","confirm":"Send the message to Sam"}]}"#;
    let Ok(reply) = serde_json::from_str::<AgentResponse>(json) else {
        return vec!["schema: reply with a confirm field failed to decode".into()];
    };
    let mut f = Vec::new();
    if reply.actions.len() != 2 {
        f.push(format!("schema: expected 2 actions, got {}", reply.actions.len()));
    }
    if reply.actions.first().and_then(|a| a.confirm.as_ref()).is_some() {
        f.push("schema: plain click should have no confirm".into());
    }
    if reply.actions.last().and_then(|a| a.confirm.as_deref()) != Some("Send the message to Sam") {
        f.push("schema: confirm text lost".into());
    }
    f
}

/// Reply extraction: fences, prose and `<think>` blocks.
pub fn extraction_failures() -> Vec<String> {
    let mut f = Vec::new();
    for (name, raw) in [
        ("fenced", "```json\n{\"status\":\"done\"}\n```"),
        ("prose", "Here you go: {\"status\":\"done\"} thanks"),
        ("think", "<think>{x}</think>{\"status\":\"done\"}"),
    ] {
        if extract_json_object(raw).as_deref() != Some("{\"status\":\"done\"}") {
            f.push(format!("extract: {name} failed"));
        }
    }
    if !matches!(interpret_reply("Done!"), Interpreted::Bare(_)) {
        f.push("extract: bare Done! not recognised".into());
    }
    f
}

/// The repeat guard: 3 -> skip, 6 -> stop.
pub fn repeat_guard_failures() -> Vec<String> {
    let mut g = RepeatGuard::new();
    let mut a = AgentAction::new(ActionKind::Click);
    a.point_2d = Some(vec![500.0, 500.0]);
    let batch = [a];
    let mut f = Vec::new();
    let verdicts: Vec<RepeatVerdict> = (0..6).map(|_| g.observe(&batch)).collect();
    if verdicts[1] != RepeatVerdict::Proceed {
        f.push("repeat: 2nd identical batch should run".into());
    }
    if !matches!(verdicts[2], RepeatVerdict::Skip { .. }) {
        f.push("repeat: 3rd identical batch should be skipped".into());
    }
    if !matches!(verdicts[5], RepeatVerdict::Stop { .. }) {
        f.push("repeat: 6th identical batch should stop".into());
    }
    f
}

/// Hidden `--probe-server`: sends a tiny text-only turn through the real [`BasaltClient`] and
/// prints the parsed reply. Returns the process exit code.
pub fn probe_server(endpoint: &str, model: &str, api_key: Option<&str>) -> i32 {
    let config = Config {
        endpoint: endpoint.into(),
        api_key: api_key.map(String::from),
        model: model.into(),
        goal: "Say hi in your message, set status need_input and no actions.".into(),
        max_tokens: 256,
        ..Config::default()
    };
    let client = BasaltClient::new(config.clone());
    client.seed(&config.goal);
    match client.next(None, Some("(text-only probe: there is no screen clip this turn)")) {
        Ok(r) => {
            println!("probe: ok in {} ms", r.latency_ms);
            println!("probe: status={} actions={}", r.response.status.as_str(), r.response.actions.len());
            println!("probe: thought — {}", r.response.thought);
            0
        }
        Err(e) => {
            println!("probe: FAILED — {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn selftests_pass() {
        assert!(super::schema_failures().is_empty());
        assert!(super::extraction_failures().is_empty());
        assert!(super::repeat_guard_failures().is_empty());
    }
}
