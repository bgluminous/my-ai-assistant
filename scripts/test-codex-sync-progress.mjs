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

const railOf = node => node.querySelector('[role="progressbar"]');
function assertStep(node, step) {
  const rail = railOf(node);
  assert.equal(node.querySelectorAll('[role="progressbar"]').length, 1);
  assert.equal(rail.hidden, false);
  assert.equal(rail.getAttribute("aria-valuenow"), String(step));
  const markers = [...rail.querySelectorAll(".sync-step")];
  assert.equal(markers.length, 4);
  assert.deepEqual(markers.map(marker => marker.dataset.state),
    markers.map((_, i) => i + 1 < step ? "past" : i + 1 === step ? "current" : "next"));
  assert.equal(rail.style.getPropertyValue("--sync-fill"), String((step - 1) / 3));
}

test("three surfaces share one status read and one track per surface", async () => {
  const f = await fixture();
  assert.deepEqual(f.calls, ["codex_usage_sync_status"]);
  for (const id of ["stats", "settings", "tray"]) {
    const n = f.node(id);
    assert.equal(n.hidden, false);
    assert.match(n.textContent, /500 \/ 2,300 条/);
    assertStep(n, 3);
  }
  f.send(snapshot(2, "downloading"));
  assert.match(f.node("stats").textContent, /800 条 · 2 页/);
  assertStep(f.node("stats"), 3);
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
  assertStep(late, 3);
  assert.equal(railOf(late).classList.contains("can-advance"), false);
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
    assertStep(f.node(id), 4);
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
  assertStep(f.node("tray"), 3);
  assert.equal(railOf(f.node("tray")).classList.contains("waiting"), false);
  f.send({ sequence: 3, state: "disabled", pendingRecords: 0, progress: null, error: null });
  assert.equal(f.node("stats").hidden, true);
  assert.equal(f.node("tray").hidden, true);
  assert.equal(f.node("settings").hidden, false);
  assert.match(f.node("settings").textContent, /未启用，仅采集本机数据/);
  f.send(snapshot(2));
  assert.equal(f.node("stats").hidden, true);
});

test("historical download, uploads, recovery and optional streams stay at the same checkpoint", async () => {
  const f = await fixture(snapshot(1, "waiting"));
  const node = f.node("stats"), rail = railOf(node);
  let sequence = 1;
  for (const [phase, step] of [
    ["scanning", 1], ["storing", 2], ["connecting", 3], ["downloading", 3],
    ["uploading", 3], ["downloading", 3], ["serviceTiers", 3], ["modelPerformance", 3],
    ["recovering", 3], ["connecting", 3], ["uploading", 3],
  ]) {
    const s = snapshot(++sequence, phase);
    s.progress.uploadTotal = 0;
    s.progress.uploadedRecords = 0;
    f.send(s);
    assert.equal(railOf(node), rail);
    assertStep(node, step);
    assert.doesNotMatch(node.textContent, /%/);
  }
  const next = snapshot(++sequence, "waiting");
  next.progress.roundId++;
  f.send(next);
  assertStep(node, 1);
  assert.equal(rail.classList.contains("can-advance"), false);
  f.send(snapshot(++sequence, "completed", { state: "idle" }));
  assertStep(node, 1);
});

test("sample downloads count three saved pages on all surfaces and fall back on older servers", async () => {
  const f = await fixture();
  for (const [page, done] of [[1, 500], [2, 1000], [3, 1203]]) {
    const s = snapshot(page + 1, "modelPerformance");
    s.progress.detail = { kind: "download", stream: "modelOutputSpeed", received: done, processed: done, total: 1203, pages: page };
    f.send(s);
    for (const id of ["stats", "settings", "tray"]) {
      const n = f.node(id);
      assert.match(n.textContent, /下载模型输出速度样本/);
      assert.ok(n.textContent.includes(done.toLocaleString("zh-CN") + " / 1,203 条"));
      assertStep(n, 3);
    }
  }
  const legacy = snapshot(5, "modelPerformance");
  legacy.progress.detail = { kind: "download", stream: "performance", received: 500, pages: 1, total: null };
  f.send(legacy);
  assert.match(f.node("stats").textContent, /下载模型性能样本.*500 条 · 1 页/s);
  assertStep(f.node("stats"), 3);
  const failure = { ...legacy, sequence: 6, state: "error", error: "sync_network",
    progress: { ...legacy.progress, phase: "failed" } };
  f.send(failure);
  assert.match(f.node("stats").textContent, /模型性能样本 · 已保存 500 条 · 1 页/);
  assert.equal(f.node("tray").querySelector(".sync-progress-counts").textContent, "已保存 500 条 · 1 页");
  const trayError = f.node("tray").querySelector(".sync-progress-error");
  assert.equal(trayError.title, trayError.textContent);
  const filtered = snapshot(7, "downloading");
  filtered.progress.detail = { kind: "download", stream: "usage", received: 0, processed: 500, total: 1000, pages: 1 };
  f.send(filtered);
  assert.match(f.node("stats").textContent, /已处理 500 \/ 1,000 个变更 · 已下载 0 条/);
  assertStep(f.node("stats"), 3);
  assert.match(f.node("tray").textContent, /变更 500 \/ 1,000 · 已收 0 条/);
});

test("files, feedback and tiers keep their units while moving through the three working stages", async () => {
  const f = await fixture(snapshot(1, "waiting"));
  let sequence = 1;
  for (const [phase, detail, wording, step] of [
    ["scanning", { kind: "discovering", done: 8 }, /已发现 8 个文件/, 1],
    ["scanning", { kind: "files", done: 3, total: 8 }, /已扫描 3 \/ 8 个文件/, 1],
    ["scanning", { kind: "feedback", done: 1, total: 4 }, /1 \/ 4 个会话/, 1],
    ["storing", { kind: "files", done: 6, total: 8 }, /已处理 6 \/ 8 个文件/, 2],
    ["serviceTiers", { kind: "upload", stream: "tierSamples", done: 500, total: 700 }, /上传档位采样/, 3],
    ["serviceTiers", { kind: "download", stream: "serviceTiers", received: 0, pages: 1, processed: 0, total: 0 }, /已是最新/, 3],
  ]) {
    const s = snapshot(++sequence, phase);
    s.progress.detail = detail;
    f.send(s);
    assert.match(f.node("stats").textContent, wording);
    assertStep(f.node("stats"), step);
  }
});

test("a reopened window restores the interrupted phase and supports older terminal snapshots", async () => {
  const failure = snapshot(4, "failed", { state: "error", error: "sync_network" });
  failure.progress.detail = { kind: "upload", stream: "tierSamples", done: 45, total: 90 };
  const transfer = await fixture(failure);
  assertStep(transfer.node("tray"), 3);
  assert.equal(transfer.node("tray").querySelector(".sync-progress-counts").textContent, "已确认上传 45 条");
  assert.match(transfer.node("settings").textContent, /档位采样 · 已确认上传 45 条/);
  failure.progress.detail = { kind: "files", done: 5, total: 9 };
  const files = await fixture(failure);
  assert.equal(railOf(files.node("settings")).hidden, true);
  assert.match(files.node("settings").textContent, /已处理 5 \/ 9 个文件/);
  for (const [failedDuring, step] of [["scanning", 1], ["storing", 2], ["connecting", 3]]) {
    const s = snapshot(1, "failed", { state: "error", error: "sync_task_failed" });
    s.progress.failedDuring = failedDuring;
    s.progress.detail = failedDuring === "connecting" ? null : { kind: "files", done: 5, total: 9 };
    const reopened = await fixture(s);
    assertStep(reopened.node("tray"), step);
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
