//! Real-X11 smoke test. IGNORED by default because it injects input; run it deliberately:
//!
//!   linux/spark.sh input test -p skydive-input --test smoke -- --ignored --nocapture
//!
//! Safety: it creates its OWN override-redirect window and takes an active keyboard and pointer
//! grab on it before injecting anything, so every injected event is delivered to that window and
//! to no other app. If a grab fails it injects nothing. The only other things it touches: it
//! launches gnome-calculator (and closes only the process it started), and for the hotkey it
//! grabs F13 (nothing else uses that key).

use skydive_input::keys::{keysym_char, ks};
use skydive_input::{desktop, AppInfo, ExecHooks, Executor, GlobalHotkey, HotkeyChoice, InputMonitor, KillSwitch};
use skydive_core::{ActionKind, AgentAction};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::sleep;
use std::time::{Duration, Instant};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::*;
use x11rb::protocol::{xtest, Event};
use x11rb::rust_connection::RustConnection;
use x11rb::{COPY_DEPTH_FROM_PARENT, CURRENT_TIME, NONE};

#[derive(Clone, Debug)]
enum Rec {
    Key { keysym: u32, state: u16 },
    KeyUp,
    Button { detail: u8, root_x: i16, root_y: i16, press: bool },
}

struct Hooks;
impl ExecHooks for Hooks {
    fn may_continue(&self, _: bool, _: bool, _: Option<[f64; 2]>) -> bool {
        true
    }
    fn confirm(&self, _: &str) -> bool {
        true
    }
    fn front_app(&self) -> Option<AppInfo> {
        None
    }
}

struct Cleanup {
    conn: Arc<RustConnection>,
    win: u32,
    root: u32,
    pointer: (i16, i16),
    grabbed: bool,
}
impl Drop for Cleanup {
    fn drop(&mut self) {
        if self.grabbed {
            let _ = self.conn.ungrab_keyboard(CURRENT_TIME);
            let _ = self.conn.ungrab_pointer(CURRENT_TIME);
        }
        let _ = self.conn.destroy_window(self.win);
        let _ = xtest::fake_input(&*self.conn, MOTION_NOTIFY_EVENT, 0, 0, self.root, self.pointer.0, self.pointer.1, 0);
        let _ = self.conn.flush();
    }
}

fn action(kind: ActionKind) -> AgentAction {
    AgentAction::new(kind)
}

fn pgrep(name: &str) -> Vec<u32> {
    // pgrep -x compares the kernel's 15-character process name, so "gnome-calculator" must be cut.
    let name: String = name.chars().take(15).collect();
    let out = std::process::Command::new("pgrep").args(["-x", &name]).output().expect("pgrep");
    String::from_utf8_lossy(&out.stdout).lines().filter_map(|l| l.trim().parse().ok()).collect()
}

#[test]
#[ignore]
fn smoke_real_x11() {
    std::env::set_var("XDG_STATE_HOME", "/dev/null"); // keep the real action log clean
    let mut failures: Vec<String> = Vec::new();
    macro_rules! check {
        ($cond:expr, $($msg:tt)*) => {
            if !$cond { let m = format!($($msg)*); println!("FAIL: {m}"); failures.push(m); } else { println!("ok:   {}", stringify!($cond)); }
        };
    }

    let (conn, sn) = RustConnection::connect(None).expect("connect to DISPLAY (run on the Spark via spark.sh)");
    let conn = Arc::new(conn);
    let root = conn.setup().roots[sn].root;
    let ex = Executor::new(true);
    let disp = ex.main_display().expect("main display");
    println!("main display: {disp:?}");
    let ptr = conn.query_pointer(root).unwrap().reply().unwrap();

    // ---- our own window ------------------------------------------------------------------
    let win = conn.generate_id().unwrap();
    let (wx, wy, ww, wh) = (disp.x + 200, disp.y + 150, 500u16, 300u16);
    conn.create_window(
        COPY_DEPTH_FROM_PARENT, win, root, wx as i16, wy as i16, ww, wh, 0, WindowClass::INPUT_OUTPUT, 0,
        &CreateWindowAux::new()
            .override_redirect(1)
            .background_pixel(0x203040)
            .event_mask(EventMask::KEY_PRESS | EventMask::KEY_RELEASE | EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION),
    )
    .unwrap();
    conn.map_window(win).unwrap();
    conn.configure_window(win, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE)).unwrap();
    conn.flush().unwrap();
    conn.get_input_focus().unwrap().reply().unwrap();
    let mut cleanup = Cleanup { conn: conn.clone(), win, root, pointer: (ptr.root_x, ptr.root_y), grabbed: false };

    let kb = conn.grab_keyboard(false, win, CURRENT_TIME, GrabMode::ASYNC, GrabMode::ASYNC).unwrap().reply().unwrap();
    let pg = conn
        .grab_pointer(false, win, EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION, GrabMode::ASYNC, GrabMode::ASYNC, NONE, NONE, CURRENT_TIME)
        .unwrap()
        .reply()
        .unwrap();
    cleanup.grabbed = true;
    if kb.status != GrabStatus::SUCCESS || pg.status != GrabStatus::SUCCESS {
        panic!("could not take the keyboard/pointer grab ({:?}/{:?}); injecting nothing", kb.status, pg.status);
    }

    // ---- reader thread: decodes keysyms at event time (the typing remaps keycodes) --------
    let recs: Arc<Mutex<Vec<Rec>>> = Arc::default();
    let stop = Arc::new(AtomicBool::new(false));
    let reader = {
        let (conn, recs, stop) = (conn.clone(), recs.clone(), stop.clone());
        std::thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                match conn.poll_for_event() {
                    Ok(Some(Event::KeyPress(e))) => {
                        let col = if u16::from(e.state) & 1 != 0 { 1 } else { 0 };
                        let m = conn.get_keyboard_mapping(e.detail, 1).unwrap().reply().unwrap();
                        let keysym = m.keysyms.get(col).copied().unwrap_or(0);
                        recs.lock().unwrap().push(Rec::Key { keysym, state: u16::from(e.state) });
                    }
                    Ok(Some(Event::KeyRelease(_))) => recs.lock().unwrap().push(Rec::KeyUp),
                    Ok(Some(Event::ButtonPress(e))) => recs.lock().unwrap().push(Rec::Button { detail: e.detail, root_x: e.root_x, root_y: e.root_y, press: true }),
                    Ok(Some(Event::ButtonRelease(e))) => recs.lock().unwrap().push(Rec::Button { detail: e.detail, root_x: e.root_x, root_y: e.root_y, press: false }),
                    Ok(Some(_)) => {}
                    Ok(None) => sleep(Duration::from_millis(3)),
                    Err(_) => break,
                }
            }
        })
    };
    let take = |recs: &Arc<Mutex<Vec<Rec>>>| -> Vec<Rec> {
        sleep(Duration::from_millis(250));
        std::mem::take(&mut *recs.lock().unwrap())
    };
    let run = |ex: &Executor, actions: Vec<AgentAction>| ex.execute(&actions, &Hooks);
    let pt = |px: i32, py: i32| -> Vec<f64> {
        vec![((px - disp.x) as f64 + 0.5) * 1000.0 / disp.width as f64, ((py - disp.y) as f64 + 0.5) * 1000.0 / disp.height as f64]
    };
    let (tx, ty) = (wx + 250, wy + 150);

    // ---- watchers (kill switch / input monitor) ------------------------------------------
    let kill_fired = Arc::new(AtomicUsize::new(0));
    let user_fired = Arc::new(AtomicUsize::new(0));
    let ks_ = KillSwitch::start({
        let k = kill_fired.clone();
        Box::new(move || {
            k.fetch_add(1, Ordering::SeqCst);
        })
    });
    let im = InputMonitor::start({
        let u = user_fired.clone();
        Box::new(move || {
            u.fetch_add(1, Ordering::SeqCst);
        })
    });
    check!(ks_.healthy(), "kill switch healthy: {:?}", ks_.last_error());
    check!(im.healthy(), "input monitor healthy: {:?}", im.last_error());

    // ---- clicks ----------------------------------------------------------------------------
    let mut a = action(ActionKind::Click);
    a.point_2d = Some(pt(tx, ty));
    run(&ex, vec![a.clone()]);
    let r = take(&recs);
    let presses: Vec<_> = r.iter().filter(|r| matches!(r, Rec::Button { detail: 1, press: true, .. })).collect();
    check!(presses.len() == 1, "click: one left press, got {r:?}");
    if let Some(Rec::Button { root_x, root_y, .. }) = presses.first() {
        check!((*root_x as i32 - tx).abs() <= 1 && (*root_y as i32 - ty).abs() <= 1, "click landed at ({root_x},{root_y}), wanted ({tx},{ty})");
    }
    check!(r.iter().any(|r| matches!(r, Rec::Button { detail: 1, press: false, .. })), "click released");

    let mut a = action(ActionKind::DoubleClick);
    a.point_2d = Some(pt(tx, ty));
    run(&ex, vec![a]);
    let r = take(&recs);
    check!(r.iter().filter(|r| matches!(r, Rec::Button { detail: 1, press: true, .. })).count() == 2, "double click = two presses: {r:?}");

    let mut a = action(ActionKind::RightClick);
    a.point_2d = Some(pt(tx + 20, ty + 20));
    run(&ex, vec![a]);
    let r = take(&recs);
    check!(r.iter().filter(|r| matches!(r, Rec::Button { detail: 3, press: true, .. })).count() == 1, "right click: {r:?}");

    // hostile points: NaN must not click anywhere; 1e30 clamps (but then it would click the far
    // corner, outside our window, which the pointer grab still delivers to us).
    let mut a = action(ActionKind::Click);
    a.point_2d = Some(vec![f64::NAN, 5.0]);
    run(&ex, vec![a]);
    check!(take(&recs).is_empty(), "NaN point injects nothing");
    let mut a = action(ActionKind::Click);
    a.point_2d = Some(vec![1e30, 1e30]);
    run(&ex, vec![a]);
    let r = take(&recs);
    let far = r.iter().find_map(|r| match r { Rec::Button { detail: 1, press: true, root_x, root_y } => Some((*root_x as i32, *root_y as i32)), _ => None });
    check!(far == Some((disp.x + disp.width as i32 - 1, disp.y + disp.height as i32 - 1)), "1e30 clamps to the last pixel, got {far:?}");

    // ---- scroll -------------------------------------------------------------------------------
    let mut a = action(ActionKind::Scroll);
    a.amount = Some(3.0);
    let mut b = action(ActionKind::Scroll);
    b.amount = Some(-2.0);
    run(&ex, vec![a, b]);
    let r = take(&recs);
    check!(r.iter().filter(|r| matches!(r, Rec::Button { detail: 5, press: true, .. })).count() == 3, "scroll down x3: {r:?}");
    check!(r.iter().filter(|r| matches!(r, Rec::Button { detail: 4, press: true, .. })).count() == 2, "scroll up x2");

    // ---- typing ---------------------------------------------------------------------------------
    let typed = |text: &str| -> String {
        let mut a = action(ActionKind::Type);
        a.text = Some(text.to_string());
        run(&ex, vec![a]);
        sleep(Duration::from_millis(300));
        take(&recs)
            .iter()
            .filter_map(|r| match r { Rec::Key { keysym, .. } => keysym_char(*keysym), _ => None })
            .collect()
    };
    let t1 = "Hello, World! 123 ~@# {x} a/b\\c";
    check!(typed(t1) == t1, "ASCII typed back identically");
    let t2 = "héllo Ωπ 日本語 😀 ñ";
    let got = typed(t2);
    check!(got == t2, "unicode typed back identically: sent {t2:?} got {got:?}");
    let long: String = "The quick brown fox jumps over the lazy dog. ".repeat(4);
    check!(typed(&long) == long, "long text (chunking)");
    let got = typed("a\r\nb");
    check!(got == "a\nb", "CRLF types one Return, got {got:?}");
    // the spare keycode must be restored
    {
        let km = skydive_input::xconn::Keymap::fetch(&conn).unwrap();
        check!(km.lookup(0x0100_03a9).is_none(), "Omega is not left bound to a keycode");
    }

    // ---- key combos ---------------------------------------------------------------------------------
    let key = |name: &str| -> Vec<Rec> {
        let mut a = action(ActionKind::KeyPress);
        a.key = Some(name.to_string());
        run(&ex, vec![a]);
        take(&recs)
    };
    let has = |r: &[Rec], sym: u32, mask: u16| r.iter().any(|x| matches!(x, Rec::Key { keysym, state } if (*keysym == sym || keysym_char(*keysym).map(|c| c.to_ascii_lowercase() as u32) == Some(sym)) && state & mask == mask));
    let r = key("ctrl+l");
    check!(has(&r, ks::CONTROL_L, 0) && has(&r, 'l' as u32, 0x04), "ctrl+l: {r:?}");
    let r = key("ctrl+shift+n");
    check!(has(&r, 'n' as u32, 0x05), "ctrl+shift+n: {r:?}");
    let r = key("alt+tab");
    check!(has(&r, ks::TAB, 0x08), "alt+tab: {r:?}");
    let r = key("super");
    check!(has(&r, ks::SUPER_L, 0), "super alone: {r:?}");
    let r = key("super+space");
    check!(has(&r, ks::SPACE, 0x40), "super+space: {r:?}");
    let r = key("cmd+a");
    check!(has(&r, 'a' as u32, 0x04), "cmd+a is ctrl+a: {r:?}");
    let r = key("return");
    check!(has(&r, ks::RETURN, 0), "return: {r:?}");
    let r = key("pagedown");
    check!(has(&r, ks::PAGE_DOWN, 0), "pagedown: {r:?}");
    let r = key("F5");
    check!(has(&r, ks::F1 + 4, 0), "f5: {r:?}");
    let r = key("not-a-key");
    check!(r.is_empty(), "unknown key injects nothing");
    // every modifier released again
    let q = conn.query_pointer(root).unwrap().reply().unwrap();
    check!(u16::from(q.mask) & 0x4d == 0, "no modifier left held: mask {:#x}", u16::from(q.mask));

    // ---- our own Escapes must not trip the kill switch; the monitor must have SEEN them -------------
    let before = ks_.synthetic_events_seen();
    run(&ex, vec![action_key("escape"), action_key("escape"), action_key("escape")]);
    take(&recs);
    sleep(Duration::from_millis(200));
    check!(kill_fired.load(Ordering::SeqCst) == 0, "own Esc x3 did not fire the kill switch");
    check!(ks_.synthetic_events_seen() >= before + 3, "kill switch saw the Escapes and classified them as XTEST ({} -> {})", before, ks_.synthetic_events_seen());
    check!(ks_.healthy(), "kill switch still healthy");
    check!(user_fired.load(Ordering::SeqCst) == 0, "no 'real input' reported for our own events (clicks, keys, scroll, motion)");
    check!(im.synthetic_events_seen() > 10, "input monitor saw our events as XTEST: {}", im.synthetic_events_seen());

    // ---- wait is cancellable ------------------------------------------------------------------------
    let mut w = action(ActionKind::Wait);
    w.duration = Some(10.0);
    let ex2 = ex.clone();
    let th = std::thread::spawn(move || {
        sleep(Duration::from_millis(150));
        ex2.flush_and_cancel();
    });
    let t = Instant::now();
    run(&ex, vec![w.clone(), w]);
    th.join().unwrap();
    check!(t.elapsed() < Duration::from_secs(2), "cancel cut a 10 s wait short ({:?})", t.elapsed());
    ex.rearm();

    // ---- dry run injects nothing ---------------------------------------------------------------------
    let dry = Executor::new(false);
    let mut a = action(ActionKind::Click);
    a.point_2d = Some(pt(tx, ty));
    run(&dry, vec![a, action_key("a")]);
    check!(take(&recs).is_empty(), "dry run injects nothing");

    // ---- release the grabs, stop the reader ----------------------------------------------------------
    drop(ks_);
    drop(im);
    stop.store(true, Ordering::SeqCst);
    reader.join().unwrap();
    conn.ungrab_keyboard(CURRENT_TIME).unwrap();
    conn.ungrab_pointer(CURRENT_TIME).unwrap();
    conn.flush().unwrap();
    cleanup.grabbed = false;

    // ---- global hotkey ------------------------------------------------------------------------------------
    // This keyboard has no F13, so bind F13 to a spare keycode for the duration of the test. A
    // modifier-free key whose grab succeeded is consumed by the grab, so no application sees it
    // (we never press modifiers outside our own window).
    let km = skydive_input::xconn::Keymap::fetch(&conn).unwrap();
    let f13 = ks::F1 + 12;
    let spare = km.spare_keycode().expect("a spare keycode");
    let bound_here = km.lookup(f13).is_none();
    if bound_here {
        conn.change_keyboard_mapping(1, spare, 2, &[f13, f13]).unwrap();
        conn.get_input_focus().unwrap().reply().unwrap();
        sleep(Duration::from_millis(100));
    }
    let code = skydive_input::xconn::Keymap::fetch(&conn).unwrap().lookup(f13).unwrap().keycode;
    let hk_count = Arc::new(AtomicUsize::new(0));
    let hk = GlobalHotkey::start(HotkeyChoice::F13, {
        let c = hk_count.clone();
        Box::new(move || {
            c.fetch_add(1, Ordering::SeqCst);
        })
    });
    check!(hk.healthy(), "F13 grab in place: {:?}", hk.last_error());
    if hk.healthy() {
        xtest::fake_input(&*conn, KEY_PRESS_EVENT, code, 0, NONE, 0, 0, 0).unwrap();
        xtest::fake_input(&*conn, KEY_RELEASE_EVENT, code, 0, NONE, 0, 0, 0).unwrap();
        conn.flush().unwrap();
        sleep(Duration::from_millis(500));
        check!(hk_count.load(Ordering::SeqCst) == 1, "F13 grab fired once, got {}", hk_count.load(Ordering::SeqCst));
        run(&ex, vec![action_key("f13")]); // the agent's own press must NOT trigger it
        sleep(Duration::from_millis(500));
        check!(hk_count.load(Ordering::SeqCst) == 1, "own F13 ignored by the hotkey, count {}", hk_count.load(Ordering::SeqCst));
        // Switching to a shortcut GNOME may own: must report, not crash; switching back recovers.
        hk.set_choice(HotkeyChoice::SuperSpace);
        sleep(Duration::from_millis(500));
        println!("super+space: healthy={} err={:?}", hk.healthy(), hk.last_error());
        hk.set_choice(HotkeyChoice::F13);
        sleep(Duration::from_millis(2500)); // a refused grab retries every 2 s
        check!(hk.healthy(), "regrabbed F13 after set_choice: {:?}", hk.last_error());
    } else {
        println!("SKIP hotkey injection (no grab, so nothing is injected)");
    }
    drop(hk);
    if bound_here {
        conn.change_keyboard_mapping(1, spare, 2, &[0, 0]).unwrap();
        conn.get_input_focus().unwrap().reply().unwrap();
    }

    // ---- open_app ----------------------------------------------------------------------------------------
    println!("default browser: {:?}", desktop::default_browser());
    println!("frontmost app: {:?}", desktop::frontmost_app());
    let before = pgrep("gnome-calculator");
    let opened = desktop::open_app("calculator");
    check!(opened, "open_app(\"calculator\") returned true");
    let t = Instant::now();
    let mut mine: Vec<u32> = vec![];
    while t.elapsed() < Duration::from_secs(8) {
        mine = pgrep("gnome-calculator").into_iter().filter(|p| !before.contains(p)).collect();
        if !mine.is_empty() || !before.is_empty() {
            break;
        }
        sleep(Duration::from_millis(200));
    }
    sleep(Duration::from_millis(800));
    if before.is_empty() {
        check!(!mine.is_empty(), "gnome-calculator process appeared");
    } else {
        println!("note: gnome-calculator was already running ({before:?}); open_app raised it instead of launching");
    }
    println!("frontmost after open_app: {:?}", desktop::frontmost_app());
    check!(desktop::raise_app("calculator"), "raise_app finds the calculator window");
    for pid in &mine {
        let _ = std::process::Command::new("kill").arg(pid.to_string()).status(); // only what WE started
    }
    let t = Instant::now();
    while !mine.is_empty() && mine.iter().any(|p| std::path::Path::new(&format!("/proc/{p}")).exists()) && t.elapsed() < Duration::from_secs(5) {
        sleep(Duration::from_millis(100));
    }
    check!(mine.iter().all(|p| !std::path::Path::new(&format!("/proc/{p}")).exists()), "launched calculator closed");
    check!(!desktop::open_app("definitely-not-an-app-xyz"), "unknown app returns false");

    drop(cleanup);
    assert!(failures.is_empty(), "smoke failures:\n{}", failures.join("\n"));
}

fn action_key(k: &str) -> AgentAction {
    let mut a = AgentAction::new(ActionKind::KeyPress);
    a.key = Some(k.to_string());
    a
}
