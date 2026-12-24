// node --experimental-vm-modules --test scripts/test-codex-refresh.mjs
// 执行生产刷新编排与 usage_data，只替换 IPC、时钟与绘图，避免访问真实账户和同步服务。
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import vm from "node:vm";
import { i18nFixture } from "./i18n-fixture.mjs";

const sources = Object.fromEntries(await Promise.all(
  ["accounts", "usage", "tray_panel", "usage_data", "account_order", "account_refresh"].map(async name =>
    [name, await readFile(new URL(`../src/${name}.js`, import.meta.url), "utf8")])
));
const tick = () => new Promise(resolve => setImmediate(resolve));
function deferred() {
  let resolve, reject;
  const promise = new Promise((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}
function scan(tokens = 10) {
  return { aggregate: { totalTokens: tokens, totalEquivalentUsd: 1, models: [], daily: [], hourly: [] },
    modelPerformance: {}, roots: [], sessions: 1 };
}

async function fixture(name, { sync, ipc, accounts = [], globalMinutes = 0, syncStatus = { state: "idle" } } = {}) {
  const calls = [], timers = new Map(), intervals = new Map(), listeners = new Map(), nodes = new Map();
  const storage = new Map([["trayTab", "cursor"]]);
  const target = new EventTarget();
  let nextTimer = 0, period = globalMinutes, now = Date.now(), changed, sharedDue;
  class ClockDate extends Date {
    constructor(...args) { super(...(args.length ? args : [now])); }
    static now() { return now; }
  }
  class Node {
    value = ""; hidden = false; disabled = false; textContent = ""; dataset = {}; children = []; handlers = new Map();
    classList = { toggle() {}, add() {}, remove() {}, contains() { return false; } };
    style = {};
    addEventListener(type, handler) { this.handlers.set(type, handler); }
    querySelectorAll() { return []; } querySelector() { return new Node(); }
    closest() { return null; } after() {}
    setAttribute() {} getAttribute() { return ""; } removeAttribute() {} focus() {}
    append(...children) { this.children.push(...children); }
    replaceChildren(...children) { this.children = children; }
    click() { return this.handlers.get("click")?.({ target: this }); }
  }
  const el = id => { if (!nodes.has(id)) nodes.set(id, new Node()); return nodes.get(id); };
  const setTimer = map => (callback, ms) => { const id = ++nextTimer; map.set(id, { callback, ms, at: now + ms }); return id; };
  const clock = { setTimeout: setTimer(timers), clearTimeout: id => timers.delete(id),
    setInterval: setTimer(intervals), clearInterval: id => intervals.delete(id) };
  const invoke = async (cmd, args) => {
    calls.push({ cmd, args });
    const custom = ipc?.(cmd, args);
    if (custom !== undefined) return custom;
    if (cmd === "codex_usage_sync_now") return sync ? sync(args) : { state: "idle" };
    if (cmd === "accounts_set_interval") { period = args.intervalMinutes; return { accounts, intervalMinutes: period }; }
    if (cmd === "accounts_list") return { accounts, intervalMinutes: period };
    if (cmd === "account_refresh") return accounts.find(a => a.id === args.id);
    if (cmd === "cursor_usage_deleted_list" || cmd === "codex_usage_devices") return [];
    if (cmd === "codex_usage_sync_get") return { sourceHome: "" };
    if (cmd === "codex_usage_sync_status") return syncStatus;
    if (cmd === "app_update_status") return { revision: 0 };
    if (["codex_usage_query", "codex_scan_sessions", "claude_scan_sessions"].includes(cmd)) return scan();
    if (cmd === "cursor_usage_fetch") return { agg: scan().aggregate, syncedAt: Date.now() };
    throw new Error(`Unexpected IPC: ${cmd}`);
  };
  const hooks = { statuses: [], renders: [], noop() {} };
  const shared = { el, invoke, emit: async () => {}, listen: async (type, fn) => {
    const handlers = listeners.get(type) || []; handlers.push(fn); listeners.set(type, handlers); return () => {};
  }, resetError: error => String(error).replace(/^Error: /, ""), toast: (kind, text) => hooks.statuses.push({ kind, text }),
  dismissToast() {}, fillStatus: (node, kind, text) => { node.textContent = text; },
  escapeHtml: value => String(value), fmtInt: value => String(value), chartAnimMs: () => 0 };
  class DetailEvent extends Event { constructor(type, options) { super(type); this.detail = options?.detail; } }
  const context = vm.createContext({ console, Date: ClockDate, ...clock, hooks, Element: Node, Option: Node, CustomEvent: DetailEvent,
    window: { ...clock, addEventListener: target.addEventListener.bind(target), dispatchEvent: target.dispatchEvent.bind(target) },
    document: { querySelector: el, querySelectorAll: () => [], createElement: () => new Node(), addEventListener() {} },
    localStorage: { get length() { return storage.size; }, key: i => [...storage.keys()][i],
      getItem: k => storage.get(k) ?? null, setItem: (k, v) => storage.set(k, v), removeItem: k => storage.delete(k) },
  });
  // 测试接缝只替换绘图/行渲染，生产调度、数据加载、事件与加载状态逻辑原样执行。
  const presentation = {
    accounts: `render = updateRow = hooks.noop; export { loadInitial };`,
    usage: `renderOverviewTable = hooks.noop;
      renderOverviewMerged = () => {
        const local = overviewResults.get("local");
        if (local?.scan) {
          hooks.renders.push({ key: "merged", value: local.scan, view: selectionKey() });
          markUpdated(local.at);
        }
        return { models: [] };
      };
      renderLocalScan = (key, value, at) => { hooks.renders.push({ key, value, view: selectionKey() }); markUpdated(at); };
      renderCursorAccount = hooks.noop;
      rebuildChips = applyVisibility = syncRangeControls = hooks.noop;
      deletedDirty = false;
      export { refreshUsage, loadView, renderModelDetails };
      export function choose(key) { panelVisible = true; renderedFor = ""; selectedKeys.clear(); if (key !== "all") selectedKeys.add(key); syncSelection(); }
      export function shiftDay(offset) { anchor = new Date(dayStartMs(offset)); }
      export function state() { return { loading, manual: !!manualRefresh, local: overviewResults.get("local") }; }`,
    tray_panel: `render = applyTab = applyDayHead = updateRefreshButton = syncOverviewLoading = overviewTip = hooks.noop;
      renderOverview = (data, at, scope) => hooks.renders.push({ ...data, scope });
      export { refreshAll, loadOverview, shiftDay, setTab };
      export function choose(tab) { trayTab = tab; }
      export function state() { return { refreshing, overviewLoading }; }`,
  }[name];
  let text = sources[name];
  if (name === "tray_panel") text = text.replace("/* ---------- 初始化 ---------- */", presentation + "\n/* ---------- 初始化 ---------- */");
  else text += "\n" + presentation;
  const imports = new Map();
  for (const code of [text, sources.usage_data, sources.account_order]) {
    for (const [, names, path] of code.matchAll(/import\s*\{([^}]+)\}\s*from\s*"([^"]+)"/g)) {
      const exports = imports.get(path) || new Set();
      for (const field of names.split(",").map(s => s.trim()).filter(Boolean)) exports.add(field.split(/\s+as\s+/)[0]);
      imports.set(path, exports);
    }
  }
  const modules = new Map();
  for (const [path, names] of imports) {
    if (["./usage_data.js", "./account_order.js", "./account_refresh.js"].includes(path)) continue;
    modules.set(path, new vm.SyntheticModule([...names], function () {
      for (const key of names) this.setExport(key,
        path === "./shared.js" ? shared[key] || hooks.noop
        : key === "syncError" ? shared.resetError
        : key === "cursorIdentity" ? account => ({ primary: account.note || account.id, secondary: "" })
        : key === "getAccounts" ? () => accounts
        : key === "onAccountsChanged" ? fn => { changed = fn; }
        : key === "onSharedUsageRefresh" ? fn => { sharedDue = fn; }
        : key === "getRefreshIntervalMinutes" ? () => period
        : key === "updatePresentation" ? () => ({}) : hooks.noop);
    }, { context }));
  }
  modules.set("./i18n.js", await i18nFixture(context));
  const order = new vm.SourceTextModule(sources.account_order, { context });
  await order.link(path => modules.get(path)); await order.evaluate();
  modules.set("./account_order.js", order);
  const scheduler = new vm.SourceTextModule(sources.account_refresh, { context });
  await scheduler.link(() => { throw new Error("unexpected import"); }); await scheduler.evaluate();
  modules.set("./account_refresh.js", scheduler);
  const data = new vm.SourceTextModule(sources.usage_data, { context });
  await data.link(path => modules.get(path));
  await data.evaluate();
  modules.set("./usage_data.js", data);
  const entry = new vm.SourceTextModule(text, { context });
  await entry.link(path => modules.get(path));
  await entry.evaluate();
  if (name === "usage") entry.namespace.initUsage();
  await tick();
  calls.length = 0;
  return { api: entry.namespace, usageData: data.namespace, calls, timers, intervals, hooks, el,
    async advance(ms) {
      const until = now + ms;
      let turns = 0;
      for (;;) {
        const next = [...timers].filter(([, timer]) => timer.at <= until).sort((a, b) => a[1].at - b[1].at)[0];
        if (!next) break;
        assert.ok(++turns < 2000, "timers must not spin");
        const [id, timer] = next; timers.delete(id); now = timer.at; await timer.callback(); await tick();
      }
      now = Math.max(now, until);
    },
    async changeAccounts(list, metadata) { accounts = list; changed?.(accounts, metadata); await tick(); },
    async syncShared() { await sharedDue?.(); await tick(); },
    async event(reason) { for (const fn of listeners.get("codex-usage-changed") || []) fn({ payload: { reason } }); await tick(); },
    async windowEvent(type, detail) { target.dispatchEvent(new DetailEvent(type, { detail })); await tick(); },
    async broadcast(type, payload) { for (const fn of listeners.get(type) || []) fn({ payload }); await tick(); },
  };
}

test("source filters fold after two rows, keep selections and expand without loading data", async () => {
  const f = await fixture("usage");
  const group = f.el("#usage-sources"), toggle = f.el("#usage-sources-toggle");
  group.clientWidth = 600;
  const chips = [0, 0, 40, 40, 80, 80].map((top, index) => ({
    offsetTop: top, getAttribute: () => index === 5 ? "true" : "false",
  }));
  group.append(...chips);
  await f.windowEvent("resize");
  assert.equal(toggle.textContent, "+1");
  assert.ok(chips[4].hidden && !chips[5].hidden);
  toggle.click();
  assert.ok(chips.every(chip => !chip.hidden));
  toggle.click();
  assert.ok(chips[4].hidden);
  for (const chip of chips) chip.offsetTop = 0;
  await f.windowEvent("resize");
  assert.ok(toggle.hidden && chips.every(chip => !chip.hidden));
  assert.deepEqual(f.calls, []);
});

test("global timer runs once without accounts, changes period and stops including delayed startup", async () => {
  const f = await fixture("accounts", { globalMinutes: 5 });
  await f.api.loadInitial();
  const startup = [...f.timers.values()].find(t => t.ms === 3000);
  assert.ok(startup);
  await f.advance(3000);
  assert.equal(f.calls.filter(c => c.cmd === "codex_usage_sync_now").length, 1);
  assert.equal(f.calls.find(c => c.cmd === "codex_usage_sync_now").args.trigger, "interval");
  await f.api.setRefreshInterval(15);
  assert.equal(f.timers.size, 1);
  assert.equal([...f.timers.values()][0].ms, 900_000);
  await f.api.setRefreshInterval(0);
  const before = f.calls.length;
  startup.callback();
  await f.advance(900_000);
  assert.equal(f.timers.size, 0);
  assert.equal(f.intervals.size, 0);
  assert.equal(f.calls.length, before);
});

test("one timer cycle syncs once while all managed accounts refresh", async () => {
  const accounts = ["cursor", "codex", "claude"].map(kind => ({ id: kind, kind }));
  const f = await fixture("accounts", { accounts, globalMinutes: 5 });
  await f.api.loadInitial();
  await f.advance(3000);
  assert.equal(f.calls.filter(c => c.cmd === "codex_usage_sync_now").length, 1);
  assert.equal(f.calls.filter(c => c.cmd === "account_refresh").length, 3);
});

test("main and tray batches run providers concurrently, keep local order and survive one failure", async () => {
  const kinds = ["cursor", "codex", "claude", "opencode"];
  const accounts = kinds.flatMap(kind => [1, 2].map(n => ({ id: `${kind}-${n}`, kind, token: "fixture" })));
  for (const name of ["accounts", "tray_panel"]) {
    const pending = new Map(accounts.map(account => [account.id, deferred()]));
    const f = await fixture(name, { accounts, ipc: (cmd, args) => {
      if (cmd === "account_refresh") return pending.get(args.id).promise;
    } });
    if (name === "accounts") await f.api.loadInitial();
    f.calls.length = 0;
    const job = name === "accounts" ? f.api.refreshAccounts(accounts.map(account => account.id)) : f.api.refreshAll();
    await tick();
    const ids = () => f.calls.filter(call => call.cmd === "account_refresh").map(call => call.args.id);
    assert.deepEqual(ids(), kinds.map(kind => `${kind}-1`));
    pending.get("claude-1").reject(new Error("offline"));
    await tick();
    assert.equal(ids().at(-1), "claude-2");
    assert.equal(ids().includes("cursor-2"), false);
    for (const account of accounts) pending.get(account.id).resolve(account);
    await job;
    assert.equal(ids().length, accounts.length);
    for (const kind of kinds) assert.deepEqual(ids().filter(id => id.startsWith(kind)), [`${kind}-1`, `${kind}-2`]);
  }
});

test("automatic account updates skip shared logs until the global task while manual updates retain the linkage", async () => {
  for (const kind of ["cursor", "codex", "claude"]) {
    const original = { id: kind, kind, token: "fixture", lastRefreshAt: 1 };
    const f = await fixture("usage", { accounts: [original], globalMinutes: 15 });
    await f.changeAccounts([original]); f.calls.length = 0;
    await f.changeAccounts([{ ...original, lastRefreshAt: 2 }], { automaticIds: [kind] });
    assert.equal(f.calls.filter(call => /scan_sessions|usage_query/.test(call.cmd)).length, 0);
    assert.equal(f.calls.filter(call => call.cmd === "cursor_usage_fetch").length, kind === "cursor" ? 1 : 0);
    await f.syncShared();
    assert.ok(f.calls.some(call => call.cmd === "claude_scan_sessions"));
    assert.ok(f.calls.some(call => /codex_(scan_sessions|usage_query)/.test(call.cmd)));
    await f.advance(61_000); f.calls.length = 0;
    await f.changeAccounts([{ ...original, lastRefreshAt: 3 }]);
    if (kind !== "cursor") assert.ok(f.calls.some(call => /scan_sessions|usage_query/.test(call.cmd)));
  }
});

test("short account overrides never accelerate the global sync and notifications identify automatic refreshes", async () => {
  const accounts = [{ id: "cursor", kind: "cursor" }, { id: "opencode", kind: "opencode", refreshIntervalMinutes: 5 }];
  const f = await fixture("accounts", { accounts, globalMinutes: 15 });
  const automatic = [];
  f.api.onAccountsChanged((_list, metadata) => automatic.push([...metadata.automaticIds]));
  await f.api.loadInitial(); await f.advance(3000); f.calls.length = 0; automatic.length = 0;
  await f.advance(300_000);
  assert.deepEqual(f.calls.filter(call => call.cmd === "account_refresh").map(call => call.args.id), ["opencode"]);
  assert.equal(f.calls.some(call => call.cmd === "codex_usage_sync_now"), false);
  assert.deepEqual(automatic.at(-1), ["opencode"]);
  await f.api.refreshAccounts(["opencode"]);
  assert.deepEqual(automatic.at(-1), []);
});

test("Claude-only statistics finish without waiting for GPT and ignore GPT data notices", async () => {
  const remote = deferred();
  const f = await fixture("usage", { sync: () => remote.promise });
  f.api.choose("local-claude");
  const refresh = f.el("#usage-refresh").click();
  await tick();
  assert.equal(f.api.state().loading, false);
  assert.ok(f.calls.some(c => c.cmd === "claude_scan_sessions"));
  assert.ok(f.calls.some(c => c.cmd === "codex_usage_sync_now"));
  await f.event("local");
  await f.event("sync");
  assert.equal(f.calls.filter(c => c.cmd === "claude_scan_sessions").length, 1);
  assert.equal(f.calls.filter(c => c.cmd === "codex_usage_query").length, 0);
  assert.equal(f.hooks.renders.at(-1).key, "local-claude");
  remote.reject(new Error("sync_network"));
  await refresh;
  assert.equal(f.api.state().loading, false);
  assert.ok(!f.hooks.statuses.some(s => s.text.includes("扫描失败")));
  assert.equal(f.calls.filter(c => c.cmd === "codex_usage_sync_now").length, 1);
});

test("merged statistics render local data before sync and merge both data notices without restarting Claude", async () => {
  const remote = deferred();
  let tokens = 10;
  const f = await fixture("usage", { sync: () => remote.promise,
    ipc: cmd => ["codex_scan_sessions", "codex_usage_query"].includes(cmd) ? scan(tokens) : undefined });
  f.api.choose("all");
  const refresh = f.api.refreshUsage();
  await tick();
  assert.equal(f.api.state().loading, false);
  assert.equal(f.api.state().local.scan.aggregate.totalTokens, 10);
  assert.ok(f.calls.some(c => c.cmd === "claude_scan_sessions"));
  assert.ok(!f.calls.some(c => c.cmd === "codex_usage_query"));
  tokens = 20;
  await f.event("local");
  assert.equal(f.api.state().local.scan.aggregate.totalTokens, 20);
  tokens = 30;
  await f.event("sync");
  assert.equal(f.api.state().local.scan.aggregate.totalTokens, 30);
  remote.resolve({ state: "idle" });
  await refresh;
  assert.equal(f.hooks.renders.at(-1).value.aggregate.totalTokens, 30);
  assert.equal(f.api.state().loading, false);
  assert.equal(f.calls.filter(c => c.cmd === "codex_usage_sync_now").length, 1);
  assert.equal(f.calls.filter(c => c.cmd === "claude_scan_sessions").length, 1);
});

test("manual OpenCode refresh suppresses account prefetch even for workspaces waiting for a lane", async () => {
  const accounts = ["a", "b", "c"].map(id => ({ id, token: "wrk_" + id, kind: "opencode", lastRefreshAt: 1 }));
  const pending = deferred();
  const f = await fixture("usage", { accounts, ipc: cmd => cmd === "opencode_usage_fetch" ? pending.promise : undefined });
  await f.changeAccounts(accounts);
  f.api.choose("all");
  const refresh = f.api.refreshUsage();
  await tick();
  const requests = () => f.calls.filter(call => call.cmd === "opencode_usage_fetch").map(call => call.args);
  assert.equal(requests().length, 2);
  await f.changeAccounts(accounts.map(a => ({ ...a, lastRefreshAt: 2 })));
  assert.equal(requests().length, 2);
  pending.resolve({ agg: { ...scan().aggregate, modelPerformance: {} }, syncedAt: Date.now() });
  await refresh;
  assert.deepEqual(requests().map(a => [a.accountId, a.mode]), [["a", "full"], ["b", "full"], ["c", "full"]]);
  await f.advance(61_000);
  await f.changeAccounts(accounts.map(a => ({ ...a, lastRefreshAt: a.id === "c" ? 3 : 2 })));
  assert.deepEqual(requests().map(a => a.mode), ["full", "full", "full", "sync"]);
});

test("tray model rows merge sources and retain both token and cost leaders without double counting", async () => {
  const costs = [10, 9, 8, 7, 6, 1, 50, 2];
  const models = costs.map((usd, i) => ({ model: "m" + i, totalTokens: 100 - 10 * i, equivalentUsd: usd }));
  function sample(rows) {
    const result = scan(rows.reduce((n, row) => n + row.totalTokens, 0));
    result.aggregate.models = rows;
    result.aggregate.totalEquivalentUsd = rows.reduce((n, row) => n + row.equivalentUsd, 0);
    return result;
  }
  const f = await fixture("tray_panel", { ipc: cmd => {
    if (cmd === "codex_scan_sessions" || cmd === "codex_usage_query") return {
      ...sample(models),
      modelPerformance: {
        m0: { modelResponses: 3, modelOutputTokens: 400, modelOutputMs: 5000, messages: 2, contentTokens: 200, outputMs: 4000 },
        m7: { messages: 1, contentTokens: 60, outputMs: 1000 },
      },
    };
    if (cmd === "claude_scan_sessions") return {
      ...sample([{ model: "m0", totalTokens: 25, equivalentUsd: 2 }]),
      modelPerformance: { m0: { messages: 1, contentTokens: 999, outputMs: 1000 } },
    };
  } });
  f.api.choose("overview");
  await f.api.loadOverview();
  const report = f.hooks.renders.at(-1);
  assert.deepEqual(Array.from(report.models, row => [row.name, row.tokens, row.usd]), [
    ["m0", 125, 12], ["m1", 90, 9], ["m2", 80, 8], ["m3", 70, 7], ["m4", 60, 6],
    ["m6", 40, 50], ["其他", 80, 3],
  ]);
  assert.equal(report.models.reduce((n, row) => n + row.tokens, 0), report.totalTokens);
  assert.equal(report.models.reduce((n, row) => n + row.usd, 0), report.totalUsd);
  assert.equal(report.models[0].speeds.model.rate, 80);
  assert.equal(report.models[0].speeds.reply.rate, 50);
  assert.ok(report.models.slice(1).every(row => !row.speeds));
});

test("Tray shows a multi-day usage slice immediately and reads speeds only from the selected day", async () => {
  for (const period of ["all", "week"]) {
    const archive = deferred(), wide = scan(500);
    wide.modelPerformance = { "wrong-range": { modelResponses: 1, modelOutputTokens: 999, modelOutputMs: 1000 } };
    const f = await fixture("tray_panel", { ipc: cmd => {
      if (cmd === "codex_scan_sessions") return wide;
      if (cmd === "codex_usage_query") return archive.promise;
      if (cmd === "claude_scan_sessions") return scan(0);
    } });
    const past = period === "week";
    const { dayStartMs, localYmd, fetchCodexScan } = f.usageData;
    const start = dayStartMs(past ? -1 : 0), end = dayStartMs(past ? 0 : 1);
    wide.aggregate.daily = [{ date: localYmd(start), tokens: 40, equivalentUsd: 1,
      models: [{ model: "fast", tokens: 40, equivalentUsd: 1 }] }];
    await fetchCodexScan(past ? { sinceMs: dayStartMs(-6), untilMs: dayStartMs(1) } : { days: 0 });
    f.calls.length = 0;
    f.api.choose("overview");
    if (past) f.api.shiftDay(-1);
    const ready = f.api.loadOverview();
    await tick();
    const preview = f.hooks.renders.at(-1);
    assert.equal(preview.totalTokens, 40);
    assert.deepEqual(Array.from(preview.models, row => row.name), ["fast"]);
    assert.equal(preview.models[0].speeds, undefined);
    const reads = f.calls.filter(c => c.cmd === "codex_usage_query");
    assert.equal(reads.length, 1);
    assert.deepEqual([reads[0].args.sinceMs, reads[0].args.untilMs, reads[0].args.deviceIds], [start, end, null]);
    assert.ok(!f.calls.some(c => c.cmd === "codex_scan_sessions"));

    const day = scan(40);
    day.aggregate.models = [{ model: "fast", totalTokens: 40, equivalentUsd: 1 }];
    day.modelPerformance.fast = { modelResponses: 1, modelOutputTokens: 45, modelOutputMs: 500 };
    archive.resolve(day);
    await ready;
    const [row] = f.hooks.renders.at(-1).models;
    assert.equal(row.speeds.model.rate, 90);
    assert.equal(row.speeds.reply.rate, null);
    assert.equal(f.calls.filter(c => c.cmd === "codex_usage_sync_now").length, past ? 1 : 0);
  }
});

test("tray uses only the selected day's OpenCode timings when a multi-day aggregate is cached", async () => {
  const account = { id: "workspace", kind: "opencode", note: "Workspace", status: { alive: true } };
  const metric = (tokens, estimated = 0) => ({ modelOutputTokens: tokens, modelOutputMs: 1000,
    modelResponses: 1, estimatedResponses: estimated, firstTokenCounts: { 100: 1 } });
  const model = { model: "shared", totalTokens: 100, equivalentUsd: 1 };
  const aggregate = { ...scan(100).aggregate, source: "opencode", models: [model] };
  const f = await fixture("tray_panel", { accounts: [account], ipc: (cmd, args) => {
    if (cmd !== "opencode_usage_fetch") return;
    const performance = args.mode === "read"
      ? { shared: metric(args.start === f.usageData.dayStartMs(0) ? 120 : 100, 1) }
      : { "wide-only": metric(900) };
    return { agg: { ...aggregate, modelPerformance: performance }, syncedAt: Date.now() };
  } });
  const { dayStartMs, localYmd } = f.usageData;
  aggregate.daily = [0, -1].map(day => ({ date: localYmd(dayStartMs(day)), tokens: 100, equivalentUsd: 1,
    models: [{ model: "shared", tokens: 100, equivalentUsd: 1 }] }));
  await f.usageData.fetchOpenCodeAggregate(account, "0");
  f.api.choose("overview");
  for (const day of [0, -1]) {
    if (day) f.api.shiftDay(day);
    await f.api.loadOverview();
    const report = f.hooks.renders.at(-1);
    assert.equal(report.models.some(row => row.name === "wide-only"), false);
    const speed = report.models.find(row => row.name === "shared").speeds.openCode;
    assert.equal(speed.rate, day ? 100 : 120);
    assert.equal(speed.estimated, 1);
    assert.ok(f.calls.some(c => c.cmd === "opencode_usage_fetch" && c.args.mode === "read" && c.args.start === dayStartMs(day)));
  }
});

test("switching days during a speed backfill starts the new day immediately and keeps its loading state", async () => {
  const today = deferred(), yesterday = deferred(), wide = scan(500);
  const f = await fixture("tray_panel", { ipc: (cmd, args) => {
    if (cmd === "codex_scan_sessions") return wide;
    if (cmd === "codex_usage_query") return args.sinceMs === f.usageData.dayStartMs(0) ? today.promise : yesterday.promise;
    if (cmd === "claude_scan_sessions") return scan(0);
  } });
  const { localYmd, dayStartMs } = f.usageData;
  wide.aggregate.daily = [0, -1].map(offset => ({ date: localYmd(dayStartMs(offset)), tokens: 10, equivalentUsd: 1 }));
  await f.usageData.fetchCodexScan({ days: 0 });
  f.api.choose("overview");
  const first = f.api.loadOverview();
  await tick();
  f.api.shiftDay(-1);
  await tick();
  assert.equal(f.calls.filter(c => c.cmd === "codex_usage_query").length, 2);
  assert.equal(f.hooks.renders.at(-1).scope.start, dayStartMs(-1));
  today.resolve({ ...scan(0), modelPerformance: { today: { modelResponses: 1, modelOutputTokens: 200, modelOutputMs: 1000 } } });
  await first;
  assert.equal(f.api.state().overviewLoading, true);
  assert.equal(f.hooks.renders.at(-1).models.length, 0);
  yesterday.resolve({ ...scan(0), modelPerformance: { yesterday: { messages: 1, contentTokens: 35, outputMs: 1000 } } });
  await f.api.loadOverview();
  const report = f.hooks.renders.at(-1);
  assert.deepEqual(Array.from(report.models, row => [row.name, row.speeds.reply.rate]), [["yesterday", 35]]);
  assert.equal(f.api.state().overviewLoading, false);
});

test("the Tray accounts tab and overview manually sync without accounts and finish loading", async () => {
  for (const tab of ["accounts", "overview"]) {
    const remote = deferred();
    const f = await fixture("tray_panel", { sync: () => remote.promise });
    f.api.choose(tab);
    await f.el("#tray-refresh").click();
    await tick();
    assert.equal(f.calls.filter(c => c.cmd === "codex_usage_sync_now").length, 1);
    assert.equal(f.calls.find(c => c.cmd === "codex_usage_sync_now").args.trigger, "manual");
    assert.equal(f.api.state().refreshing, false);
    assert.equal(f.api.state().overviewLoading, false);
    if (tab === "overview") assert.equal(f.hooks.renders.at(-1).rows.find(r => r.id === "local").tokens, 10);
    await f.el("#tray-refresh").click();
    assert.equal(f.calls.filter(c => c.cmd === "codex_usage_sync_now").length, 1);
    remote.resolve({ state: "idle" });
    await tick();
  }
});

test("switching to Tray overview and moving the date use viewing triggers without date filters", async () => {
  const f = await fixture("tray_panel");
  f.api.setTab("overview");
  await f.api.loadOverview();
  f.api.shiftDay(-1);
  await f.api.loadOverview();
  const syncs = f.calls.filter(c => c.cmd === "codex_usage_sync_now");
  assert.equal(syncs.length, 2);
  assert.ok(syncs.every(c => JSON.stringify(c.args) === '{"trigger":"viewing"}'));
  assert.ok(f.calls.filter(c => c.cmd === "codex_scan_sessions").some(c => c.args.untilMs != null));
});

test("Tray viewing asks backend freshness once; completion event only reloads the archive", async () => {
  const f = await fixture("tray_panel");
  f.api.choose("overview");
  await f.api.loadOverview({ viewing: true });
  assert.equal(f.calls.find(c => c.cmd === "codex_usage_sync_now").args.trigger, "viewing");
  await f.event("sync");
  await f.api.loadOverview();
  assert.equal(f.calls.filter(c => c.cmd === "codex_usage_sync_now").length, 1);
  assert.equal(f.api.state().overviewLoading, false);
});

test("Tray sync failure preserves local totals without marking the local scan as failed", async () => {
  const f = await fixture("tray_panel", { sync: async () => { throw new Error("sync_network"); } });
  f.api.choose("overview");
  await f.api.loadOverview({ viewing: true });
  await f.api.loadOverview();
  const local = f.hooks.renders.at(-1).rows.find(row => row.id === "local");
  assert.equal(local.tokens, 10);
  assert.equal(local.error, undefined);
  assert.equal(f.api.state().overviewLoading, false);
});

test("another window's failed sync only reloads Tray local data", async () => {
  const f = await fixture("tray_panel", { syncStatus: { state: "error", error: "sync_network" } });
  f.api.choose("overview");
  await f.event("sync");
  await f.api.loadOverview();
  assert.equal(f.hooks.renders.at(-1).rows.find(row => row.id === "local").error, undefined);
  assert.equal(f.calls.filter(c => c.cmd === "codex_usage_sync_now").length, 0);
});

test("both windows update local totals during a pending sync without restarting pending Cursor or Claude", async () => {
  for (const name of ["usage", "tray_panel"]) {
    const remote = deferred(), cursor = deferred();
    let tokens = 10;
    const f = await fixture(name, { sync: () => remote.promise, accounts: [{ id: "cursor", kind: "cursor" }],
      ipc: cmd => cmd === "cursor_usage_fetch" ? cursor.promise
        : ["codex_scan_sessions", "codex_usage_query"].includes(cmd) ? scan(tokens) : undefined });
    f.api.choose(name === "usage" ? "all" : "overview");
    const refresh = name === "usage" ? f.api.refreshUsage() : f.api.loadOverview({ viewing: true });
    await tick();
    tokens = 25;
    await f.event("local");
    const total = name === "usage" ? f.api.state().local.scan.aggregate.totalTokens
      : f.hooks.renders.at(-1).rows.find(r => r.id === "local").tokens;
    assert.equal(total, 25);
    assert.equal(f.calls.filter(c => c.cmd === "cursor_usage_fetch").length, 1);
    assert.equal(f.calls.filter(c => c.cmd === "claude_scan_sessions").length, 1);
    tokens = 40;
    await f.event("sync");
    assert.equal(f.calls.filter(c => c.cmd === "cursor_usage_fetch").length, 1);
    cursor.resolve({ agg: scan(5).aggregate, syncedAt: Date.now() });
    await refresh;
    remote.resolve({ state: "idle" });
    await tick();
    assert.equal(f.calls.filter(c => c.cmd === "codex_usage_sync_now").length, 1);
  }
});

test("late GPT archive results cannot overwrite a new source, date, device or configuration", async () => {
  for (const change of ["source", "date", "device", "config"]) {
    const old = deferred();
    let pending = false;
    let tokens = 10;
    const f = await fixture("usage", { ipc: (cmd) => cmd === "codex_usage_query" && pending ? old.promise
      : ["codex_scan_sessions", "codex_usage_query", "claude_scan_sessions"].includes(cmd) ? scan(tokens) : undefined });
    f.api.choose("local");
    await f.api.loadView(true);
    pending = true;
    await f.event("local");
    pending = false;
    tokens = 25;
    if (change === "source") f.api.choose("local-claude");
    if (change === "date") f.api.shiftDay(-1);
    if (change === "device") f.api.choose("device:other-device");
    if (change === "config") await f.event("config");
    else await f.api.loadView(true);
    old.resolve(scan(999));
    await tick();
    assert.equal(f.hooks.renders.at(-1).value.aggregate.totalTokens, 25, change);
    assert.ok(!f.hooks.statuses.some(s => s.text.includes("sync_cancelled")), change);
    assert.equal(f.calls.filter(c => c.cmd === "codex_usage_sync_now").length, 0);
  }
});

test("Tray date switches are not queued behind sync and ignore the old day's late archive result", async () => {
  const remote = deferred(), old = deferred();
  let holdArchive = false;
  function timedScan(tokens) {
    return { ...scan(tokens), modelPerformance: { fast: { messages: 1, contentTokens: tokens, outputMs: 1000 } } };
  }
  const f = await fixture("tray_panel", { sync: () => remote.promise, ipc: (cmd, args) => {
    if (cmd === "codex_usage_query" && holdArchive) return old.promise;
    if (["codex_usage_query", "codex_scan_sessions"].includes(cmd)) {
      return timedScan(args.sinceMs < f.usageData.dayStartMs(0) ? 25 : 10);
    }
  } });
  f.api.choose("overview");
  await f.api.loadOverview({ viewing: true });
  assert.equal(f.hooks.renders.at(-1).models[0].speeds.reply.rate, 10);
  holdArchive = true;
  await f.event("local");
  holdArchive = false;
  f.api.shiftDay(-1);
  await f.api.loadOverview();
  const day = f.hooks.renders.at(-1).scope.start;
  old.resolve(timedScan(999));
  await tick();
  assert.equal(f.hooks.renders.at(-1).scope.start, day);
  assert.equal(f.hooks.renders.at(-1).rows.find(r => r.id === "local").tokens, 25);
  assert.equal(f.hooks.renders.at(-1).models[0].speeds.reply.rate, 25);
  assert.equal(f.api.state().overviewLoading, false);
  assert.equal(f.calls.filter(c => c.cmd === "codex_usage_sync_now").length, 1);
  remote.resolve({ state: "idle" });
});

test("duplicate notices coalesce and reread the newest archive without a new sync", async () => {
  for (const name of ["usage", "tray_panel"]) {
    const old = deferred();
    let pending = false, tokens = 10;
    const f = await fixture(name, { ipc: cmd => cmd === "codex_usage_query" && pending ? old.promise
      : ["codex_scan_sessions", "codex_usage_query"].includes(cmd) ? scan(tokens) : undefined });
    f.api.choose(name === "usage" ? "local" : "overview");
    if (name === "usage") await f.api.loadView(true);
    else await f.api.loadOverview();
    pending = true;
    await Promise.all([f.event("local"), f.event("local")]);
    assert.equal(f.calls.filter(c => c.cmd === "codex_usage_query").length, 1);
    tokens = 30;
    await f.event("sync");
    pending = false;
    old.resolve(scan(15));
    await tick();
    const total = name === "usage" ? f.hooks.renders.at(-1).value.aggregate.totalTokens
      : f.hooks.renders.at(-1).rows.find(r => r.id === "local").tokens;
    assert.equal(total, 30);
    assert.equal(f.calls.filter(c => c.cmd === "codex_usage_sync_now").length, 0);
  }
});

test("a hidden statistics view reloads local data when shown again", async () => {
  let tokens = 10;
  const f = await fixture("usage", { ipc: cmd => ["codex_scan_sessions", "codex_usage_query"].includes(cmd) ? scan(tokens) : undefined });
  f.api.choose("local");
  await f.api.loadView(true);
  await f.windowEvent("panelshown", { id: "accounts-panel" });
  tokens = 25;
  await f.event("local");
  assert.equal(f.hooks.renders.at(-1).value.aggregate.totalTokens, 10);
  await f.windowEvent("panelshown", { id: "usage-panel" });
  assert.equal(f.hooks.renders.at(-1).value.aggregate.totalTokens, 25);
});

test("model rows show median latency, the mean and turn count on hover, and weighted output speed", async () => {
  const f = await fixture("usage");
  const models = [{ model: "model-fast" }, { model: "other" }];
  f.api.renderModelDetails(models, {
    "model-fast": { firstTokenMedianMs: 2000, firstTokenMs: 12000, turns: 3, contentTokens: 200, outputMs: 4000, messages: 2,
      modelResponses: 3, modelOutputTokens: 400, modelOutputMs: 5000 },
    "model-ultrafast": { firstTokenMedianMs: 0, firstTokenMs: 0, turns: 1, messages: 0 },
    "output-only": { firstTokenMedianMs: null, firstTokenMs: 0, turns: 0, contentTokens: 10, outputMs: 500, messages: 1 },
    "model-output-only": { modelResponses: 1, modelOutputTokens: 45, modelOutputMs: 500 },
  });
  const rows = f.el("#usage-body").children;
  assert.equal(f.el("#usage-output-speed").hidden, false);
  assert.match(rows[0].innerHTML, /title="平均延迟 4\.00 秒，3 个有效回合[^"]*">2\.00<\/td>/);
  assert.match(rows[1].innerHTML, /title="有效回合数为 0">—<\/td>/);
  assert.match(rows[2].innerHTML, /title="平均延迟 0\.00 秒，1 个有效回合[^"]*">0\.00<\/td>/);
  const speeds = row => [...row.innerHTML.split('<td class="num"><span class="output-speeds">').at(-1)
    .matchAll(/class="output-speed-line" title="([^"]*)"><span class="muted">([^<]+)<\/span><span>([^<]+)<\/span>/g)];
  assert.deepEqual(rows.map(row => speeds(row).map(match => match[3])), [
    ["80.0", "50.0"], ["—", "—"], ["—", "—"], ["—", "20.0"], ["90.0", "—"],
  ]);
  assert.deepEqual(speeds(rows[0]).map(match => match[2]), ["模型输出（估算）", "可见回复正文"]);
  assert.match(speeds(rows[0])[0][1], /工具调用参数.*有效响应数为 3/);
  assert.match(speeds(rows[0])[1][1], /2 条有效回复/);
  assert.ok(rows.every(row => (row.innerHTML.match(/<td\b/g) || []).length === 9));
  f.api.renderModelDetails(models, null);
  assert.equal(f.el("#usage-output-speed").hidden, true);
  assert.equal(f.el("#usage-body").children.length, 2);
  assert.equal((f.el("#usage-body").children[0].innerHTML.match(/<td\b/g) || []).length, 7);
});

test("GPT cache broadcasts redraw the Tray without fetching other sources", async () => {
  const f = await fixture("tray_panel", { accounts: [{ id: "cursor", kind: "cursor" }] });
  f.api.choose("overview");
  await f.api.loadOverview();
  const before = f.calls.length;
  await f.broadcast("usage-cache-changed", { key: "usage-cache:v8:scan8:all::", origin: "another-window" });
  assert.equal(f.calls.length, before);
});

test("statistics hidden during an archive read pick up the completed result when reopened", async () => {
  const archive = deferred();
  const f = await fixture("usage", { ipc: cmd => cmd === "codex_usage_query" ? archive.promise : undefined });
  f.api.choose("local");
  await f.api.loadView(true);
  await f.event("local");
  await f.windowEvent("panelshown", { id: "accounts-panel" });
  archive.resolve(scan(35));
  await tick();
  assert.equal(f.hooks.renders.at(-1).value.aggregate.totalTokens, 10);
  await f.windowEvent("panelshown", { id: "usage-panel" });
  assert.equal(f.hooks.renders.at(-1).value.aggregate.totalTokens, 35);
});
