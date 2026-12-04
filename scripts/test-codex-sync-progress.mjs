// node --experimental-vm-modules --test scripts/test-codex-sync-progress.mjs
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import vm from "node:vm";
import { i18nFixture } from "./i18n-fixture.mjs";
import { parseHTML } from "linkedom";

const code = await readFile(new URL("../src/sync_progress.js", import.meta.url), "utf8");
const errors = await readFile(new URL("../src/sync_errors.js", import.meta.url), "utf8");
const tick = () => new Promise(resolve => setImmediate(resolve));
const snapshot = (sequence, phase = "uploading", extra = {}) => ({
  sequence, state: "running", pendingRecords: 1800, lastSuccessAt: null, error: null,
  progress: { roundId: 1, phase, uploadedRecords: 500, uploadTotal: 2300,
    downloadedRecords: 800, downloadedPages: 2, finishedAt: null }, ...extra,
});
async function fixture(initial = snapshot(1), delayed = null) {
  const { document } = parseHTML('<main><div id="stats"></div><div id="settings"></div><div id="tray"></div></main>');
  const listeners = new Map(), calls = [], timers = new Map();
  let now = 100_000, timerId = 0;
  class Clock extends Date { static now() { return now; } }
  const context = vm.createContext({ document, Date: Clock,
    setTimeout: (callback, ms) => { const id = ++timerId; timers.set(id, { at: now + ms, callback }); return id; },
    clearTimeout: id => timers.delete(id),
  });
  const shared = new vm.SyntheticModule(["invoke", "listen", "resetError"], function () {
    this.setExport("invoke", async cmd => {
      calls.push(cmd);
      assert(listeners.has("codex-usage-sync-status"), "subscribe before snapshot");
      assert.equal(cmd, "codex_usage_sync_status", "progress must not start sync or reload statistics");
      return delayed ? delayed : initial;
    });
    this.setExport("listen", async (name, fn) => { assert(!listeners.has(name)); listeners.set(name, fn); return () => {}; });
    this.setExport("resetError", error => String(error).replace(/^Error: /, ""));
  }, { context });
  const errorModule = new vm.SourceTextModule(errors, { context });
  const language = await i18nFixture(context);
  await errorModule.link(path => path === "./i18n.js" ? language : shared);
  const module = new vm.SourceTextModule(code, { context });
  await module.link(path => path === "./i18n.js" ? language : path === "./shared.js" ? shared : errorModule);
  await module.evaluate();
  const api = module.namespace;
  const node = id => document.getElementById(id);
  api.mountSyncProgress(node("stats"));
  api.mountSyncProgress(node("settings"), { showDisabled: true });
  api.mountSyncProgress(node("tray"), { compact: true });
  await tick();
  return { api, node, calls, timers, document,
    send: status => listeners.get("codex-usage-sync-status")({ payload: status }),
    advance(ms) {
      now += ms;
      for (const [id, task] of [...timers]) if (task.at <= now) { timers.delete(id); task.callback(); }
    },
  };
}

test("three surfaces use real upload progress and share one read without starting sync", async () => {
  const f = await fixture();
  assert.deepEqual(f.calls, ["codex_usage_sync_status"]);
  for (const id of ["stats", "settings", "tray"]) {
    const n = f.node(id);
    assert.equal(n.hidden, false);
    assert.match(n.textContent, /500 \/ 2,300 条/);
    assert.equal(n.querySelector("progress").getAttribute("value"), "21");
  }
  f.send(snapshot(2, "downloading"));
  assert.match(f.node("stats").textContent, /800 条 · 2 页/);
  assert.equal(f.node("stats").querySelector("progress").hasAttribute("value"), false);
  assert.equal(f.calls.length, 1);
});

test("late query and out of order events cannot overwrite newer progress", async () => {
  let resolve;
  const delayed = new Promise(yes => { resolve = yes; });
  const f = await fixture(snapshot(1), delayed);
  f.send(snapshot(10, "downloading"));
  resolve(snapshot(1));
  await tick();
  f.send(snapshot(9, "uploading"));
  assert.match(f.node("stats").textContent, /正在下载/);
  const late = f.document.createElement("div");
  f.api.mountSyncProgress(late);
  assert.match(late.textContent, /正在下载/);
  await tick();
  assert.match(late.textContent, /正在下载/);
});

test("success collapses only in tray after five seconds and reopening does not extend it", async () => {
  const f = await fixture();
  const done = snapshot(2, "completed", { state: "idle", lastSuccessAt: 100_000 });
  done.progress.finishedAt = 100_000;
  f.send(done);
  for (const id of ["stats", "settings", "tray"]) {
    assert.equal(f.node(id).querySelector(".sync-progress-title").textContent, "GPT 同步完成");
  }
  f.advance(4999);
  assert.equal(f.node("tray").hidden, false);
  f.advance(1);
  assert.equal(f.node("tray").hidden, true);
  assert.equal(f.node("stats").hidden, false);
  assert.match(f.node("settings").textContent, /已上传 500 条 · 已下载 800 条/);
  f.send(done);
  assert.equal(f.node("tray").hidden, true);
});

test("failures persist with committed counts; new configuration hides unconfigured views", async () => {
  const f = await fixture();
  f.send(snapshot(2, "failed", { state: "paused", error: "sync_forbidden" }));
  f.advance(60_000);
  assert.equal(f.node("tray").hidden, false);
  assert.match(f.node("tray").textContent, /账户已停用/);
  assert.match(f.node("stats").textContent, /已上传 500 条/);
  assert.equal(f.node("tray").querySelector("progress").hidden, true);
  f.send({ sequence: 3, state: "disabled", pendingRecords: 0, progress: null, error: null });
  assert.equal(f.node("stats").hidden, true);
  assert.equal(f.node("tray").hidden, true);
  assert.equal(f.node("settings").hidden, false);
  assert.match(f.node("settings").textContent, /未启用，仅采集本机数据/);
  f.send(snapshot(2));
  assert.equal(f.node("stats").hidden, true);
});

test("zero uploads and early phases never claim an overall percentage", async () => {
  const f = await fixture();
  for (const phase of ["waiting", "scanning", "storing", "connecting", "recovering", "uploading"]) {
    const s = snapshot(2, phase);
    s.progress.uploadTotal = 0;
    s.progress.uploadedRecords = 0;
    f.send(s);
    assert.equal(f.node("stats").querySelector("progress").hasAttribute("value"), false);
    assert.equal(f.node("stats").querySelector(".sync-progress-percent").hidden, true);
  }
});

test("sample downloads count three saved pages on all surfaces and fall back on older servers", async () => {
  const f = await fixture();
  for (const [page, done, percent] of [[1, 500, 41], [2, 1000, 83], [3, 1203, 100]]) {
    const s = snapshot(page + 1, "modelPerformance");
    s.progress.detail = { kind: "download", stream: "modelOutputSpeed", received: done, processed: done, total: 1203, pages: page };
    f.send(s);
    for (const id of ["stats", "settings", "tray"]) {
      const n = f.node(id);
      assert.match(n.textContent, /下载模型输出速度样本/);
      assert.equal(n.querySelector("progress").getAttribute("value"), String(percent));
      assert.equal(n.querySelector(".sync-progress-percent").hidden, false);
    }
  }
  const legacy = snapshot(5, "modelPerformance");
  legacy.progress.detail = { kind: "download", stream: "performance", received: 500, pages: 1, total: null };
  f.send(legacy);
  assert.match(f.node("stats").textContent, /下载模型性能样本.*500 条 · 1 页/s);
  assert.equal(f.node("stats").querySelector("progress").hasAttribute("value"), false);
  const failure = { ...legacy, sequence: 6, state: "error", error: "sync_network",
    progress: { ...legacy.progress, phase: "failed" } };
  f.send(failure);
  assert.match(f.node("stats").textContent, /模型性能样本 · 已保存 500 条 · 1 页/);
  const filtered = snapshot(7, "downloading");
  filtered.progress.detail = { kind: "download", stream: "usage", received: 0, processed: 500, total: 1000, pages: 1 };
  f.send(filtered);
  assert.match(f.node("stats").textContent, /已处理 500 \/ 1,000 个变更 · 已下载 0 条/);
  assert.equal(f.node("stats").querySelector("progress").getAttribute("value"), "50");
});

test("file, feedback and tier phases show their own units and reset between activities", async () => {
  const f = await fixture();
  for (const [phase, detail, wording, percent] of [
    ["scanning", { kind: "discovering", done: 8 }, /已发现 8 个文件/, null],
    ["scanning", { kind: "files", done: 3, total: 8 }, /3 \/ 8 个文件/, "37"],
    ["scanning", { kind: "feedback", done: 1, total: 4 }, /1 \/ 4 个会话/, "25"],
    ["storing", { kind: "files", done: 6, total: 8 }, /6 \/ 8 个文件/, "75"],
    ["serviceTiers", { kind: "upload", stream: "tierSamples", done: 500, total: 700 }, /上传档位采样/, "71"],
    ["serviceTiers", { kind: "download", stream: "serviceTiers", received: 0, pages: 1, processed: 0, total: 0 }, /已是最新/, null],
  ]) {
    const s = snapshot(2, phase);
    s.progress.detail = detail;
    f.send(s);
    assert.match(f.node("stats").textContent, wording);
    assert.equal(f.node("stats").querySelector("progress").getAttribute("value"), percent);
  }
});

test("elapsed time follows the backend stage across windows without polling and stops on termination", async () => {
  const s = snapshot(1, "connecting");
  s.progress.stageStartedAt = 95_000;
  const f = await fixture(s);
  assert.match(f.node("stats").textContent, /已用 5 秒/);
  f.advance(7000);
  assert.match(f.node("settings").textContent, /已用 12 秒/);
  const late = f.document.createElement("div");
  const dispose = f.api.mountSyncProgress(late);
  assert.match(late.textContent, /已用 12 秒/);
  dispose();
  await tick();
  const calls = f.calls.length;
  f.advance(2000);
  assert.match(f.node("stats").textContent, /已用 14 秒/);
  assert.equal(f.calls.length, calls);
  f.send(snapshot(2, "failed", { state: "error", error: "sync_network" }));
  assert.equal(f.timers.size, 0);
  assert.equal(f.node("stats").querySelector(".sync-progress-elapsed").hidden, true);
});

test("status lives outside source filters and has separate device errors", async () => {
  const html = await readFile(new URL("../src/index.html", import.meta.url), "utf8");
  const { document } = parseHTML(html);
  assert.equal(document.querySelector("#usage-local-form #usage-sync-summary"), null);
  assert.ok(document.querySelector("#settings-sync #gpt-sync-progress"));
  assert.ok(document.querySelector("#usage-codex-device-error"));
  const tray = parseHTML(await readFile(new URL("../src/tray.html", import.meta.url), "utf8")).document;
  assert.ok(tray.querySelector("#tray-sync-progress"));
});
