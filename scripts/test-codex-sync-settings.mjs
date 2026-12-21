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
const trayHtml = await readFile(new URL("../src/tray.html", import.meta.url), "utf8");
async function fixture(state = "idle", configOverrides = {}, markup = html, confirm = async () => false) {
  const requests = [];
  const listeners = new Map();
  const { document } = parseHTML(markup);
  function el(id) {
    const node = document.querySelector(id);
    assert.ok(node, `Unknown HTML element ${id}`);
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
  const context = vm.createContext({
    window: document.defaultView, document, setTimeout, clearTimeout, CustomEvent: document.defaultView.CustomEvent,
    navigator: { languages: ["zh-CN"] }, localStorage: { setItem() {} },
  });
  const shared = new vm.SyntheticModule(["el", "invoke", "listen", "fillStatus", "resetError", "copyText", "toast"], function () {
    this.setExport("el", el);
    this.setExport("invoke", async (command, args) => {
      requests.push({ command, args });
      if (command === "codex_usage_sync_get") return config;
      if (command === "codex_usage_reset_device") {
        assert.equal(args.deviceId, config.deviceId);
        config.deviceId = "b".repeat(32);
        return { deviceId: config.deviceId, name: "MAA-test-bbbbbbbb" };
      }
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
    this.setExport("copyText", async text => { requests.push({ command: "copyText", text }); });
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
  if (markup === trayHtml) {
    api.initTraySyncStatus();
    await api.refreshSyncStatus();
  } else {
    api.initSyncSettings(confirm);
    await api.loadSyncSettings();
  }
  requests.length = 0;
  return { api, el, requests, document, setLanguage: language.namespace.setLanguage, click: (id) => el(id).handlers.get("click")(),
    send: next => listeners.get("codex-usage-sync-status")({ payload: next }) };
}

test("tray navigation stays in the header and the footer hides the whole sync badge on expiry", async () => {
  const f = await fixture("idle", {}, trayHtml);
  const badge = f.el("#tray-sync-badge"), button = f.el("#tray-sync-toggle");
  const header = f.el(".tray-head"), footer = f.el(".tray-footer"), progress = f.el("#tray-sync-progress");
  assert.ok(header.contains(f.el(".tray-tabs")) && header.contains(f.el("#tray-day-picker")) && header.contains(f.el("#tray-add")));
  assert.equal(badge.parentElement, footer);
  assert.ok(footer.contains(f.el("#tray-ov-updated")) && footer.contains(f.el("#tray-refresh")) && footer.contains(f.el("#tray-open")));
  assert.ok(badge.hidden);
  const transfer = { roundId: 1, phase: "downloading", detail: { kind: "download", stream: "usage", received: 500, pages: 2 } };
  f.send({ sequence: 1, state: "running", progress: transfer });
  assert.equal(badge.hidden, false);
  assert.match(button.textContent, /下载用量记录/);
  assert.match(button.textContent, /已保存 500 条 · 2 页/);
  assert.equal(progress.querySelector('[role="progressbar"]').getAttribute("aria-valuenow"), "3");
  f.send({ sequence: 2, state: "paused", error: "sync_forbidden", progress: { ...transfer, phase: "failed", failedDuring: "downloading" } });
  assert.match(button.textContent, /同步暂停/);
  assert.match(button.textContent, /账户已停用/);
  assert.match(button.textContent, /已保存 500 条/);
  const complete = { ...transfer, phase: "completed", uploadedRecords: 0, downloadedRecords: 142, finishedAt: Date.now() };
  f.send({ sequence: 3, state: "idle", progress: complete });
  assert.equal(badge.hidden, false);
  assert.match(button.textContent, /已同步/);
  await f.setLanguage("en");
  assert.equal(button.getAttribute("aria-expanded"), "false");
  assert.equal(button.querySelector(".usage-sync-quantity").textContent, "0 up · 142 down");
  assert.equal(progress.querySelector(".sync-progress-counts").textContent, "Uploaded 0 usage records · Downloaded 142");
  f.send({ sequence: 4, state: "idle", progress: { ...complete, finishedAt: Date.now() - 6000 } });
  assert.ok(badge.hidden);
  assert.deepEqual(f.requests, []);
});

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

test("reset requires confirmation, rotates only the local ID and preserves unsaved settings", async () => {
  let approved = false;
  const old = "a".repeat(32);
  const f = await fixture("idle", { deviceId: old }, html, async dialog => {
    assert.equal(dialog.danger, true);
    assert.equal(dialog.focusCancel, true);
    assert.ok(dialog.body.includes(old));
    assert.match(dialog.body, /尚未上传/);
    assert.match(dialog.body, /服务器.*保留/);
    return approved;
  });
  f.el("#gpt-sync-device-name").value = "未保存名称";
  await f.click("#gpt-sync-reset-device");
  assert.equal(f.el("#gpt-sync-device-id").textContent, old);
  assert.equal(f.requests.filter(r => r.command !== "codex_usage_sync_status").length, 0);
  approved = true;
  await f.click("#gpt-sync-reset-device");
  assert.equal(f.el("#gpt-sync-device-id").textContent, "b".repeat(32));
  assert.equal(f.el("#gpt-sync-device-name").value, "未保存名称");
  assert.equal(f.el("#gpt-sync-device-name").placeholder, "MAA-test-bbbbbbbb");
  assert.deepEqual(f.requests.filter(r => r.command !== "codex_usage_sync_status").map(r => r.command),
    ["codex_usage_reset_device"]);
  assert.equal(f.el("#gpt-sync-reset-device").disabled, false);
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
    assert.match(f.el("#gpt-sync-result").textContent, /未上传用量或登记设备/);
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

test("setup instructions distinguish optional v1 identity from required v2 headers in both languages", async () => {
  const f = await fixture();
  // LinkeDOM 的 select.value 只读，语言选择器由 test-i18n.mjs 单独覆盖。
  f.el("#ui-language").remove();
  for (const [locale, optional] of [["zh-CN", /v1 的设备头可选/], ["en", /header is optional on v1/i]]) {
    await f.setLanguage(locale);
    f.requests.length = 0;
    await f.click("#gpt-sync-copy-prompt");
    const text = f.requests.find(r => r.command === "copyText").text;
    assert.match(text, optional);
    assert.match(text, /426 upgrade_required/);
    assert.match(text, /410 device_deleted/);
    assert.match(f.api.syncError("sync_upgrade_required"), /X-MAA-Device-Id/);
  }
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
