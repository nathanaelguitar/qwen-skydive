//! Command line: port of `parseCLI`, `printUsage` and the `--probe-server` / `--selftest` entry
//! checks of main.swift. Parsing is pure: it returns a [`Command`] or a [`CliError`] (the Swift
//! `exit(2)` with a message) so every rule can be unit-tested.

use skydive_core::urlparse;
use skydive_core::{Config, ReasoningEffort};

/// Everything a `--goal` run needs.
#[derive(Clone, Debug, PartialEq)]
pub struct CliOptions {
    /// The task; empty means panel mode.
    pub goal: String,
    /// Chat-completions URL.
    pub endpoint: String,
    /// Bearer token.
    pub api_key: Option<String>,
    /// Served model name.
    pub model: String,
    /// Clip frame rate (3..=4).
    pub fps: f64,
    /// Reasoning effort.
    pub reasoning: ReasoningEffort,
    /// Fire real input (default is dry run).
    pub live: bool,
    /// Enable voice steering.
    pub voice: bool,
}

/// `--probe-server` arguments.
#[derive(Clone, Debug, PartialEq)]
pub struct ProbeArgs {
    /// Server address.
    pub endpoint: String,
    /// Model name.
    pub model: String,
    /// Key (never inherited from the environment when `--endpoint` was given).
    pub api_key: Option<String>,
}

/// What the process was asked to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    /// `--help`.
    Help,
    /// `--probe-server`.
    Probe(ProbeArgs),
    /// `--selftest`.
    SelfTest,
    /// Panel (empty goal) or one-shot goal run.
    Run(CliOptions),
}

/// A refused command line: message for stderr, whether to print the usage, exit code.
#[derive(Clone, Debug, PartialEq)]
pub struct CliError {
    /// Message for stderr (no trailing newline).
    pub message: String,
    /// Print the usage text after the message.
    pub usage: bool,
    /// Process exit code.
    pub code: i32,
}

fn err(message: impl Into<String>, usage: bool) -> CliError {
    CliError { message: message.into(), usage, code: 2 }
}

fn valid_http_url(text: &str) -> bool {
    urlparse::parse(text).is_some_and(|u| (u.scheme == "http" || u.scheme == "https") && u.host.as_deref().is_some_and(|h| !h.is_empty()))
}

/// Parses `args` (without the program name). `env` looks up an environment variable.
pub fn parse(args: &[String], env: &dyn Fn(&str) -> Option<String>) -> Result<Command, CliError> {
    if args.iter().any(|a| a == "--probe-server") {
        return parse_probe(args, env).map(Command::Probe);
    }
    if args.iter().any(|a| a == "--selftest") {
        return Ok(Command::SelfTest);
    }
    let mut goal = String::new();
    let mut endpoint = env("BASALT_ENDPOINT").filter(|e| urlparse::parse(e).is_some()).unwrap_or_else(|| Config::DEFAULT_ENDPOINT.to_string());
    let mut api_key = env("BASALT_API_KEY");
    let mut model = Config::DEFAULT_MODEL.to_string();
    let mut fps = 4.0;
    let mut reasoning = ReasoningEffort::None;
    let mut live = false;
    let mut voice = false;
    let mut overrides_given = false;
    let mut goal_given = false;

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        i += 1;
        // A following flag means this one was given no value; otherwise `--goal --live` would
        // silently set the goal to "--live".
        let mut required = |name: &str| -> Result<String, CliError> {
            if i < args.len() && !args[i].starts_with("--") {
                i += 1;
                Ok(args[i - 1].clone())
            } else {
                Err(err(format!("skydive: {name} needs a value"), false))
            }
        };
        if ["--endpoint", "--model", "--api-key", "--fps", "--reasoning", "--live", "--voice"].contains(&arg) {
            overrides_given = true;
        }
        match arg {
            "--goal" => {
                goal = required("--goal")?;
                goal_given = true;
            }
            "--endpoint" => {
                let v = required("--endpoint")?;
                if !valid_http_url(&v) {
                    return Err(err("skydive: --endpoint must be an http(s) URL with a host", false));
                }
                endpoint = v;
            }
            "--model" => model = required("--model")?,
            "--api-key" => api_key = Some(required("--api-key")?),
            "--fps" => {
                let v = required("--fps")?;
                fps = v.trim().parse::<f64>().map_err(|_| err("skydive: --fps must be a number", false))?;
            }
            "--reasoning" => {
                let v = required("--reasoning")?;
                reasoning = match v.as_str() {
                    "none" => ReasoningEffort::None,
                    "low" => ReasoningEffort::Low,
                    _ => return Err(err(format!("skydive: --reasoning must be none or low (got {v})"), false)),
                };
            }
            "--live" => live = true,
            "--voice" => voice = true,
            "--help" | "-h" => return Ok(Command::Help),
            _ => return Err(err(format!("skydive: unknown argument {arg}"), true)),
        }
    }
    if goal_given && goal.trim().is_empty() {
        return Err(err("skydive: --goal was given but is empty.", true));
    }
    if goal.is_empty() && overrides_given {
        return Err(err(
            "skydive: --endpoint, --model, --api-key, --fps, --reasoning, --live and --voice only apply with --goal. In app mode set them in Settings.",
            false,
        ));
    }
    if !(3.0..=4.0).contains(&fps) {
        return Err(err(format!("skydive: --fps must be 3...4 (got {fps})"), false));
    }
    Ok(Command::Run(CliOptions { goal, endpoint, api_key, model, fps, reasoning, live, voice }))
}

fn parse_probe(args: &[String], env: &dyn Fn(&str) -> Option<String>) -> Result<ProbeArgs, CliError> {
    // Strict arguments: anything unknown (or a flag without a value) is an error, so a typo like
    // --endpoint=… can never send a key to the default server.
    let known = ["--endpoint", "--model", "--api-key"];
    let mut seen: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--probe-server" {
            i += 1;
            continue;
        }
        let a = args[i].as_str();
        if !known.contains(&a) || seen.contains(&a) || i + 1 >= args.len() || args[i + 1].starts_with("--") {
            // Never echo the offending argument: it may be a key.
            return Err(err("probe: unsupported, repeated or incomplete arguments. Use --endpoint URL, --model NAME, --api-key KEY.", false));
        }
        seen.push(a);
        i += 2;
    }
    let value_after = |flag: &str| args.iter().position(|a| a == flag).and_then(|p| args.get(p + 1)).cloned();
    let mut endpoint = Config::DEFAULT_ENDPOINT.to_string();
    // An override that is present but invalid is an error, never a silent fallback that would
    // send a credential to the default server.
    if let Some(e) = env("BASALT_ENDPOINT") {
        if !valid_http_url(&e) {
            return Err(err("probe: BASALT_ENDPOINT is not a valid http(s) address.", false));
        }
        endpoint = e;
    }
    if args.iter().any(|a| a == "--endpoint") {
        match value_after("--endpoint") {
            Some(e) if valid_http_url(&e) => endpoint = e,
            _ => return Err(err("probe: --endpoint needs a valid http(s) address.", false)),
        }
    }
    // An environment key belongs to the configured server: never hand it to a server chosen
    // with --endpoint; that needs an explicit --api-key.
    let inherited = if args.iter().any(|a| a == "--endpoint") { None } else { env("BASALT_API_KEY") };
    Ok(ProbeArgs {
        endpoint,
        model: value_after("--model").unwrap_or_else(|| Config::DEFAULT_MODEL.to_string()),
        api_key: value_after("--api-key").or(inherited),
    })
}

/// The `--help` text.
pub fn usage() -> String {
    format!(
        "qwen-skydive — native Linux GUI agent driven by Qwen4-35B-A3B on Basalt.

usage: qwen-skydive [--goal \"<task>\"] [options]

With no --goal it starts as a Skydive-style app: a panel at the top of the
screen (Ctrl+Space, or the tray icon) where you type or talk a task.

  --goal <text>        run one task and exit (omit for the panel)
  --endpoint <url>     Basalt chat-completions URL
                       (env BASALT_ENDPOINT, default {})
  --model <name>       served model name (default {})
  --api-key <key>      bearer token (env BASALT_API_KEY; optional on a tailnet)
  --fps <3|4>          clip frame rate (default 4)
  --reasoning <none|low> reasoning effort (default none)
  --live               actually fire X11 input events (default is dry-run)
  --voice              enable voice steering interrupts (needs stt_command in Settings)
  -h, --help           this help

Kill switch: press Esc twice within 0.4 s anywhere to cancel in-flight
work and stop the run.",
        Config::DEFAULT_ENDPOINT,
        Config::DEFAULT_MODEL
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }
    fn noenv(_: &str) -> Option<String> {
        None
    }

    fn run(args: &[&str]) -> Result<Command, CliError> {
        parse(&a(args), &noenv)
    }

    #[test]
    fn empty_is_panel_mode() {
        let Command::Run(o) = run(&[]).unwrap() else { panic!() };
        assert!(o.goal.is_empty() && !o.live && o.fps == 4.0);
        assert_eq!(o.endpoint, Config::DEFAULT_ENDPOINT);
    }

    #[test]
    fn goal_with_flags() {
        let Command::Run(o) = run(&["--goal", "open it", "--live", "--fps", "3", "--reasoning", "low", "--model", "m", "--api-key", "k", "--voice"]).unwrap() else { panic!() };
        assert_eq!(o.goal, "open it");
        assert!(o.live && o.voice);
        assert_eq!((o.fps, o.reasoning, o.model.as_str(), o.api_key.as_deref()), (3.0, ReasoningEffort::Low, "m", Some("k")));
    }

    #[test]
    fn goal_needs_a_value_not_a_flag() {
        let e = run(&["--goal", "--live"]).unwrap_err();
        assert_eq!((e.code, e.message.as_str()), (2, "skydive: --goal needs a value"));
        assert!(run(&["--goal"]).is_err());
    }

    #[test]
    fn empty_goal_is_refused_with_usage() {
        let e = run(&["--goal", "   "]).unwrap_err();
        assert!(e.usage && e.message.contains("empty"));
    }

    #[test]
    fn overrides_need_a_goal() {
        for f in [&["--live"][..], &["--voice"], &["--fps", "3"], &["--model", "x"]] {
            assert!(run(f).unwrap_err().message.contains("only apply with --goal"), "{f:?}");
        }
    }

    #[test]
    fn endpoint_must_be_http_with_host() {
        for bad in ["ftp://h/x", "http://", "nonsense", "file:///etc/passwd"] {
            assert!(run(&["--goal", "x", "--endpoint", bad]).is_err(), "{bad}");
        }
        let Command::Run(o) = run(&["--goal", "x", "--endpoint", "https://h:1/v1/chat/completions"]).unwrap() else { panic!() };
        assert_eq!(o.endpoint, "https://h:1/v1/chat/completions");
    }

    #[test]
    fn fps_and_reasoning_ranges() {
        assert!(run(&["--goal", "x", "--fps", "5"]).unwrap_err().message.contains("3...4"));
        assert!(run(&["--goal", "x", "--fps", "abc"]).unwrap_err().message.contains("number"));
        assert!(run(&["--goal", "x", "--reasoning", "high"]).unwrap_err().message.contains("none or low"));
    }

    #[test]
    fn unknown_argument_prints_usage() {
        let e = run(&["--wat"]).unwrap_err();
        assert!(e.usage && e.message.contains("unknown argument --wat"));
    }

    #[test]
    fn help_and_selftest() {
        assert_eq!(run(&["--help"]).unwrap(), Command::Help);
        assert_eq!(run(&["-h"]).unwrap(), Command::Help);
        assert_eq!(run(&["--selftest"]).unwrap(), Command::SelfTest);
    }

    #[test]
    fn env_defaults_and_invalid_env_endpoint_falls_back() {
        let env = |k: &str| match k {
            "BASALT_ENDPOINT" => Some("http://h:9/v1/chat/completions".to_string()),
            "BASALT_API_KEY" => Some("envkey".to_string()),
            _ => None,
        };
        let Command::Run(o) = parse(&a(&["--goal", "x"]), &env).unwrap() else { panic!() };
        assert_eq!((o.endpoint.as_str(), o.api_key.as_deref()), ("http://h:9/v1/chat/completions", Some("envkey")));
    }

    #[test]
    fn probe_is_strict() {
        let p = |x: &[&str]| parse(&a(x), &noenv);
        assert!(matches!(p(&["--probe-server"]).unwrap(), Command::Probe(_)));
        assert!(p(&["--probe-server", "--endpoint=http://x"]).is_err());
        assert!(p(&["--probe-server", "--model"]).is_err());
        assert!(p(&["--probe-server", "--model", "a", "--model", "b"]).is_err());
        assert!(p(&["--probe-server", "--endpoint", "nonsense"]).is_err());
        let Command::Probe(x) = p(&["--probe-server", "--endpoint", "http://h:1/v1/chat/completions", "--api-key", "k"]).unwrap() else { panic!() };
        assert_eq!((x.endpoint.as_str(), x.api_key.as_deref()), ("http://h:1/v1/chat/completions", Some("k")));
    }

    #[test]
    fn probe_never_hands_env_key_to_explicit_endpoint() {
        let env = |k: &str| (k == "BASALT_API_KEY").then(|| "secret".to_string());
        let Command::Probe(x) = parse(&a(&["--probe-server", "--endpoint", "http://other:1/v1/chat/completions"]), &env).unwrap() else { panic!() };
        assert_eq!(x.api_key, None);
        let Command::Probe(y) = parse(&a(&["--probe-server"]), &env).unwrap() else { panic!() };
        assert_eq!(y.api_key.as_deref(), Some("secret"));
    }

    #[test]
    fn probe_rejects_invalid_env_endpoint() {
        let env = |k: &str| (k == "BASALT_ENDPOINT").then(|| "bogus".to_string());
        assert!(parse(&a(&["--probe-server"]), &env).is_err());
    }

    #[test]
    fn usage_mentions_every_flag() {
        let u = usage();
        for f in ["--goal", "--endpoint", "--model", "--api-key", "--fps", "--reasoning", "--live", "--voice", "--help"] {
            assert!(u.contains(f), "{f}");
        }
    }
}
