#!/usr/bin/env python3
"""Objective benchmark of the Linux qwen-skydive release binary against the real model server.
Runs on the Spark against the throwaway Xvfb :97 (see remote.sh). One run at a time, fresh state per run.
usage: bench.py [task-id ...]   env: BENCH_RUNS, BENCH_TIMEOUT, BENCH_ENDPOINT, BENCH_MODEL, BENCH_OUT"""
import json, os, re, shutil, signal, statistics, subprocess, sys, tempfile, time

DISPLAY = ":97"
BIN = os.path.expanduser("~/skydive-bench/bin/qwen-skydive")
RUNS = int(os.environ.get("BENCH_RUNS") or 3)
TIMEOUT = float(os.environ.get("BENCH_TIMEOUT") or 120)
ENDPOINT = os.environ.get("BENCH_ENDPOINT") or "http://100.80.87.25:8081/v1/chat/completions"
MODEL = os.environ.get("BENCH_MODEL") or "Qwen4-35B-A3B-local"
OUT = os.environ.get("BENCH_OUT") or "results.json"
BENCH_TMP = "/tmp/skydive-bench"            # the task files live here (the task text names it)
WORK = tempfile.mkdtemp(prefix="skydive-bench-")
ENV_X = dict(os.environ, DISPLAY=DISPLAY, GDK_BACKEND="x11", GSK_RENDERER="cairo", NO_AT_BRIDGE="1", GSETTINGS_BACKEND="memory", XDG_CURRENT_DESKTOP="GNOME")
ENV_X.pop("WAYLAND_DISPLAY", None)


# ---------------------------------------------------------------- observing the desktop
def run(argv, **kw):
    return subprocess.run(argv, env=ENV_X, capture_output=True, text=True, timeout=20, **kw)


def windows():
    """[(title, wm_class, pid)] of all managed top-level windows on :97 (read through the window manager)."""
    out = run(["xprop", "-root", "_NET_CLIENT_LIST"]).stdout
    ids = re.findall(r"0x[0-9a-f]+", out)
    res = []
    for i in ids:
        o = run(["xprop", "-id", i, "_NET_WM_NAME", "WM_NAME", "WM_CLASS", "_NET_WM_PID"]).stdout
        title = (re.search(r'^_NET_WM_NAME\(\w+\) = "(.*)"', o, re.M) or re.search(r'^WM_NAME\(\w+\) = "(.*)"', o, re.M))
        cls = re.search(r"WM_CLASS\(\w+\) = (.*)", o)
        pid = re.search(r"_NET_WM_PID\(\w+\) = (\d+)", o)
        res.append((title.group(1) if title else "", cls.group(1).lower() if cls else "", int(pid.group(1)) if pid else 0))
    return res


def procs_with_home(home):
    """[(pid, cmdline)] of every process whose environment has HOME=<this run's private home> (ours only)."""
    res = []
    needle = b"HOME=" + home.encode() + b"\0"
    for d in os.listdir("/proc"):
        if not d.isdigit() or int(d) == os.getpid():
            continue
        try:
            env = open(f"/proc/{d}/environ", "rb").read()
            if needle in env:
                cmd = open(f"/proc/{d}/cmdline", "rb").read().replace(b"\0", b" ").decode(errors="replace").strip()
                res.append((int(d), cmd))
        except (OSError, PermissionError):
            pass
    return res


def unmount_ours():
    """The portal / gvfs daemons FUSE-mount into our private XDG_RUNTIME_DIR and leave stale mounts when killed."""
    for line in open("/proc/mounts"):
        mp = line.split()[1].replace("\\040", " ")
        if mp.startswith(WORK + "/"):
            for fu in ("fusermount3", "fusermount"):
                if subprocess.run([fu, "-uz", mp], capture_output=True).returncode == 0:
                    break


def descendants(pid):
    out = [pid]
    for d in os.listdir("/proc"):
        try:
            if d.isdigit() and int(open(f"/proc/{d}/stat").read().rsplit(")", 1)[1].split()[1]) == pid:
                out += descendants(int(d))
        except (OSError, ValueError, IndexError):
            pass
    return out


def kill_window_owners(keep_pid=0):
    """Chromium rewrites its environment, so the HOME scan misses it: also kill whatever owns a window on :97
    (the whole desktop is ours, nothing else draws there)."""
    for _t, _c, pid in windows():
        if pid and pid != keep_pid:
            for p in descendants(pid):
                try:
                    os.kill(p, signal.SIGKILL)
                except ProcessLookupError:
                    pass


def kill_all(home):
    """Kills only processes carrying this run's private HOME (the app, its D-Bus, and every app it launched)."""
    for _ in range(3):
        ps = procs_with_home(home)
        if not ps:
            return
        for pid, _c in ps:
            try:
                os.kill(pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
        time.sleep(0.4)


def user_windows(app_pid):
    return [w for w in windows() if w[2] != app_pid and "skydive" not in w[1]]


def has_win(ws, title=None, cls=None):
    return any((title is None or title.lower() in t.lower()) and (cls is None or cls in c) for t, c, _ in ws)


def calc_display_value():
    """Best effort: focus the Calculator window and copy its display with Ctrl+C, read the CLIPBOARD via GTK.
    Returns the text or None (needs python3-gi). Only ever acts on a window of this run's own Calculator."""
    try:
        wid = run(["xdotool", "search", "--onlyvisible", "--class", "calculator"]).stdout.split()
        if not wid:
            return None
        run(["xdotool", "windowfocus", wid[0]]); time.sleep(0.4)
        run(["xdotool", "key", "ctrl+c"]); time.sleep(0.5)       # XTEST key into the focused Calculator window
        code = ("import gi\ngi.require_version('Gtk','3.0')\nfrom gi.repository import Gtk,Gdk\n"
                "c=Gtk.Clipboard.get(Gdk.SELECTION_CLIPBOARD)\nprint(c.wait_for_text())")
        v = run(["python3", "-c", code]).stdout.strip()
        return None if v in ("", "None") else v
    except Exception:
        return None


# ---------------------------------------------------------------- tasks: (id, goal, verifier(ctx) -> (ok|None, note))
def v_calc_open(c):
    ok = has_win(c["wins"], cls="calculator")
    return ok, "Calculator window" if ok else "no Calculator window"


def v_editor(c):
    ok = any(k in cl for _, cl, _ in c["wins"] for k in ("texteditor", "gedit", "text-editor"))
    return ok, "text editor window" if ok else "no text editor window"


def v_terminal(c):
    p = os.path.join(BENCH_TMP, "t3.txt")
    got = open(p).read().strip() if os.path.exists(p) else None
    return got == "skydive-ok", f"t3.txt={got!r}"


def v_browser(c):
    ok = has_win(c["wins"], title="Example Domain")
    titles = [t for t, _, _ in c["wins"]]
    return ok, f"windows={titles}"


def v_files(c):
    ok = has_win(c["wins"], title="Downloads") and has_win(c["wins"], cls="nautilus")
    return ok, f"Files window titled Downloads: {ok}"


def v_calc_math(c):
    if not has_win(c["wins"], cls="calculator"):
        return False, "no Calculator window"
    val = calc_display_value()
    if val is None:
        return None, "Calculator open; result unverified (no OCR/clipboard read)"
    return val.replace(",", "").strip() == "408", f"clipboard after Ctrl+C in Calculator={val!r}"


def v_settings(c):
    ok = has_win(c["wins"], cls="gnome-control-center") or has_win(c["wins"], title="Settings")
    return ok, "Settings window" if ok else "no Settings window"


def v_hi(c):
    acts = c["steps"]
    ok = acts == 0 and not c["wins"] and c["stop"] in ("done", "need_input")
    return ok, f"live actions={acts}, new windows={len(c['wins'])}, stop={c['stop']}"


TASKS = [
    ("t1_calculator", "Open the Calculator app", v_calc_open),
    ("t2_text_editor", "Open the text editor", v_editor),
    ("t3_terminal_echo", f"Open a terminal and run this command: echo skydive-ok > {BENCH_TMP}/t3.txt", v_terminal),
    ("t4_browser", "Open the browser and go to example.com", v_browser),
    ("t5_files_downloads", "Open the Files app and go to the Downloads folder", v_files),
    ("t6_calc_12x34", "Open the Calculator and compute 12 times 34", v_calc_math),
    ("t7_settings", "Open Settings and tell me which app is open", v_settings),
    ("t8_chat_hi", "hi", v_hi),
]


# ---------------------------------------------------------------- one run
def one_run(task_id, goal, verify, n):
    home = os.path.join(WORK, f"{task_id}-{n}.home")
    for d in (".config", ".local/state", ".cache", "Downloads", "Documents", "Desktop", "Pictures", "Music", "Videos", "Public", "Templates"):
        os.makedirs(os.path.join(home, d), exist_ok=True)
    open(os.path.join(home, ".config/user-dirs.dirs"), "w").write(
        "".join(f'XDG_{k}_DIR="$HOME/{v}"\n' for k, v in [("DESKTOP", "Desktop"), ("DOWNLOAD", "Downloads"), ("DOCUMENTS", "Documents"),
                                                        ("PICTURES", "Pictures"), ("MUSIC", "Music"), ("VIDEOS", "Videos"), ("PUBLICSHARE", "Public"), ("TEMPLATES", "Templates")]))
    open(os.path.join(home, ".config/mimeapps.list"), "w").write(
        "[Default Applications]\nx-scheme-handler/http=firefox.desktop\nx-scheme-handler/https=firefox.desktop\ntext/html=firefox.desktop\n")
    cfg = os.path.join(home, ".config/qwen-skydive")
    os.makedirs(cfg, exist_ok=True)
    json.dump({"endpoint": ENDPOINT, "confirmedEndpoint": ENDPOINT, "live": True, "setupDone": True, "model": MODEL},
              open(os.path.join(cfg, "settings.json"), "w"))
    rt = os.path.join(WORK, f"{task_id}-{n}.rt")
    os.makedirs(rt, mode=0o700, exist_ok=True)
    shutil.rmtree(BENCH_TMP, ignore_errors=True)
    os.makedirs(BENCH_TMP)
    env = dict(ENV_X, HOME=home, XDG_CONFIG_HOME=home + "/.config", XDG_STATE_HOME=home + "/.local/state",
               XDG_CACHE_HOME=home + "/.cache", XDG_DATA_HOME=home + "/.local/share", XDG_RUNTIME_DIR=rt)
    bus = subprocess.Popen(["dbus-daemon", "--session", "--nofork", "--print-address=1"], env=env, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, start_new_session=True)
    env["DBUS_SESSION_BUS_ADDRESS"] = bus.stdout.readline().strip()
    out_path = os.path.join(WORK, f"{task_id}-{n}.out")
    out = open(out_path, "wb")
    t0 = time.time()
    app = subprocess.Popen([BIN, "--goal", goal, "--live", "--endpoint", ENDPOINT, "--model", MODEL], env=env, stdout=out, stderr=subprocess.STDOUT, start_new_session=True)
    t_ok = None
    timed_out = False
    next_poll = 0.0
    wall = None
    while True:
        try:
            app.wait(timeout=0.2)
            wall = round(time.time() - t0, 2)                 # the moment the process exited (0.2 s resolution)
            break
        except subprocess.TimeoutExpired:
            pass
        el = time.time() - t0
        if el > TIMEOUT:
            timed_out = True
            wall = round(el, 2)
            break
        if el >= next_poll:
            next_poll = el + 1.5
            if verify not in (v_hi, v_calc_math) and t_ok is None:   # when did the end state first hold? (xprop polling)
                try:
                    if verify({"wins": user_windows(app.pid), "steps": 0, "stop": None})[0]:
                        t_ok = round(time.time() - t0, 1)
                except Exception:
                    pass
    if timed_out:
        try:
            os.killpg(app.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
    app.wait()
    time.sleep(2.5 if not timed_out else 0.5)               # let launched apps / the shell finish
    alog = ""
    try:
        alog = open(home + "/.local/state/qwen-skydive/actions.log", errors="replace").read()
    except FileNotFoundError:
        pass
    stdout = open(out_path, errors="replace").read()
    m = re.findall(r'END status=(\w+) "(.*)"', alog)
    stop = "timeout" if timed_out else (m[-1][0] if m else ("exit%s" % app.returncode))
    steps = len(re.findall(r"(?m)^\S+ LIVE \[", alog))
    ctx = {"wins": user_windows(app.pid), "steps": steps, "stop": stop}
    try:
        ok, note = verify(ctx)
    except Exception as e:                                    # a verifier crash is not a model failure
        ok, note = None, f"verifier error: {e}"
    if ok and t_ok is None:
        t_ok = wall
    rec = {
        "task": task_id, "run": n, "goal": goal, "success": ok, "verifier_note": note, "wall_s": wall,
        "time_to_success_s": t_ok if ok else None, "steps": steps, "stop": stop,
        "model_replies": len(re.findall(r" -- MODEL ", alog)), "repeat_skips": len(re.findall(r"REPEAT x\d+", alog)),
        "end_message": (m[-1][1] if m else None), "exit_code": app.returncode,
        "actions": re.findall(r"(?m)^\S+ (LIVE .*)", alog)[:30], "model_says": re.findall(r' -- MODEL (\w+) says="(.*?)" thought', alog)[-3:],
        "actions_log_tail": alog[-5000:], "windows_at_end": [t for t, _, _ in ctx["wins"]],
    }
    if stop.startswith("exit") and not m:
        rec["stdout_tail"] = stdout[-400:]
    for p in (bus,):
        try:
            os.killpg(p.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
    kill_window_owners()
    kill_all(home)
    unmount_ours()
    shutil.rmtree(home, ignore_errors=True)
    shutil.rmtree(rt, ignore_errors=True)
    shutil.rmtree(BENCH_TMP, ignore_errors=True)
    return rec


def main():
    want = sys.argv[1:]
    tasks = [t for t in TASKS if not want or t[0] in want or t[0].split("_")[0] in want]
    results = []
    meta = {"date": time.strftime("%F %T"), "endpoint": ENDPOINT, "model": MODEL, "runs_per_task": RUNS, "timeout_s": TIMEOUT,
            "binary": "qwen-skydive (release)", "host_load": os.getloadavg(), "display": f"Xvfb {DISPLAY} 1280x800 + openbox + xcompmgr"}
    try:
        for tid, goal, ver in tasks:
            for n in range(1, RUNS + 1):
                if windows():
                    print("!! windows left over before run (killing their owners):", windows(), flush=True)
                    kill_window_owners()
                    time.sleep(1)
                r = one_run(tid, goal, ver, n)
                results.append(r)
                print(f"{tid} #{n}: success={r['success']} stop={r['stop']} wall={r['wall_s']}s steps={r['steps']} replies={r['model_replies']} — {r['verifier_note']}", flush=True)
                json.dump({"meta": meta, "runs": results}, open(OUT, "w"), indent=1)
    finally:
        unmount_ours()
        shutil.rmtree(WORK, ignore_errors=True)
        shutil.rmtree(BENCH_TMP, ignore_errors=True)


if __name__ == "__main__":
    main()
