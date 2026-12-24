// node --experimental-vm-modules --test scripts/test-opencode-cache.mjs
// 不启动应用、浏览器或中心服务；验证跨窗口事件与在途请求的缓存隔离。
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import vm from "node:vm";

const source = await readFile(new URL("../src/usage_data.js", import.meta.url), "utf8");
async function fixture(invoke) {
  const values = new Map();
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
  return { api: module.namespace, change: payload => listeners.get("opencode-usage-changed")({ payload }) };
}
const account = { id: "open", kind: "opencode", token: "wrk_fixture" };
const result = (tokens, syncedAt = Date.now(), syncError = null) => ({
  agg: { source: "opencode", modelPerformance: {}, totalTokens: tokens, models: [], totalActualUsd: 0, totalReportedCostUsd: 5 }, syncedAt, syncError,
});
test("fresh legacy caches and interrupted timing backfills retry until their workspace is complete", async () => {
  let calls = 0;
  const f = await fixture(async () => {
    const value = result(10);
    if (++calls === 1) delete value.agg.modelPerformance;
    if (calls === 2) value.agg.timingBackfillPending = true;
    return value;
  });
  for (let i = 0; i < 4; i++) await f.api.fetchOpenCodeAggregate(account, "all");
  assert.equal(calls, 3);
});
test("latency-only OpenCode samples count zero waits and average both middle values", async () => {
  const f = await fixture(async () => result(0));
  const group = firstTokenCounts => ({ m: { firstTokenCounts, modelOutputTokens: 0,
    modelOutputMs: 0, modelResponses: 0, estimatedResponses: 0 } });
  const rows = f.api.mergeOpenCodePerformance([group({ 0: 2 }), group({ 100: 1, 700: 1 })]);
  assert.equal(rows.get("m").turns, 4);
  assert.equal(rows.get("m").firstTokenMedianMs, 50);
  assert.equal(f.api.modelOutputSpeeds(rows.get("m")).model.rate, null);
});
test("OpenCode cache is reused by account and date; other workspaces remain isolated", async () => {
  const calls = [];
  const f = await fixture(async (cmd, args) => { calls.push({ cmd, args }); return result(10); });
  f.api.syncCursorUsageFilters([account]);
  await f.api.fetchCursorAggregate(account, "today:2026-11-10");
  await f.api.fetchCursorAggregate(account, "today:2026-11-10");
  assert.equal(calls.length, 1);
  assert.equal(f.api.getCachedAgg("open", "today:2026-11-10").agg.totalTokens, 10);
  assert.equal(f.api.getCachedAgg("other", "today:2026-11-10"), null);
  assert.equal(calls[0].cmd, "opencode_usage_fetch");
  assert.equal("token" in calls[0].args, false);
});
test("full sync covers pending incremental requests only for the same account, range and revision", async () => {
  const modes = [];
  const f = await fixture(async (_, args) => { modes.push(args.mode); return result(11); });
  const fetch = (options, key = "all") => f.api.fetchOpenCodeAggregate(account, key, options);
  const full = fetch({ full: true });
  assert.equal(fetch({ force: true }), full);
  assert.equal(fetch({}), full);
  const read = fetch({ archiveOnly: true });
  const other = fetch({ force: true }, "today");
  const another = f.api.fetchOpenCodeAggregate({ ...account, id: "second" }, "all", { force: true });
  f.api.purgeAccountCache(account.id);
  const retry = fetch({ force: true });
  const manual = fetch({ full: true });
  assert.deepEqual(modes, ["full", "read", "sync", "sync", "sync", "full"]);
  await Promise.all([full, read, other, another, retry, manual]);
  await fetch({ force: true });
  assert.equal(modes.length, 7);
});
test("failed sync keeps the newest partial archive while preserving its old watermark", async () => {
  let value = result(10, 1000);
  const f = await fixture(async () => value);
  await f.api.fetchCursorAggregate(account, "all", { force: true });
  value = result(15, 1000, "opencode_network_error");
  await assert.rejects(f.api.fetchCursorAggregate(account, "all", { full: true }), error => {
    assert.equal(error.usageCache.agg.totalTokens, 15);assert.equal(error.usageCache.at, 1000);return true;
  });
  assert.equal(f.api.getCachedAgg("open", "all").agg.totalTokens, 15);
});
test("backup restore purges old aggregates while normal sync notices preserve fresh data", async () => {
  const f = await fixture(async () => result(10));f.api.syncCursorUsageFilters([account]);
  await f.api.fetchCursorAggregate(account, "all");
  f.change({ workspaceId: "wrk_fixture" });assert.ok(f.api.getCachedAgg("open", "all"));
  f.change({});assert.equal(f.api.getCachedAgg("open", "all"), null);
});
test("background checks update all ranges without another fetch or a newer usage timestamp", async () => {
  let calls = 0;
  const f = await fixture(async () => {
    const value = result(++calls, 2000);
    value.agg.reconciliation = { state: "pending", checkId: 2 };
    return value;
  });
  f.api.syncCursorUsageFilters([account]);
  const a = await f.api.fetchOpenCodeAggregate(account, "all", { full: true });
  const b = await f.api.fetchOpenCodeAggregate(account, "today:2026-12-24", { archiveOnly: true });
  const publish = (checkId, state, workspaceId = account.token) =>
    f.change({ accountId: account.id, workspaceId, reconciliation: { state, checkId } });
  publish(1, "different");
  publish(3, "different", "another");
  assert.equal(a.agg.reconciliation.state, "pending");
  publish(2, "matched");
  assert.equal(a.agg.reconciliation.state, "matched");
  assert.equal(b.agg.reconciliation.state, "matched");
  f.api.forgetUsageCacheFromEvent(f.api.USAGE_CACHE_PREFIX + "agg:open:all");
  assert.equal(f.api.getCachedAgg(account.id, "all").agg.reconciliation.state, "matched");
  assert.equal(a.at, 2000);
  assert.equal(b.agg.totalTokens, 2);
  assert.equal(calls, 2);
  f.change({});
  assert.equal(f.api.getCachedAgg(account.id, "all"), null);
});
test("a completion event arriving before the full response wins over pending", async () => {
  let resolve;
  const f = await fixture(() => new Promise(done => { resolve = done; }));
  f.api.syncCursorUsageFilters([account]);
  const fetching = f.api.fetchOpenCodeAggregate(account, "all", { full: true });
  f.change({ workspaceId: account.token, accountId: account.id, reconciliation: { state: "unavailable", checkId: 8 } });
  const value = result(77);
  value.agg.reconciliation = { state: "pending", checkId: 8 };
  resolve(value);
  assert.equal((await fetching).agg.reconciliation.state, "unavailable");
  assert.equal(f.api.getCachedAgg(account.id, "all").agg.totalTokens, 77);
});
test("late responses after account removal cannot refill shared caches", async () => {
  let finish;
  const f = await fixture(() => new Promise(resolve => { finish = resolve; }));
  const pending = f.api.fetchCursorAggregate(account, "all");f.api.purgeAccountCache("open");
  finish(result(99));await pending;assert.equal(f.api.getCachedAgg("open", "all"), null);
});
