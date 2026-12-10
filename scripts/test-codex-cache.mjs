// node --experimental-vm-modules scripts/test-codex-cache.mjs
// 不启动应用、浏览器或中心服务；验证跨窗口事件与在途请求的缓存隔离。
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import vm from "node:vm";

const source = await readFile(new URL("../src/usage_data.js", import.meta.url), "utf8");
async function fixture(invoke, values = new Map()) {
  const listeners = new Map();
  const target = new EventTarget();
  class DetailEvent extends Event { constructor(type, options) { super(type); this.detail = options?.detail; } }
  const storage = {
    get length() { return values.size; },
    key: (i) => [...values.keys()][i] ?? null,
    getItem: (key) => values.get(key) ?? null,
    setItem: (key, value) => values.set(key, value),
    removeItem: (key) => values.delete(key),
  };
  const context = vm.createContext({
    console, setTimeout, clearTimeout, CustomEvent: DetailEvent, localStorage: storage,
    window: { setTimeout, clearTimeout, dispatchEvent: target.dispatchEvent.bind(target) },
  });
  const shared = new vm.SyntheticModule(["invoke", "emit", "listen"], function () {
    this.setExport("invoke", invoke);
    this.setExport("emit", async () => {});
    this.setExport("listen", async (name, fn) => { listeners.set(name, fn); return () => {}; });
  }, { context });
  const module = new vm.SourceTextModule(source, { context });
  await module.link(() => shared);
  await module.evaluate();
  return { api: module.namespace, change: (reason) => listeners.get("codex-usage-changed")({ payload: { reason } }) };
}
function scan(tokens) { return { aggregate: { totalTokens: tokens }, roots: [], sessions: 1, filesScanned: 1 }; }

test("Codex rebuilds cached aggregates missing current tiers or medians without discarding other sources", async () => {
  const oldTiers = "usage-cache:v8:scan3:all::";
  const oldMean = "usage-cache:v8:scan6:all::";
  const oldSpeed = "usage-cache:v8:scan7:all::";
  const oldEntry = JSON.stringify({ at: Date.now(), scan: scan(10) });
  const storage = new Map([[oldTiers, oldEntry], [oldMean, oldEntry], [oldSpeed, oldEntry], ["usage-cache:v8:cscan:all:", oldEntry]]);
  const calls = [];
  const { api } = await fixture(async (cmd) => { calls.push(cmd); return scan(20); }, storage);
  assert.equal(storage.has(oldTiers), false);
  assert.equal(storage.has(oldMean), false);
  assert.equal(storage.has(oldSpeed), false);
  assert.equal(api.getCachedClaudeScan("all").scan.aggregate.totalTokens, 10);
  // A window still running the older client may write its old summary after startup.
  storage.set(oldSpeed, oldEntry);
  assert.equal(api.getCachedScan("all"), null);
  const fresh = await api.fetchCodexScan({ key: "all", archiveOnly: true });
  assert.equal(fresh.scan.aggregate.totalTokens, 20);
  assert.deepEqual(calls, ["codex_usage_query"]);
});

test("old request cannot restore a previous space after configuration changes", async () => {
  let finishOld;
  let calls = 0;
  const f = await fixture(() => ++calls === 1 ? new Promise((resolve) => { finishOld = resolve; }) : Promise.resolve(scan(20)));
  const old = f.api.fetchCodexScan({ key: "all" });
  const rejected = assert.rejects(old, /sync_cancelled/);
  f.change("config");
  const fresh = await f.api.fetchCodexScan({ key: "all" });
  finishOld(scan(999));
  await rejected;
  assert.equal(fresh.scan.aggregate.totalTokens, 20);
  assert.equal(f.api.getCachedScan("all", "").scan.aggregate.totalTokens, 20);
});

test("device-filtered requests never overwrite the all-device cache", async () => {
  const calls = [];
  const f = await fixture((cmd, args) => { calls.push({ cmd, args }); return Promise.resolve(scan(args.deviceId ? 10 : 30)); });
  await f.api.fetchCodexScan({ key: "all", deviceId: "device-a" });
  await f.api.fetchCodexScan({ key: "all" });
  assert.equal(calls.length, 2);
  assert.equal(f.api.getCachedScan("all", "", "device-a").scan.aggregate.totalTokens, 10);
  assert.equal(f.api.getCachedScan("all", "").scan.aggregate.totalTokens, 30);
});

test("device sets share one query in either order while the tray reads only the unfiltered total", async () => {
  const storage = new Map(), calls = [];
  const backend = async (cmd, args) => {
    calls.push(cmd);
    return scan(args.deviceIds?.length ? 350 : 470);
  };
  const main = await fixture(backend, storage);
  const tray = await fixture(backend, storage);
  const day = "today:2026-11-29";
  const queries = [["b", "a", "a"], ["a", "b"]].map(deviceIds => main.api.fetchCodexScan({ key: day, deviceIds }));
  assert.equal(queries[0], queries[1]);
  await Promise.all(queries);
  assert.equal(tray.api.peekScanForDay("2026-11-29"), null);
  await tray.api.fetchCodexScan({ key: day });
  assert.equal(tray.api.peekScanForDay("2026-11-29").entry.scan.aggregate.totalTokens, 470);
  assert.equal(main.api.getCachedScan(day, "", ["b", "a"]).scan.aggregate.totalTokens, 350);
  assert.equal(main.api.getCachedScan(day, "", []).scan.aggregate.totalTokens, 470);
  assert.equal(main.api.getCachedScan("day:2026-11-28", "", ["a", "b"]), null);
  assert.equal(calls.length, 2);
});

test("a Tray day can use another window's calendar range only for the same home and all devices", async () => {
  const storage = new Map();
  const main = await fixture(async () => scan(40), storage);
  const tray = await fixture(async () => scan(0), storage);
  const day = "2020-01-12", range = "range:2020-01-10_2020-01-15";
  await main.api.fetchCodexScan({ key: range, home: "/other" });
  await main.api.fetchCodexScan({ key: range, deviceIds: ["other-device"] });
  assert.equal(tray.api.peekScanForDay(day), null);
  assert.equal(tray.api.peekScanForPastDay(day), null);
  await main.api.fetchCodexScan({ key: range });
  assert.equal(tray.api.peekScanForDay(day).rangeKey, range);
  assert.equal(tray.api.peekScanForPastDay(day).entry.scan.aggregate.totalTokens, 40);
  assert.equal(tray.api.peekScanForPastDay("2020-01-16"), null);
});

test("hour ranges stay distinct from each other and from the tray's complete day", async () => {
  const storage = new Map(), calls = [];
  const backend = async (cmd, args) => {
    calls.push({ cmd, args });
    if (cmd === "cursor_usage_fetch") return { agg: { totalTokens: 12, models: [] }, syncedAt: Date.now() };
    return scan(20);
  };
  const { api } = await fixture(backend, storage);
  const tray = (await fixture(backend, storage)).api;
  const time = h => new Date(2025, 1, 6, h).getTime();
  const morning = api.usageRangeKey(time(9), time(11));
  const afternoon = api.usageRangeKey(time(13), time(15));
  const full = api.usageRangeKey(time(0), time(24));
  assert.notEqual(morning, afternoon);
  assert.equal(full, "day:2025-02-06");
  for (const fetch of [api.fetchCodexScan, api.fetchClaudeScan]) {
    await fetch({ sinceMs: time(9), untilMs: time(11) });
    await fetch({ sinceMs: time(13), untilMs: time(15) });
    await fetch({ sinceMs: time(9), untilMs: time(11) });
  }
  assert.equal(calls.length, 4);
  assert.ok(calls.every(({ args }) => args.requireTimestamp === true));
  const account = { id: "cursor:test", kind: "cursor" };
  await api.fetchCursorAggregate(account, morning, { start: time(9), end: time(11) - 1 });
  api.purgeMissingAccounts([account]);
  assert.equal(api.getCachedAgg(account.id, morning).agg.totalTokens, 12);
  assert.equal(tray.getCachedAgg(account.id, morning).queryEnd, time(11) - 1);
  assert.equal(tray.peekAggForDay(account.id, "2025-02-06"), null);
  assert.equal(tray.peekScanForPastDay("2025-02-06"), null);
  assert.equal(tray.peekClaudeScanForPastDay("2025-02-06"), null);
  await api.fetchCodexScan({ sinceMs: time(0), untilMs: time(24) });
  assert.equal(calls.at(-1).args.requireTimestamp, undefined);
  assert.equal(tray.peekScanForPastDay("2025-02-06").rangeKey, full);
});

test("clearing reloads only the archive until an explicit scan or sync", async () => {
  const calls = [];
  const f = await fixture((cmd) => { calls.push(cmd); return Promise.resolve(scan(1)); });
  await f.api.fetchCodexScan({ key: "all" });
  f.change("clear");
  await f.api.fetchCodexScan({ key: "all" });
  await f.api.fetchCodexScan({ key: "all", force: true });
  assert.deepEqual(calls, ["codex_scan_sessions", "codex_usage_query", "codex_scan_sessions"]);
});

test("unrelated Claude scans continue to use their existing command", async () => {
  const calls = [];
  const f = await fixture((cmd) => { calls.push(cmd); return Promise.resolve(scan(1)); });
  f.change("clear");
  await f.api.fetchClaudeScan({ key: "all" });
  assert.deepEqual(calls, ["claude_scan_sessions"]);
});

test("main and tray caches reload the same all-device archive after sync", async () => {
  let tokens = 10;
  const calls = [];
  const backend = (cmd, args) => { calls.push({ cmd, args }); return Promise.resolve(scan(tokens)); };
  const main = await fixture(backend);
  const tray = await fixture(backend);
  await main.api.fetchCodexScan({ key: "all" });
  await tray.api.fetchCodexScan({ key: "all" });
  tokens = 25;
  for (const f of [main, tray]) f.change("sync");
  for (const f of [main, tray]) {
    assert.equal(f.api.getCachedScan("all", "").stale, true);
    const result = await f.api.fetchCodexScan({ key: "all" });
    assert.equal(result.scan.aggregate.totalTokens, 25);
  }
  assert.ok(calls.slice(-2).every((c) => c.cmd === "codex_usage_query" && c.args.deviceId === null));
});

test("local archive is readable while sync is pending; filters only affect the query", async () => {
  let finish;
  const calls = [];
  const f = await fixture((cmd, args) => {
    calls.push({ cmd, args });
    if (cmd === "codex_usage_sync_now") return new Promise((resolve) => { finish = resolve; });
    return Promise.resolve(scan(45));
  });
  const synchronization = f.api.syncCodexUsage("viewing");
  f.change("local");
  const read = await f.api.fetchCodexScan({ key: "day:2026-10-01", deviceId: "remote", sinceMs: 1, untilMs: 2 });
  assert.deepEqual(calls.map(c => c.cmd), ["codex_usage_sync_now", "codex_usage_query"]);
  assert.equal(JSON.stringify(calls[0].args), '{"trigger":"viewing"}');
  assert.equal(read.scan.aggregate.totalTokens, 45);
  assert.equal(f.api.syncCodexUsage("manual"), synchronization);
  f.change("sync");
  finish({ state: "idle", error: null });
  assert.equal((await synchronization).error, null);
  assert.equal(calls[1].cmd, "codex_usage_query");
  assert.equal(calls[1].args.deviceId, "remote");
  assert.equal(calls[1].args.sinceMs, 1);
});

test("network failure or paused automatic retry keeps newly collected local statistics", async () => {
  for (const paused of [false, true]) {
    const f = await fixture(async (cmd) => {
      if (cmd === "codex_usage_sync_now") {
        if (paused) return { state: "paused", error: "sync_forbidden" };
        throw new Error("sync_network");
      }
      assert.equal(cmd, "codex_scan_sessions");
      return scan(35);
    });
    const synchronization = f.api.syncCodexUsage("interval");
    const entry = await f.api.fetchCodexScan({ key: "all", force: true });
    assert.equal(entry.scan.aggregate.totalTokens, 35);
    assert.match(String((await synchronization).error), paused ? /sync_forbidden/ : /sync_network/);
    assert.equal(f.api.getCachedScan("all", "").scan.aggregate.totalTokens, 35);
  }
});

test("configuration change cancels an awaited sync without querying the replacement space", async () => {
  let finish;
  const calls = [];
  const f = await fixture((cmd) => {
    calls.push(cmd);
    return new Promise((resolve) => { finish = resolve; });
  });
  const result = f.api.syncCodexUsage();
  f.change("config");
  finish({ state: "idle" });
  assert.match(String((await result).error), /sync_cancelled/);
  assert.deepEqual(calls, ["codex_usage_sync_now"]);
});

test("unconfigured sync still reads collected local usage and later events never resync", async () => {
  const calls = [];
  const f = await fixture(async (cmd) => {
    calls.push(cmd);
    return cmd === "codex_usage_sync_now" ? { state: "disabled" } : scan(15);
  });
  const synchronization = f.api.syncCodexUsage();
  const entry = await f.api.fetchCodexScan({ key: "all" });
  assert.equal((await synchronization).status.state, "disabled");
  assert.equal(entry.scan.aggregate.totalTokens, 15);
  f.change("sync");
  await f.api.fetchCodexScan({ key: "all" });
  assert.deepEqual(calls, ["codex_usage_sync_now", "codex_scan_sessions", "codex_usage_query"]);
});

test("late local scans follow newer data without overwriting the archive or rescanning", async () => {
  let finishOld;
  const calls = [];
  const f = await fixture((cmd) => {
    calls.push(cmd);
    return cmd === "codex_scan_sessions" ? new Promise(resolve => { finishOld = resolve; }) : Promise.resolve(scan(40));
  });
  const old = f.api.fetchCodexScan({ key: "all" });
  f.change("local");
  const fresh = await f.api.fetchCodexScan({ key: "all" });
  finishOld(scan(5));
  assert.equal((await old).scan.aggregate.totalTokens, fresh.scan.aggregate.totalTokens);
  assert.equal(f.api.getCachedScan("all", "").scan.aggregate.totalTokens, 40);
  assert.equal(calls.filter(cmd => cmd === "codex_scan_sessions").length, 1);
});

test("a failed archive read retains stale data, but a space change discards it", async () => {
  let fail = false;
  const f = await fixture(async () => {
    if (fail) throw new Error("read_failed");
    return scan(12);
  });
  await f.api.fetchCodexScan({ key: "all" });
  f.change("local");
  fail = true;
  await assert.rejects(f.api.fetchCodexScan({ key: "all" }), error => {
    assert.equal(error.usageCache.scan.aggregate.totalTokens, 12);
    return true;
  });
  assert.equal(f.api.getCachedScan("all", "").stale, true);
  f.change("config");
  assert.equal(f.api.getCachedScan("all", ""), null);
});

test("an old sync completion cannot release a newer configuration's in-flight sync", async () => {
  const finish = [];
  const f = await fixture(() => new Promise(resolve => finish.push(resolve)));
  const old = f.api.syncCodexUsage();
  f.change("config");
  const next = f.api.syncCodexUsage();
  finish[0]({ state: "idle" });
  assert.match(String((await old).error), /sync_cancelled/);
  assert.equal(f.api.syncCodexUsage(), next);
  finish[1]({ state: "idle" });
  assert.equal((await next).error, null);
});
