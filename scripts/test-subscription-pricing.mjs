// node --experimental-vm-modules --test scripts/test-subscription-pricing.mjs
// 执行真实套餐解析、统计渲染及账户变更事件；仅替换 IPC、图表和与月费无关的交互。
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import vm from "node:vm";
import { i18nFixture } from "./i18n-fixture.mjs";
import { parseHTML } from "linkedom";

const sources = Object.fromEntries(await Promise.all(
  ["usage", "usage_data", "usage_range_picker", "account_format", "shared"].map(async name =>
    [name, await readFile(new URL(`../src/${name}.js`, import.meta.url), "utf8")])
));
const html = await readFile(new URL("../src/index.html", import.meta.url), "utf8");
const account = (id, kind, plan, extra = {}) => ({ id, kind, status: { plan, ...extra } });
const tick = () => new Promise(resolve => setImmediate(resolve));

function scan(usd = 900) {
  return { roots: [], sessions: 1, filesScanned: 1, aggregate: {
    totalTokens: 100, totalEquivalentUsd: usd, totalActualUsd: 0, unpricedModels: 0, unpricedTokens: 0,
    models: [{ model: "fixture", priced: true, events: 1, totalTokens: 100, equivalentUsd: usd, actualUsd: 0,
      inputTokens: 100, outputTokens: 0, cacheReadTokens: 0, cacheWriteTokens: 0,
      inputUsd: usd, outputUsd: 0, cacheReadUsd: 0, cacheWriteUsd: 0 }], daily: [], hourly: [],
  } };
}

async function fixture(initialAccounts = [], { charts = false, devices = [] } = {}) {
  let accounts = initialAccounts, changed;
  const calls = [], storage = new Map(), events = new Map();
  const { document, window: dom } = parseHTML(html);
  const el = selector => {
    const node = document.querySelector(selector);
    assert.ok(node, `Unknown element ${selector}`);
    return node;
  };
  for (const field of document.querySelectorAll("#usage-range-custom input")) {
    field.setCustomValidity = message => { field.validationMessage = message; };
    field.reportValidity = () => !field.validationMessage;
  }
  const hooks = { noop() {}, cache: new Map(), scans: new Map(), cursorUsage: new Map(), deletedRecords: [], devices, theme: "#123456" };
  const chartInstances = new Map(), frames = new Map();
  let frameId = 0;
  class Chart {
    constructor(canvas, config) {
      this.canvas = canvas; this.data = config.data; this.options = config.options;
      this.hidden = new Set(); this.updates = 0; this.resizes = 0; this.destroyed = false;
      canvas.parentElement.getBoundingClientRect = () => ({ width: 320, height: 230 });
      chartInstances.set(canvas.id, this);
    }
    getDataVisibility(index) { return !this.hidden.has(index); }
    toggleDataVisibility(index) { if (this.hidden.has(index)) this.hidden.delete(index); else this.hidden.add(index); }
    update() { this.updates++; }
    resize() { this.resizes++; this.width = 320; this.height = 230; this.currentDevicePixelRatio = 1; }
    destroy() { this.destroyed = true; chartInstances.delete(this.canvas.id); }
    static getChart(id) { return chartInstances.get(id); }
  }
  const invoke = async (cmd, args) => {
    calls.push({ cmd, args });
    if (cmd === "codex_usage_devices") return hooks.devices;
    if (cmd === "cursor_usage_deleted_list") return hooks.deletedRecords;
    if (cmd === "codex_usage_sync_get") return { sourceHome: "" };
    if (cmd === "codex_usage_sync_now") return { state: "idle" };
    if (cmd === "claude_scan_sessions") return hooks.scans.get("local-claude") || scan();
    if (["codex_usage_query", "codex_scan_sessions"].includes(cmd)) {
      const value = hooks.scans.get("local");
      return typeof value === "function" ? value(args.deviceIds) : value || scan();
    }
    if (["cursor_usage_fetch", "cursor_usage_slice", "opencode_usage_fetch"].includes(cmd)) {
      return { agg: hooks.cursorUsage.get(args.accountId) || scan().aggregate, syncedAt: Date.now() };
    }
    throw new Error(`Unexpected IPC ${cmd}`);
  };
  const shared = {
    el, invoke, emit: async () => {}, listen: async () => () => {},
    fmtInt: String, fmtTokens: String, fmtUsd: n => `$${Number(n).toFixed(2)}`,
    escapeHtml: String, kindLabel: String, iconAction: () => document.createElement("button"),
    resetError: String, chartAnimMs: () => 0,
  };
  const context = vm.createContext({ console, document, hooks, Chart, Date, Element: dom.Element, Event: dom.Event, CustomEvent: dom.CustomEvent,
    getComputedStyle: () => ({ getPropertyValue: () => hooks.theme }),
    requestAnimationFrame: callback => { const id = ++frameId; frames.set(id, callback); return id; },
    cancelAnimationFrame: id => frames.delete(id),
    setTimeout: () => 1, clearTimeout() {}, setInterval: () => 1, clearInterval() {},
    window: {
      addEventListener: (type, fn) => { const handlers = events.get(type) || []; handlers.push(fn); events.set(type, handlers); },
      dispatchEvent: event => { for (const fn of events.get(event.type) || []) fn(event); },
    },
    localStorage: { get length() { return storage.size; }, key: i => [...storage.keys()][i],
      getItem: k => storage.get(k) ?? null, setItem: (k, v) => storage.set(k, v), removeItem: k => storage.delete(k) },
  });
  const sharedModule = new vm.SourceTextModule(sources.shared, { context });
  const language = await i18nFixture(context);
  await sharedModule.link(() => language);
  await sharedModule.evaluate();
  for (const name of ["topSlices", "colorFor", "compactTokens", "fmtShare", "tickDate"]) shared[name] = sharedModule.namespace[name];
  const seams = `
    ${charts ? "" : "renderCharts ="} renderBreakdown = applyVisibility = hooks.noop;
    getCachedLocal = (key) => hooks.cache.get(key) || null;
    export { renderOverviewTable, renderOverviewMerged, renderLocalScan, renderCursorAccount, refreshUsage, loadView,
      destroyUsageCharts, scheduleUsageChartResize };
    export function setCustomRange(start, until) {
      period = "custom"; setCustomHours(new Date(start), new Date(until));
    }
    export function choose(keys = [], mode = "month", visible = true) {
      selectedKeys.clear(); for (const key of keys) selectedKeys.add(key);
      syncSelection(); period = mode; panelVisible = visible; lastAttemptAt = Date.now();
    }
    export function seed(entries, records = []) {
      overviewResults.clear(); for (const [key, value] of entries) overviewResults.set(key, value);
      deletedRecords = records;
      deletedDirty = false;
    }
    export function hide() { panelVisible = false; }
  `;
  const imports = new Map();
  for (const code of [sources.usage, sources.usage_data]) {
    for (const [, names, path] of code.matchAll(/import\s*\{([^}]+)\}\s*from\s*"([^"]+)"/g)) {
      const namesSet = imports.get(path) || new Set();
      for (const name of names.split(",").map(s => s.trim()).filter(Boolean)) namesSet.add(name.split(/\s+as\s+/)[0]);
      imports.set(path, namesSet);
    }
  }
  const modules = new Map([["./i18n.js", language]]);
  for (const [path, names] of imports) {
    if (["./i18n.js", "./usage_data.js", "./account_format.js"].includes(path)) continue;
    modules.set(path, new vm.SyntheticModule([...names], function () {
      for (const name of names) this.setExport(name,
        path === "./shared.js" ? shared[name] || hooks.noop
        : name === "getAccounts" ? () => accounts
        : name === "onAccountsChanged" ? fn => { changed = fn; }
        : name === "getRefreshIntervalMinutes" ? () => 0
        : name === "refreshAccounts" ? async ids => { calls.push({ cmd: "refreshAccounts", ids: [...ids] }); }
        : name === "openRawEvents" ? options => { hooks.rawBill = options; }
        : name === "confirmDialog" ? async dialog => { hooks.confirmation = dialog; return false; }
        : name === "syncError" ? String : hooks.noop);
    }, { context }));
  }
  for (const name of ["usage_data", "account_format", "usage_range_picker"]) {
    const module = new vm.SourceTextModule(sources[name], { context });
    await module.link(path => modules.get(path));
    await module.evaluate();
    modules.set(`./${name}.js`, module);
  }
  const entry = new vm.SourceTextModule(sources.usage + seams, { context });
  await entry.link(path => modules.get(path));
  await entry.evaluate();
  const api = entry.namespace;
  api.initUsage();
  changed(accounts);
  await tick();
  calls.length = 0;
  const panel = async id => {
    for (const fn of events.get("panelshown") || []) fn({ detail: { id } });
    await tick();
  };
  return { api, el, calls, hooks, charts: chartInstances, usageData: modules.get("./usage_data.js").namespace,
    format: modules.get("./account_format.js").namespace,
    dispatch(type, detail) { context.window.dispatchEvent({ type, detail }); },
    flushFrames() {
      for (let count = 0; frames.size && count < 10; count++) {
        const callbacks = [...frames.values()]; frames.clear(); callbacks.forEach(callback => callback());
      }
    },
    change(list) { accounts = list; changed(list); },
    show: () => panel("usage-panel"), hide: () => panel("accounts-panel"),
    rows() { return [...el("#usage-overview-body").children].map(row => [...row.children].map(cell => cell.textContent)); },
  };
}

test("GPT exact plan tiers, explicit Business seats and unknown plans", async () => {
  const { format } = await fixture();
  for (const [plan, expected] of [
    ["prolite", 100], [" Pro ", 200], ["promax", 500], ["plus", 20], ["go", 8], ["free", 0],
    ["team", 25], ["business_standard", 25], ["self_serve_business_prolite", 125],
    ["business", null], ["enterprise", null], ["new_tier", null], [undefined, null],
  ]) assert.equal(format.accountPlanInfo(account("a", "codex", plan)).monthlyUsd, expected, plan);
  assert.equal(format.accountPlanInfo(account("a", "codex", "prolite")).label, "Pro（$100）");
  assert.equal(format.accountPlanInfo(account("a", "codex", "pro")).label, "Pro（$200）");
  assert.equal(format.accountPlanInfo(account("a", "codex", "promax")).label, "Pro（$500）");
});

test("Claude Max legacy tiers and Team seats never share personal pricing", async () => {
  const { format } = await fixture();
  for (const [plan, extra, expected] of [
    ["pro", {}, 20], ["free", {}, 0], ["ultra", {}, 200], ["max", {}, null],
    ["claude_max", { rateLimitTier: "default_claude_max_5x" }, 100],
    ["max", { rateLimitTier: "default_claude_max_20x" }, 200],
    ["default_claude_max_20x", {}, 200], ["default_claude_max_5x", {}, 100],
    ["team", { rateLimitTier: "default_claude_max_5x" }, null],
    ["team", { rateLimitTier: "default_claude_max_5x", seatTier: "team_premium" }, 125],
    ["claude_team", { seatTier: "team_standard" }, 25], ["enterprise", {}, null],
    ["max", { rateLimitTier: "future_tier" }, null],
  ]) assert.equal(format.accountPlanInfo(account("a", "claude", plan, extra)).monthlyUsd, expected, plan);
  assert.equal(format.accountPlanInfo(account("a", "claude", "max", { rateLimitTier: "default_claude_max_20x" })).label, "Max 20x");
});

test("screenshot accounts total $300; local and merged $900 usage both render 3x", async () => {
  const accounts = [account("p", "codex", "pro"), account("l", "codex", "prolite"), account("u", "codex", "unknown")];
  const f = await fixture(accounts);
  assert.equal(f.format.accountsPlanMonthlyUsd([...accounts, accounts[0]], "codex"), 300);
  f.api.choose(["local"]);
  f.api.renderLocalScan("local", scan(), Date.now());
  assert.equal(f.el("#sum-plan").textContent, "$300 · 3.0×");
  f.api.choose();
  f.api.seed([["local", { state: "ok", scan: scan(), at: Date.now() }]]);
  f.api.renderOverviewTable(); f.api.renderOverviewMerged();
  assert.equal(f.el("#sum-plan").textContent, "$300 · 3.0×");
  assert.equal(f.rows().find(row => row[0].includes("ChatGPT"))[3], "$300/月");
  assert.equal(f.rows().at(-1)[6], "3.0×");
});

test("merged numerator includes unknown-provider and unknown-Cursor usage; selection controls denominator", async () => {
  const f = await fixture([account("p", "codex", "prolite"), account("c", "claude", "unknown"),
    account("known", "cursor", null, { membershipType: "pro" }), account("unknown", "cursor", null)]);
  const entries = [["local", { scan: scan(100) }], ["local-claude", { scan: scan(300) }],
    ["known", { agg: scan(20).aggregate }], ["unknown", { agg: scan(180).aggregate }]];
  f.api.choose(); f.api.seed(entries); f.api.renderOverviewTable(); f.api.renderOverviewMerged();
  assert.equal(f.el("#sum-plan").textContent, "$120 · 5.0×");
  assert.equal(f.rows().at(-1)[6], "5.0×");
  f.api.choose(["local", "local-claude"]); f.api.renderOverviewTable(); f.api.renderOverviewMerged();
  assert.equal(f.el("#sum-plan").textContent, "$100 · 4.0×");
  assert.equal(f.rows().at(-1)[3], "$100/月");
});

test("Claude single-source view sums known Max tiers including last-known failed accounts", async () => {
  const f = await fixture([
    account("a", "claude", "max", { rateLimitTier: "default_claude_max_5x" }),
    account("b", "claude", "max", { rateLimitTier: "default_claude_max_20x", alive: false }),
    account("c", "claude", "unknown"), account("p", "codex", "promax"),
  ]);
  f.api.choose(["local-claude"]); f.api.renderLocalScan("local-claude", scan(), Date.now());
  assert.equal(f.el("#sum-plan").textContent, "$300 · 3.0×");
  assert.equal(f.el("#usage-results").querySelector("#card-actual"), null);
});

test("unknown/free denominators show no ratio while daily mode keeps the monthly-fee card", async () => {
  const f = await fixture();
  f.api.choose(["local"]); f.api.renderLocalScan("local", scan(), Date.now());
  assert.equal(f.el("#sum-plan").textContent, "—");
  f.change([account("f", "codex", "free")]);
  assert.equal(f.el("#sum-plan").textContent, "$0 · —");
  f.api.choose(["local"], "day"); f.api.renderLocalScan("local", scan(), Date.now());
  assert.equal(f.el("#card-plan").hidden, false);
  assert.equal(f.el("#sum-plan").textContent, "$0 · —");
});

test("failed deleted-account reads use the same known denominator in table and card", async () => {
  const f = await fixture([account("cursor", "cursor", null, { membershipType: "pro" })]);
  f.api.choose(["cursor", "deleted"]);
  f.api.seed([["cursor", { agg: scan(100).aggregate }], ["archived", { state: "error", error: "fixture" }]],
    [{ accountId: "archived", membershipType: "pro" }]);
  f.api.renderOverviewTable(); f.api.renderOverviewMerged();
  assert.equal(f.el("#sum-plan").textContent, "$40 · 2.5×");
  assert.equal(f.rows().at(-1)[3], "$40/月");
  assert.equal(f.rows().at(-1)[6], "2.5×");
  assert.ok(f.rows().every(row => row.length === 7));
  assert.deepEqual(f.rows().find(row => row[0].includes("已删除")).slice(4), ["—", "—", "—"]);
});

test("plan changes, account addition/removal and hidden views update without rescanning", async () => {
  const f = await fixture([account("p", "codex", "prolite")]);
  const at = Date.now();
  f.hooks.cache.set("local", { scan: scan(), at });
  f.api.choose(["local"]); f.api.renderLocalScan("local", scan(), at);
  f.change([account("p", "codex", "pro")]);
  assert.equal(f.el("#sum-plan").textContent, "$200 · 4.5×");
  f.change([account("p", "codex", "pro"), account("l", "codex", "prolite")]);
  assert.equal(f.el("#sum-plan").textContent, "$300 · 3.0×");
  f.api.hide(); f.change([account("l", "codex", "prolite")]);
  await f.show();
  assert.equal(f.el("#sum-plan").textContent, "$100 · 9.0×");
  assert.equal(f.calls.filter(c => /usage_query|scan_sessions|usage_fetch/.test(c.cmd)).length, 0);
  // 跨窗口旧缓存不能因为套餐变化覆盖正在展示的较新用量。
  f.hooks.cache.set("local", { scan: scan(1), at: at - 10_000 });
  f.change([account("l", "codex", "promax")]);
  assert.equal(f.el("#sum-plan").textContent, "$500 · 1.8×");
  // 即使没有用量缓存，也可以从正在展示的聚合重新计算月费。
  f.hooks.cache.clear(); f.change([]);
  assert.equal(f.el("#sum-plan").textContent, "—");
});

test("merged cards update when only account metadata changes", async () => {
  const f = await fixture([account("p", "codex", "prolite"), account("c", "claude", "pro")]);
  f.api.choose(); f.api.seed([["local", { scan: scan(900), at: Date.now() }], ["local-claude", { scan: scan(60), at: Date.now() }]]);
  f.api.renderOverviewTable(); f.api.renderOverviewMerged();
  assert.equal(f.el("#sum-plan").textContent, "$120 · 8.0×");
  f.change([account("p", "codex", "pro"), account("c", "claude", "max", { rateLimitTier: "default_claude_max_20x" })]);
  assert.equal(f.el("#sum-plan").textContent, "$400 · 2.4×");
  assert.equal(f.rows().at(-1)[6], "2.4×");
});

for (const hidden of [false, true]) {
  test(`removing Cursor with retained usage keeps totals ${hidden ? "after reopening the hidden page" : "on the visible page"}`, async () => {
    const gpt = account("gpt", "codex", "pro");
    const cursor = account("cursor", "cursor", null, { membershipType: "pro" });
    const f = await fixture([gpt, cursor]);
    f.hooks.scans.set("local", scan(600));
    f.hooks.scans.set("local-claude", scan(0));
    f.hooks.cursorUsage.set("cursor", scan(300).aggregate);
    f.api.choose();
    // 真实加载建立新鲜用量缓存；删除只需重新读取保留记录和本地切片。
    await f.api.loadView(true);
    assert.equal(f.el("#sum-plan").textContent, "$220 · 4.1×");
    if (hidden) await f.hide();
    f.calls.length = 0;
    f.hooks.deletedRecords = [{ accountId: "cursor", name: "retained", membershipType: "pro" }];
    f.change([gpt]);
    if (hidden) {
      assert.equal(f.calls.length, 0, "hidden pages defer loading until reopened");
      await f.show();
    } else await tick();

    assert.equal(f.el("#sum-equivalent").textContent, "$900.00");
    assert.equal(f.el("#sum-plan").textContent, "$220 · 4.1×");
    const rows = f.rows();
    assert.equal(rows.filter(row => row[0].includes("已删除")).length, 1);
    assert.deepEqual(rows.at(-1).slice(3), ["$220/月", "300", "$900.00", "4.1×"]);
    assert.ok(rows.every(row => row.length === 7));
    assert.deepEqual(f.calls.map(c => c.cmd), ["cursor_usage_deleted_list", "cursor_usage_slice"]);
    assert.equal(f.calls[1].args.accountId, "cursor");

    // 再次进入页面命中新鲜缓存；套餐变化仍重算包含保留记录的合计，不重新扫描。
    f.calls.length = 0;
    await f.hide(); await f.show();
    f.change([account("gpt", "codex", "prolite")]);
    assert.equal(f.el("#sum-plan").textContent, "$120 · 7.5×");
    assert.equal(f.rows().at(-1)[6], "7.5×");
    assert.equal(f.calls.length, 0);
  });
}

test("device filtering changes usage but never multiplies account monthly fees", async () => {
  const f = await fixture([account("p", "codex", "pro"), account("l", "codex", "prolite")]);
  f.api.choose(["local"]); f.api.renderLocalScan("local", scan(900), Date.now());
  f.api.choose(["device:device-a"]);
  f.api.renderLocalScan("local", scan(300), Date.now());
  assert.equal(f.el("#sum-plan").textContent, "$300 · 1.0×");
});

test("manual refresh includes accounts of selected GPT/Claude platforms only", async () => {
  const f = await fixture([account("p", "codex", "pro"), account("l", "codex", "prolite"), account("c", "claude", "pro"),
    account("cursor", "cursor", null, { membershipType: "pro" })]);
  f.api.choose(["local-claude"]); await f.api.refreshUsage();
  assert.deepEqual(f.calls.find(c => c.cmd === "refreshAccounts").ids, ["c"]);
  f.calls.length = 0;
  f.api.choose(["local", "cursor"]); await f.api.refreshUsage();
  assert.deepEqual(f.calls.find(c => c.cmd === "refreshAccounts").ids.sort(), ["cursor", "l", "p"]);
});

test("OpenCode plans use official prices, Teams member count and payg without a subscription fee", async () => {
  const { format } = await fixture();
  for (const [plan, extra, expected] of [["go", {}, 10], ["go-plus", {}, 40],
    ["go-teams", { memberCount: 3 }, 60], ["go-teams", {}, null], ["payg", {}, 0], ["unknown", {}, null]]) {
    assert.equal(format.accountPlanInfo(account("o", "opencode", plan, extra)).monthlyUsd, expected, plan);
  }
});
test("OpenCode background completion changes only the visible workspace summary text", async () => {
  const first = account("one", "opencode", "go");
  const other = account("two", "opencode", "go");
  const f = await fixture([first, other]);
  f.api.choose(["one"]);
  const agg = { ...scan(80).aggregate, source: "opencode", reconciliation: { state: "pending", checkId: 3 } };
  f.api.renderCursorAccount(first, agg, Date.now());
  const meta = f.el("#usage-meta");
  const row = f.el("#usage-body").firstElementChild;
  const publish = (accountId, checkId, state) => f.dispatch("opencode-reconciled", {
    accountId, reconciliation: { state, checkId, date: "2026-12-23" },
  });
  publish("two", 5, "unavailable");
  publish("one", 2, "different");
  assert.match(meta.textContent, /正在后台核对官方汇总/);
  publish("one", 3, "matched");
  assert.match(meta.textContent, /Token 总量核对一致/);
  assert.equal(f.el("#usage-body").firstElementChild, row);
  assert.equal(f.calls.length, 0);
});

test("Cursor and OpenCode usage show equivalent costs while retaining coverage and reconciliation", async () => {
  const opencode = account("o", "opencode", "go-plus");
  const cursor = account("c", "cursor", null, { membershipType: "pro" });
  const f = await fixture([opencode, cursor]);
  const agg = { ...scan(80).aggregate, source: "opencode", totalReportedCostUsd: 12,
    models: [{ ...scan(80).aggregate.models[0], reportedCostUsd: 12 }], coverageGaps: [{ sinceMs: 1, untilMs: 2 }],
    coverageStart: Date.now() - 86400000, reconciliation: { state: "matched", date: "2026-11-09" } };
  const cursorAgg = { ...scan(20).aggregate, totalActualUsd: 3,
    models: [{ ...scan(20).aggregate.models[0], actualUsd: 3 }] };
  const assertNoSpending = (performance = true) => {
    assert.equal(f.el("#usage-results").querySelector("#card-actual"), null);
    assert.equal(f.el("#usage-results").querySelector("#sum-actual"), null);
    assert.doesNotMatch(f.el("#usage-results").textContent, /实际支出|记录成本|实扣/);
    assert.doesNotMatch(f.el("#usage-overview").textContent, /实际支出|记录成本|实扣/);
    const body = f.el("#usage-body");
    const visibleColumns = body.closest("table").querySelectorAll("thead th:not([hidden])").length;
    assert.equal(visibleColumns, performance ? 9 : 7);
    for (const row of body.children) assert.equal(row.children.length, visibleColumns);
  };
  f.api.choose(["o"]); f.api.renderCursorAccount(opencode, agg, Date.now());
  assertNoSpending();
  assert.equal(f.el("#sum-equivalent").textContent, "$80.00");
  assert.equal(f.el("#usage-body").firstElementChild.children[6].textContent, "$80.00");
  assert.equal(f.el("#sum-plan").textContent, "$40 · 2.0×");
  assert.match(f.el("#usage-meta").textContent, /历史缺口/);
  assert.match(f.el("#usage-meta").textContent, /官方模型 Token 总量核对一致/);
  f.api.choose(["c"]); f.api.renderCursorAccount(cursor, cursorAgg, Date.now());
  assertNoSpending(false);
  assert.equal(f.el("#sum-equivalent").textContent, "$20.00");
  assert.equal(f.el("#sum-plan").textContent, "$20 · 1.0×");
  f.api.choose(["o", "c"]); f.api.seed([["o", { agg }], ["c", { agg: cursorAgg }]]);
  f.api.renderOverviewTable(); f.api.renderOverviewMerged();
  assertNoSpending();
  assert.equal(f.el("#sum-equivalent").textContent, "$100.00");
  assert.equal(f.el("#sum-plan").textContent, "$60 · 1.7×");
  const row = f.rows().find(r => r[0].includes("opencode"));
  assert.match(row[0], /历史覆盖不完整/);
  assert.deepEqual(f.rows().at(-1).slice(3), ["$60/月", "200", "$100.00", "1.7×"]);
  for (const period of ["day", "week", "month", "all"]) {
    f.api.choose(["o", "c"], period);
    f.api.renderOverviewTable(); f.api.renderOverviewMerged();
    assertNoSpending();
    assert.equal(f.el("#sum-equivalent").textContent, "$100.00");
    assert.equal(f.el("#card-plan").hidden, false);
    assert.ok(f.rows().every(row => row.length === 7));
  }
  f.api.choose(["o"]); f.api.renderCursorAccount(opencode, { ...agg, models: [], totalTokens: 0, totalEquivalentUsd: 0 }, Date.now());
  assertNoSpending();
  assert.equal(f.el("#usage-body").children.length, 0);
});
test("OpenCode refresh uses only its workspace archive IPC and does not send credentials", async () => {
  const opencode = { ...account("o", "opencode", "go"), token: "wrk_fixture", opencodeAuthorized: true };
  const f = await fixture([opencode]);
  f.api.choose(["o"]);
  await f.api.refreshUsage();
  const call = f.calls.find(c => c.cmd === "opencode_usage_fetch");
  assert.ok(call); assert.equal(call.args.accountId, "o"); assert.equal(call.args.mode, "full");
  assert.equal("token" in call.args, false); assert.equal("refreshToken" in call.args, false);
  assert.equal(f.calls.some(c => c.cmd === "cursor_usage_fetch"), false);
});

test("OpenCode model details pool selected workspaces and distinguish ChatGPT on the same model", async () => {
  const a = account("a", "opencode", "go"), b = account("b", "opencode", "go");
  const f = await fixture([a, b]);
  const logs = (modelOutputMs, estimatedResponses, firstTokenCounts) => ({
    ...scan(10).aggregate, source: "opencode", modelPerformance: { fixture: {
      modelResponses: 1, modelOutputTokens: 600, modelOutputMs, estimatedResponses, firstTokenCounts,
    } },
  });
  const first = logs(5000, 0, { 1000: 3 }), second = logs(6000, 1, { 9000: 1 });
  const model = () => f.el("#usage-body").firstElementChild;
  f.api.choose(["a"]); f.api.renderCursorAccount(a, first, Date.now());
  assert.equal(model().children[7].textContent, "1.00");
  assert.equal(model().children[8].textContent, "120.0");
  f.api.choose(["b"]); f.api.renderCursorAccount(b, second, Date.now());
  assert.equal(model().children[8].textContent, "≈100.0");
  const local = { ...scan(1), modelPerformance: { fixture: {
    turns: 1, firstTokenMs: 800, firstTokenMedianMs: 800, modelResponses: 1, modelOutputTokens: 40, modelOutputMs: 1000,
  } } };
  f.api.seed([["a", { agg: first }], ["b", { agg: second }], ["local", { scan: local }]]);
  f.api.choose(["a", "b"]); f.api.renderOverviewMerged();
  assert.equal(model().children[7].textContent, "1.00");
  assert.match(model().children[7].title, /4 个有效请求/);
  assert.equal(model().children[8].textContent, "≈109.1");
  assert.match(model().children[8].title, /2 个有效请求，其中 1 个/);
  f.api.choose(["a", "b", "local"]); f.api.renderOverviewMerged();
  assert.match(model().children[7].textContent, /ChatGPT0\.80OpenCode1\.00/);
  assert.match(model().children[8].textContent, /ChatGPT.*40\.0.*OpenCode≈109\.1/);
  assert.deepEqual(Array.from(model().children[8].querySelectorAll(".muted"), label => label.textContent),
    ["ChatGPT · 模型输出（估算）", "ChatGPT · 可见回复正文", "OpenCode"]);
  assert.equal(f.el("#usage-body").children.length, 1);
});

test("mixed model rows omit source labels when only one source has samples", async () => {
  const f = await fixture([account("work", "opencode", "go")]);
  const local = scan();
  local.modelPerformance = {
    "gpt-model": { turns: 1, firstTokenMs: 3190, firstTokenMedianMs: 3190, modelResponses: 1,
      modelOutputTokens: 430, modelOutputMs: 10000, messages: 1, contentTokens: 606, outputMs: 10000 },
    "workspace-model": { turns: 0, modelResponses: 0, messages: 0 },
  };
  const workspace = { ...scan().aggregate, modelPerformance: {
    "workspace-model": { firstTokenCounts: { 3300: 1 }, modelResponses: 1,
      modelOutputTokens: 651, modelOutputMs: 10000, estimatedResponses: 0 },
  } };
  f.api.seed([["work", { agg: workspace }], ["local", { scan: local }]]);
  f.api.choose(["work", "local"]); f.api.renderOverviewMerged();

  const rows = new Map(Array.from(f.el("#usage-body").children, row =>
    [row.children[0].firstChild.textContent.trim(), row]));
  const values = name => Array.from(rows.get(name).children).slice(7).map(cell => cell.textContent);
  assert.deepEqual(values("gpt-model"), ["3.19", "模型输出（估算）43.0可见回复正文60.6"]);
  assert.deepEqual(values("workspace-model"), ["3.30", "65.1"]);
  assert.deepEqual(values("fixture"), ["—", "—"]);
  assert.match(rows.get("gpt-model").children[7].title, /1 个有效回合/);
  assert.match(rows.get("workspace-model").children[8].title, /1 个有效请求/);
});


async function customHourControls() {
  const f = await fixture([account("cur", "cursor", "pro")]);
  f.api.choose(["cur"]);
  f.el('[data-period="custom"]').click();
  await tick();
  f.calls.length = 0;
  return f;
}

function applyHours(f, start, end) {
  f.el("#usage-range-start").value = start;
  f.el("#usage-range-end").value = end;
  f.el("#usage-range-apply").click();
}

function useTimeZone(t, zone) {
  const previous = process.env.TZ;
  process.env.TZ = zone;
  t.after(() => {
    if (previous === undefined) delete process.env.TZ;
    else process.env.TZ = previous;
  });
}

test("a full day ends at next midnight and refresh preserves an unsubmitted edit", async t => {
  const start = "2025-06-14T00:00", until = "2025-06-15T00:00";
  t.mock.timers.enable({ apis: ["Date"], now: Date.parse("2025-06-14T10:16") });
  const f = await customHourControls();
  applyHours(f, start, until);
  await tick();
  const lastQuery = () => f.calls.findLast(call => call.cmd === "cursor_usage_fetch").args;
  assert.equal(lastQuery().end, Date.now());
  assert.equal(lastQuery().start, Date.parse(start));
  assert.equal(f.el("#usage-range-end").value, until);
  f.el("#usage-range-start").value = "2025-06-14T09:00";
  t.mock.timers.setTime(Date.parse("2025-06-14T12:30"));
  await f.api.refreshUsage();
  assert.equal(lastQuery().end, Date.now());
  assert.equal(lastQuery().start, Date.parse(start));
  assert.equal(f.el("#usage-range-start").value, "2025-06-14T09:00");
  t.mock.timers.setTime(Date.parse("2025-06-15T01:30"));
  await f.api.refreshUsage();
  assert.equal(lastQuery().end, Date.parse(until) - 1);
});

test("custom inputs validate whole hours, missing values and both future bounds", async t => {
  const today = "2025-06-14";
  const tomorrow = "2025-06-15";
  t.mock.timers.enable({ apis: ["Date"], now: Date.parse(today + "T10:16") });
  const f = await customHourControls();
  assert.equal(f.el("#usage-range-start").max, today + "T23:00");
  assert.equal(f.el("#usage-range-end").max, tomorrow + "T00:00");
  for (const [start, end, invalid, message] of [
    ["", today + "T09:00", "#usage-range-start", /日期与时间/],
    [today + "T09:00", "", "#usage-range-end", /日期与时间/],
    [today + "T09:30", today + "T10:00", "#usage-range-start", /请选择整点/],
    [today + "T09:00", today + "T10:15", "#usage-range-end", /请选择整点/],
    [today + "T00:00", tomorrow + "T01:00", "#usage-range-end", /明天 00:00/],
    [tomorrow + "T00:00", today + "T00:00", "#usage-range-start", /不能晚于今天/],
    [today + "T09:00", today + "T09:00", "#usage-range-end", /相同/],
    [today + "T12:00", today + "T13:00", "#usage-range-start", /已经开始/],
  ]) {
    applyHours(f, start, end);
    await tick();
    assert.equal(f.el(invalid).getAttribute("aria-invalid"), "true");
    assert.match(f.el(invalid).validationMessage, message);
    assert.equal(f.calls.length, 0);
  }
  applyHours(f, today + "T00:00", tomorrow + "T00:00");
  await tick();
  const query = f.calls.findLast(call => call.cmd === "cursor_usage_fetch").args;
  assert.equal(query.end, Date.now());
  assert.equal(f.el("#usage-range-end").value, tomorrow + "T00:00");
  assert.equal(f.el("#usage-range-start").hasAttribute("aria-invalid"), false);
  assert.equal(f.el("#usage-range-end").hasAttribute("aria-invalid"), false);
});

test("Enter applies a reversed range, and returning to Custom restores the last query", async () => {
  const f = await customHourControls();
  const start = f.el("#usage-range-start"), end = f.el("#usage-range-end");
  const nav = f.el("#usage-range-nav"), custom = f.el("#usage-range-custom");
  const from = "2025-02-06T22:00", until = "2025-02-07T00:00";
  assert.equal(custom.hidden, false);
  assert.equal(nav.hidden, true);
  for (const field of [start, end]) {
    assert.equal(field.getAttribute("type"), "datetime-local");
    assert.equal(field.getAttribute("step"), "3600");
  }
  start.value = until;
  end.value = from;
  const Event = end.ownerDocument.defaultView.Event;
  end.dispatchEvent(new Event("input", { bubbles: true }));
  assert.equal(f.calls.length, 0);
  end.dispatchEvent(Object.assign(new Event("keydown", { bubbles: true }), { key: "Enter" }));
  await tick();
  const query = f.calls.findLast(call => call.cmd === "cursor_usage_fetch").args;
  assert.equal(query.start, Date.parse(from));
  assert.equal(query.end + 1, Date.parse(until));
  assert.equal(start.value, from);
  assert.equal(end.value, until);
  f.el("#usage-raw").click();
  assert.match(f.hooks.rawBill.rangeText(), /2月7日 00:00/);

  end.value = "2025-02-07T06:00";
  for (const mode of ["day", "week", "month", "all"]) {
    f.el(`[data-period="${mode}"]`).click();
    assert.equal(custom.hidden, true);
    assert.equal(nav.hidden, mode === "all");
    if (mode !== "all") {
      const label = f.el("#usage-range-label").textContent;
      f.el("#usage-range-prev").click();
      assert.notEqual(f.el("#usage-range-label").textContent, label);
      f.el("#usage-range-next").click();
      assert.equal(f.el("#usage-range-label").textContent, label);
    }
  }
  f.el('[data-period="custom"]').click();
  assert.equal(custom.hidden, false);
  assert.equal(nav.hidden, true);
  assert.equal(start.value, from);
  assert.equal(end.value, until);
  await tick();
});

test("the calendar and hour grid edit drafts and restrict the last selectable day", async t => {
  t.mock.timers.enable({ apis: ["Date"], now: Date.parse("2025-06-14T10:16") });
  const f = await customHourControls();
  const start = f.el("#usage-range-start"), end = f.el("#usage-range-end");
  const picker = f.el("#usage-range-picker");
  start.nextElementSibling.click();
  assert.equal(picker.hidden, false);
  assert.equal(picker.querySelectorAll("[data-hour]").length, 24);
  assert.equal(picker.querySelector('[data-day="2025-06-15"]').disabled, true);
  picker.querySelector('[data-day="2025-06-14"]').click();
  assert.equal(picker.querySelector('[data-hour="11"]').disabled, true);
  picker.querySelector('[data-hour="9"]').click();
  assert.equal(start.value, "2025-06-14T09:00");
  assert.equal(picker.hidden, true);
  end.nextElementSibling.click();
  picker.querySelector('[data-day="2025-06-15"]').click();
  assert.deepEqual([...picker.querySelectorAll("[data-hour]")].filter(b => !b.disabled).map(b => b.dataset.hour), ["0"]);
  picker.querySelector('[data-hour="0"]').click();
  assert.equal(end.value, "2025-06-15T00:00");
  assert.equal(f.calls.length, 0);
  f.el("#usage-range-apply").click();
  await tick();
  const query = f.calls.findLast(call => call.cmd === "cursor_usage_fetch").args;
  assert.equal(query.start, Date.parse(start.value));
  assert.equal(query.end, Date.now());
});

test("keyboard month navigation keeps the edit until a day is chosen, Escape closes the picker", async () => {
  const f = await customHourControls();
  const start = f.el("#usage-range-start"), trigger = start.nextElementSibling, picker = f.el("#usage-range-picker");
  const key = (target, key, options = {}) => target.dispatchEvent(Object.assign(
    new start.ownerDocument.defaultView.Event("keydown", { bubbles: true, cancelable: true }), { key, ...options }));
  start.value = "2024-02-29T09:00";
  key(start, "ArrowDown", { altKey: true });
  assert.equal(trigger.getAttribute("aria-expanded"), "true");
  const cursor = () => picker.querySelector('[data-day][tabindex="0"]');
  assert.equal(cursor().dataset.day, "2024-02-29");
  key(cursor(), "PageDown");
  assert.equal(cursor().dataset.day, "2024-03-29");
  key(cursor(), "Home");
  assert.equal(cursor().dataset.day, "2024-03-25");
  assert.equal(start.value, "2024-02-29T09:00");
  key(cursor(), "Escape");
  assert.equal(picker.hidden, true);
  assert.equal(trigger.getAttribute("aria-expanded"), "false");
  assert.equal(f.calls.length, 0);
});

test("Current hour reads the local clock on click and edits only the open endpoint", async t => {
  useTimeZone(t, "Asia/Kathmandu");
  t.mock.timers.enable({ apis: ["Date"], now: Date.parse("2025-06-13T23:59") });
  const f = await customHourControls();
  const start = f.el("#usage-range-start"), end = f.el("#usage-range-end");
  const picker = f.el("#usage-range-picker"), now = picker.querySelector('[data-action="current-hour"]');
  const originalEnd = end.value;
  start.nextElementSibling.click();
  t.mock.timers.setTime(Date.parse("2025-06-14T00:04"));
  now.click();
  assert.equal(start.value, "2025-06-14T00:00");
  assert.equal(end.value, originalEnd);
  assert.equal(picker.hidden, true);
  end.nextElementSibling.click();
  t.mock.timers.setTime(Date.parse("2025-06-14T16:37:59.700"));
  now.click();
  assert.equal(start.value, "2025-06-14T00:00");
  assert.equal(end.value, "2025-06-14T16:00");
  assert.equal(picker.hidden, true);
  assert.equal(f.calls.length, 0);
  f.el("#usage-range-apply").click();
  await tick();
  const query = f.calls.findLast(call => call.cmd === "cursor_usage_fetch").args;
  assert.equal(query.start, Date.parse(start.value));
  assert.equal(query.end + 1, Date.parse(end.value));
});

test("Current hour uses the preceding valid hour during a half-hour DST jump", async t => {
  useTimeZone(t, "Australia/Lord_Howe");
  t.mock.timers.enable({ apis: ["Date"], now: Date.parse("2025-10-05T02:45") });
  const f = await customHourControls();
  const start = f.el("#usage-range-start");
  start.nextElementSibling.click();
  f.el('[data-action="current-hour"]').click();
  assert.equal(start.value, "2025-10-05T01:00");
  assert.equal(f.calls.length, 0);
});

test("full-day presets fill both fields across a skipped midnight without issuing a query", async t => {
  useTimeZone(t, "America/Sao_Paulo");
  t.mock.timers.enable({ apis: ["Date"], now: Date.parse("2018-11-03T10:16") });
  const f = await customHourControls();
  const start = f.el("#usage-range-start"), end = f.el("#usage-range-end");
  for (const [offset, from, until] of [
    ["-1", "2018-11-02T00:00", "2018-11-03T00:00"],
    ["0", "2018-11-03T00:00", "2018-11-04T01:00"],
  ]) {
    end.nextElementSibling.click();
    f.el(`[data-day-offset="${offset}"]`).click();
    assert.equal(start.value, from);
    assert.equal(end.value, until);
    assert.equal(f.el("#usage-range-picker").hidden, true);
    assert.equal(f.calls.length, 0);
  }
  assert.equal(end.max, "2018-11-04T01:00");
});

test("the two occurrences of New York's repeated hour are both included", async t => {
  useTimeZone(t, "America/New_York");
  const f = await customHourControls();
  applyHours(f, "2025-11-02T01:00", "2025-11-02T02:00");
  await tick();
  const { start, end } = f.calls.findLast(call => call.cmd === "cursor_usage_fetch").args;
  assert.equal(start, Date.parse("2025-11-02T01:00-04:00"));
  assert.equal(end + 1, Date.parse("2025-11-02T02:00-05:00"));
});

for (const [zone, day, from, elapsedMinutes] of [
  ["Australia/Lord_Howe", "2025-10-05", "01:00", 90],
  ["Antarctica/Troll", "2025-03-30", "00:00", 60],
]) {
  test(`datetime inputs reject a missing local hour at either endpoint in ${zone}`, async t => {
    useTimeZone(t, zone);
    const f = await customHourControls();
    for (const [start, end, field] of [["02:00", "03:00", "#usage-range-start"], [from, "02:00", "#usage-range-end"]]) {
      applyHours(f, day + "T" + start, day + "T" + end);
      assert.equal(f.el(field).getAttribute("aria-invalid"), "true");
      assert.match(f.el(field).validationMessage, /整点/);
      assert.equal(f.calls.length, 0);
    }
    applyHours(f, day + "T" + from, day + "T03:00");
    await tick();
    const { start, end } = f.calls.findLast(call => call.cmd === "cursor_usage_fetch").args;
    assert.equal(end + 1 - start, elapsedMinutes * 60_000);
    assert.equal(f.el("#usage-range-end").hasAttribute("aria-invalid"), false);
  });
}

test("custom hours reach each source with the same cutoff and crop the trend axis", async () => {
  const f = await fixture([account("cur", "cursor", "pro"), account("oc", "opencode", "go")], { charts: true });
  f.api.choose([]);
  const start = "2025-02-06T22:00";
  const cases = [
    ["2025-02-07T01:00", 3, "2/6 22:00", "2/7 00:00"],
    ["2025-02-08T22:00", 48, "2/6 22:00", "2/8 21:00"],
    ["2025-02-08T23:00", 3, "2025-02-06", "2025-02-08"],
  ];
  for (const [until, count, first, last] of cases) {
    f.api.setCustomRange(start, until);
    f.calls.length = 0;
    await f.api.loadView(true);
    const chart = f.charts.get("chart-daily");
    assert.equal(chart.data.labels.length, count);
    assert.equal(chart.data.labels[0], first);
    assert.equal(chart.data.labels.at(-1), last);
    const calls = new Map(f.calls.map(({ cmd, args }) => [cmd, args]));
    for (const cmd of ["cursor_usage_fetch", "opencode_usage_fetch"]) {
      assert.equal(calls.get(cmd).start, Date.parse(start));
      assert.equal(calls.get(cmd).end, Date.parse(until) - 1);
    }
    for (const cmd of ["codex_scan_sessions", "claude_scan_sessions"]) {
      assert.equal(calls.get(cmd).sinceMs, Date.parse(start));
      assert.equal(calls.get(cmd).untilMs, Date.parse(until));
      assert.equal(calls.get(cmd).requireTimestamp, true);
    }
  }
});

test("opening a cached bill uses its query cutoff and keeps the displayed time range", async () => {
  const cursor = account("cur", "cursor", "pro");
  const f = await fixture([cursor]);
  const now = new Date();
  const start = new Date(now).setHours(now.getHours() - 2, 0, 0, 0);
  const until = new Date(now).setHours(now.getHours() + 1, 0, 0, 0);
  const cutoff = now.getTime() - 300_000;
  f.api.choose([cursor.id]);
  f.api.setCustomRange(start, until);
  await f.usageData.fetchCursorAggregate(cursor, f.usageData.usageRangeKey(start, until), { start, end: cutoff });
  f.el("#usage-raw").click();
  assert.equal(f.hooks.rawBill.start, start);
  assert.equal(f.hooks.rawBill.end, cutoff);
  const label = f.hooks.rawBill.rangeText();
  f.api.choose([cursor.id], "day");
  assert.equal(f.hooks.rawBill.rangeText(), label);
});

test("all ranges show monthly fees and ratios with a uniform table format", async () => {
  const accounts = [account("g", "codex", "pro"), account("o", "opencode", "go"),
    account("c", "cursor", null, { membershipType: "free" }), account("a", "claude", "unknown")];
  const f = await fixture(accounts);
  f.api.seed([["o", { agg: scan(10).aggregate }], ["c", { agg: scan(0).aggregate }],
    ["local", { scan: scan(200) }], ["local-claude", { scan: scan(0) }]]);
  for (const mode of ["day", "week", "month", "all", "custom"]) {
    f.api.choose([], mode);
    if (mode === "custom") f.api.setCustomRange("2026-11-09T00:00", "2026-11-11T00:00");
    f.api.renderOverviewTable(); f.api.renderOverviewMerged();
    assert.equal(f.el("#card-plan").hidden, false);
    assert.equal(f.el("#sum-plan").textContent, "$210 · 1.0×");
    assert.deepEqual(f.rows().slice(0, -1).map(row => row[3]).sort(), ["$0/月", "$10/月", "$200/月", "—"].sort());
    assert.equal(f.rows().at(-1)[6], "1.0×");
    assert.equal(f.el("#usage-overview-body").closest("table").querySelectorAll("th")[3].textContent, "套餐月费");
  }
});

test("OpenCode usage names follow the account note and update charts without rescanning", async () => {
  const original = { ...account("o", "opencode", "go", { name: "Personal", workspaceName: "Personal", email: "a@example.invalid" }),
    note: "a@example.invalid", noteAuto: true };
  const f = await fixture([original], { charts: true });
  f.api.choose(["o"]); f.api.renderCursorAccount(original, scan(10).aggregate, Date.now());
  assert.doesNotMatch(f.el("#usage-sources").textContent, /Personal/);
  assert.equal(f.el("#usage-sources").querySelector(".chip-sub"), null);
  assert.deepEqual(Array.from(f.charts.get("chart-sources").data.labels), ["a@example.invalid"]);
  f.calls.length = 0;
  f.change([{ ...original, note: "工作账户", noteAuto: false }]);
  assert.match(f.el("#usage-sources").textContent, /工作账户/);
  assert.match(f.el("#usage-meta").textContent, /工作账户/);
  assert.deepEqual(Array.from(f.charts.get("chart-sources").data.labels), ["工作账户"]);
  assert.equal(f.calls.filter(call => /usage_query|scan_sessions|usage_fetch/.test(call.cmd)).length, 0);
  f.change([{ ...original, note: "" }]);
  assert.deepEqual(Array.from(f.charts.get("chart-sources").data.labels), ["a@example.invalid"]);
});

function usageTokens(tokens) {
  const agg = scan(tokens).aggregate;
  return { ...agg, totalTokens: tokens, models: [{ ...agg.models[0], totalTokens: tokens, inputTokens: tokens }] };
}

test("device chips filter charts and bills, preserve other sources and follow device list changes", async () => {
  const a = "12345678a".padEnd(32, "0"), b = "12345678b".padEnd(32, "0");
  const devices = [{ deviceId: a, name: "Desk", local: true }, { deviceId: b, name: "Desk", local: false }];
  const cursor = { ...account("job", "cursor", "pro"), note: "Work", noteAuto: false };
  const f = await fixture([cursor, account("gpt", "codex", "plus")], { charts: true, devices });
  f.hooks.cursorUsage.set("job", usageTokens(10));
  f.hooks.scans.set("local", (ids = []) => {
    const parts = ids.length === 1 ? [[ids[0], ids[0] === a ? 150 : 250]] : [[a, 100], [b, 200], [null, 50]];
    return { ...scan(), aggregate: usageTokens(parts.reduce((sum, [, n]) => sum + n, 0)),
      deviceBreakdown: parts.map(([deviceId, n]) => ({ deviceId, ...usageTokens(n) })) };
  });
  f.api.choose();
  const chips = () => [...f.el("#usage-sources").children];
  const chip = label => chips().find(btn => btn.textContent.includes(label));
  const click = async label => { assert.ok(chip(label), label); chip(label).click(); await tick(); };
  const pressed = label => chip(label).getAttribute("aria-pressed");
  await click("12345678a");
  assert.match(chip("12345678a").textContent, /本机/);
  assert.equal(f.el("#sum-tokens").textContent, "150");
  assert.equal(f.el("#usage-codex-clear").hidden, false);
  f.el("#usage-codex-clear").click();
  assert.match(f.hooks.confirmation.body, /Desk · 12345678a/);
  await click("12345678b");
  assert.equal(f.el("#sum-tokens").textContent, "350");
  assert.equal(f.el("#usage-codex-clear").hidden, true);
  assert.deepEqual(Array.from(f.charts.get("chart-sources").data.datasets[0].data), [200, 100, 50]);
  assert.deepEqual(Array.from(f.charts.get("chart-daily").data.datasets, d => d.label),
    Array.from(f.charts.get("chart-sources").data.labels));
  assert.deepEqual(f.rows().map(row => row[4]), ["200", "100", "50", "350"]);
  assert.match(f.rows()[2][0], /多设备共有/);
  assert.equal(f.rows().at(-1)[3], "$20/月");
  await click("Work");
  assert.equal(f.el("#sum-tokens").textContent, "360");
  await click("全部设备");
  assert.equal(pressed("Work"), "true");
  assert.equal(pressed("12345678a"), "false");
  await click("12345678b");
  assert.equal(pressed("全部设备"), "false");
  assert.equal(f.el("#sum-tokens").textContent, "260");
  f.hooks.devices = [devices[0], { ...devices[1], name: "Laptop" }, { deviceId: "c".repeat(32), name: "Studio" }];
  f.dispatch("codex-usage-view-changed", { reason: "sync" }); await tick();
  assert.equal(pressed("Laptop"), "true");
  assert.equal(pressed("Studio"), "false");
  assert.match(f.rows()[0][0], /Laptop/);
  assert.equal(f.rows().some(row => row[0].includes("多设备共有")), false);
  await click("全部总览");
  assert.equal(pressed("全部总览"), "true");
  assert.ok(chips().every(btn => btn === chip("全部总览") || btn.getAttribute("aria-pressed") === "false"));
  await click("Work");
  await click("Laptop");
  f.hooks.devices = [devices[0]];
  f.dispatch("codex-usage-view-changed", { reason: "config" }); await tick();
  assert.equal(chip("Laptop"), undefined);
  assert.equal(pressed("Work"), "true");
  assert.equal(f.el("#sum-tokens").textContent, "10");
});

test("a local-only installation shows its device even in an empty date range", async () => {
  const id = "a".repeat(32);
  const f = await fixture([], { charts: true, devices: [{ deviceId: id, name: "Desk", local: true }] });
  f.hooks.scans.set("local", { ...scan(0), aggregate: usageTokens(0), deviceBreakdown: [] });
  f.api.choose();
  const chips = [...f.el("#usage-sources").children];
  assert.equal(chips.filter(btn => btn.querySelector(".kind-codex")).length, 2);
  chips.find(btn => btn.title === "本机 · Desk").click(); await tick();
  assert.deepEqual(Array.from(f.calls.find(call => call.cmd === "codex_scan_sessions").args.deviceIds), [id]);
  assert.equal(f.el("#usage-codex-clear").hidden, false);
  assert.deepEqual(f.rows().map(row => row[4]), ["0", "0"]);
  assert.match(f.rows()[0][0], /本机 · Desk/);
  assert.equal(f.rows().some(row => row[0].includes("多设备共有")), false);
});

test("source composition uses aggregate tokens, keeps same-name accounts distinct and includes shared and archived sources", async () => {
  const accounts = ["one", "two"].map(id => ({ ...account(id, "cursor", null, { membershipType: "pro" }), note: "same", noteAuto: false }));
  const f = await fixture(accounts, { charts: true });
  f.api.choose();
  f.api.seed([["one", { agg: usageTokens(100) }], ["two", { agg: usageTokens(200) }],
    ["local", { scan: { ...scan(), aggregate: usageTokens(300) } }],
    ["local-claude", { scan: { ...scan(), aggregate: usageTokens(400) } }],
    ["archived", { agg: usageTokens(50), state: "error", error: "cached" }]], [{ accountId: "archived", note: "saved" }]);
  f.api.renderOverviewMerged();
  const chart = f.charts.get("chart-sources");
  assert.deepEqual(Array.from(chart.data.datasets[0].data), [400, 300, 200, 100, 50]);
  assert.equal(chart.data.labels.filter(label => label === "same").length, 2);
  assert.ok(chart.data.labels.some(label => label.includes("已删除")));
  assert.equal(f.el("#sum-tokens").textContent, "1050");
  assert.equal(f.el("#legend-sources").children.length, 5);
  f.el("#legend-sources").firstElementChild.click();
  assert.equal(chart.getDataVisibility(0), false);
  assert.equal(f.el("#legend-sources").firstElementChild.classList.contains("slice-hidden"), true);
  f.el("#legend-sources").firstElementChild.click();
  assert.equal(chart.getDataVisibility(0), true);
});

test("source chart handles Top 8, single and empty sources, and participates in theme, resize and cleanup", async () => {
  const accounts = Array.from({ length: 10 }, (_, i) => ({ ...account(`a${i}`, "cursor", null), note: `account-${i}`, noteAuto: false }));
  const f = await fixture(accounts, { charts: true });
  f.api.choose(accounts.map(account => account.id));
  f.api.seed(accounts.map((account, i) => [account.id, { agg: usageTokens(i + 1) }]));
  f.api.renderOverviewMerged();
  const chart = f.charts.get("chart-sources");
  assert.equal(chart.data.labels.length, 9);
  assert.equal(chart.data.labels.at(-1), "其他");
  assert.equal(chart.data.datasets[0].data.at(-1), 3);
  assert.equal(chart.data.datasets[0].data.reduce((total, n) => total + n, 0), 55);
  f.api.choose(["a0"]); f.api.renderCursorAccount(accounts[0], usageTokens(40), Date.now());
  assert.equal(f.charts.get("chart-sources"), chart);
  const tooltip = chart.options.plugins.tooltip.callbacks.label({ chart, dataset: chart.data.datasets[0], parsed: 40, label: "account-0" });
  assert.match(tooltip, /100%/);
  f.hooks.theme = "#abcdef"; f.dispatch("themechange");
  assert.equal(chart.data.datasets[0].borderColor, "#abcdef");
  f.el("#usage-panel").hidden = false;
  f.api.scheduleUsageChartResize(); f.flushFrames();
  assert.ok(chart.resizes > 0);
  f.api.renderCursorAccount(accounts[0], { ...usageTokens(0), models: [] }, Date.now());
  assert.equal(chart.data.datasets[0].data.length, 0);
  assert.equal(f.el("#legend-sources").children.length, 0);
  f.api.destroyUsageCharts();
  assert.equal(chart.destroyed, true);
  assert.equal(f.charts.size, 0);
});
