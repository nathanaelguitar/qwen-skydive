"""Shared helpers for the skydive e2e scenarios (run on the Spark against the throwaway Xvfb)."""
import json, os, shutil, signal, subprocess, tempfile, time

DISPLAY = os.environ.get("E2E_DISPLAY", ":98")
BIN = os.environ.get("E2E_BIN", os.path.expanduser("~/skydive-e2e/bin"))
HERE = os.path.dirname(os.path.abspath(__file__))
WORK = tempfile.mkdtemp(prefix="skydive-e2e-")          # every temp file lives here; removed by cleanup()
ENV_X = dict(os.environ, DISPLAY=DISPLAY, GDK_BACKEND="x11", GSK_RENDERER="cairo", NO_AT_BRIDGE="1")
ENV_X.pop("WAYLAND_DISPLAY", None)
procs = []
apps = []                                              # (Popen) everything we started, killed by cleanup()
_port = [18100]


def cleanup():
    for p in reversed(procs):
        kill(p)
    shutil.rmtree(WORK, ignore_errors=True)


def kill(p):
    """Kills only a process group WE started (never by name)."""
    if p.poll() is None:
        try:
            os.killpg(p.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
    try:
        p.wait(timeout=5)
    except Exception:
        pass


def spawn(argv, name, env=None):
    out = open(os.path.join(WORK, f"{name}.out"), "ab")
    p = subprocess.Popen(argv, stdout=out, stderr=subprocess.STDOUT, env=env or ENV_X, start_new_session=True)
    p.out_path = out.name
    procs.append(p)
    return p


def text(p):
    try:
        return open(p.out_path, errors="replace").read()
    except FileNotFoundError:
        return ""


def wait_for(pred, timeout, step=0.05):
    end = time.time() + timeout
    while time.time() < end:
        v = pred()
        if v:
            return v
        time.sleep(step)
    return pred()


def xdo(*args, check=False):
    return subprocess.run(["xdotool", *map(str, args)], env=ENV_X, capture_output=True, text=True, check=check, timeout=20)


class Mock:
    def __init__(self, name, steps, after="done"):
        _port[0] += 1
        self.port = _port[0]
        self.log = os.path.join(WORK, f"{name}.requests.jsonl")
        open(self.log, "w").close()
        sp = os.path.join(WORK, f"{name}.script.json")
        json.dump({"steps": steps, "after": after}, open(sp, "w"))
        self.proc = spawn(["python3", os.path.join(HERE, "mock_model.py"), "--port", str(self.port), "--script", sp, "--log", self.log], f"{name}.mock")
        wait_for(lambda: "listening" in text(self.proc), 5)
        self.url = f"http://127.0.0.1:{self.port}/v1/chat/completions"

    def requests(self):
        return [json.loads(l) for l in open(self.log) if l.strip()]

    def stop(self):
        kill(self.proc)


class App:
    """One qwen-skydive process in its own HOME / config / state / D-Bus session."""

    def __init__(self, name, args, binary="qwen-skydive-e2e", env_extra=None, settings=None):
        self.name = name
        self.home = os.path.join(WORK, f"{name}.home")
        for d in ("", "/.config", "/.local/state"):
            os.makedirs(self.home + d, exist_ok=True)
        self.cfg = os.path.join(self.home, ".config", "qwen-skydive")
        os.makedirs(self.cfg, exist_ok=True)
        if settings is not None:
            self.write_settings(settings)
        env = dict(ENV_X, HOME=self.home, XDG_CONFIG_HOME=self.home + "/.config", XDG_STATE_HOME=self.home + "/.local/state",
                   XDG_CACHE_HOME=self.home + "/.cache", RUST_BACKTRACE="1")
        env.update(env_extra or {})
        # a private session bus per app: the tray registers here, never on the owner's real bus
        self.bus = spawn(["dbus-daemon", "--session", "--nofork", "--print-address=1"], name + ".bus", env)
        wait_for(lambda: text(self.bus).strip().startswith("unix:"), 5)
        self.bus_addr = text(self.bus).strip().splitlines()[0]
        env["DBUS_SESSION_BUS_ADDRESS"] = self.bus_addr
        self.env = env
        self.proc = spawn([os.path.join(BIN, binary), *args], name, env)
        apps.append(self)
        self.actions_log = self.home + "/.local/state/qwen-skydive/actions.log"

    def write_settings(self, d):
        tmp = os.path.join(self.cfg, "settings.json.tmp")
        json.dump(d, open(tmp, "w"))
        os.replace(tmp, os.path.join(self.cfg, "settings.json"))

    def out(self):
        return text(self.proc)

    def alog(self):
        try:
            return open(self.actions_log, errors="replace").read()
        except FileNotFoundError:
            return ""

    def alive(self):
        return self.proc.poll() is None

    def wait_exit(self, timeout):
        try:
            return self.proc.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            return None

    def kill(self):
        kill(self.proc)


def acting(actions, thought="mock", message=None):
    d = {"thought": thought, "status": "acting", "actions": actions}
    if message:
        d["message"] = message
    return d


def done(msg="Done."):
    return {"thought": "mock", "message": msg, "status": "done", "actions": []}


def goal_args(url, goal="e2e goal"):
    return ["--goal", goal, "--live", "--endpoint", url, "--model", "mock", "--fps", "3"]


def settings_for(url, live=True):
    return {"endpoint": url, "confirmedEndpoint": url, "live": live, "setupDone": True, "model": "mock"}
