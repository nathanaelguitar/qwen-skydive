//! Cycles every UI state for visual checks:
//!   cargo run -p skydive-ui --example ui-demo [-- --hold SECS] [--state NAME]
//! `--state a,b,c` plays those states once (held `--hold` seconds each) and then parks.
//! States: idle preview working listening steering done need_input paused rings countdown settings.
use skydive_ui::{UiCommand as C, UiEvent, UiOptions};
use std::sync::mpsc::channel;
use std::time::Duration;

fn present(status: &str, points: Vec<[f64; 2]>, message: &str) -> C {
    C::Present { status: status.into(), points, telemetry: String::new(), message: message.into(), seconds: 3600.0 }
}

fn state(name: &str) -> Vec<C> {
    let run = |live| C::SetRunning { running: true, live };
    let idle = |live| C::SetRunning { running: false, live };
    match name {
        "idle" => vec![C::ClearHud, idle(true), C::SetMic(false), C::Show],
        "preview" => vec![C::ClearHud, idle(false), C::SetLive(false), C::Show],
        "working" => vec![C::SetLive(true), run(true), present("acting", vec![], "Opening the browser to search for flights.")],
        "listening" => vec![C::SetMic(true), run(true)],
        "steering" => vec![C::SetMic(false), run(false), C::SetPaused(false), present("acting", vec![[300.0, 400.0]], "Clicking the search box.")],
        "paused" => vec![C::SetPaused(true), present("paused", vec![], "")],
        "done" => vec![idle(true), present("done", vec![], "All done: the tab is open.")],
        "need_input" => vec![idle(true), present("need_input", vec![], "I need your input: which account should I use?")],
        "rings" => vec![idle(true), present("acting", vec![[250.0, 300.0], [600.0, 450.0], [820.0, 700.0]], "Three clicks in a row.")],
        "countdown" => vec![C::ClearHud, C::Countdown { reason: "Send the message to Alex".into(), seconds: 3600.0 }],
        "hide" => vec![C::Hide],
        "show" => vec![C::Show],
        "toggle" => vec![C::Toggle],
        "restore" => vec![C::RestoreDraft("send the report to Alex".into())],
        "cancelcd" => vec![C::CancelCountdown],
        "settings" => vec![C::ShowSettings { pane: Some("model".into()) }],
        _ => vec![],
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut hold = 4u64;
    let mut only: Option<String> = None;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--hold" => { hold = args.get(i + 1).and_then(|s| s.parse().ok()).unwrap_or(4); i += 1; }
            "--state" => { only = args.get(i + 1).cloned(); i += 1; }
            _ => {}
        }
        i += 1;
    }
    env_logger::init();
    if args.iter().any(|a| a == "--probe") {
        std::thread::spawn(|| loop {
            std::thread::sleep(Duration::from_secs(2));
            for t in ["Skydive HUD", "Skydive"] {
                println!("PROBE {t}: input-shape rects = {:?}", input_shape_rects(t));
            }
        });
    }
    let (etx, erx) = channel();
    let (ctx, crx) = channel();
    let ctx2 = ctx.clone();
    std::thread::spawn(move || {
        while let Ok(e) = erx.recv() {
            println!("EVENT {e:?}");
            match e {
                UiEvent::Quit => { let _ = ctx.send(C::Quit); }
                UiEvent::ShowSettings => { let _ = ctx.send(C::ShowSettings { pane: None }); }
                UiEvent::Mic(on) => { let _ = ctx.send(C::SetMic(on)); }
                _ => {}
            }
        }
    });
    let only_given = only.is_some();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(1500));
        let names: Vec<String> = match only {
            Some(n) => n.split(',').map(|x| x.to_string()).collect(),
            None => ["idle", "preview", "working", "listening", "steering", "paused", "done", "need_input", "rings", "countdown", "cancelcd", "hide", "show", "restore", "toggle", "toggle", "settings"]
                .iter().map(|s| s.to_string()).collect(),
        };
        let once = only_given;
        loop {
            for n in &names {
                println!("STATE {n}");
                for c in state(n) { let _ = ctx2.send(c); }
                std::thread::sleep(Duration::from_secs(hold));
            }
            if once { loop { std::thread::sleep(Duration::from_secs(3600)); } }
        }
    });
    let opts = UiOptions { live: true, show_panel: true, tray: true };
    if let Err(e) = skydive_ui::run(opts, etx, crx) { eprintln!("ui error: {e:#}"); }
}

/// Number of rectangles in the INPUT shape of the window titled `title` (0 = click-through).
fn input_shape_rects(title: &str) -> Option<usize> {
    use x11rb::connection::Connection;
    use x11rb::protocol::shape::{ConnectionExt as _, SK};
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _};
    let (conn, num) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots[num].root;
    let tree = conn.query_tree(root).ok()?.reply().ok()?;
    let name = conn.intern_atom(false, b"_NET_WM_NAME").ok()?.reply().ok()?.atom;
    let utf8 = conn.intern_atom(false, b"UTF8_STRING").ok()?.reply().ok()?.atom;
    let mut stack = tree.children;
    while let Some(w) = stack.pop() {
        if let Ok(Ok(p)) = conn.get_property(false, w, name, utf8, 0, 64).map(|c| c.reply()) {
            if p.value == title.as_bytes() {
                let r = conn.shape_get_rectangles(w, SK::INPUT).ok()?.reply().ok()?;
                return Some(r.rectangles.len());
            }
        }
        let _ = AtomEnum::WINDOW;
        if let Ok(Ok(t)) = conn.query_tree(w).map(|c| c.reply()) {
            stack.extend(t.children);
        }
    }
    None
}
