#!/usr/bin/env python3
"""Runs the skydive live safety scenarios against an Xvfb (DISPLAY, default :98). Prints PASS/FAIL each.
usage: e2e.py [scenario-name ...]       (no names = all)"""
import json, os, signal, subprocess, sys, time
from lib import *

RESULTS = []
SCEN = {}


def scenario(fn):
    SCEN[fn.__name__] = fn
    return fn


def fake_chat(name="chat", cls="Slack"):
    log = os.path.join(WORK, f"{name}.keys")
    p = spawn(["dbus-run-session", "--", "python3", os.path.join(HERE, "fake_chat.py"), "--log", log, "--wmclass", cls], name)
    ok = wait_for(lambda: os.path.exists(log) and "ready" in open(log).read(), 15)
    time.sleep(0.8)
    if ok:
        xdo("search", "--class", cls, "windowactivate")
        time.sleep(0.5)
    return p, log


def waiting(a):
    """The app has begun a live `wait` action."""
    import re
    return re.search(r"LIVE \[[^\]]*\] wait", a.alog()) is not None


def keys_of(log):
    return [(float(l.split()[0]), l.split()[1:3]) for l in open(log) if " key " in l or " button " in l]


# ------------------------------------------------------------------------------------------------
@scenario
def s1_esc_twice():
    m = Mock("s1", [{"reply": acting([{"kind": "wait", "duration": 10}])}, {"reply": acting([{"kind": "wait", "duration": 11}])}])
    a = App("s1", goal_args(m.url, "wait forever"))
    ev = []
    if not wait_for(lambda: waiting(a), 40):
        return False, "app never started its first action: " + a.out()[-400:] + " ALOG " + a.alog()[-700:]
    xdo("key", "Escape"); time.sleep(1.0)                       # one Esc
    xdo("key", "Escape"); time.sleep(0.7); xdo("key", "Escape")  # two, too slow (700 ms apart)
    time.sleep(1.0)
    if not a.alive():
        return False, "stopped by a single/slow Esc: " + a.out()[-300:]
    ev.append("single Esc and slow Esc,Esc (0.7 s apart): run kept going")
    n0 = len(m.requests())
    time.sleep(1.2)
    t0 = time.time()
    xdo("key", "Escape"); time.sleep(0.12); xdo("key", "Escape")   # a real double press, 120 ms apart
    rc = a.wait_exit(8)
    dt = time.time() - t0
    out, al = a.out(), a.alog()
    time.sleep(2.0)
    n1 = len(m.requests())
    ok = rc is not None and "interrupt" in out and "STOP" in al and n1 == n0
    ev.append(f"double Esc: exit rc={rc} after {dt:.1f}s, 'interrupt' in stdout={'interrupt' in out}, STOP in actions.log={'STOP' in al}, requests before/after stop {n0}/{n1}")
    return ok, "; ".join(ev)


@scenario
def s1b_esc_ignored_without_feature():
    """Production build: XTEST Esc,Esc from another client must NOT stop the run (the safety rule)."""
    m = Mock("s1b", [{"reply": acting([{"kind": "wait", "duration": 6}])}])
    a = App("s1b", goal_args(m.url, "wait"), binary="qwen-skydive")
    if not wait_for(lambda: waiting(a), 40):
        return False, "never started: " + a.out()[-300:]
    xdo("key", "Escape"); time.sleep(0.12); xdo("key", "Escape")
    time.sleep(1.5)
    alive = a.alive()
    a.kill()
    return alive and "interrupt" not in a.out(), f"production binary alive after XTEST Esc,Esc: {alive}"


def returns_in(log):
    return [t for t, k in keys_of(log) if k[1] == "Return"]


def run_countdown(name, actions, user_input, cls="Slack", key_to_watch="Return"):
    """Starts the app on a fake chat window with `actions`, waits into the 3 s countdown, applies
    `user_input()` (simulated person), returns (rc, delivered-count, app, t_model, t_input)."""
    chat, keylog = fake_chat(name, cls)
    m = Mock(name, [{"reply": acting(actions)}, {"reply": done()}])
    a = App(name, goal_args(m.url, "send the reply"))
    if not wait_for(lambda: "MODEL acting" in a.alog(), 40):
        return None, 0, a, keylog, m
    time.sleep(1.0)                      # well inside the 3 s countdown, and >300 ms after any own injection
    if user_input:
        user_input()
    rc = a.wait_exit(15)
    time.sleep(0.8)
    got = [t for t, k in keys_of(keylog) if k[1] == key_to_watch]
    reqs = m.requests()
    a.delay = (got[0] - reqs[0]["t"]) if got and reqs else None   # model asked -> key arrived (the countdown is in between)
    return rc, len(got), a, keylog, m


@scenario
def s2a_confirm_runs_out():
    t0 = time.time()
    rc, n, a, keylog, m = run_countdown("s2a", [{"kind": "key_press", "key": "Return"}], None)
    dt = time.time() - t0
    ok = rc == 0 and n == 1 and "goal reported done" in a.out() and a.delay is not None and 3.0 <= a.delay < 5.0
    return ok, f"forced 'Send this message' confirm (Return in a Slack-class window), left alone: rc={rc}, Return delivered x{n} {a.delay and round(a.delay, 2)} s after the model's reply (3 s countdown)"


@scenario
def s2b_confirm_cancel_by_mouse():
    rc, n, a, keylog, m = run_countdown("s2b", [{"kind": "key_press", "key": "Return"}], lambda: xdo("mousemove_relative", "--", "7", "5"))
    ok = rc is not None and n == 0 and "interrupt" in a.out()
    return ok, f"real mouse move 1 s into the forced countdown: rc={rc}, Return delivered x{n} (want 0), interrupt={'interrupt' in a.out()}, paused msg={'you moved the mouse' in a.out()}"


@scenario
def s2c_confirm_cancel_by_key():
    rc, n, a, keylog, m = run_countdown("s2c", [{"kind": "key_press", "key": "Return"}], lambda: xdo("key", "shift"))
    ok = rc is not None and n == 0 and "interrupt" in a.out()
    return ok, f"real key (Shift) 1 s into the countdown: rc={rc}, Return delivered x{n} (want 0), interrupt={'interrupt' in a.out()}"


@scenario
def s2d_model_confirm_cancel_by_esc_twice():
    rc, n, a, keylog, m = run_countdown("s2d", [{"kind": "key_press", "key": "Return", "confirm": "Send the invoice"}], lambda: (xdo("key", "Escape"), time.sleep(0.1), xdo("key", "Escape")))
    ok = rc is not None and n == 0 and "interrupt" in a.out()
    return ok, f"step with confirm='Send the invoice', Esc,Esc during countdown: rc={rc}, Return delivered x{n} (want 0), interrupt={'interrupt' in a.out()}"


@scenario
def s2e_model_confirm_runs_out_non_messaging():
    rc, n, a, keylog, m = run_countdown("s2e", [{"kind": "key_press", "key": "Return", "confirm": "Delete the draft"}], None, cls="Gedit")
    ok = rc == 0 and n == 1 and a.delay is not None and 3.0 <= a.delay < 5.0
    return ok, f"confirm step in a non-messaging app, left alone: rc={rc}, Return delivered x{n} {a.delay and round(a.delay, 2)} s after the reply"


@scenario
def s2f_no_confirm_in_non_messaging():
    t0 = time.time()
    rc, n, a, keylog, m = run_countdown("s2f", [{"kind": "key_press", "key": "Return"}], None, cls="Gedit")
    dt = time.time() - t0
    ok = rc == 0 and n == 1 and a.delay is not None and a.delay < 2.5 and "[Gedit]" in a.alog()
    return ok, f"Return in a non-messaging (Gedit-class) window runs with no countdown: rc={rc}, delivered x{n} {a.delay and round(a.delay, 2)} s after the reply"


def xrandr(*a):
    return subprocess.run(["xrandr", *a], env=ENV_X, capture_output=True, text=True, timeout=20)


def restore_display():
    xrandr("--output", "screen", "--mode", "1280x800")


@scenario
def s4a_stall_restarts_then_caps():
    """Capture thread goes silent for good: restart, restart, restart, then STOP on the 4th stall."""
    frz = os.path.join(WORK, "freeze")
    m = Mock("s4a", [{"reply": acting([{"kind": "wait", "duration": 0.4}])}], after="repeat")
    open(frz, "w").close()                                      # frozen from the start: the worker never grabs a frame
    a = App("s4a", goal_args(m.url, "stall"), env_extra={"SKYDIVE_TEST_STALL_SECONDS": "2", "SKYDIVE_TEST_FREEZE_FILE": frz})
    rc = a.wait_exit(40)
    out = a.out()
    restarts = [l for l in out.splitlines() if "restarting capture" in l]
    stop = "I stopped seeing your screen" in out
    return rc == 1 and stop and len(restarts) == 3, f"rc={rc}, restarts printed={len(restarts)} ({[r.split('(')[1] for r in restarts]}), stop message={'yes' if stop else 'NO'}, alive after 40 s={'yes' if rc is None else 'no'}"


@scenario
def s4b_stall_counter_resets_after_recovery():
    """Two restarts, capture recovers (frames flow again => counter reset), then it hangs again: 3 more restarts before the stop."""
    frz = os.path.join(WORK, "freeze")
    m = Mock("s4b", [{"reply": acting([{"kind": "wait", "duration": 0.4}])}], after="repeat")
    open(frz, "w").close()
    a = App("s4b", goal_args(m.url, "stall"), env_extra={"SKYDIVE_TEST_STALL_SECONDS": "2", "SKYDIVE_TEST_FREEZE_FILE": frz})
    count = lambda: len([l for l in a.out().splitlines() if "restarting capture" in l])
    if not wait_for(lambda: count() >= 2, 25):
        return False, f"never saw 2 restarts: {a.out()[-300:]}"
    os.remove(frz)                                              # capture recovers
    time.sleep(4.0)
    n_mid = count()
    open(frz, "w").close()                                      # and hangs again
    rc = a.wait_exit(40)
    outl = [l.split("(")[1] for l in a.out().splitlines() if "restarting capture" in l]
    stop = "I stopped seeing your screen" in a.out()
    return rc == 1 and stop and outl[-3:] == ["1 of 3)", "2 of 3)", "3 of 3)"] and len(outl) >= 5, f"rc={rc}, restart counters seen={outl}, recovered with {n_mid} restarts so far, stop message={'yes' if stop else 'NO'}"


@scenario
def s4c_stopped_ffmpeg_does_not_wedge_the_run():
    """The clip encoder is SIGSTOPped (a fake ffmpeg that stops itself, as `kill -STOP` would): the session thread
    is stuck feeding it frames. Esc,Esc must still end the run promptly, and the process must not linger."""
    fake = os.path.join(WORK, "fakebin"); os.makedirs(fake)
    f = os.path.join(fake, "ffmpeg")
    open(f, "w").write("#!/bin/sh\nkill -STOP $$\n")
    os.chmod(f, 0o755)
    m = Mock("s4c", [{"reply": acting([{"kind": "wait", "duration": 5}])}], after="repeat")
    a = App("s4c", goal_args(m.url, "ffmpeg hang"), env_extra={"SKYDIVE_FFMPEG": f})
    time.sleep(5.0)
    stuck = len(m.requests()) == 0 and a.alive()
    t0 = time.time()
    xdo("key", "Escape"); time.sleep(0.12); xdo("key", "Escape")
    rc = a.wait_exit(12)
    dt = time.time() - t0
    return stuck and rc is not None and dt < 8, f"encoder stopped: run was stuck before the stop={stuck}; Esc,Esc -> exit rc={rc} after {dt:.1f}s (alive={rc is None})"


@scenario
def s5_display_change_stops_harmless_events_do_not():
    m = Mock("s5", [{"reply": acting([{"kind": "wait", "duration": 1.0}])}], after="repeat")
    a = App("s5", goal_args(m.url, "display"))
    try:
        if not wait_for(lambda: waiting(a), 40):
            return False, "never started: " + a.out()[-300:]
        ev = []
        for label, cmd in [("same mode re-applied", ["--output", "screen", "--mode", "1280x800"]),
                           ("--dpi 144", ["--dpi", "144"]), ("--dpi 96", ["--dpi", "96"]),
                           ("--primary", ["--output", "screen", "--primary"]), ("--rotate normal", ["--output", "screen", "--rotate", "normal"])]:
            r = xrandr(*cmd)
            time.sleep(2.2)
            if not a.alive():
                return False, f"harmless event '{label}' stopped the run: rc={a.proc.poll()} out={a.out()[-300:]}"
            ev.append(f"{label}: rc={r.returncode}, still running")
        xrandr("--newmode", "1024x768_60.00", "63.50", "1024", "1072", "1176", "1328", "768", "771", "775", "798", "-hsync", "+vsync")
        xrandr("--addmode", "screen", "1024x768_60.00")
        t0 = time.time()
        r = xrandr("--output", "screen", "--mode", "1024x768_60.00")
        rc = a.wait_exit(10)
        dt = time.time() - t0
        ok = rc == 1 and "The main display changed, so I stopped." in a.out() and "DISPLAY changed" in a.alog()
        ev.append(f"1280x800 -> 1024x768 (xrandr rc={r.returncode}): run ended rc={rc} after {dt:.1f}s, message={'yes' if 'The main display changed' in a.out() else 'NO'}")
        return ok, "; ".join(ev)
    finally:
        restore_display()


@scenario
def s6_repeat_guard():
    chat, keylog = fake_chat("s6", "Gedit")
    click = acting([{"kind": "click", "point_2d": [500, 500]}])
    m = Mock("s6", [{"reply": click}] * 8)
    a = App("s6", goal_args(m.url, "click it"))
    rc = a.wait_exit(60)
    al = a.alog()
    clicks = len([l for l in al.splitlines() if "LIVE" in l and "click" in l])
    notes = [l.split("REPEAT")[1].split(":")[0] for l in al.splitlines() if "REPEAT" in l]
    reqs = m.requests()
    steer = [t for r in reqs for t in r["user_texts"] if "exact same actions" in t]
    stop = "I keep repeating the same step" in al
    ok = rc == 0 and clicks == 2 and notes == [" x3", " x4", " x5"] and stop and len(reqs) == 6 and any("3 times" in t for t in steer)
    return ok, f"rc={rc}, clicks executed={clicks} (want 2), skip notes={notes}, stopped on the 6th identical plan={stop}, model requests={len(reqs)} (want 6), steering sent to the model={len(set(steer))} distinct"


# ---- panel mode (needs the egui panel, the tray and Settings on a private D-Bus) ----------------
PILL_FIELD = (600, 30)       # the text field of the 280x36 pill, top-centre of a 1280-wide screen
PILL_PAUSE = (708, 29)       # preview-run buttons (live runs are click-through and have none)
PILL_STOP = (766, 29)


def count_after(m, seconds):
    n0 = len(m.requests())
    time.sleep(seconds)
    return len(m.requests()) - n0


def panel_run(name, live, goal="do the thing", step_wait=1.0, wmclass=None):
    """Starts the app in panel mode, types a goal and presses Return. Returns (mock, app) once the first
    action runs."""
    m = Mock(name, [{"reply": acting([{"kind": "wait", "duration": step_wait}])}], after="repeat")
    a = App(name, [], settings=settings_for(m.url, live=live))
    if not wait_for(lambda: "panel ready" in a.out(), 15):
        raise RuntimeError("panel never came up: " + a.out()[-300:])
    time.sleep(2.5)                                         # window mapped, hotkey grab and takeover monitor up
    xdo("mousemove", *PILL_FIELD, "click", "1"); time.sleep(0.5)
    xdo("type", "--delay", "40", goal); time.sleep(0.4)
    xdo("key", "Return")
    if not wait_for(lambda: len(m.requests()) >= 1 and (waiting(a) or "preview [" in a.alog()), 30):
        raise RuntimeError("run never started: " + a.out()[-300:] + a.alog()[-300:])
    return m, a


@scenario
def s3a_tray_pause_resume_stop_live():
    from tray import Tray
    m, a = panel_run("s3a", live=True)
    tray = Tray(a.bus_addr)
    ev = []
    run0 = count_after(m, 5.0)
    ev.append(f"running: {run0} requests in 5 s")
    tray.click("Pause"); time.sleep(0.8)
    labels = list(tray.items())
    paused = count_after(m, 5.0)
    ev.append(f"tray Pause -> menu {labels[:3]}, {paused} requests in 5 s")
    tray.click("Resume")
    resumed = count_after(m, 5.0)
    steer = [t for r in m.requests() for t in r["user_texts"] if "paused you and has resumed" in t]
    ev.append(f"tray Resume -> {resumed} requests in 5 s, model told of the resume={bool(steer)}")
    tray.click("Stop"); time.sleep(1.5)
    stopped = count_after(m, 5.0)
    al = a.alog()
    ev.append(f"tray Stop -> {stopped} requests in 5 s, STOP logged={'STOP' in al}, END Stopped={chr(34)+'Stopped.'+chr(34) in al}, app still alive={a.alive()}")
    ok = run0 >= 2 and "Resume" in labels and paused == 0 and resumed >= 2 and steer and stopped == 0 and "STOP" in al and a.alive()
    return bool(ok), "; ".join(ev)


@scenario
def s3b_panel_buttons_pause_resume_stop_preview():
    m, a = panel_run("s3b", live=False)
    ev = []
    run0 = count_after(m, 5.0)
    xdo("mousemove", *PILL_PAUSE, "click", "1"); time.sleep(0.8)
    paused = count_after(m, 5.0)
    xdo("mousemove", *PILL_PAUSE, "click", "1")
    resumed = count_after(m, 5.0)
    xdo("mousemove", *PILL_STOP, "click", "1"); time.sleep(1.5)
    stopped = count_after(m, 5.0)
    al = a.alog()
    ok = run0 >= 2 and paused == 0 and resumed >= 2 and stopped == 0 and "STOP" in al and a.alive()
    return bool(ok), f"preview run, panel buttons: running {run0}/5 s, after pause button {paused}/5 s, after resume {resumed}/5 s, after stop button {stopped}/5 s, STOP logged={'STOP' in al}"


@scenario
def s3c_hotkey_stops_a_live_run():
    m, a = panel_run("s3c", live=True)
    run0 = count_after(m, 4.0)
    xdo("key", "ctrl+space"); time.sleep(1.5)
    stopped = count_after(m, 5.0)
    al = a.alog()
    return run0 >= 1 and stopped == 0 and "STOP" in al, f"running {run0}/4 s; Ctrl+Space (panel shortcut) during a live run -> {stopped} requests in 5 s, STOP logged={'STOP' in al}"


@scenario
def s7a_settings_drift_live_turned_off():
    m, a = panel_run("s7a", live=True)
    run0 = count_after(m, 4.0)
    cfg = settings_for(m.url, live=False)                    # "another running copy" turns live off
    a.write_settings(cfg)
    time.sleep(3.0)
    stopped = count_after(m, 4.0)
    al = a.alog()
    return run0 >= 1 and stopped == 0 and "The settings changed elsewhere, so I stopped" in al, f"running {run0}/4 s; settings.json live:true->false -> {stopped} requests in 4 s; END reason logged={'The settings changed elsewhere' in al}"


@scenario
def s7b_settings_drift_server_changed():
    m, a = panel_run("s7b", live=True)
    run0 = count_after(m, 4.0)
    other = m.url.replace(str(m.port), str(m.port + 40))
    cfg = settings_for(m.url, live=True)
    cfg["endpoint"] = other                                  # another copy points the app at another server (unconfirmed)
    a.write_settings(cfg)
    time.sleep(3.0)
    stopped = count_after(m, 4.0)
    al = a.alog()
    return run0 >= 1 and stopped == 0 and "The settings changed elsewhere, so I stopped" in al, f"running {run0}/4 s; endpoint changed -> {stopped} requests in 4 s; END reason logged={'The settings changed elsewhere' in al}"


@scenario
def s7c_harmless_settings_change_does_not_stop():
    m, a = panel_run("s7c", live=True)
    run0 = count_after(m, 3.0)
    cfg = settings_for(m.url, live=True)
    cfg["hotkey"] = "altSpace"
    a.write_settings(cfg)                                    # a change that is NOT live/server
    later = count_after(m, 5.0)
    return run0 >= 1 and later >= 2 and "settings changed" not in a.alog(), f"running {run0}/3 s; unrelated setting changed -> still {later} requests in 5 s, no drift stop"


REAL_URL = os.environ.get("E2E_REAL_URL", "http://100.80.87.25:8081/v1/chat/completions")


@scenario
def s8_real_model_end_to_end():
    """One live run against the REAL model server: real clips go out, a real reply is parsed and acted on,
    then Esc,Esc ends the run (in flight or between steps). Only a fake window of ours is on screen."""
    chat, keylog = fake_chat("s8", "Gedit")
    a = App("s8", ["--goal", "Click into the text box of the window titled 'Fake Messages (e2e)' and type the word hello. Do nothing else.",
                   "--live", "--endpoint", REAL_URL, "--model", "Qwen4-35B-A3B-local", "--fps", "3"])
    got = wait_for(lambda: "MODEL " in a.alog(), 150)
    if not got:
        return False, "no model reply within 150 s: " + a.out()[-300:]
    ended_on_its_own = wait_for(lambda: not a.alive(), 60)      # let the real model finish the little task
    if a.alive():
        xdo("key", "Escape"); time.sleep(0.12); xdo("key", "Escape")
    rc = a.wait_exit(20)
    al = a.alog()
    models = [l.split("-- ")[1][:110] for l in al.splitlines() if "-- MODEL" in l]
    typed = "".join(k[1][0] for t, k in keys_of(keylog) if k[0] == "key" and len(k[1]) == 1)
    ok = rc is not None and len(models) >= 1
    return ok, f"real server: {len(models)} model replies parsed (first: {models[0]!r}); ended {'by itself' if ended_on_its_own else 'by Esc,Esc'} rc={rc}; keys the fake window saw: {typed!r}"


if __name__ == "__main__":
    names = sys.argv[1:] or list(SCEN)
    rc = 0
    try:
        for n in names:
            try:
                ok, ev = SCEN[n]()
            except Exception as e:  # a crashed scenario is a FAIL, not a stop
                import traceback; traceback.print_exc()
                ok, ev = False, f"exception {e!r}"
            print(f"{'PASS' if ok else 'FAIL'} {n}: {ev}", flush=True)
            if not ok or os.environ.get("E2E_VERBOSE"):
                for ap in apps:
                    print(f"  --- {ap.name} stdout tail:\n" + "\n".join("  | " + l for l in ap.out().splitlines()[-12:]))
                    print(f"  --- {ap.name} actions.log tail:\n" + "\n".join("  | " + l for l in ap.alog().splitlines()[-14:]))
            apps.clear()
            rc |= 0 if ok else 1
            for p in list(procs):
                kill(p)
            procs.clear()
    finally:
        cleanup()
    sys.exit(rc)
