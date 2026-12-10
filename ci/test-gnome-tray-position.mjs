import assert from 'node:assert/strict';
import {panelPosition} from '../src-tauri/gnome-shell/ai-assistant-tray@xilore.com/position.mjs';

const frame = {width: 480, height: 600};
const secondary = {x: -1600, y: -188, width: 1600, height: 868};
assert.deepEqual(panelPosition([-48, -216], [24, 24], frame, secondary), [-504, -188]);
assert.deepEqual(panelPosition([-1596, 680], [24, 24], frame, secondary), [-1600, 76]);
assert.deepEqual(panelPosition([-51.5, -212.5], [25, 25], frame, secondary), [-506, -183]);
assert.deepEqual(panelPosition([392, 0], [16, 16], frame,
    {x: 0, y: 20, width: 400, height: 300}), [0, 20]);
