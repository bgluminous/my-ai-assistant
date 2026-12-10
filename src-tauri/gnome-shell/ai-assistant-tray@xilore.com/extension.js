import Clutter from 'gi://Clutter';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import St from 'gi://St';

import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';
import * as Main from 'resource:///org/gnome/shell/ui/main.js';
import * as PanelMenu from 'resource:///org/gnome/shell/ui/panelMenu.js';
import {panelPosition} from './position.mjs';

const service = 'com.xilore.MyAiAssistant.Tray';
const path = '/com/xilore/MyAiAssistant/Tray';
const flags = Gio.DBusCallFlags.NO_AUTO_START;
const actions = ['panel', 'show', 'quit'];

export default class AssistantTray extends Extension {
    enable() {
        this._watch = Gio.bus_watch_name(Gio.BusType.SESSION, service,
            Gio.BusNameWatcherFlags.NONE,
            (bus, _name, owner) => this._connectApp(bus, owner),
            () => this._disconnectApp());
    }

    async _connectApp(bus, owner) {
        this._disconnectApp();
        const cancel = new Gio.Cancellable();
        this._peer = {bus, owner, cancel, attachRequested: false};
        try {
            // Mutter's window PID and the bus daemon's PID identify the same process.
            const reply = await bus.call('org.freedesktop.DBus', '/org/freedesktop/DBus',
                'org.freedesktop.DBus', 'GetConnectionUnixProcessID',
                new GLib.Variant('(s)', [owner]), null, flags, 2000, cancel);
            if (cancel.is_cancelled())
                return;
            [this._pid] = reply.deepUnpack();
            this._labelsSignal = bus.signal_subscribe(owner, service, 'LabelsChanged', path,
                null, Gio.DBusSignalFlags.NONE, () => this._refreshLabels());
            const labels = (await this._call('GetLabels')).deepUnpack();
            if (cancel.is_cancelled())
                return;
            const button = new PanelMenu.Button(0.5, labels[0]);
            // Give this single-icon button one horizontal inset, including on Yaru.
            button.set_style('-minimum-hpadding: 4px; -natural-hpadding: 8px;');
            this._button = button;
            this._icon = new St.Icon({
                gicon: new Gio.FileIcon({file: this.dir.get_child('tray.png')}),
                style_class: 'system-status-icon',
                style: 'margin: 0; padding: 0;',
            });
            button.add_child(this._icon);

            // Shell 50 owns the menu gesture and its grab. Give it the secondary
            // button and recognize primary clicks separately on release.
            button._clickGesture.required_button = Clutter.BUTTON_SECONDARY;
            const click = new Clutter.ClickGesture({required_button: Clutter.BUTTON_PRIMARY});
            click.connect('recognize', () => this._activate('click'));
            button.add_action(click);
            button.connect('key-press-event', (_actor, event) => {
                const key = event.get_key_symbol();
                if ([Clutter.KEY_Return, Clutter.KEY_KP_Enter, Clutter.KEY_space].includes(key)) {
                    this._activate('click');
                    return Clutter.EVENT_STOP;
                }
                if ([Clutter.KEY_Menu, Clutter.KEY_Down].includes(key) ||
                    (key === Clutter.KEY_F10 && (event.get_state() & Clutter.ModifierType.SHIFT_MASK))) {
                    button.menu.toggle();
                    return Clutter.EVENT_STOP;
                }
                return Clutter.EVENT_PROPAGATE;
            });
            this._items = actions.map((action, i) =>
                button.menu.addAction(labels[i + 1], () => this._activate(action)));
            this._setLabels(labels);
            Main.panel.addToStatusArea(this.uuid, button);
            this._map = global.window_manager.connect('map', (_wm, actor) =>
                this._positionPanel(actor.meta_window));
            this._outside = global.stage.connect('captured-event', (_stage, event) => {
                if (event.type() === Clutter.EventType.BUTTON_PRESS ||
                    event.type() === Clutter.EventType.TOUCH_BEGIN)
                    this._dismissOutside(event);
                return Clutter.EVENT_PROPAGATE;
            });
            this._peer.attachRequested = true;
            await this._call('SetAttached', new GLib.Variant('(b)', [true]));
        } catch (e) {
            if (!cancel.is_cancelled()) {
                console.error('AI Assistant tray connection failed', e);
                this._disconnectApp();
            }
        }
    }

    _call(method, params = null) {
        const {bus, owner, cancel} = this._peer;
        return bus.call(owner, path, service, method, params, null, flags, 3000, cancel);
    }

    _activate(action) {
        const {cancel} = this._peer;
        this._call('Activate', new GLib.Variant('(s)', [action])).catch(e => {
            if (!cancel.is_cancelled())
                console.error('AI Assistant tray action failed', e);
        });
    }

    async _refreshLabels() {
        const {cancel} = this._peer;
        try {
            const reply = await this._call('GetLabels');
            if (!cancel.is_cancelled() && this._items)
                this._setLabels(reply.deepUnpack());
        } catch (e) {
            if (!cancel.is_cancelled())
                console.error('AI Assistant tray labels unavailable', e);
        }
    }

    _setLabels([title, ...labels]) {
        this._button.accessible_name = title;
        this._panelTitle = labels[0];
        this._items.forEach((item, i) => { item.label.text = labels[i]; });
    }

    _isPanel(win) {
        return win && win.get_pid() === this._pid && win.get_title() === this._panelTitle;
    }

    _dismissOutside(event) {
        // Clicking empty Wayland desktop space can leave the panel focused.
        const win = global.display.focus_window;
        if (!this._isPanel(win))
            return;
        const [x, y] = event.get_coords();
        const inside = (left, top, width, height) =>
            x >= left && x < left + width && y >= top && y < top + height;
        const frame = win.get_frame_rect();
        if (!inside(frame.x, frame.y, frame.width, frame.height) &&
            !inside(...this._button.get_transformed_position(), ...this._button.get_transformed_size()))
            this._activate('dismiss');
    }

    _positionPanel(win) {
        if (!this._isPanel(win))
            return;
        const monitor = Main.layoutManager.findMonitorForActor(this._icon);
        if (!monitor)
            return;
        const area = Main.layoutManager.getWorkAreaForMonitor(monitor.index);
        const [x, y] = panelPosition(this._icon.get_transformed_position(),
            this._icon.get_transformed_size(), win.get_frame_rect(), area);
        win.move_frame(false, x, y);
        Main.activateWindow(win);
    }

    _disconnectApp() {
        if (!this._peer)
            return;
        const {bus, owner, cancel, attachRequested} = this._peer;
        cancel.cancel();
        if (attachRequested) {
            // The app may have accepted the handoff even if its reply never arrived.
            bus.call(owner, path, service, 'SetAttached', new GLib.Variant('(b)', [false]),
                null, flags, 1000, null, null);
        }
        if (this._labelsSignal)
            bus.signal_unsubscribe(this._labelsSignal);
        if (this._map)
            global.window_manager.disconnect(this._map);
        if (this._outside)
            global.stage.disconnect(this._outside);
        this._button?.destroy();
        this._button = this._items = this._icon = this._peer = null;
        this._map = this._outside = this._labelsSignal = 0;
    }

    disable() {
        Gio.bus_unwatch_name(this._watch);
        this._disconnectApp();
    }
}
