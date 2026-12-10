import assert from 'node:assert/strict';
import {readFile} from 'node:fs/promises';
import vm from 'node:vm';
import {test} from 'node:test';

const source = await readFile(new URL(
    '../src-tauri/gnome-shell/ai-assistant-tray@xilore.com/extension.js', import.meta.url), 'utf8');

async function fixture(onAttach) {
    const buttons = [], calls = [];
    class Signals {
        connect() { return 1; }
        disconnect() {}
    }
    class Button extends Signals {
        _clickGesture = {};
        menu = {addAction: () => ({label: {}})};
        set_style() {}
        add_child() {}
        add_action() {}
        destroy() { this.destroyed = true; }
    }
    class Cancellable {
        cancel() { this.cancelled = true; }
        is_cancelled() { return !!this.cancelled; }
    }
    class Variant {
        constructor(_type, values) { this.values = values; }
        deepUnpack() { return this.values; }
    }
    const context = vm.createContext({
        global: {window_manager: new Signals(), stage: new Signals()},
        console: {error() {}},
    });
    const bindings = {
        'gi://Clutter': {default: {ClickGesture: Signals}},
        'gi://Gio': {default: {Cancellable, DBusCallFlags: {NO_AUTO_START: 1}, DBusSignalFlags: {NONE: 0},
            FileIcon: class {}, bus_unwatch_name() {}}},
        'gi://GLib': {default: {Variant}},
        'gi://St': {default: {Icon: class {}}},
        'resource:///org/gnome/shell/extensions/extension.js': {Extension: class {dir = {get_child() {}};}},
        'resource:///org/gnome/shell/ui/main.js': {panel: {addToStatusArea: (_uuid, b) => buttons.push(b)}},
        'resource:///org/gnome/shell/ui/panelMenu.js': {Button},
        './position.mjs': {panelPosition() {}},
    };
    const extension = new vm.SourceTextModule(source, {context});
    await extension.link(name => new vm.SyntheticModule(Object.keys(bindings[name]), function () {
        for (const [key, value] of Object.entries(bindings[name])) this.setExport(key, value);
    }, {context}));
    await extension.evaluate();
    const app = new extension.namespace.default();
    const attached = new Map();
    const bus = {
        signal_subscribe: () => 1,
        signal_unsubscribe() {},
        async call(owner, _path, _interface, method, args, _reply, _flags, _timeout, cancel) {
            if (method === 'GetConnectionUnixProcessID') return new Variant('(u)', [42]);
            if (method === 'GetLabels') return new Variant('(ssss)', ['App', 'Panel', 'Show', 'Quit']);
            assert.equal(method, 'SetAttached');
            const [value] = args.deepUnpack();
            calls.push([owner, value]);
            if (cancel?.is_cancelled()) throw new Error('cancelled');
            // The app updates the fallback before the acknowledgement reaches the extension.
            attached.set(owner, value);
            if (value) await onAttach(owner);
        },
    };
    return {app, bus, attached, buttons, calls};
}

test('a lost attach reply restores the fallback when the Shell button is removed', async () => {
    const f = await fixture(() => { throw new Error('reply timed out'); });
    await f.app._connectApp(f.bus, ':1.21');
    assert.equal(f.buttons[0].destroyed, true);
    assert.equal(f.attached.get(':1.21'), false);
    f.app.disable();
    assert.deepEqual(f.calls, [[':1.21', true], [':1.21', false]]);
});

test('a late failure from a replaced owner leaves the new owner attached until disable', async () => {
    let rejectOld, sent;
    const oldSent = new Promise(resolve => { sent = resolve; });
    const f = await fixture(owner => {
        if (owner === ':1.21') return new Promise((_resolve, reject) => { rejectOld = reject; sent(); });
    });
    const previous = f.app._connectApp(f.bus, ':1.21');
    await oldSent;
    await f.app._connectApp(f.bus, ':1.22');
    rejectOld(new Error('late reply'));
    await previous;
    assert.equal(f.attached.get(':1.21'), false);
    assert.equal(f.attached.get(':1.22'), true);
    assert.equal(f.buttons[1].destroyed, undefined);
    f.app.disable();
    assert.equal(f.attached.get(':1.22'), false);
    assert.deepEqual(f.calls, [[':1.21', true], [':1.21', false], [':1.22', true], [':1.22', false]]);
});
