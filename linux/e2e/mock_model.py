#!/usr/bin/env python3
"""Tiny OpenAI-compatible mock for the skydive e2e tests: replays scripted replies, logs requests.

usage: mock_model.py --port N --script script.json --log requests.jsonl
script.json: {"steps": [ {"delay": 0.0, "reply": {AgentResponse}} | {"delay":..,"raw":"text"} | {"status": 500} ],
              "after": "done" (default) | "repeat"}      # what to answer once the steps run out
GET  /v1/models           -> a model list (the app's "Test connection")
POST /v1/chat/completions -> step number = request number (0-based); each request is appended to the log
"""
import argparse, json, sys, threading, time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

ap = argparse.ArgumentParser()
ap.add_argument("--port", type=int, required=True)
ap.add_argument("--script", required=True)
ap.add_argument("--log", required=True)
args = ap.parse_args()
script = json.load(open(args.script))
steps, after = script["steps"], script.get("after", "done")
lock = threading.Lock()
counter = [0]
DONE = {"thought": "mock: script finished", "message": "Done.", "status": "done", "actions": []}


def texts_of(body):
    out, has_video = [], False
    for m in body.get("messages", []):
        c = m.get("content")
        if isinstance(c, str):
            out.append((m.get("role"), c))
        elif isinstance(c, list):
            for p in c:
                if p.get("type") == "text":
                    out.append((m.get("role"), p.get("text", "")))
                elif "video" in str(p.get("type")):
                    has_video = True
    return out, has_video


class H(BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def _send(self, code, obj):
        data = json.dumps(obj).encode()
        try:
            self.send_response(code)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)
        except (BrokenPipeError, ConnectionResetError):
            pass

    def do_GET(self):
        if self.path.rstrip("/").endswith("/models"):
            self._send(200, {"object": "list", "data": [{"id": "mock", "object": "model"}]})
        else:
            self._send(404, {"error": "not found"})

    def do_POST(self):
        n = int(self.headers.get("Content-Length", "0"))
        body = json.loads(self.rfile.read(n) or b"{}")
        with lock:
            idx = counter[0]
            counter[0] += 1
        texts, has_video = texts_of(body)
        with lock, open(args.log, "a") as f:
            f.write(json.dumps({"n": idx, "t": time.time(), "has_video": has_video, "user_texts": [t for r, t in texts if r == "user"][-6:]}) + "\n")
        if idx < len(steps):
            step = steps[idx]
        elif after == "repeat":
            step = steps[-1]
        else:
            step = {"reply": DONE}
        time.sleep(float(step.get("delay", 0)))
        if "status" in step:
            return self._send(step["status"], {"error": "scripted failure"})
        content = step["raw"] if "raw" in step else json.dumps(step["reply"])
        self._send(200, {"choices": [{"message": {"role": "assistant", "content": content}}], "usage": {"completion_tokens": 7}})


ThreadingHTTPServer.daemon_threads = True
srv = ThreadingHTTPServer(("127.0.0.1", args.port), H)
print("mock listening", args.port, flush=True)
srv.serve_forever()
