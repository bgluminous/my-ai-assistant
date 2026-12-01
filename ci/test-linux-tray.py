"""Exercise the packaged application's real AppIndicator menu on an isolated session bus."""
import subprocess
import sys
import time
from pathlib import Path

import dbus
import dbus.service
from dbus.mainloop.glib import DBusGMainLoop
from gi.repository import GLib

WATCHER = "org.kde.StatusNotifierWatcher"
PROPERTIES = "org.freedesktop.DBus.Properties"
WATCHER_PATH = "/StatusNotifierWatcher"


class Watcher(dbus.service.Object):
    def __init__(self, bus):
        self.name = dbus.service.BusName(WATCHER, bus=bus)
        super().__init__(self.name, WATCHER_PATH)
        self.items = []

    @dbus.service.method(WATCHER, in_signature="s", sender_keyword="sender")
    def RegisterStatusNotifierItem(self, service, sender=None):
        address = sender + service if service.startswith("/") else service + "/StatusNotifierItem"
        self.items.append(address)
        self.StatusNotifierItemRegistered(address)

    @dbus.service.signal(WATCHER, signature="s")
    def StatusNotifierItemRegistered(self, address):
        pass

    @dbus.service.method(PROPERTIES, in_signature="ss", out_signature="v")
    def Get(self, interface, prop):
        return self.GetAll(interface)[prop]

    @dbus.service.method(PROPERTIES, in_signature="s", out_signature="a{sv}")
    def GetAll(self, interface):
        if interface != WATCHER:
            return {}
        return {"RegisteredStatusNotifierItems": dbus.Array(self.items, signature="s"),
                "IsStatusNotifierHostRegistered": dbus.Boolean(True),
                "ProtocolVersion": dbus.Int32(0)}


def wait_for(read, description, timeout=45):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        result = read()
        if result:
            return result
        time.sleep(0.15)
    raise RuntimeError(description)


def windows():
    lines = subprocess.check_output(["wmctrl", "-lGx"], text=True).splitlines()
    matches = []
    for line in lines:
        wid, _, _, _, width, _, wm_class, *_ = line.split()
        if wm_class.partition(".")[0] == "my-ai-assistant":
            matches.append((wid, int(width)))
    return matches


def close(process):
    if process is not None and process.poll() is None:
        process.terminate()
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()


def test(binary):
    bus = dbus.SessionBus()
    host = subprocess.Popen([sys.executable, str(Path(__file__)), "--watcher"])
    app = None
    try:
        wait_for(lambda: bus.name_has_owner(WATCHER), "tray host did not start")
        watcher = dbus.Interface(bus.get_object(WATCHER, WATCHER_PATH), PROPERTIES)
        app = subprocess.Popen([binary, "--autostart"])
        items = wait_for(lambda: watcher.Get(WATCHER, "RegisteredStatusNotifierItems"),
                         "the packaged app did not register its tray icon")
        service, path = items[0].split("/", 1)
        item = dbus.Interface(bus.get_object(service, "/" + path), PROPERTIES)
        menu_path = item.Get("org.kde.StatusNotifierItem", "Menu")
        menu = dbus.Interface(bus.get_object(service, menu_path), "com.canonical.dbusmenu")

        def labels():
            _, root = menu.GetLayout(0, 1, ["label"])
            result = {str(p.get("label", "")).replace("_", ""): i for i, p, _ in root[2]}
            return result if {"Account panel", "Show main window", "Quit"} <= result.keys() else None

        entries = wait_for(labels, "tray menu items missing")
        assert not windows(), "silent autostart showed a window despite a usable tray"

        def click(label):
            menu.Event(entries[label], "clicked", dbus.Int32(0, variant_level=1), dbus.UInt32(0))

        click("Account panel")
        wait_for(lambda: any(width < 600 for _, width in windows()), "account panel did not open")
        click("Show main window")
        main = wait_for(lambda: next((wid for wid, width in windows() if width > 900), None),
                        "main window did not open")
        subprocess.run(["wmctrl", "-ic", main], check=True)
        wait_for(lambda: all(wid != main for wid, _ in windows()),
                 "main window was not hidden")
        assert app.poll() is None, "close unexpectedly exited the app with a tray"
        click("Quit")
        assert app.wait(timeout=10) == 0
    finally:
        close(app)
        close(host)


if __name__ == "__main__":
    if sys.argv[1] == "--watcher":
        DBusGMainLoop(set_as_default=True)
        watcher = Watcher(dbus.SessionBus())
        GLib.MainLoop().run()
    else:
        test(sys.argv[1])
