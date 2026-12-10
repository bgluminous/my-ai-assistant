use std::cell::OnceCell;

use gio::prelude::*;
use gtk::glib;
use tauri::{AppHandle, Manager};

use super::{refresh_host, DesktopTray, Ordering};
use crate::ui_language;

const SHELL: &str = "org.gnome.Shell";
const NAME: &str = "com.xilore.MyAiAssistant.Tray";
const PATH: &str = "/com/xilore/MyAiAssistant/Tray";
const INTERFACE: &str = r#"<node><interface name="com.xilore.MyAiAssistant.Tray">
    <method name="GetLabels">
        <arg direction="out" type="s" name="app"/><arg direction="out" type="s" name="panel"/>
        <arg direction="out" type="s" name="show"/><arg direction="out" type="s" name="quit"/>
    </method>
    <method name="SetAttached"><arg direction="in" type="b" name="attached"/></method>
    <method name="Activate"><arg direction="in" type="s" name="action"/></method>
    <signal name="LabelsChanged"/>
</interface></node>"#;

thread_local! {
    static BUS: OnceCell<gio::DBusConnection> = const { OnceCell::new() };
}

fn bus_daemon(
    bus: &gio::DBusConnection,
    method: &str,
    args: &glib::Variant,
) -> Option<glib::Variant> {
    bus.call_sync(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        method,
        Some(args),
        None,
        gio::DBusCallFlags::NO_AUTO_START,
        500,
        gio::Cancellable::NONE,
    )
    .ok()
}

fn set_attached(app: &AppHandle, attached: bool) {
    let state = app.state::<DesktopTray>();
    if state.native.swap(attached, Ordering::AcqRel) != attached {
        state.awaiting_host.store(false, Ordering::Release);
        refresh_host(app, !attached);
    }
}

pub(super) fn install(app: &AppHandle) -> bool {
    let Ok(bus) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) else {
        return false;
    };
    let Some(interface) = gio::DBusNodeInfo::for_xml(INTERFACE)
        .ok()
        .and_then(|node| node.lookup_interface(NAME))
    else {
        return false;
    };
    let handle = app.clone();
    let registration = bus.register_object(
        PATH,
        &interface,
        move |bus, sender, _, _, method, args, call| {
            // Only the current Shell owner may attach a host or dispatch a menu action.
            let owner = bus_daemon(&bus, "GetNameOwner", &(SHELL,).to_variant())
                .and_then(|v| v.get::<(String,)>());
            if !owner.is_some_and(|(name,)| name == sender) {
                call.return_dbus_error(
                    "org.freedesktop.DBus.Error.AccessDenied",
                    "GNOME Shell required",
                );
                return;
            }
            match method {
                "GetLabels" => {
                    let lang = ui_language::current();
                    let labels = (
                        lang.text("app.title"),
                        lang.text("tray.title"),
                        lang.text("tray.showMain"),
                        lang.text("tray.quit"),
                    )
                        .to_variant();
                    call.return_value(Some(&labels));
                }
                "SetAttached" => {
                    if let Some((attached,)) = args.get::<(bool,)>() {
                        set_attached(&handle, attached);
                    }
                    call.return_value(None);
                }
                "Activate" => {
                    let action = args.child_value(0);
                    match action.str() {
                        Some("click") => {
                            super::super::on_left_click(handle.clone(), super::show_panel)
                        }
                        Some("dismiss") => {
                            if let Some(panel) = handle.get_webview_window("tray") {
                                let _ = panel.hide();
                            }
                        }
                        Some(id @ ("show" | "panel" | "quit")) => {
                            call.return_value(None);
                            super::super::menu_action(&handle, id);
                            return;
                        }
                        _ => {
                            call.return_dbus_error(
                                "org.freedesktop.DBus.Error.InvalidArgs",
                                "Unknown action",
                            );
                            return;
                        }
                    }
                    call.return_value(None);
                }
                _ => call.return_dbus_error(
                    "org.freedesktop.DBus.Error.UnknownMethod",
                    "Unknown method",
                ),
            }
        },
        |_, _, _, _, _| ().to_variant(),
        |_, _, _, _, _, _| false,
    );
    let Ok(registration) = registration else {
        return false;
    };
    // Request the name only after exporting the object. Never displace another instance.
    if bus_daemon(&bus, "RequestName", &(NAME, 4u32).to_variant()).and_then(|v| v.get::<(u32,)>())
        != Some((1,))
    {
        let _ = bus.unregister_object(registration);
        return false;
    }
    let handle = app.clone();
    gio::bus_watch_name_on_connection(
        &bus,
        SHELL,
        gio::BusNameWatcherFlags::NONE,
        |_, _, _| {},
        move |_, _| set_attached(&handle, false),
    );
    BUS.with(|cell| {
        let _ = cell.set(bus);
    });
    true
}

pub(super) fn labels_changed() {
    BUS.with(|cell| {
        if let Some(bus) = cell.get() {
            let _ = bus.emit_signal(Some(SHELL), PATH, NAME, "LabelsChanged", None);
        }
    });
}
