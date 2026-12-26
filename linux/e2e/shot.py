#!/usr/bin/env python3
"""Screenshot of the root window to a PNG (debug aid): shot.py out.png [x y w h]"""
import os, sys
os.environ.setdefault("GDK_BACKEND", "x11")
import gi
gi.require_version("Gdk", "3.0")
from gi.repository import Gdk
root = Gdk.get_default_root_window()
x, y, w, h = (int(v) for v in sys.argv[2:6]) if len(sys.argv) >= 6 else (0, 0, root.get_width(), root.get_height())
Gdk.pixbuf_get_from_window(root, x, y, w, h).savev(sys.argv[1], "png", [], [])
