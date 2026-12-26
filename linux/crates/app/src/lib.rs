//! Qwen Skydive for Linux: the application crate. Port of main.swift (CLI, `AgentLoop`),
//! `SelfTest.swift` and `VoiceInputManager.swift`, wiring `skydive-core`, `-capture`, `-input`
//! and `-ui` together.

pub mod agent;
pub mod cli;
pub mod logic;
pub mod selftest;
pub mod voice;

use cli::Command;
use skydive_core::settings::Settings;
use skydive_ui::{UiCommand, UiEvent, UiOptions};
use std::sync::mpsc::channel;

/// The program: returns the process exit code (never returns while the app runs).
pub fn real_main() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match cli::parse(&args, &|k| std::env::var(k).ok()) {
        Err(e) => {
            eprintln!("{}", e.message);
            if e.usage {
                println!("{}", cli::usage());
            }
            e.code
        }
        Ok(Command::Help) => {
            println!("{}", cli::usage());
            0
        }
        Ok(Command::Probe(p)) => selftest::probe(&p),
        Ok(Command::SelfTest) => selftest::run(),
        Ok(Command::Run(o)) => run_app(o),
    }
}

fn run_app(o: cli::CliOptions) -> i32 {
    let panel_mode = o.goal.is_empty();
    let (ui_tx, ui_rx) = channel::<UiCommand>();
    let (ev_tx, ev_rx) = channel::<UiEvent>();
    let app = agent::App::new(o.clone(), ui_tx);
    if let Some(code) = app.start() {
        return code;
    }
    {
        let app = app.clone();
        std::thread::Builder::new()
            .name("skydive-events".into())
            .spawn(move || {
                while let Ok(ev) = ev_rx.recv() {
                    app.handle_ui_event(ev);
                }
            })
            .ok();
    }
    let opts = if panel_mode {
        UiOptions { live: Settings::shared().live(), show_panel: true, tray: true }
    } else {
        UiOptions { live: o.live, show_panel: false, tray: false }
    };
    match skydive_ui::run(opts, ev_tx, ui_rx) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("skydive: startup failed — {e}");
            if panel_mode {
                1
            } else {
                // A --goal run can go on without the overlay; the session thread ends the process.
                eprintln!("skydive: continuing without the overlay.");
                loop {
                    std::thread::park();
                }
            }
        }
    }
}
