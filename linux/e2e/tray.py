"""Drives the app's StatusNotifierItem tray menu over its private D-Bus (com.canonical.dbusmenu), like a click
in the GNOME AppIndicator menu would."""
import gi
from gi.repository import Gio, GLib


class Tray:
    def __init__(self, addr):
        self.conn = Gio.DBusConnection.new_for_address_sync(
            addr, Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, None, None)
        names = self._call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "ListNames", None, "(as)")[0]
        items = [n for n in names if n.startswith("org.kde.StatusNotifierItem")]
        if not items:
            raise RuntimeError("no StatusNotifierItem on the bus")
        self.name = items[0]
        self.menu_path = self._call(self.name, "/StatusNotifierItem", "org.freedesktop.DBus.Properties", "Get",
                                    GLib.Variant("(ss)", ("org.kde.StatusNotifierItem", "Menu")), "(v)")[0]

    def _call(self, dest, path, iface, method, params, reply):
        r = self.conn.call_sync(dest, path, iface, method, params, GLib.VariantType(reply), Gio.DBusCallFlags.NONE, 5000, None)
        return r.unpack()

    def items(self):
        """{label: id} of the menu entries now."""
        _rev, (_id, _props, children) = self._call(self.name, self.menu_path, "com.canonical.dbusmenu", "GetLayout",
                                                   GLib.Variant("(iias)", (0, -1, [])), "(u(ia{sv}av))")
        out = {}
        for c in children:
            cid, props, _ = c
            if props.get("label"):
                out[props["label"]] = cid
        return out

    def click(self, label):
        cid = self.items()[label]
        self.conn.call_sync(self.name, self.menu_path, "com.canonical.dbusmenu", "Event",
                            GLib.Variant("(isvu)", (cid, "clicked", GLib.Variant("i", 0), 0)), None, Gio.DBusCallFlags.NONE, 5000, None)
