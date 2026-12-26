#!/usr/bin/env python3
"""A fake messaging window for the e2e tests (nothing is ever sent anywhere).

A GTK3 window whose WM_CLASS is a listed messaging app (default "Slack"), with a text box. Every key
press and button press it receives is appended to --log as `<unix-time> key <name>` / `<t> button N`.
usage: fake_chat.py --log FILE [--wmclass Slack]
"""
import argparse, os, time
os.environ.setdefault("GDK_BACKEND", "x11"); os.environ.setdefault("NO_AT_BRIDGE", "1")
import gi
gi.require_version("Gtk", "3.0"); gi.require_version("Gdk", "3.0")
from gi.repository import Gtk, Gdk, GLib

ap = argparse.ArgumentParser(); ap.add_argument("--log", required=True); ap.add_argument("--wmclass", dest="cls", default="Slack")
a = ap.parse_args()
def log(s):
    with open(a.log, "a") as f: f.write(f"{time.time():.3f} {s}\n")
w = Gtk.Window(title="Fake Messages (e2e)")
w.set_wmclass(a.cls.lower(), a.cls)
w.set_default_size(500, 300); w.move(300, 250)
tv = Gtk.TextView(); w.add(tv)
w.connect("destroy", Gtk.main_quit)
w.connect("key-press-event", lambda _w, e: log("key " + (Gdk.keyval_name(e.keyval) or "?")) and False)
w.connect("button-press-event", lambda _w, e: log(f"button {e.button}") and False)
w.add_events(Gdk.EventMask.BUTTON_PRESS_MASK)
w.show_all(); w.present()
log("ready")
Gtk.main()
