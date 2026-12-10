//! GNOME Shell draws its own indicator. Other Linux desktops can use XEmbed or StatusNotifier.
mod shell;
use std::{
    cell::OnceCell,
    ptr,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use gio::prelude::*;
use gtk::{gdk, gdk_pixbuf, glib, prelude::*};
use tauri::{menu::Menu, AppHandle, Manager, Wry};
use x11rb::{
    protocol::xproto::{AtomEnum, ConnectionExt},
    rust_connection::RustConnection,
};

use crate::{main_window, ui_language};

const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";

glib::wrapper! {
    // gtk-rs exposes the deprecated GTK3 status icon through its FFI bindings.
    struct StatusIcon(Object<gtk::ffi::GtkStatusIcon, gtk::ffi::GtkStatusIconClass>);
    match fn { type_ => || gtk::ffi::gtk_status_icon_get_type(), }
}

thread_local! {
    // GTK objects, including icon geometry and signals, belong to the GUI thread.
    static ICON: OnceCell<StatusIcon> = const { OnceCell::new() };
}

struct DesktopTray {
    menu: Menu<Wry>,
    embedded: AtomicBool,
    native: AtomicBool,
    awaiting_host: AtomicBool,
}

fn existing_atom(conn: &RustConnection, name: &str) -> Option<u32> {
    let atom = conn
        .intern_atom(true, name.as_bytes())
        .ok()?
        .reply()
        .ok()?
        .atom;
    (atom != 0).then_some(atom)
}

fn xembed_host() -> Option<(RustConnection, u32)> {
    let (conn, screen) = x11rb::connect(None).ok()?;
    let selection = existing_atom(&conn, &format!("_NET_SYSTEM_TRAY_S{screen}"))?;
    let owner = conn
        .get_selection_owner(selection)
        .ok()?
        .reply()
        .ok()?
        .owner;
    (owner != 0).then_some((conn, owner))
}

fn tray_orientation(conn: &RustConnection, owner: u32) -> Option<u32> {
    let property = existing_atom(conn, "_NET_SYSTEM_TRAY_ORIENTATION")?;
    let reply = conn
        .get_property(false, owner, property, AtomEnum::CARDINAL, 0, 1)
        .ok()?
        .reply()
        .ok()?;
    if reply.bytes_after != 0 {
        return None;
    }
    reply.value32().and_then(|mut values| values.next())
}

fn gnome_desktop() -> bool {
    [
        "XDG_CURRENT_DESKTOP",
        "XDG_SESSION_DESKTOP",
        "DESKTOP_SESSION",
    ]
    .iter()
    .any(|key| {
        std::env::var(key)
            .unwrap_or_default()
            .split(':')
            .any(|name| name.eq_ignore_ascii_case("gnome") || name.eq_ignore_ascii_case("ubuntu"))
    })
}

// Use the same full-color artwork as the packaged GNOME extension and application launcher.
pub(super) const TRAY_IMAGE: tauri::image::Image<'static> =
    tauri::include_image!("icons/128x128@2x.png");

fn needs_x11_for_tray(
    orientation: Option<u32>,
    indicator_registered: impl FnOnce() -> bool,
) -> bool {
    // A bridge can own the selection too. Change the process-wide backend order only
    // for a horizontal or vertical tray without a registered StatusNotifier host.
    matches!(orientation, Some(0 | 1)) && !indicator_registered()
}

pub fn prefer_xembed_display() {
    if gnome_desktop() || std::env::var_os("GDK_BACKEND").is_some() {
        return;
    }
    let Some((conn, owner)) = xembed_host() else {
        return;
    };
    if needs_x11_for_tray(tray_orientation(&conn, owner), indicator_host) {
        gdk::set_allowed_backends("x11,*");
    }
}

fn bus_property(service: &str, path: &str, property: &str) -> Option<glib::Variant> {
    let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).ok()?;
    let result = bus
        .call_sync(
            Some(service),
            path,
            "org.freedesktop.DBus.Properties",
            "Get",
            Some(&(service, property).to_variant()),
            None,
            gio::DBusCallFlags::NO_AUTO_START,
            600,
            gio::Cancellable::NONE,
        )
        .ok()?;
    result.get::<(glib::Variant,)>().map(|(value,)| value)
}

fn indicator_host() -> bool {
    bus_property(WATCHER, WATCHER_PATH, "IsStatusNotifierHostRegistered")
        .and_then(|v| v.get::<bool>())
        .unwrap_or(false)
}

pub fn available(app: &AppHandle) -> bool {
    app.try_state::<DesktopTray>()
        .is_some_and(|s| s.native.load(Ordering::Acquire) || s.embedded.load(Ordering::Acquire))
        || (app.tray_by_id("main-tray").is_some() && indicator_host())
}

pub fn awaiting_host(app: &AppHandle) -> bool {
    app.try_state::<DesktopTray>()
        .is_some_and(|s| s.awaiting_host.load(Ordering::Acquire))
}

/// Only advertise an AppIndicator when the desktop has no direct-click host.
/// An undocked GTK status icon will re-embed automatically when its host returns.
fn refresh_host(app: &AppHandle, reveal_if_lost: bool) {
    let state = app.state::<DesktopTray>();
    if state.native.load(Ordering::Acquire) || state.embedded.load(Ordering::Acquire) {
        app.remove_tray_by_id("main-tray");
        return;
    }
    if state.awaiting_host.load(Ordering::Acquire) {
        return;
    }
    if indicator_host() {
        if app.tray_by_id("main-tray").is_some() {
            return;
        }
        match super::build_indicator(app, &state.menu) {
            Ok(()) => return,
            Err(err) => eprintln!("Desktop tray unavailable: {err}"),
        }
    } else {
        app.remove_tray_by_id("main-tray");
    }
    if reveal_if_lost
        && app
            .get_webview_window(main_window::LABEL)
            .is_some_and(|w| w.is_visible().ok() == Some(false))
    {
        main_window::show(app);
    }
}

fn watch_indicator_host(app: &AppHandle) {
    let Ok(bus) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) else {
        return;
    };
    let appeared = app.clone();
    let vanished = app.clone();
    gio::bus_watch_name_on_connection(
        &bus,
        WATCHER,
        gio::BusNameWatcherFlags::NONE,
        move |_, _, _| refresh_host(&appeared, true),
        move |_, _| refresh_host(&vanished, true),
    );
    for signal in [
        "StatusNotifierHostRegistered",
        "StatusNotifierHostUnregistered",
    ] {
        let handle = app.clone();
        bus.signal_subscribe(
            Some(WATCHER),
            Some(WATCHER),
            Some(signal),
            Some(WATCHER_PATH),
            None,
            gio::DBusSignalFlags::NONE,
            move |_, _, _, _, _, _| refresh_host(&handle, true),
        );
    }
}

pub fn setup(app: &AppHandle, menu: Menu<Wry>) -> tauri::Result<()> {
    app.manage(DesktopTray {
        menu,
        embedded: AtomicBool::new(false),
        native: AtomicBool::new(false),
        awaiting_host: AtomicBool::new(false),
    });
    if gnome_desktop() {
        let waiting = shell::install(app);
        app.state::<DesktopTray>()
            .awaiting_host
            .store(waiting, Ordering::Release);
    } else if gdk::Display::default().is_some_and(|d| d.backend().is_x11()) {
        install_xembed(app);
    }
    if awaiting_host(app) {
        // Both XEmbed docking and the Shell handshake finish on the GTK main loop.
        let handle = app.clone();
        glib::timeout_add_local_once(Duration::from_secs(2), move || {
            if handle
                .state::<DesktopTray>()
                .awaiting_host
                .swap(false, Ordering::AcqRel)
            {
                refresh_host(&handle, true);
            }
        });
    }
    watch_indicator_host(app);
    refresh_host(app, false);
    Ok(())
}

fn install_xembed(app: &AppHandle) {
    let image = TRAY_IMAGE;
    let pixbuf = gdk_pixbuf::Pixbuf::from_bytes(
        &glib::Bytes::from_owned(image.rgba().to_vec()),
        gdk_pixbuf::Colorspace::Rgb,
        true,
        8,
        image.width() as i32,
        image.height() as i32,
        (image.width() * 4) as i32,
    );
    let title = ui_language::current().text("app.title");
    let icon = glib::Object::builder::<StatusIcon>()
        .property("visible", false)
        .property("title", title)
        .property("tooltip-text", title)
        .build();
    icon.set_property("pixbuf", &pixbuf);
    let handle = app.clone();
    icon.connect_local("activate", false, move |_| {
        let timestamp = gtk::current_event_time();
        super::on_left_click(handle.clone(), move |app| show_panel_at(app, timestamp));
        None
    });
    let handle = app.clone();
    icon.connect_local("popup-menu", false, move |args| {
        if args[1].get::<u32>().ok() != Some(3) {
            popup_menu(&handle);
        }
        None
    });
    // A quick right-click releases outside the newly opened menu and dismisses
    // it again. Wait for release, keeping GTK's keyboard popup signal above.
    let handle = app.clone();
    icon.connect_local("button-release-event", false, move |args| {
        let right = args[1].get::<gdk::Event>().ok().and_then(|e| e.button()) == Some(3);
        if right {
            popup_menu(&handle);
        }
        Some(right.to_value())
    });
    let handle = app.clone();
    icon.connect_notify_local(Some("embedded"), move |icon, _| {
        let state = handle.state::<DesktopTray>();
        let embedded = icon.property::<bool>("embedded");
        if state.embedded.swap(embedded, Ordering::AcqRel) != embedded {
            state.awaiting_host.store(false, Ordering::Release);
            refresh_host(&handle, true);
        }
    });
    icon.set_property("visible", true);
    let embedded = icon.property::<bool>("embedded");
    let state = app.state::<DesktopTray>();
    state.embedded.store(embedded, Ordering::Release);
    let waiting = !embedded && xembed_host().is_some();
    state.awaiting_host.store(waiting, Ordering::Release);
    ICON.with(|cell| {
        let _ = cell.set(icon);
    });
}

pub fn update_title(title: &str) {
    shell::labels_changed();
    ICON.with(|cell| {
        if let Some(icon) = cell.get() {
            icon.set_property("title", title);
            icon.set_property("tooltip-text", title);
        }
    });
}

fn popup_menu(app: &AppHandle) {
    if let Some(win) = app.get_webview_window(main_window::LABEL) {
        let _ = win.popup_menu(&app.state::<DesktopTray>().menu);
    }
}

fn icon_geometry() -> Option<(gdk::Rectangle, bool)> {
    ICON.with(|cell| {
        let icon = cell.get()?;
        if !icon.property::<bool>("embedded") {
            return None;
        }
        let mut rect = gdk::ffi::GdkRectangle {
            x: 0,
            y: 0,
            width: 0,
            height: 0,
        };
        let mut orientation = gtk::ffi::GTK_ORIENTATION_HORIZONTAL;
        // GTK fills both outputs in GDK application pixels on the icon's screen.
        let ok = unsafe {
            gtk::ffi::gtk_status_icon_get_geometry(
                icon.as_ptr(),
                ptr::null_mut(),
                &mut rect,
                &mut orientation,
            )
        };
        if ok == 0 || rect.width <= 0 || rect.height <= 0 {
            return None;
        }
        Some((
            gdk::Rectangle::new(rect.x, rect.y, rect.width, rect.height),
            orientation == gtk::ffi::GTK_ORIENTATION_HORIZONTAL,
        ))
    })
}

/// All arguments are GDK logical coordinates, including signed monitor origins.
fn panel_position(
    icon: gdk::Rectangle,
    work: gdk::Rectangle,
    horizontal: bool,
    (width, height): (i32, i32),
) -> (i32, i32) {
    fn beside(start: i32, size: i32, origin: i32, extent: i32, panel: i32) -> i32 {
        const GAP: i32 = 4;
        let end = start + size;
        if origin + extent - end >= start - origin {
            end + GAP
        } else {
            start - GAP - panel
        }
    }
    let (x, y) = if horizontal {
        (
            icon.x() + icon.width() - width,
            beside(icon.y(), icon.height(), work.y(), work.height(), height),
        )
    } else {
        (
            beside(icon.x(), icon.width(), work.x(), work.width(), width),
            icon.y(),
        )
    };
    (
        x.clamp(work.x(), work.x() + (work.width() - width).max(0)),
        y.clamp(work.y(), work.y() + (work.height() - height).max(0)),
    )
}

pub fn show_panel(app: &AppHandle) {
    show_panel_at(app, gtk::current_event_time());
}

fn show_panel_at(app: &AppHandle, timestamp: u32) {
    let Some(panel) = app.get_webview_window("tray") else {
        return;
    };
    if app.state::<DesktopTray>().native.load(Ordering::Acquire) {
        // The Shell extension positions the mapped window in compositor coordinates.
        let _ = panel.show();
        let _ = panel.set_focus();
        return;
    }
    if let (Ok(window), Some((icon, horizontal))) = (panel.gtk_window(), icon_geometry()) {
        if let Some(monitor) = window
            .display()
            .monitor_at_point(icon.x() + icon.width() / 2, icon.y() + icon.height() / 2)
        {
            let (x, y) = panel_position(icon, monitor.workarea(), horizontal, window.size());
            window.move_(x, y);
            window.show_all();
            window.move_(x, y);
            window.present_with_time(timestamp);
            return;
        }
    }
    // The StatusNotifier menu has no icon rectangle on native Wayland.
    let _ = panel.center();
    let _ = panel.show();
    let _ = panel.set_focus();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_xembed_requires_a_standalone_tray_before_preferring_x11() {
        for orientation in [None, Some(2), Some(0), Some(1)] {
            assert!(!needs_x11_for_tray(orientation, || true));
        }
        assert!(!needs_x11_for_tray(None, || false));
        assert!(!needs_x11_for_tray(Some(2), || false));
        assert!(needs_x11_for_tray(Some(0), || false));
        assert!(needs_x11_for_tray(Some(1), || false));
    }

    #[test]
    fn linux_tray_positions_on_the_icons_monitor() {
        let rect = gdk::Rectangle::new;
        let panel = (480, 600);
        let work = rect(-1600, -188, 1600, 868);
        assert_eq!(
            panel_position(rect(-48, -216, 24, 24), work, true, panel),
            (-504, -188)
        );
        assert_eq!(
            panel_position(rect(-1596, 680, 24, 24), work, true, panel),
            (-1600, 76)
        );
        assert_eq!(
            panel_position(rect(-24, 590, 24, 24), work, false, panel),
            (-508, 80)
        );
        assert_eq!(
            panel_position(rect(10, 0, 16, 16), rect(0, 20, 400, 300), true, panel),
            (0, 20)
        );
    }
}
