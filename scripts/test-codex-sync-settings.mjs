// node --experimental-vm-modules scripts/test-codex-sync-settings.mjs
// 使用隔离的 IPC 和 DOM 替身，验证精简设置后的测试连接、保存与账户提示。
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import vm from "node:vm";
import { i18nFixture } from "./i18n-fixture.mjs";
import { parseHTML } from "linkedom";

const source = await readFile(new URL("../src/usage_sync.js", import.meta.url), "utf8");
const html = await readFile(new URL("../src/index.html", import.meta.url), "utf8");
const ids = new Set([...html.matchAll(/id="([^"]+)"/g)].map((m) => `#${m[1]}`));
async function fixture(state = "idle", configOverrides = {}) {
  const requests = [];
  const listeners = new Map();
  const { document } = parseHTML(html);
  function el(id) {
    assert(ids.has(id), `Unknown HTML element ${id}`);
    const node = document.querySelector(id);
    if (!node.handlers) {
      node.handlers = new Map();
      const listen = node.addEventListener.bind(node);
      node.addEventListener = (name, handler, options) => {
        node.handlers.set(name, handler);
        listen(name, handler, options);
      };
    }
    return node;
  }
  const config = {
    serverUrl: "https://sync.example.test/maa", hasKey: true, intervalMinutes: 5,
    sourceHome: "", deviceName: "设备 A", useProxy: true, ...configOverrides,
  };
  const status = { state, pendingRecords: 2, lastSuccessAt: null, error: state === "paused" ? "sync_forbidden" : null };
  const context = vm.createContext({ window: document.defaultView, document, setTimeout, clearTimeout });
  const shared = new vm.SyntheticModule(["el", "invoke", "listen", "fillStatus", "resetError", "copyText", "toast"], function () {
    this.setExport("el", el);
    this.setExport("invoke", async (command, args) => {
      requests.push({ command, args });
      if (command === "codex_usage_sync_get") return config;
      if (command === "codex_usage_sync_status") return status;
      if (command === "codex_usage_sync_test") return { protocolVersion: 1, spaceId: "account", epoch: "epoch" };
      if (command === "codex_usage_sync_set") {
        const { key, ...values } = args.config;
        Object.assign(config, values, { hasKey: key === null ? config.hasKey : !!key });
        return config;
      }
      throw new Error(`Unexpected command: ${command}`);
    });
    this.setExport("listen", async (name, callback) => {
      listeners.set(name, callback);
      return () => listeners.delete(name);
    });
    this.setExport("fillStatus", (node, kind, text) => { node.kind = kind; node.textContent = typeof text === "function" ? text() : text; });
    this.setExport("resetError", (error) => String(error));
    this.setExport("copyText", async () => {});
    this.setExport("toast", () => {});
  }, { context });
  const errors = new vm.SourceTextModule(await readFile(new URL("../src/sync_errors.js", import.meta.url), "utf8"), { context });
  const language = await i18nFixture(context);
  await errors.link(path => path === "./i18n.js" ? language : shared);
  const progress = new vm.SourceTextModule(await readFile(new URL("../src/sync_progress.js", import.meta.url), "utf8"), { context });
  await progress.link((specifier) => specifier === "./i18n.js" ? language : specifier === "./shared.js" ? shared : errors);
  const module = new vm.SourceTextModule(source, { context });
  await module.link((specifier) => {
    if (specifier === "./i18n.js") return language;
    if (specifier === "./shared.js") return shared;
    if (specifier === "./sync_errors.js") return errors;
    if (specifier === "./sync_progress.js") return progress;
    throw new Error(`Unexpected import: ${specifier}`);
  });
  await module.evaluate();
  const api = module.namespace;
  api.initSyncSettings();
  await api.loadSyncSettings();
  requests.length = 0;
  return { api, el, requests, document, click: (id) => el(id).handlers.get("click")(),
    send: next => listeners.get("codex-usage-sync-status")({ payload: next }) };
}

async function hoverFixture() {
  const f = await fixture();
  const badge = f.el("#usage-sync-badge"), button = f.el("#usage-sync-toggle");
  const content = f.el("#usage-sync-summary");
  button.getBoundingClientRect = badge.getBoundingClientRect = () => ({ left: 980, right: 1106, width: 126, top: 280, bottom: 310 });
  Object.assign(f.document.documentElement, { clientWidth: 1190, clientHeight: 825 });
  Object.assign(content, { offsetHeight: 130, clientHeight: 128, scrollHeight: 128 });
  Object.assign(content.parentElement, { offsetWidth: 352, offsetHeight: 137 });
  const fire = (target, type, props = {}) => {
    const event = new f.document.defaultView.Event(type, { bubbles: true });
    Object.assign(event, props);
    target.dispatchEvent(event);
  };
  return { ...f, badge, button, fire, open: () => button.getAttribute("aria-expanded") === "true" };
}

test("hovering reveals the same live track and moving away dismisses details without starting a sync", async () => {
  const f = await hoverFixture(), { badge, button } = f;
  const content = f.el("#usage-sync-summary");
  const inline = f.el("#usage-sync-inline");
  const rail = badge.querySelector('[role="progressbar"]');
  assert.ok(rail.hidden);
  assert.ok(inline.hidden);
  assert.equal(badge.querySelector(".usage-sync-label").textContent, "同步就绪");
  const progress = { roundId: 1, phase: "uploading", detail: { kind: "upload", stream: "usage", done: 7, total: 18 } };
  f.send({ sequence: 1, state: "running", progress });
  assert.equal(rail.getAttribute("aria-valuenow"), "3");
  assert.ok(badge.classList.contains("show-rail"));
  assert.equal(inline.hidden, false);
  assert.match(inline.textContent, /7 \/ 18 条/);
  f.fire(badge, "pointerenter", { pointerType: "mouse" });
  assert.ok(f.open());
  assert.equal(button.getAttribute("aria-describedby"), "usage-sync-readout");
  assert.equal(content.querySelector('[role="progressbar"]'), rail);
  assert.match(content.textContent, /7 \/ 18 条/);
  f.send({ sequence: 2, state: "running", progress: { ...progress, detail: { ...progress.detail, done: 18 } } });
  assert.match(content.textContent, /18 \/ 18 条/);
  assert.match(inline.textContent, /18 \/ 18 条/);
  f.fire(badge, "pointerleave", { pointerType: "mouse" });
  assert.equal(f.open(), false);
  assert.equal(button.hasAttribute("aria-describedby"), false);
  assert.equal(badge.querySelector('[role="progressbar"]'), rail);
  f.send({ sequence: 3, state: "idle", progress: { ...progress, phase: "completed", finishedAt: Date.now() - 6000 } });
  assert.equal(badge.classList.contains("show-rail"), false);
  assert.ok(inline.hidden);
  assert.equal(badge.querySelector(".usage-sync-label").textContent, "已同步");
  f.fire(badge, "pointerenter", { pointerType: "mouse" });
  f.send({ sequence: 4, state: "disabled", progress: null });
  assert.ok(badge.hidden && !f.open());
  assert.deepEqual(f.requests, []);
});

test("keyboard focus and touch open the card, while Escape, focus-out and an outside tap dismiss it", async () => {
  const f = await hoverFixture(), { badge, button } = f;
  const matches = button.matches.bind(button);
  button.matches = selector => selector === ":focus-visible" || matches(selector);
  f.fire(button, "focusin");
  assert.ok(f.open());
  f.fire(f.document, "keydown", { key: "Escape" });
  assert.equal(f.open(), false);
  f.fire(button, "focusin");
  f.fire(button, "focusout", { relatedTarget: f.el("#usage-refresh") });
  assert.equal(f.open(), false);
  f.fire(badge, "pointerenter", { pointerType: "touch" });
  assert.equal(f.open(), false);
  button.click();
  assert.ok(f.open());
  button.click();
  assert.equal(f.open(), false);
  button.click();
  f.fire(f.el("#usage-refresh"), "pointerdown", { pointerType: "touch" });
  assert.equal(f.open(), false);
  assert.deepEqual(f.requests, []);
});

test("connection test uses the form without saving or starting sync", async () => {
  for (const useProxy of [false, true]) {
    const f = await fixture("idle", { useProxy: !useProxy });
    f.el("#gpt-sync-key").value = "replacement-test-key";
    f.el("#gpt-sync-use-proxy").checked = useProxy;
    await f.click("#gpt-sync-test");
    const actions = f.requests.filter((r) => r.command !== "codex_usage_sync_status");
    assert.equal(actions.length, 1);
    assert.equal(actions[0].command, "codex_usage_sync_test");
    assert.equal(actions[0].args.config.serverUrl, "https://sync.example.test/maa");
    assert.equal(actions[0].args.config.key, "replacement-test-key");
    assert.equal(actions[0].args.config.useProxy, useProxy);
    assert.equal("intervalMinutes" in actions[0].args.config, false);
    assert.match(f.el("#gpt-sync-result").textContent, /未上传数据或登记设备/);
    await f.api.loadSyncSettings();
    assert.equal(f.el("#gpt-sync-use-proxy").checked, !useProxy);
  }
});

test("proxy preference defaults on and loads the saved choice", async () => {
  for (const useProxy of [undefined, true, false]) {
    const f = await fixture("idle", { useProxy });
    assert.equal(f.el("#gpt-sync-use-proxy").checked, useProxy !== false);
    assert.equal(await f.api.saveSyncSettings(true), true);
    assert.equal(f.requests.length, 0);
  }
});

test("changing only the proxy toggle saves once and survives reloading", async () => {
  const f = await fixture();
  for (const useProxy of [false, true]) {
    f.el("#gpt-sync-use-proxy").checked = useProxy;
    assert.equal(await f.api.saveSyncSettings(true), true);
    const saves = f.requests.filter((r) => r.command === "codex_usage_sync_set");
    assert.equal(saves.length, 1);
    assert.equal(saves[0].args.config.useProxy, useProxy);
    assert.equal(saves[0].args.config.key, null);
    assert.equal(f.el("#gpt-sync-use-proxy").checked, useProxy);
    f.requests.length = 0;
    assert.equal(await f.api.saveSyncSettings(true), true);
    assert.equal(f.requests.length, 0);
  }
});

test("paused account stays visible in usage and the Done save path remains available", async () => {
  const f = await fixture("paused");
  assert.match(f.el("#usage-sync-summary").textContent, /账户已停用/);
  assert.match(f.el("#usage-sync-summary").textContent, /联系服务端管理员/);
  assert.match(f.el("#usage-sync-summary").textContent, /统计页.*刷新/);
  f.el("#gpt-sync-device-name").value = "设备 B";
  assert.equal(await f.api.saveSyncSettings(true), true);
  const saves = f.requests.filter((r) => r.command === "codex_usage_sync_set");
  assert.equal(saves.length, 1);
  assert.equal(saves[0].args.config.deviceName, "设备 B");
  assert.equal(saves[0].args.config.key, null);
  assert.equal(f.el("#gpt-sync-key").value, "");
  assert.equal(f.el("#gpt-sync-test").disabled, false);
  f.requests.length = 0;
  assert.equal(await f.api.saveSyncSettings(true), true);
  assert.equal(f.requests.length, 0);
});

test("reset key tells users to update every machine without exposing the saved key", async () => {
  const f = await fixture();
  const message = f.api.syncError("sync_unauthorized");
  assert.match(message, /无效或已被重置/);
  assert.match(message, /所有机器/);
  assert.doesNotMatch(message, /账户已停用/);
  assert.equal(f.el("#gpt-sync-key").value, "");
  assert.match(f.el("#gpt-sync-key").placeholder, /留空保留/);
});
