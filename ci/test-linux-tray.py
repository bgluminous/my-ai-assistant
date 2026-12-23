"""Exercise the packaged application with isolated Linux tray hosts."""
import os
import re
import subprocess
import sys
import time
from pathlib import Path

import dbus
import dbus.service
from dbus.mainloop.glib import DBusGMainLoop
from gi.repository import GdkPixbuf, GLib
from Xlib import X, display, error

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


class WaitTimeout(RuntimeError):
    """The probe never became ready before its deadline."""


def wait_for(read, description, timeout=45):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        result = read()
        if result:
            return result
        time.sleep(0.15)
    raise WaitTimeout(description)


def windows():
    clients = subprocess.check_output(["xprop", "-root", "_NET_CLIENT_LIST"], text=True)
    matches = []
    for wid in re.findall(r"0x[0-9a-fA-F]+", clients):
        props = subprocess.run(["xprop", "-id", wid, "WM_CLASS"], capture_output=True, text=True)
        if '"my-ai-assistant",' in props.stdout.lower():
            matches.append((wid, geometry(wid)[2]))
    return matches


def close(process):
    if process is not None and process.poll() is None:
        process.terminate()
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()


def app_items(bus, watcher, pid):
    daemon = dbus.Interface(bus.get_object("org.freedesktop.DBus", "/org/freedesktop/DBus"),
                            "org.freedesktop.DBus")
    items = watcher.Get(WATCHER, "RegisteredStatusNotifierItems")
    return [item for item in items if daemon.GetConnectionUnixProcessID(item.split("/", 1)[0]) == pid]


def test(binary):
    bus = dbus.SessionBus()
    host = subprocess.Popen([sys.executable, str(Path(__file__)), "--watcher"])
    app = None
    try:
        wait_for(lambda: bus.name_has_owner(WATCHER), "tray host did not start")
        watcher = dbus.Interface(bus.get_object(WATCHER, WATCHER_PATH), PROPERTIES)
        app = subprocess.Popen([binary, "--autostart"])
        items = wait_for(lambda: app_items(bus, watcher, app.pid),
                         "the packaged app did not register its tray icon")
        service, path = items[0].split("/", 1)
        item = dbus.Interface(bus.get_object(service, "/" + path), PROPERTIES)
        # AppIndicator re-encodes its icon. Its colors and alpha must match the launcher.
        reference = Path(__file__).resolve().parents[1] / "src-tauri/icons/128x128@2x.png"
        fallback = GdkPixbuf.Pixbuf.new_from_file(str(item.Get("org.kde.StatusNotifierItem", "IconName")))
        expected = GdkPixbuf.Pixbuf.new_from_file(str(reference))
        assert (fallback.get_width(), fallback.get_height(), fallback.get_has_alpha()) == (
            expected.get_width(), expected.get_height(), True)
        assert fallback.get_pixels() == expected.get_pixels(), "AppIndicator changed the icon colors"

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


def geometry(wid):
    output = subprocess.check_output(["xdotool", "getwindowgeometry", "--shell", wid], text=True)
    props = dict(line.split("=", 1) for line in output.splitlines())
    return tuple(int(props[key]) for key in ("X", "Y", "WIDTH", "HEIGHT"))


def test_shell(binary):
    service = "com.xilore.MyAiAssistant.Tray"
    path = "/com/xilore/MyAiAssistant/Tray"
    bus = dbus.SessionBus()
    name = "org.gnome.Shell"
    assert bus.request_name(name, dbus.bus.NAME_FLAG_DO_NOT_QUEUE) == dbus.bus.REQUEST_NAME_REPLY_PRIMARY_OWNER
    host = None
    app = subprocess.Popen([binary, "--autostart"], env=dict(os.environ, XDG_CURRENT_DESKTOP="ubuntu:GNOME"))
    try:
        wait_for(lambda: bus.name_has_owner(service), "GNOME tray service missing")
        tray = dbus.Interface(bus.get_object(service, path), service)
        assert tuple(tray.GetLabels())[1:] == ("Account panel", "Show main window", "Quit")
        tray.SetAttached(True)
        time.sleep(2.2)
        assert not windows(), "silent autostart showed a window despite a Shell button"
        tray.Activate("click")
        wait_for(lambda: any(width < 600 for _, width in windows()), "single click did not open the panel")
        tray.Activate("click")
        wait_for(lambda: not windows(), "second click did not close the panel")
        host = subprocess.Popen([sys.executable, str(Path(__file__)), "--watcher"])
        wait_for(lambda: bus.name_has_owner(WATCHER), "fallback host did not start")
        watcher = dbus.Interface(bus.get_object(WATCHER, WATCHER_PATH), PROPERTIES)
        assert not app_items(bus, watcher, app.pid), "duplicate tray icon"
        tray.SetAttached(False)
        wait_for(lambda: app_items(bus, watcher, app.pid), "disabling the extension lost the fallback")
        assert not windows(), "another tray host is still available"
        tray.SetAttached(True)
        close(host)
        time.sleep(.4)
        assert not windows(), "closing the fallback also removed the Shell entry"
        bus.release_name(name)
        wait_for(windows, "losing the last tray host stranded the application")
    finally:
        close(app)
        close(host)


def check_running(process, name):
    status = process.poll()
    if status is not None:
        raise RuntimeError(f"{name} exited with status {status} during the XEmbed test")


def tray_window(connection, selection, *, icon=False):
    # A visible top-level window alone does not confirm ownership. Query the
    # current stalonetray window every time, including after a host restart.
    tray = connection.get_selection_owner(selection)
    if not tray:
        return None
    try:
        wm_class = tray.get_wm_class()
        if not wm_class or wm_class[1].lower() != "stalonetray":
            return None
        if tray.get_attributes().map_state != X.IsViewable:
            return None
        if not icon:
            return hex(tray.id)
        # stalonetray reparents the plug into an intermediate window.
        pending = list(tray.query_tree().children)
        while pending:
            child = pending.pop()
            names = child.get_wm_class()
            if names and names[0].lower() == "my-ai-assistant":
                if child.get_attributes().map_state == X.IsViewable:
                    return hex(child.id)
            pending.extend(child.query_tree().children)
    except error.BadWindow:
        # An intermediate window disappeared while the tray was reparenting.
        return None
    return None


def test_xembed(binary, hidpi=False):
    def xdo(*args):
        subprocess.run(["xdotool", *args], check=True)

    def window(panel):
        return next((wid for wid, width in windows() if (width < 600 * scale) == panel), None)

    def start_host():
        options = ["--icon-size", "16", "--kludges", "force_icons_size"] if hidpi else ["--icon-size", "32"]
        return subprocess.Popen(["stalonetray", "--xsync", "-c", "/dev/null", "--geometry",
                                 "1x1-0+0", "--window-type", "dock", *options])

    def host_window():
        check_running(host, "stalonetray")
        return tray_window(connection, selection)

    def embedded():
        check_running(host, "stalonetray")
        check_running(app, "application")
        return tray_window(connection, selection, icon=True)

    scale = 2 if hidpi else 1
    host = watcher_process = app = None
    connection = display.Display()
    try:
        selection = connection.intern_atom(f"_NET_SYSTEM_TRAY_S{connection.get_default_screen()}")
        # Retry only a missed initial handshake. Give a slow runner the full
        # original timeout on its final attempt.
        for attempt, timeout in enumerate((15, 45)):
            host = start_host()
            tray = wait_for(host_window, "XEmbed host did not start")
            app = subprocess.Popen([binary, "--autostart"], env=dict(os.environ, GDK_SCALE=str(scale)))
            try:
                message = f"the packaged icon was not docked in stalonetray (scale={scale}, tray={tray})"
                wait_for(embedded, message, timeout)
                break
            except WaitTimeout:
                check_running(host, "stalonetray")
                check_running(app, "application")
                if attempt:
                    raise
                print(f"{message}, retrying startup once", file=sys.stderr, flush=True)
                close(app)
                close(host)
                app = host = None
        # Allow both the embed handshake and frontend first paint to finish.
        time.sleep(1.5)
        assert not windows(), "silent autostart showed a window with an embedded icon"

        def click(button="1", repeat="1"):
            # The plug can be replaced while GTK finishes mapping the tray.
            icon = wait_for(embedded, "XEmbed icon disappeared before a click", timeout=3)
            _, _, width, height = geometry(icon)
            xdo("mousemove", "--window", icon, str(width // 2), str(height // 2),
                "click", "--repeat", repeat, "--delay", "65", button)
            return icon

        if hidpi:
            click()
            wait_for(lambda: window(True), "scaled XEmbed icon did not open the panel")
            click()
            wait_for(lambda: not window(True), "scaled XEmbed icon did not close the panel")
            return

        icon = click()
        panel = wait_for(lambda: window(True), "single left-click did not open the panel")
        x, y, width, _ = geometry(panel)
        tx, ty, tw, th = geometry(icon)
        assert abs((x + width) - (tx + tw)) <= 4 and 0 <= y - (ty + th) <= 6, (
            "panel was not anchored below the tray", geometry(panel), geometry(tray))
        click()
        wait_for(lambda: not window(True), "second single click did not hide the panel")
        time.sleep(0.5)
        assert not window(True), "focus loss reopened the panel"

        click(repeat="2")
        main = wait_for(lambda: window(False), "double-click did not open the main window")
        assert not window(True), "double-click also showed the panel"
        time.sleep(0.5)
        click()
        panel = wait_for(lambda: window(True), "panel could not be reopened")
        wait_for(lambda: int(subprocess.check_output(["xdotool", "getactivewindow"]))
                 == int(panel, 16), "panel did not receive focus")
        xdo("mousemove", "--window", main, "50", "80", "click", "1")
        wait_for(lambda: not window(True), "panel did not hide on focus loss")
        subprocess.run(["wmctrl", "-ic", main], check=True)
        wait_for(lambda: not windows(), "close did not hide the main window")

        click("3")

        def popup_window():
            visible = subprocess.run(["xdotool", "search", "--onlyvisible", "--classname",
                                      "^my-ai-assistant$"], capture_output=True, text=True)
            for wid in visible.stdout.splitlines():
                props = subprocess.check_output(["xprop", "-id", wid, "_NET_WM_WINDOW_TYPE"], text=True)
                if "_MENU" in props:
                    return wid
            return None

        popup = wait_for(popup_window, "right-click did not display the native menu")
        _, _, menu_width, menu_height = geometry(popup)
        # Show main window is the middle of three translated menu entries.
        xdo("mousemove", "--window", popup, str(menu_width // 2), str(menu_height // 2), "click", "1")
        main = wait_for(lambda: window(False), "right-click menu did not open the main window")
        subprocess.run(["wmctrl", "-ic", main], check=True)
        wait_for(lambda: not windows(), "main window did not return to the tray")

        bus = dbus.SessionBus()
        watcher_process = subprocess.Popen([sys.executable, str(Path(__file__)), "--watcher"])
        wait_for(lambda: bus.name_has_owner(WATCHER), "fallback host did not start")
        watcher = dbus.Interface(bus.get_object(WATCHER, WATCHER_PATH), PROPERTIES)
        assert not app_items(bus, watcher, app.pid), "duplicate tray icon"
        close(host)
        wait_for(lambda: app_items(bus, watcher, app.pid),
                 "fallback icon did not register after losing XEmbed")
        assert not windows(), "losing XEmbed showed the main window despite a working fallback"
        close(watcher_process)
        main = wait_for(lambda: window(False), "losing the fallback host stranded the app")

        host = start_host()
        tray = wait_for(host_window, "XEmbed host did not restart")
        wait_for(embedded, "the icon did not re-embed when its host returned")
        subprocess.run(["wmctrl", "-ic", main], check=True)
        wait_for(lambda: not windows(), "the app did not hide after re-embedding")
        close(host)
        main = wait_for(lambda: window(False), "losing the last tray host stranded the app")
        subprocess.run(["wmctrl", "-ic", main], check=True)
        assert app.wait(timeout=10) == 0
    finally:
        close(app)
        close(host)
        close(watcher_process)
        connection.close()


if __name__ == "__main__":
    if sys.argv[1] == "--watcher":
        DBusGMainLoop(set_as_default=True)
        watcher = Watcher(dbus.SessionBus())
        GLib.MainLoop().run()
    elif sys.argv[2:] == ["shell"]:
        test_shell(sys.argv[1])
    elif sys.argv[2:] in (["xembed"], ["xembed-hidpi"]):
        test_xembed(sys.argv[1], hidpi=sys.argv[2] == "xembed-hidpi")
    else:
        test(sys.argv[1])
