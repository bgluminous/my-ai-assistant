import { locale, translate } from "./i18n.js";
import { firstLocalHour, hourLabel, localHourValue, parseLocalHour, initUsageRangePicker } from "./usage_range_picker.js";
import {
  el,
  invoke,
  listen,
  fmtInt,
  fmtTokens,
  fmtUsd,
  compactTokens,
  fmtShare,
  colorFor,
  hexAlpha,
  chartAnimMs,
  setChartHoverHit,
  bindChartHoverLeave,
  pieSliceLabelsPlugin,
  resetError,
  toast,
  dismissToast,
  escapeHtml,
  kindLabel,
  tickDate,
  topSlices,
  iconAction,
} from "./shared.js";
import {
  getCachedAgg as cacheGetAgg,
  getCachedScan as cacheGetScan,
  getCachedClaudeScan as cacheGetClaudeScan,
  modelOutputSpeeds,
  mergeOpenCodePerformance,
  fetchCursorAggregate,
  fetchArchivedAggregate,
  listDeletedUsage,
  removeDeletedUsage,
  updateDeletedUsageAccount,
  setDeletedUsageMembership,
  fetchCodexScan,
  syncCodexUsage,
  fetchClaudeScan,
  purgeAccountCache,
  purgeMissingAccounts,
  setUsageCacheTtlMs,
  DEFAULT_USAGE_TTL_MS,
  USAGE_CACHE_PREFIX,
  CODEX_SCAN_CACHE_PREFIX,
  USAGE_CACHE_EVENT,
  USAGE_CACHE_ORIGIN,
  USAGE_LOCAL_CLEARED_EVENT,
  USAGE_PRICING_CHANGED_EVENT,
  OPENCODE_CHECK_EVENT,
  CODEX_USAGE_CHANGED_EVENT,
  forgetUsageCacheFromEvent,
  usageRangeKey,
  dayStartMs,
  localYmd,
  addLocalDays,
  parseYmd,
} from "./usage_data.js";
import {
  getAccounts,
  onAccountsChanged,
  onSharedUsageRefresh,
  refreshAccounts,
  getRefreshIntervalMinutes,
  confirmDialog,
  editDeletedAccountDialog,
  selectDialog,
} from "./accounts.js";
import { membershipLabel, planMonthlyUsd, accountPlanInfo, accountsPlanMonthlyUsd, cursorPlanChoices, relativeFromUnixSeconds, cursorIdentity } from "./account_format.js";
import { generateCursorSnapshot } from "./snapshot.js";
import { openRawEvents } from "./raw_events.js";
import { syncError } from "./usage_sync.js";

// 用量统计：Cursor 账单数据源自「账户管理」中保存的 Cursor 账户，自动拉取，无需手动输入。
// Codex / Claude 账户不在本页展示（额度信息见「账户管理」）；它们的账单只能来自本地会话日志，
// 分别由本地扫描（CODEX_HOME / CLAUDE_CONFIG_DIR）折算，在总览中作为独立来源行参与合并。
// 统计对象为多选（点击 chip 切换选中 / 取消，「全部总览」= 全选）：
// - 全部总览：各 Cursor 账户 + 已删除账户保留数据 + 本地 Codex + 本地 Claude 合并；
// - 单选一项：专属视图——单个 Cursor 账户（可生成快照）/ 本地 Codex 或 Claude 用量分析（带目录
//   输入与重新扫描）/「已删除」（全部已删除账户合并）；
// - 选中两项及以上：所选来源的合并视图，结构与全部总览相同（卡片 / 图表 / 明细 + 各来源账单表）。
// 时间范围支持日 / 周 / 月翻页、全部用量，或自定义起止整点。
// 默认「日」= 今天。完整自然日与托盘共用缓存，自定义的部分日期按起止时刻单独缓存。
// 不超过 48 小时的区间按小时柱图（后端按区间内日期给出 hourly），
// 其余按日柱图，周 / 月按完整日历区间列轴（未到的日子留空）。所有柱图横轴统一从左到右由旧到新。
//
// 缓存策略：与托盘总览共用 usage_data.js（内存 + localStorage，缓存键前缀由该模块统一维护）。
// 打开视图时先用缓存（含过期缓存）立即渲染，再在后台拉取最新数据原地刷新（stale-while-revalidate）。
// Cursor 账户的数据源是后端按账户维护的本地用量事件库：各跨度都由后端从事件库切片，事件库在
// 有效期内只切片不联网（切换跨度不再联网），过期才增量同步；「刷新」按钮强制全量重拉。
//
// 已删除账户：删除 Cursor 账户时勾选「保留统计数据」，其事件库会带账户展示信息留在本机。
// 总览把它们当作独立来源（标「已删除」）计入合计与合并图表，只在所选跨度内有用量时出现；
// 行内提供「删除统计数据」彻底清理。有记录时筛选末尾多一个「已删除」chip（键 DELETED_SELECTION），
// 作为一个整体项参与选择：单选即全部已删除账户的合并用量与逐账户账单表；托盘总览不计入。
//
// 刷新模型——只有两类入口会真正重新统计，其余一律只从缓存重绘：
// 1. 看数据：进入本页 / 切换数据源或跨度 / 再点当前 chip。结果区展示的正是当前视图且未过期
//    则什么都不做；否则重新加载当前视图，各来源缓存在有效期内直接命中，过期的才走网络。
//    「刷新」与本地「扫描」按钮是强制版（忽略缓存）。
// 2. 统一刷新：任何入口（账户页 / 托盘 / 本页「刷新」/ accounts.js 的定时刷新）刷新账户状态后，
//    本页检测「刚刷新过的账户」，后台按当前跨度强制预取其用量写入共享缓存；预取完成或托盘
//    写入缓存后，本页只用缓存原地重绘当前视图（rerenderFromCache），不会顺带重新统计其它来源。
//    定时刷新只有 accounts.js 一个定时器，本页不再自带定时器（同一间隔两条链会重复拉取）。

const DEFAULT_TTL_MS = DEFAULT_USAGE_TTL_MS; // 未开启定时刷新时的结果缓存有效期
const HOUR_MS = 3_600_000;
const OVERVIEW_CONCURRENCY = 2;
// 账户刷新触发的用量预取：缓存比这更新鲜就跳过（防与刚完成的拉取重复走网络）
const PREFETCH_MIN_AGE_MS = 60_000;

// 筛选项可多选。空集为全部总览，仅选 GPT 设备时共用一份按设备集合查询的 GPT 视图。
const selectedKeys = new Set();
let selection = "all";
// 时间范围：period 为周期类型，anchor 为周期内任意一天（本地 0 点），日 / 周 / 月由它定位当前区间，
// 自定义区间按本地日历整点保存，起点含、终点不含。实际查询截止时间逐次计算。
let period = "day"; // "day" | "week" | "month" | "all" | "custom"
let anchor = new Date(dayStartMs(0));
let customHours = null;
let closeRangePicker;
let loadSeq = 0; // 加载序号，防止过期的异步结果覆盖新视图
let loading = false;
let panelVisible = false;
let renderedFor = ""; // 结果区当前展示的 selection+range（隐藏时为空）
let renderedAt = 0; // 结果区数据的获取时间（显示「更新于」与缓存标记）
let lastAttemptAt = 0; // 最近一次完整加载的完成时间（新鲜度门控；失败来源不再把整页永久拖成过期）
let usageInterval = 0; // 定时刷新间隔（分钟，0 = 关闭），与账户状态刷新共用；本页只用它推导缓存有效期
let accountIdsSig = "";
let accountPlansSig = "";
let plansDirty = false; // 套餐或名称变化不改变用量缓存时间，但必须重绘月费、倍数和图例
const overviewResults = new Map(); // accountId -> { state, agg?, error? }
let deletedRecords = []; // 已删除账户保留的统计数据记录（后端 cursor_usage_deleted_list）
let deletedDirty = true; // 账户增删后置脏，下次总览加载时重新拉取已删除记录列表
let deletedListSeq = 0;
// accountId -> { at: lastRefreshAt, token }：检测「刚刷新过」（触发用量预取）与「凭据刚更换」（作废旧缓存）
const seenAccounts = new Map();
let seenInitialized = false; // 首批账户快照只登记不预取（启动时账户数据来自磁盘，并非刚刷新）
let rerenderTimer = null; // 预取完成 / 对端缓存写入后的重渲染合并计时器
let cacheDirty = false; // 页面隐藏期间共享缓存有过更新，下次显示先从缓存重绘

/* ---------- 图表主题 ---------- */

let tokenChart = null; // 各模型 Token 数量（环形饼图）
let modelChart = null; // 各模型等价费用（环形饼图）
let doughnutChart = null; // Token 构成
let sourceChart = null; // 各账号 / 来源 Token 构成
let dailyChart = null; // 按日 / 按小时柱图
let usageChartResizeFrame = null;

/** 隐藏 / 恢复窗口时可能漏掉尺寸通知；数据 update 不会重新测量画布。
 *  合并触发并等两帧布局落定，只修正尺寸，不重载数据或重建图表。 */
function scheduleUsageChartResize() {
  if (usageChartResizeFrame !== null || ![dailyChart, tokenChart, modelChart, doughnutChart, sourceChart].some(Boolean)) return;
  if (document.hidden || el("#usage-panel").hidden || el("#usage-results").hidden) return;
  usageChartResizeFrame = requestAnimationFrame(() => {
    usageChartResizeFrame = requestAnimationFrame(() => {
      usageChartResizeFrame = null;
      if (document.hidden || el("#usage-panel").hidden || el("#usage-results").hidden) return;
      for (const chart of [dailyChart, tokenChart, modelChart, doughnutChart, sourceChart]) {
        const container = chart?.canvas?.parentElement;
        if (!container) continue;
        const { width, height } = container.getBoundingClientRect();
        if (width <= 0 || height <= 0) continue;
        if (
          Math.abs(chart.width - width) > 1 || Math.abs(chart.height - height) > 1 ||
          chart.currentDevicePixelRatio !== (window.devicePixelRatio || 1)
        ) {
          chart.resize();
        }
      }
    });
  });
}

function cssVar(name) {
  const v = getComputedStyle(document.documentElement).getPropertyValue(name).trim();
  return v || undefined;
}
function chartTheme() {
  return {
    tick: cssVar("--chart-tick"),
    tickStrong: cssVar("--chart-tick-strong"),
    grid: cssVar("--chart-grid"),
    border: cssVar("--chart-border"),
  };
}
function applyChartTheme() {
  const t = chartTheme();
  // 环形图的图例是 HTML（跟随 CSS 变量换色），这里只需换扇区分隔色
  for (const chart of [tokenChart, modelChart, doughnutChart, sourceChart]) {
    if (!chart) continue;
    chart.data.datasets[0].borderColor = t.border;
    chart.update("none");
  }
  if (dailyChart) {
    dailyChart.options.scales.x.ticks.color = t.tick;
    dailyChart.options.scales.y.ticks.color = t.tickStrong;
    dailyChart.options.scales.y.grid.color = t.grid;
    dailyChart.options.plugins.legend.labels.color = t.tickStrong;
    dailyChart.$todayBandColor = todayBandColor();
    dailyChart.update("none");
  }
}
window.addEventListener("themechange", applyChartTheme);

/* ---------- 小工具 ---------- */

function setStatus(kind, text) {
  toast(kind, text, { key: "usage" });
}
function clearStatus() {
  dismissToast("usage");
}

const PERIODS = ["day", "week", "month", "all", "custom"];
const calendarDate = (date) => date.toLocaleDateString(locale(), { year: "numeric", month: "short", day: "numeric" });
const weekdayDate = (date) => date.toLocaleDateString(locale(), { year: "numeric", month: "short", day: "numeric", weekday: "short" });

// 两个本地扫描来源（本地 Codex / Claude Code 会话日志）的全部差异点：总览行、图例、
// 类型标签、单来源视图的表单元素与缓存 / 拉取入口，其余逻辑按此配置驱动一份实现。
const LOCAL_SOURCES = {
  local: {
    tag: "codex",
    get label() { return translate("usage.chatgptUsageAnalysis"); },
    get title() { return translate("usage.chatgptUsageAnalysis"); },
    mergedName: "ChatGPT",
    get emptyText() { return translate("usage.noGptUsageRecordsInThisRange"); },
    form: "#usage-local-form",
    homeInput: "#usage-codex-home",
    scanBtn: "#usage-codex-scan",
    cachePrefix: CODEX_SCAN_CACHE_PREFIX,
    getCached: cacheGetScan,
    fetch: fetchCodexScan,
  },
  "local-claude": {
    tag: "claude",
    get label() { return translate("usage.localClaudeAnalysis"); },
    get title() { return translate("usage.localClaudeUsageAnalysis"); },
    get mergedName() { return translate("trayPanel.localClaude"); },
    get emptyText() { return translate("usage.noUsageFoundInLocalClaudeCode"); },
    form: "#usage-claude-form",
    homeInput: "#usage-claude-home",
    scanBtn: "#usage-claude-scan",
    cachePrefix: "cscan:",
    getCached: cacheGetClaudeScan,
    fetch: fetchClaudeScan,
  },
};
const LOCAL_KEYS = Object.keys(LOCAL_SOURCES);
// 「已删除」chip 的键：全部已删除账户保留的数据作为一个整体项参与选择
const DELETED_SELECTION = "deleted";
// 多种来源组合使用合并视图。仅勾选不同 GPT 设备时共用 GPT 视图。
const MULTI_SELECTION = "multi";
const DEVICE_PREFIX = "device:";
const isDeviceKey = (key) => key.startsWith(DEVICE_PREFIX);

function selectedDeviceIds() {
  return [...selectedKeys].filter(isDeviceKey).map((key) => key.slice(DEVICE_PREFIX.length)).sort();
}

function isLocalSelection(value = selection) {
  return Object.prototype.hasOwnProperty.call(LOCAL_SOURCES, value);
}
function isDeletedSelection(value = selection) {
  return value === DELETED_SELECTION;
}
function isMultiSelection(value = selection) {
  return value === MULTI_SELECTION;
}
/** 合并视图（全部总览 / 多选 / 已删除）：结果区为多来源合并，下方带「各来源账单」表。 */
function isMergedView() {
  return selection === "all" || isMultiSelection() || isDeletedSelection();
}
/** 由 selectedKeys 推导 selection。 */
function syncSelection() {
  if (!selectedKeys.size) selection = "all";
  else if ([...selectedKeys].every(isDeviceKey)) selection = "local";
  else if (selectedKeys.size === 1) selection = [...selectedKeys][0];
  else selection = MULTI_SELECTION;
}
/**
 * 当前视图参与合并的来源：全部总览取全部；多选按 selectedKeys 过滤；
 * 「已删除」单选只含已删除账户，GPT 设备共享一个存档查询。
 */
function activeSources() {
  const all = selection === "all";
  return {
    cursorAccounts: getAccounts().filter((a) => (a.kind === "cursor" || a.kind === "opencode") && (all || selectedKeys.has(a.id))),
    localKeys: LOCAL_KEYS.filter((key) => all || selectedKeys.has(key) || (key === "local" && selectedDeviceIds().length > 0)),
    includeDeleted: all || selectedKeys.has(DELETED_SELECTION),
  };
}
/** 本地来源表单里填写的会话目录（已 trim，空串表示用默认目录）。 */
function localHomeRaw(key) {
  if (key === "local") return ""; // GPT 采集目录由后端持久化，主窗口与托盘共用。
  return el(LOCAL_SOURCES[key].homeInput).value.trim();
}

let codexDeviceListSeq = 0;
let codexDevices = null;

function indexCodexDevices(devices) {
  const byName = new Map();
  for (const device of devices) {
    if (!byName.has(device.name)) byName.set(device.name, []);
    byName.get(device.name).push(device.deviceId);
  }
  return new Map(devices.map((device) => {
    const ids = byName.get(device.name);
    let shortId = "";
    if (ids.length > 1) {
      let length = 8;
      const others = ids.filter((id) => id !== device.deviceId);
      while (length < device.deviceId.length && others.some((id) => id.startsWith(device.deviceId.slice(0, length)))) length++;
      shortId = device.deviceId.slice(0, length);
    }
    return [device.deviceId, { ...device, shortId }];
  }));
}

function deviceName(device) {
  return (device.local ? translate("usage.thisDevice") : "") + device.name;
}

function deviceLabel(id) {
  if (id == null) return translate("usage.sharedDevices");
  const device = codexDevices?.get(id);
  if (!device) return `MAA-${id.slice(0, 8)}`;
  return [deviceName(device), device.shortId].filter(Boolean).join(" · ");
}

async function refreshCodexDevices() {
  const seq = ++codexDeviceListSeq;
  el("#usage-codex-device-error").hidden = true;
  try {
    const [devices, config] = await Promise.all([invoke("codex_usage_devices"), invoke("codex_usage_sync_get")]);
    if (seq !== codexDeviceListSeq) return true;
    codexDevices = indexCodexDevices(devices);
    el("#usage-codex-home").value = config.sourceHome;
  } catch (error) {
    if (seq !== codexDeviceListSeq) return true;
    const node = el("#usage-codex-device-error");
    node.textContent = translate("usage.couldNotReadDevices", syncError(error));
    node.hidden = false;
  }
  const current = selectionKey();
  rebuildChips();
  if (current !== selectionKey()) {
    applyVisibility();
    if (panelVisible) void loadView(false);
    else {
      loadSeq++;
      loading = false;
      setLoadingHint(false);
    }
    return true;
  }
  return false;
}

/* ---------- 时间范围（周期 + 滑动 / 自定义区间） ---------- */

function isAllPeriod() {
  return period === "all";
}
/** 本地自然日 0 点的 Date（按日历日推算，夏令时切换日也正确）。 */
function dayStart(d) {
  return new Date(d.getFullYear(), d.getMonth(), d.getDate());
}
/** 所在周的周一 0 点。 */
function weekStart(d) {
  const base = dayStart(d);
  const offset = (base.getDay() + 6) % 7; // 周一 = 0
  return addLocalDays(base, -offset);
}
/** 所有有界区间均含 start、不含 until。周 / 月的坐标轴覆盖完整日历周期。 */
function currentRange() {
  if (isAllPeriod()) return null;
  if (period === "custom") {
    return { start: dateAtCalendarHour(customHours.start), until: dateAtCalendarHour(customHours.until) };
  }
  if (period === "day") return { start: anchor, until: addLocalDays(anchor, 1) };
  if (period === "week") {
    const start = weekStart(anchor);
    return { start, until: addLocalDays(start, 7) };
  }
  const start = new Date(anchor.getFullYear(), anchor.getMonth(), 1);
  return { start, until: new Date(anchor.getFullYear(), anchor.getMonth() + 1, 1) };
}
function nextLocalHour(date) {
  const next = new Date(date);
  next.setHours(next.getHours() + 1, 0, 0, 0);
  return next;
}
// 用 UTC 字段保存本地钟面上的整点，避免将所选日期按 UTC 解释。
function calendarHour(date) {
  const clock = new Date(0);
  clock.setUTCFullYear(date.getFullYear(), date.getMonth(), date.getDate());
  return clock.setUTCHours(date.getHours()) / HOUR_MS;
}
function dateAtCalendarHour(hour) {
  for (;; hour++) {
    const clock = new Date(hour * HOUR_MS);
    if (!Number.isFinite(clock.getTime())) return clock;
    // 去掉 Z 后按本地钟面解析。跳时中的边界都顺延到同一个有效整点。
    const local = new Date(clock.toISOString().slice(0, -1));
    if (local.getMinutes() === 0 && calendarHour(local) === hour) return local;
  }
}
function setCustomHours(start, until) {
  customHours = { start: calendarHour(start), until: calendarHour(until) };
}
function isHourlyMode(range = currentRange()) {
  return !!range && range.until - range.start <= 48 * HOUR_MS;
}
/** 后端以本地日期和小时分桶。跳过不存在的小时，回拨时同名小时只显示一次。 */
function hourlySlots(range) {
  const slots = [];
  for (let date = range.start; date < range.until; date = nextLocalHour(date)) {
    slots.push({ ymd: localYmd(date), hour: date.getHours() });
  }
  return slots;
}
function rangeKey() {
  const r = currentRange();
  return r ? usageRangeKey(r.start.getTime(), r.until.getTime()) : "0";
}
/** 本地 Codex / Claude 扫描的缓存键：与 rangeKey 一致，「全部」为 all。 */
function scanKey() {
  return isAllPeriod() ? "all" : rangeKey();
}
/** 事件库和逐笔账单使用毫秒闭区间，进行中的区间只查到当前时刻。 */
function rangeBounds(r = currentRange(), asOf = Date.now()) {
  if (!r) return { start: null, end: null };
  return { start: r.start.getTime(), end: Math.min(r.until.getTime() - 1, asOf) };
}
function fmtMd(d) {
  return d.toLocaleDateString(locale(), { month: "short", day: "numeric" });
}
/** 当前区间的可读名称（工具栏导航与结果区说明共用）。 */
function rangeText(r = currentRange(), mode = period) {
  if (!r) return translate("usage.allTime");
  const todayMs = dayStartMs(0);
  if (mode === "day") {
    const ms = r.start.getTime();
    if (ms === todayMs) return translate("usage.today");
    if (ms === dayStartMs(-1)) return translate("trayPanel.yesterday2");
    return weekdayDate(r.start);
  }
  if (mode === "week") {
    const prefix = weekStart(new Date(todayMs)).getTime() === r.start.getTime() ? translate("usage.thisWeek") : "";
    return `${prefix}${fmtMd(r.start)} – ${fmtMd(addLocalDays(r.until, -1))}`;
  }
  if (mode === "month") {
    const now = new Date(todayMs);
    const current = now.getFullYear() === r.start.getFullYear() && now.getMonth() === r.start.getMonth();
    return (current ? translate("usage.thisMonth") : "") + r.start.toLocaleDateString(locale(), { year: "numeric", month: "long" });
  }
  const endDate = localYmd(r.start) === localYmd(r.until) ? "" : calendarDate(r.until) + " ";
  return `${calendarDate(r.start)} ${hourLabel(r.start.getHours())} – ${endDate}${hourLabel(r.until.getHours())}`;
}
/** 按小时柱图的说明尾巴（结果区 meta 文案）。 */
function hourlyTail() {
  const range = currentRange();
  const now = Date.now();
  const highlight = range.start <= now && now < range.until ? translate("usage.currentHourHighlighted") : "";
  return translate("usage.hourlyDistributionInRange", highlight);
}

/**
 * 本页统一展示身份。OpenCode 沿用账户页备注，避免把工作区名当作用户名优先展示；
 * Cursor 保持既有命名口径。本页独立处理，不改变托盘的展示规则。
 */
function usageIdentity(account) {
  if (account?.kind !== "opencode") return cursorIdentity(account);
  const status = account.status || {};
  const email = String(status.email || "").trim();
  const primary = String(account.note || "").trim() || email
    || String(status.workspaceName || status.name || "").trim() || translate("accounts.unnamedAccount");
  return { primary, email: email && email !== primary ? email : "" };
}

function accountLabel(account) {
  return usageIdentity(account).primary;
}
/** 已删除账户的名称：用删除时保留的展示信息按同一口径推导。 */
function deletedLabel(record) {
  return cursorIdentity({
    note: record.note,
    noteAuto: record.noteAuto !== false,
    status: { name: record.name, email: record.email },
  }).primary;
}
/** 聚合结果在所选跨度内是否有用量（已删除账户无用量时不占总览行）。 */
function hasUsage(agg) {
  return !!agg && (agg.totalTokens > 0 || (Array.isArray(agg.models) && agg.models.length > 0));
}
/** 已删除账户的删除日期（本地 YYYY-MM-DD），总览状态列展示「数据截至」。 */
function fmtDeletedAt(ms) {
  const n = Number(ms);
  return Number.isFinite(n) && n > 0 ? localYmd(new Date(n)) : "—";
}
function currentAccount() {
  return getAccounts().find((a) => a.id === selection) || null;
}
function selectionKey() {
  if (isLocalSelection()) return `${selection}:${scanKey()}:${localHomeRaw(selection)}:${selectedDeviceIds().join(",")}`;
  // 多选：所选集合本身也是视图身份的一部分
  if (isMultiSelection()) return `multi:${[...selectedKeys].sort().join(",")}:${rangeKey()}:${scanKey()}`;
  // 今天的键含日期（today:YYYY-MM-DD），跨零点后自动视为新视图
  return `${selection}:${rangeKey()}`;
}
/**
 * 标记结果区已渲染。at 为数据的实际获取时间（缓存数据传缓存时间），
 * 用于「更新于」文案与（缓存）标记；新鲜度门控另见 isRenderedFresh。
 */
function markUpdated(at) {
  renderedFor = selectionKey();
  renderedAt = Number.isFinite(at) && at > 0 ? at : Date.now();
  const stale = Date.now() - renderedAt >= effectiveTtlMs();
  const date = new Date(renderedAt);
  const time = date.toLocaleTimeString(locale(), { hour12: false });
  const updated = el("#usage-updated");
  const label = translate("usage.dataUpdated2", time, stale ? translate("accountFormat.cached") : "");
  updated.title = label;
  updated.querySelector("span").textContent = label;
  const clock = updated.querySelector("time");
  clock.dateTime = date.toISOString();
  clock.textContent = time;
  clock.setAttribute("aria-label", label);
}

/** 结果缓存有效期：开启定时刷新后与刷新间隔保持一致。 */
function effectiveTtlMs() {
  return usageInterval > 0 ? usageInterval * 60_000 : DEFAULT_TTL_MS;
}

/**
 * 结果区是否无需重载：正在展示当前视图，且数据时间或最近一次完整加载在有效期内。
 * 门控同时看 lastAttemptAt 是关键——某来源持续失败时其数据时间永远陈旧，若只看
 * renderedAt，整页会被它拖成「永久过期」，每次进页都重新统计；改为「刚试过就不再试」，
 * 到期或手动刷新时才重试失败来源。
 */
function isRenderedFresh() {
  return (
    selectionKey() === renderedFor &&
    Date.now() - Math.max(renderedAt, lastAttemptAt) < effectiveTtlMs()
  );
}

/**
 * 与持久化的定时刷新设置同步（初次加载 / 设置弹窗修改时）：只更新缓存有效期。
 * 定时重新统计本身由 accounts.js 的定时器驱动——账户状态刷新完成后经 prefetchUsageFor
 * 预取用量，本页不再自带第二个定时器。
 */
function syncUsageInterval(minutes) {
  const n = Number(minutes);
  if (!Number.isFinite(n) || n === usageInterval) return;
  usageInterval = n;
  setUsageCacheTtlMs(usageInterval > 0 ? usageInterval * 60_000 : DEFAULT_TTL_MS);
}

/* ---------- 结果区渲染（卡片 / 图表 / 明细表） ---------- */

function tokenCostCell(tokens, usd, priced) {
  const count = escapeHtml(fmtTokens(tokens));
  const full = fmtInt(tokens);
  if (!priced || !(tokens > 0)) return `<td class="num" title="${full}">${count}</td>`;
  return `<td class="num" title="${full}">${count}<span class="cell-cost">${fmtUsd(usd)}</span></td>`;
}

function renderBreakdown(agg) {
  const box = el("#usage-breakdown");
  const items = [
    [translate("usage.input"), agg.totalInputUsd],
    [translate("usage.cacheRead"), agg.totalCacheReadUsd],
    [translate("usage.cacheWrite"), agg.totalCacheWriteUsd],
    [translate("usage.output"), agg.totalOutputUsd],
  ];
  box.hidden = false;
  box.innerHTML =
    `<span class="cost-breakdown-label">${escapeHtml(translate("snapshot.equivalentCostBreakdown"))}</span>` +
    items
      .map(
        ([label, usd]) =>
          `<span class="cost-chip"><span class="cost-chip-label">${escapeHtml(label)}</span> ${fmtUsd(usd || 0)}</span>`
      )
      .join("");
}

function performanceCells(codex, openCode) {
  const format = (value, digits) => Number.isFinite(value) ? value.toLocaleString(locale(), {
    minimumFractionDigits: digits, maximumFractionDigits: digits,
  }) : "—";
  const line = ({ label, value, hint }) =>
    `<span class="output-speed-line" title="${escapeHtml(hint)}"><span class="muted">${escapeHtml(label)}</span><span>${value}</span></span>`;
  const cell = items => {
    if (items.length === 1) {
      const { value, hint } = items[0];
      return `<td class="num" title="${escapeHtml(hint)}">${value}</td>`;
    }
    return '<td class="num"><span class="output-speeds">' + items.map(line).join("") + '</span></td>';
  };
  const latencies = [], speeds = [];
  if (codex || !openCode) {
    const { turns = 0, firstTokenMs, firstTokenMedianMs } = codex || {};
    latencies.push({ label: "ChatGPT", value: format(turns && firstTokenMedianMs != null ? firstTokenMedianMs / 1000 : null, 2),
      hint: turns ? translate("usage.firstTokenSummary", format(firstTokenMs / turns / 1000, 2), fmtInt(turns))
        : translate("usage.noFirstTokenSamples") });
    const { model, reply } = modelOutputSpeeds(codex);
    for (const [metric, label, hint] of [
      [model, "usage.modelOutputSpeed", "usage.modelOutputSamples"],
      [reply, "usage.visibleReplySpeed", "usage.outputSpeedSamples"],
    ]) {
      speeds.push({ label: (openCode ? "ChatGPT · " : "") + translate(label), value: format(metric.rate, 1),
        hint: translate(hint, fmtInt(metric.samples)) });
    }
  }
  if (openCode) {
    const { turns = 0, firstTokenMs, firstTokenMedianMs, estimatedResponses = 0 } = openCode;
    const { model } = modelOutputSpeeds(openCode);
    latencies.push({ label: "OpenCode", value: format(turns ? firstTokenMedianMs / 1000 : null, 2),
      hint: translate("usage.openCodeFirstTokenSummary", fmtInt(turns), format(turns ? firstTokenMs / turns / 1000 : null, 2)) });
    speeds.push({ label: "OpenCode", value: (estimatedResponses ? "≈" : "") + format(model.rate, 1),
      hint: translate("usage.openCodeSpeedSamples", fmtInt(model.samples), fmtInt(estimatedResponses)) });
  }
  return cell(latencies) + cell(speeds);
}

function renderModelDetails(models, modelPerformance, openCodePerformance = null) {
  const body = el("#usage-body");
  body.replaceChildren();
  const showPerformance = modelPerformance !== null || openCodePerformance !== null;
  el("#usage-first-token").hidden = !showPerformance;
  el("#usage-output-speed").hidden = !showPerformance;
  const metrics = new Map(Object.entries(modelPerformance || {}));
  const extraModels = new Set([...metrics.keys(), ...(openCodePerformance?.keys() || [])]);
  const withSamples = stats =>
    (stats?.turns > 0 || stats?.modelResponses > 0 || stats?.messages > 0) ? stats : null;
  const cells = model => {
    const codex = withSamples(metrics.get(model));
    const openCode = withSamples(openCodePerformance?.get(model));
    if (openCodePerformance && !openCode && !codex) {
      const latency = escapeHtml(translate("usage.openCodeFirstTokenSummary", fmtInt(0), "—"));
      const speed = escapeHtml(translate("usage.openCodeSpeedSamples", fmtInt(0), fmtInt(0)));
      return `<td class="num" title="${latency}">—</td><td class="num" title="${speed}">—</td>`;
    }
    return performanceCells(codex, openCode);
  };
  for (const m of models) {
    const tr = document.createElement("tr");
    const priceTag = m.priced
      ? `<span class="tag">${escapeHtml(m.pricedAs)}</span>`
      : `<span class="tag unpriced">${escapeHtml(translate("rawEvents.unpriced"))}</span>`;
    tr.innerHTML = `
      <td>${escapeHtml(m.model)} ${priceTag}</td>
      ${tokenCostCell(m.inputTokens, m.inputUsd, m.priced)}
      ${tokenCostCell(m.cacheReadTokens, m.cacheReadUsd, m.priced)}
      ${tokenCostCell(m.cacheWriteTokens, m.cacheWriteUsd, m.priced)}
      ${tokenCostCell(m.outputTokens, m.outputUsd, m.priced)}
      <td class="num" title="${fmtInt(m.totalTokens)}">${fmtTokens(m.totalTokens)}</td>
      <td class="num">${m.priced ? fmtUsd(m.equivalentUsd) : "—"}</td>
      ${showPerformance ? cells(m.model) : ""}`;
    extraModels.delete(m.model);
    body.append(tr);
  }
  // A timed reply can exist before a usage row arrives, or on the other side of midnight.
  for (const model of extraModels) {
    const tr = document.createElement("tr");
    tr.innerHTML = `<td>${escapeHtml(model)}</td>${'<td class="num">—</td>'.repeat(6)}${cells(model)}`;
    body.append(tr);
  }
}

let lastAggRender = null; // 单位切换时用当前数据即时重绘

/**
 * 渲染结果区（卡片 / 图表 / 明细表）。
 * opts.plan = { monthlyUsd, equivalentUsd } 时显示「套餐月费 · 等价倍数」卡片，
 * equivalentUsd 为所选来源的全部等价费用，monthlyUsd 为已知账户月费之和。
 * opts.dailySources 为各来源的 label / totalTokens / daily / hourly，供堆叠柱和来源饼图使用。
 * 总览按账户分段，缺省使用 agg 单列。
 * 各模型等价费用饼图直接取合并后的 agg.models，不区分来源。
 */
function renderAggregate(agg, { metaText, plan, dailySources, modelPerformance = null, openCodePerformance = null }) {
  const sources =
    dailySources != null
      ? dailySources
      : [{ label: translate("usage.usage"), totalTokens: agg.totalTokens, daily: agg.daily || [], hourly: agg.hourly || [] }];
  lastAggRender = { agg, opts: { metaText, plan, dailySources: sources, modelPerformance, openCodePerformance } };
  el("#usage-skeleton").hidden = true;
  el("#usage-results").hidden = false;
  el("#sum-equivalent").textContent = fmtUsd(agg.totalEquivalentUsd);
  const planCard = el("#card-plan");
  if (plan) {
    planCard.hidden = false;
    const ratio = plan.monthlyUsd > 0 ? plan.equivalentUsd / plan.monthlyUsd : null;
    el("#sum-plan").textContent = plan.monthlyUsd != null
      ? `$${plan.monthlyUsd} · ${ratio != null ? `${ratio.toFixed(1)}×` : "—"}` : "—";
    el("#sum-plan").title = ratio != null ? translate("usage.equivalentApiCostInThisRangeIs", ratio.toFixed(2)) : "";
  } else {
    planCard.hidden = true;
  }
  el("#sum-tokens").textContent = fmtTokens(agg.totalTokens);
  el("#sum-tokens").title = fmtInt(agg.totalTokens);
  el("#sum-unpriced").textContent = translate("usage.tokens", agg.unpricedModels, fmtTokens(agg.unpricedTokens));
  el("#usage-meta").textContent = metaText || "";

  renderModelDetails(agg.models, modelPerformance, openCodePerformance);
  renderBreakdown(agg);
  renderCharts(agg, sources);
}

/**
 * 按日图横轴日期与小时图都从左到右由旧到新。
 * 有界区间按完整日历区间列出（本周 / 本月尚未到来的日子留空）；「全部」从最早有数据的日期到今天。
 */
function dailyAxisLabels(sources) {
  const now = new Date();
  const today0 = new Date(now.getFullYear(), now.getMonth(), now.getDate());
  const range = currentRange();
  if (range) {
    const labels = [];
    let cur = dayStart(range.start);
    while (cur < range.until && labels.length < 3660) {
      labels.push(localYmd(cur));
      cur = addLocalDays(cur, 1);
    }
    return labels;
  }
  let min = null;
  for (const s of sources || []) {
    for (const d of s.daily || []) {
      if (d && d.date && (!min || d.date < min)) min = d.date;
    }
  }
  if (!min) {
    const labels = [];
    for (let i = 6; i >= 0; i -= 1) labels.push(localYmd(addLocalDays(today0, -i)));
    return labels;
  }
  const labels = [];
  let cur = parseYmd(min);
  while (cur.getTime() <= today0.getTime() && labels.length < 3660) {
    labels.push(localYmd(cur));
    cur = addLocalDays(cur, 1);
  }
  return labels;
}
function titleDate(ymd) {
  const p = String(ymd).split("-");
  if (p.length !== 3) return ymd;
  return new Date(Number(p[0]), Number(p[1]) - 1, Number(p[2])).toLocaleDateString(locale(), { year: "numeric", month: "short", day: "numeric" });
}

function updateDailyHover(chart, hit) {
  setChartHoverHit(chart, hit, { stroke: chartTheme().tickStrong, hitBorder: 2 });
}

/**
 * 「今天」跨度下在 24h 小时图给当前小时列画背景带作高亮。索引挂在 chart.$todayIndex
 * （-1 / null 不画），颜色取 chart.$todayBandColor；独立于数据集配色，
 * 与悬停变暗逻辑（applyChartHoverDim 重建 backgroundColor）互不干扰。
 */
const todayBandPlugin = {
  id: "todayBand",
  beforeDatasetsDraw(chart) {
    const idx = chart.$todayIndex;
    if (idx == null || idx < 0) return;
    const x = chart.scales.x;
    const area = chart.chartArea;
    if (!x || !area) return;
    const labels = chart.data.labels || [];
    const step = labels.length > 1 ? Math.abs(x.getPixelForValue(1) - x.getPixelForValue(0)) : x.width;
    if (!Number.isFinite(step) || step <= 0) return;
    const cx = x.getPixelForValue(idx);
    const { ctx } = chart;
    ctx.save();
    ctx.fillStyle = chart.$todayBandColor || "rgba(110, 168, 254, 0.10)";
    ctx.fillRect(cx - step / 2, area.top, step, area.bottom - area.top);
    ctx.restore();
  },
};

function todayBandColor() {
  const accent = cssVar("--accent");
  return accent ? hexAlpha(accent, 0.12) : "rgba(110, 168, 254, 0.10)";
}

function codexDeviceRows(result) {
  const selected = selectedDeviceIds();
  const scan = result?.scan;
  const byId = new Map((scan?.deviceBreakdown || []).map((part) => [part.deviceId, part]));
  const ids = selected.length ? selected : codexDevices?.keys() || [];
  for (const id of ids) {
    if (!byId.has(id)) byId.set(id, scan ? { totalTokens: 0, totalEquivalentUsd: 0 } : null);
  }
  // 首次读取设备清单或读取旧的汇总缓存时，仍可展示已有的合计。
  if (!byId.size || (scan && !scan.deviceBreakdown)) {
    return [{ kind: "local", result, agg: scan?.aggregate, tokens: scan?.aggregate.totalTokens || 0,
      label: selected.length === 1 ? deviceLabel(selected[0]) : LOCAL_SOURCES.local.label }];
  }
  return [...byId].map(([id, agg]) => ({
    kind: "local", label: deviceLabel(id), device: true, result, agg, tokens: agg?.totalTokens || 0,
  }));
}

/** 账单、堆叠柱和来源饼图使用相同的来源分项，按总 Token 降序。 */
function overviewSourceOrder() {
  const entries = [];
  const active = activeSources();
  for (const a of active.cursorAccounts) {
    const r = overviewResults.get(a.id) || null;
    entries.push({ kind: "cursor", account: a, result: r, tokens: r && r.agg ? r.agg.totalTokens : 0 });
  }
  // 已删除账户：只在所选跨度内有用量（或切片出错需要露出错误）时占一行，切片未完成的不占位
  if (active.includeDeleted) {
    for (const record of deletedRecords) {
      const r = overviewResults.get(record.accountId) || null;
      if (!r || (r.state !== "error" && !hasUsage(r.agg))) continue;
      entries.push({ kind: "cursor-deleted", record, result: r, tokens: r.agg ? r.agg.totalTokens : 0 });
    }
  }
  for (const key of active.localKeys) {
    const local = overviewResults.get(key) || null;
    if (key === "local") entries.push(...codexDeviceRows(local));
    else {
      const agg = local?.scan?.aggregate;
      entries.push({ kind: key, result: local, label: LOCAL_SOURCES[key].label, agg, tokens: agg?.totalTokens || 0 });
    }
  }
  entries.sort((a, b) => b.tokens - a.tokens);
  return entries;
}

function collectDailySources() {
  const sources = [];
  for (const src of overviewSourceOrder()) {
    if (src.kind === "cursor" || src.kind === "cursor-deleted") {
      const r = src.result;
      if (!r || !r.agg) continue;
      sources.push({
        label: src.kind === "cursor" ? accountLabel(src.account) : translate("trayPanel.deleted", deletedLabel(src.record)),
        totalTokens: r.agg.totalTokens,
        daily: r.agg.daily || [],
        hourly: r.agg.hourly || [],
      });
    } else {
      const scanAgg = src.agg;
      if (scanAgg) {
        sources.push({
          label: src.device ? `ChatGPT · ${src.label}` : src.label,
          device: src.device,
          totalTokens: scanAgg.totalTokens,
          daily: scanAgg.daily || [],
          hourly: scanAgg.hourly || [],
        });
      }
    }
  }
  return sources;
}

function renderDailyChart(sources) {
  const t = chartTheme();
  const list = Array.isArray(sources) ? sources : [];
  const range = currentRange();
  const hourlyMode = isHourlyMode(range);
  const dayLabel = rangeText();
  el("#chart-daily-title").textContent = hourlyMode ? translate("usage.hourlyTokens", dayLabel) : translate("usage.dailyTokens");
  // 只列出选中的小时。48 小时内也可能跨越三个本地日期。
  let slots = null;
  let labels;
  if (hourlyMode) {
    slots = hourlySlots(range);
    const crossDay = slots[0].ymd !== slots[slots.length - 1].ymd;
    labels = slots.map(s => (crossDay ? tickDate(s.ymd) + " " : "") + hourLabel(s.hour));
  } else {
    labels = dailyAxisLabels(list);
  }
  const baseColors = list.map((_, i) => colorFor(i));
  const meta = [];
  const datasets = list.map((s, i) => {
    let rows;
    if (hourlyMode) {
      const byKey = new Map((s.hourly || []).filter((r) => r && r.date).map((r) => [`${r.date}#${Number(r.hour)}`, r]));
      rows = slots.map((slot) => byKey.get(`${slot.ymd}#${slot.hour}`) || null);
    } else {
      const byDate = new Map((s.daily || []).map((d) => [d.date, d]));
      rows = labels.map((label) => byDate.get(label) || null);
    }
    meta.push(rows);
    return {
      label: s.label,
      data: rows.map((r) => (r && r.tokens > 0 ? r.tokens : null)),
      backgroundColor: baseColors[i],
      hoverBackgroundColor: baseColors[i],
      borderColor: baseColors[i],
      borderWidth: 0,
      borderRadius: 2,
      maxBarThickness: 42,
      stack: "daily",
      skipNull: true,
    };
  });
  const motion = chartAnimMs(600);
  const colorMs = chartAnimMs(150);
  const attachMeta = (chart) => {
    chart.$baseColors = baseColors;
    chart.$dailyMeta = meta;
    chart.$hoverKey = "";
    chart.$hourly = hourlyMode;
    chart.$dayLabel = dayLabel;
    chart.$slots = slots;
    // 高亮带：小时图且区间含今天时标记当前小时列（已结束的日子与按日图不高亮）
    const now = new Date();
    const todayYmd = localYmd(now);
    chart.$todayIndex =
      hourlyMode && slots ? slots.findIndex((s) => s.ymd === todayYmd && s.hour === now.getHours()) : -1;
    chart.$todayBandColor = todayBandColor();
  };

  if (dailyChart) {
    dailyChart.data.labels = labels;
    dailyChart.data.datasets = datasets;
    attachMeta(dailyChart);
    dailyChart.options.animation = { duration: motion, easing: "easeOutQuart" };
    dailyChart.update();
    return;
  }

  dailyChart = new Chart(el("#chart-daily"), {
    type: "bar",
    data: { labels, datasets },
    plugins: [todayBandPlugin],
    options: {
      responsive: true,
      maintainAspectRatio: false,
      interaction: { mode: "nearest", intersect: true, axis: "xy" },
      animation: { duration: motion, easing: "easeOutQuart" },
      animations: {
        colors: { duration: colorMs, easing: "easeOutQuad" },
        borderWidth: { duration: colorMs },
      },
      plugins: {
        legend: {
          position: "bottom",
          labels: { color: t.tickStrong, boxWidth: 10, boxHeight: 10 },
          onHover(event, item, legend) {
            if (event.native && event.native.target) event.native.target.style.cursor = "pointer";
            updateDailyHover(legend.chart, { datasetIndex: item.datasetIndex, index: -1 });
          },
          onLeave(_event, _item, legend) {
            updateDailyHover(legend.chart, null);
          },
        },
        tooltip: {
          position: "nearest",
          filter: (item) => item.raw != null && item.raw > 0,
          callbacks: {
            title(items) {
              if (!items.length) return "";
              const chart = items[0].chart;
              const label = chart.data.labels[items[0].dataIndex];
              if (chart.$hourly) {
                const slot = chart.$slots ? chart.$slots[items[0].dataIndex] : null;
                if (!slot) return String(label);
                return `${titleDate(slot.ymd)} ${slot.hour}:00 – ${slot.hour + 1}:00`;
              }
              return titleDate(label);
            },
            label(ctx) {
              if (ctx.raw == null) return null;
              return ` ${ctx.dataset.label}: ${fmtTokens(ctx.raw)}`;
            },
            afterLabel(ctx) {
              const row =
                ctx.chart.$dailyMeta && ctx.chart.$dailyMeta[ctx.datasetIndex]
                  ? ctx.chart.$dailyMeta[ctx.datasetIndex][ctx.dataIndex]
                  : null;
              if (!row) return "";
              return [translate("trayPanel.equivalent", fmtUsd(row.equivalentUsd || 0))];
            },
            footer(items) {
              if (!items.length) return "";
              const chart = items[0].chart;
              const idx = items[0].dataIndex;
              let sum = 0;
              for (const ds of chart.data.datasets) {
                const v = ds.data[idx];
                if (typeof v === "number") sum += v;
              }
              return `${chart.$hourly ? translate("usage.hourlyTotal") : translate("usage.dailyTotal")} ${fmtTokens(sum)}`;
            },
          },
        },
      },
      onHover(_event, elements, chart) {
        if (chart.canvas) chart.canvas.style.cursor = elements.length ? "pointer" : "default";
        const hit = elements[0];
        updateDailyHover(chart, hit ? { datasetIndex: hit.datasetIndex, index: hit.index } : null);
      },
      scales: {
        x: {
          stacked: true,
          ticks: {
            color: t.tick,
            maxRotation: 0,
            autoSkip: true,
            maxTicksLimit: 12,
            callback(value) {
              return tickDate(this.getLabelForValue(value));
            },
          },
          grid: { display: false },
        },
        y: {
          stacked: true,
          beginAtZero: true,
          ticks: {
            color: t.tickStrong,
            callback: (value) => fmtTokens(value),
          },
          grid: { color: t.grid },
        },
      },
    },
  });
  attachMeta(dailyChart);
  bindChartHoverLeave(dailyChart);
}

/** 销毁全部图表实例并清掉画布上的孤儿注册。
 *  Chart 构造中途失败时实例已注册到画布、模块变量却为 null，之后每次
 *  new Chart 都会抛「Canvas is already in use」；这里连孤儿一起清理才能重建。 */
function destroyUsageCharts() {
  if (usageChartResizeFrame !== null) cancelAnimationFrame(usageChartResizeFrame);
  usageChartResizeFrame = null;
  for (const chart of [dailyChart, tokenChart, modelChart, doughnutChart, sourceChart]) {
    if (chart) {
      try { chart.destroy(); } catch { /* ignore */ }
    }
  }
  dailyChart = null;
  tokenChart = null;
  modelChart = null;
  doughnutChart = null;
  sourceChart = null;
  if (typeof Chart === "undefined" || typeof Chart.getChart !== "function") return;
  for (const id of ["chart-daily", "chart-tokens", "chart-models", "chart-doughnut", "chart-sources"]) {
    const orphan = Chart.getChart(id);
    if (orphan) {
      try { orphan.destroy(); } catch { /* ignore */ }
    }
  }
}

/**
 * 图表渲染的防护壳：图表异常绝不能中断统计流程（否则各来源拉取根本不会
 * 发起，状态列永远停在「统计中…」）。失败时销毁并重建一次，仍失败则本轮
 * 放弃图表，卡片与明细表不受影响。
 */
function renderCharts(agg, dailySources) {
  try {
    renderChartsInner(agg, dailySources);
  } catch (error) {
    console.error(translate("usage.chartFailedToRenderResettingAndRetrying"), error);
    destroyUsageCharts();
    try {
      renderChartsInner(agg, dailySources);
    } catch (retryError) {
      console.error(translate("usage.chartRebuildFailedSkippingChart"), retryError);
      destroyUsageCharts();
    }
  }
  scheduleUsageChartResize();
}

/**
 * 环形图的 HTML 图例（画布外定宽列表，见 .pie-legend）：色块 + 名字（过长省略，title 放全名与数值），
 * 点击切换对应扇区的显示 / 隐藏（与 Chart.js 自带图例一致）。每次渲染整体重建，
 * 隐藏状态从图表实例回读。
 */
function renderPieLegend(listId, chart, labels, colors, fmtValue) {
  const list = el(`#${listId}`);
  const data = (chart.data.datasets[0] && chart.data.datasets[0].data) || [];
  const total = data.reduce((sum, v, i) => sum + (chart.getDataVisibility(i) ? Number(v) || 0 : 0), 0);
  list.replaceChildren(
    ...labels.map((label, i) => {
      const li = document.createElement("li");
      const hidden = !chart.getDataVisibility(i);
      li.classList.toggle("slice-hidden", hidden);
      const swatch = document.createElement("span");
      swatch.className = "pie-legend-swatch";
      swatch.style.background = colors[i];
      const text = document.createElement("span");
      text.className = "pie-legend-label";
      text.textContent = label;
      const value = Number(data[i]) || 0;
      const share = hidden ? "" : fmtShare(value, total);
      li.title = `${label}：${fmtValue(value)}${share ? `（${share}）` : ""}`;
      li.append(swatch, text);
      li.addEventListener("click", () => {
        chart.toggleDataVisibility(i);
        chart.update();
        renderPieLegend(listId, chart, labels, colors, fmtValue);
      });
      return li;
    })
  );
}

/** 环形图 Chart.js 配置：图例交给画布外的 HTML 列表，画布只画圆环与扇区标注。 */
function doughnutOptions(labelFormatter) {
  return {
    responsive: true,
    maintainAspectRatio: false,
    animation: { duration: chartAnimMs(1000) },
    plugins: {
      legend: { display: false },
      tooltip: {
        callbacks: {
          label(ctx) {
            const total = ctx.dataset.data.reduce(
              (sum, v, i) => sum + (ctx.chart.getDataVisibility(i) ? Number(v) || 0 : 0),
              0
            );
            const share = fmtShare(ctx.parsed, total);
            return ` ${ctx.label}: ${labelFormatter(ctx.parsed)}${share ? `（${share}）` : ""}`;
          },
        },
      },
    },
  };
}

// 图表实例常驻，重复渲染时原地更新数据（渐进合并时不闪烁）
function renderChartsInner(agg, dailySources) {
  renderDailyChart(dailySources);
  const t = chartTheme();

  // 各模型 Token 数量饼图：Top 8 + 其他；未定价模型也计入
  const tokenSlices = topSlices(agg.models, "totalTokens", 8);
  const tokenLabels = tokenSlices.map((s) => s.label);
  const tokenData = tokenSlices.map((s) => Math.round(s.value));
  const tokenColors = tokenSlices.map((_, i) => colorFor(i));
  if (tokenChart) {
    tokenChart.data.labels = tokenLabels;
    tokenChart.data.datasets[0].data = tokenData;
    tokenChart.data.datasets[0].backgroundColor = tokenColors;
    tokenChart.update();
  } else {
    tokenChart = new Chart(el("#chart-tokens"), {
      type: "doughnut",
      data: {
        labels: tokenLabels,
        datasets: [
          {
            data: tokenData,
            backgroundColor: tokenColors,
            borderColor: t.border,
            borderWidth: 2,
          },
        ],
      },
      plugins: [pieSliceLabelsPlugin],
      options: doughnutOptions(fmtTokens),
    });
    // 扇区上标注占比 + 紧凑 token 数；配置挂实例属性，不能进 options（scriptable 解析陷阱）
    tokenChart.$pieSliceLabels = {
      formatter: (value, share) => [share, compactTokens(value)],
    };
  }
  bindChartHoverLeave(tokenChart);
  renderPieLegend("legend-tokens", tokenChart, tokenLabels, tokenColors, fmtTokens);

  // 各模型等价费用饼图：Top 8 + 其他；仅统计已定价（费用 > 0）的模型
  const costSlices = topSlices(agg.models, "equivalentUsd", 8);
  const modelLabels = costSlices.map((s) => s.label);
  const modelData = costSlices.map((s) => Number(s.value.toFixed(4)));
  const modelColors = costSlices.map((_, i) => colorFor(i));
  if (modelChart) {
    modelChart.data.labels = modelLabels;
    modelChart.data.datasets[0].data = modelData;
    modelChart.data.datasets[0].backgroundColor = modelColors;
    modelChart.update();
  } else {
    modelChart = new Chart(el("#chart-models"), {
      type: "doughnut",
      data: {
        labels: modelLabels,
        datasets: [
          {
            data: modelData,
            backgroundColor: modelColors,
            borderColor: t.border,
            borderWidth: 2,
          },
        ],
      },
      plugins: [pieSliceLabelsPlugin],
      options: doughnutOptions(fmtUsd),
    });
    // 扇区上标注占比 + 金额；配置挂实例属性，不能进 options（scriptable 解析陷阱）
    modelChart.$pieSliceLabels = {
      formatter: (value, share) => [share, fmtUsd(value)],
    };
  }
  bindChartHoverLeave(modelChart);
  renderPieLegend("legend-models", modelChart, modelLabels, modelColors, fmtUsd);

  const sums = agg.models.reduce(
    (acc, m) => {
      acc.input += m.inputTokens;
      acc.cacheRead += m.cacheReadTokens;
      acc.cacheWrite += m.cacheWriteTokens;
      acc.output += m.outputTokens;
      return acc;
    },
    { input: 0, cacheRead: 0, cacheWrite: 0, output: 0 }
  );
  const doughnutData = [sums.input, sums.cacheRead, sums.cacheWrite, sums.output];
  const doughnutLabels = [translate("usage.input"), translate("usage.cacheRead"), translate("usage.cacheWrite"), translate("usage.output")];
  const doughnutColors = [colorFor(0), colorFor(2), colorFor(4), colorFor(1)];
  if (doughnutChart) {
    doughnutChart.data.datasets[0].data = doughnutData;
    doughnutChart.update();
  } else {
    doughnutChart = new Chart(el("#chart-doughnut"), {
      type: "doughnut",
      data: {
        labels: doughnutLabels,
        datasets: [
          {
            data: doughnutData,
            backgroundColor: doughnutColors,
            borderColor: t.border,
            borderWidth: 2,
          },
        ],
      },
      plugins: [pieSliceLabelsPlugin],
      options: doughnutOptions(fmtTokens),
    });
    // 扇区上标注占比 + 紧凑 token 数；配置挂实例属性，不能进 options（scriptable 解析陷阱）
    doughnutChart.$pieSliceLabels = {
      formatter: (value, share) => [share, compactTokens(value)],
    };
  }
  bindChartHoverLeave(doughnutChart);
  renderPieLegend("legend-doughnut", doughnutChart, doughnutLabels, doughnutColors, fmtTokens);

  // 按当前区间聚合总量统计来源，不能用按日数据求和（无时间戳的用量也计入总量）。
  // 每项对应独立来源，同名账户不合并；本地日志保持各自的共享来源口径。
  const sourceSlices = topSlices(dailySources.map((source) => ({
    model: source.label, totalTokens: source.totalTokens, device: source.device,
  })), "totalTokens", 8, (source) => source.device);
  const sourceLabels = sourceSlices.map((slice) => slice.label);
  const sourceData = sourceSlices.map((slice) => Math.round(slice.value));
  const sourceColors = sourceSlices.map((_, i) => colorFor(i));
  if (sourceChart) {
    // 图例隐藏状态按下标保存。筛选或排序后，同一位置换了来源就恢复显示。
    sourceChart.data.labels.forEach((label, i) => {
      if (label !== sourceLabels[i] && !sourceChart.getDataVisibility(i)) sourceChart.toggleDataVisibility(i);
    });
    sourceChart.data.labels = sourceLabels;
    sourceChart.data.datasets[0].data = sourceData;
    sourceChart.data.datasets[0].backgroundColor = sourceColors;
    sourceChart.update();
  } else {
    sourceChart = new Chart(el("#chart-sources"), {
      type: "doughnut",
      data: {
        labels: sourceLabels,
        datasets: [{ data: sourceData, backgroundColor: sourceColors, borderColor: t.border, borderWidth: 2 }],
      },
      plugins: [pieSliceLabelsPlugin],
      options: doughnutOptions(fmtTokens),
    });
    sourceChart.$pieSliceLabels = { formatter: (value, share) => [share, compactTokens(value)] };
  }
  bindChartHoverLeave(sourceChart);
  renderPieLegend("legend-sources", sourceChart, sourceLabels, sourceColors, fmtTokens);
}

/* ---------- 数据源选择（chips） ---------- */

let allSourcesExpanded = false;

function fitSourceRows() {
  const group = el("#usage-sources");
  if (!group.clientWidth) return;
  const toggle = el("#usage-sources-toggle");
  const chips = [...group.children];
  // 先按当前宽度和语言测量自然换行，已选对象始终可见。
  for (const chip of chips) chip.hidden = false;
  const firstTop = chips[0]?.offsetTop;
  const second = chips.find(chip => chip.offsetTop > firstTop);
  const extra = second ? chips.filter(chip => chip.offsetTop > second.offsetTop
    && chip.getAttribute("aria-pressed") !== "true") : [];
  const focusedToggle = document.activeElement === toggle;
  const moveFocus = !allSourcesExpanded && extra.includes(document.activeElement);
  for (const chip of extra) chip.hidden = !allSourcesExpanded;
  toggle.hidden = !extra.length;
  toggle.setAttribute("aria-expanded", String(allSourcesExpanded));
  if (extra.length) {
    const count = extra.length.toLocaleString(locale());
    toggle.textContent = allSourcesExpanded ? translate("usage.collapseSources") : "+" + count;
    toggle.title = allSourcesExpanded ? translate("usage.collapseSources") : translate("usage.showMoreSources", count);
    toggle.setAttribute("aria-label", toggle.title);
    if (moveFocus) toggle.focus({ preventScroll: true });
  } else if (focusedToggle) {
    (chips.find(chip => chip.getAttribute("aria-pressed") === "true") || chips[0])?.focus({ preventScroll: true });
  }
}

function initSourceDisclosure() {
  el("#usage-sources-toggle").addEventListener("click", () => {
    allSourcesExpanded = !allSourcesExpanded;
    fitSourceRows();
  });
  if (typeof ResizeObserver === "function") {
    let lastWidth = -1;
    new ResizeObserver(([entry]) => {
      const width = entry.contentRect.width;
      if (width === lastWidth) return;
      lastWidth = width;
      fitSourceRows();
    }).observe(el("#usage-sources"));
  } else {
    window.addEventListener("resize", fitSourceRows);
  }
}

/**
 * 重建统计对象 chip 行，并清理已失效的选中项（账户已删除 / 已删除记录已清空），
 * 随后按 selectedKeys 重新推导 selection。多选：点击切换选中，「全部总览」= 全选（空集）。
 */
function rebuildChips() {
  const cursorAccounts = getAccounts().filter((a) => a.kind === "cursor" || a.kind === "opencode");
  const valid = new Set([...cursorAccounts.map((a) => a.id), ...LOCAL_KEYS]);
  for (const id of codexDevices?.keys() || []) valid.add(DEVICE_PREFIX + id);
  if (deletedRecords.length) valid.add(DELETED_SELECTION);
  for (const key of [...selectedKeys]) {
    if (!valid.has(key) && (codexDevices || !isDeviceKey(key))) selectedKeys.delete(key);
  }
  syncSelection();

  const chips = [{ value: "all", label: translate("usage.allSources"), sub: "", kind: null }];
  // 账户 chip：名字为主显示，邮箱作为小字排在下一行（与主显示相同时不重复）
  for (const a of cursorAccounts) {
    const { primary, email } = usageIdentity(a);
    chips.push({ value: a.id, label: primary, sub: email, kind: a.kind });
  }
  chips.push({ value: "local", label: translate("usage.allDevices"), kind: "codex" });
  const devices = [...(codexDevices?.values() || [])].sort(
    (a, b) => Number(b.local) - Number(a.local) || a.name.localeCompare(b.name, locale())
  );
  for (const device of devices) {
    chips.push({ value: DEVICE_PREFIX + device.deviceId, label: deviceName(device), sub: device.shortId, kind: "codex" });
  }
  if (!codexDevices) {
    // 清单暂不可用时保留用户选的 ID，避免悄然扩大统计范围。
    for (const id of selectedDeviceIds()) chips.push({ value: DEVICE_PREFIX + id, label: deviceLabel(id), kind: "codex" });
  }
  chips.push({ value: "local-claude", label: translate("usage.localUsageAnalysis"), kind: "claude" });
  // 已删除账户保留的统计数据：有记录时在末尾给一个「已删除」chip，作为一个整体项参与选择
  if (deletedRecords.length) chips.push({ value: DELETED_SELECTION, label: translate("usage.deleted"), sub: "", kind: "cursor" });

  const group = el("#usage-sources");
  const focusedValue = document.activeElement?.parentElement === group ? document.activeElement.value : null;
  group.replaceChildren(
    ...chips.map((c) => {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.value = c.value;
      const active = c.value === "all" ? selection === "all" : selectedKeys.has(c.value);
      btn.className = `chip-select${c.sub ? " has-sub" : ""}${active ? " active" : ""}`;
      btn.setAttribute("aria-pressed", active ? "true" : "false");
      if (c.kind) {
        const tag = document.createElement("span");
        tag.className = `tag kind-${c.kind}`;
        tag.textContent = kindLabel(c.kind);
        btn.append(tag);
      }
      const label = document.createElement("span");
      label.className = isDeviceKey(c.value) ? "chip-device-name" : "chip-source-name";
      label.textContent = c.label;
      if (c.kind) btn.title = [c.label, c.sub].filter(Boolean).join(" · ");
      if (c.sub) {
        const ident = document.createElement("span");
        ident.className = "chip-ident";
        const sub = document.createElement("span");
        sub.className = "chip-sub";
        sub.textContent = c.sub;
        ident.append(label, sub);
        btn.append(ident);
      } else {
        btn.append(label);
      }
      btn.addEventListener("click", () => selectSource(c.value));
      return btn;
    })
  );
  el("#usage-codex-clear").hidden = !codexDevices || selection !== "local" || selectedDeviceIds().length !== 1;
  fitSourceRows();
  if (focusedValue) {
    const replacement = [...group.children].find(chip => chip.value === focusedValue) || group.firstElementChild;
    (replacement.hidden ? el("#usage-sources-toggle") : replacement).focus({ preventScroll: true });
  }
}

function applyVisibility() {
  // 本地来源的目录输入 / 重新扫描只在单选该来源时显示；多选时用默认目录
  for (const key of LOCAL_KEYS) el(LOCAL_SOURCES[key].form).hidden = selection !== key;
  // 各来源账单表：合并视图（全部总览 / 多选 / 已删除）列出参与合并的来源
  el("#usage-overview").hidden = !isMergedView();
  // 单个托管用量来源可查看原始账单；快照从 Cursor 事件库生成。
  el("#usage-raw").hidden = isMergedView() || isLocalSelection() || !currentAccount();
  el("#usage-snapshot").hidden = isMergedView() || isLocalSelection() || currentAccount()?.kind === "opencode";
  el("#usage-results").hidden = true;
  el("#usage-skeleton").hidden = true;
  renderedFor = ""; // 结果区已被隐藏，需要重新渲染
  lastAttemptAt = 0;
  clearStatus();
}

/** chip 点击：切换该项选中 / 取消；「全部总览」清空选择（已是总览时再点 = 重新加载）。 */
function selectSource(value) {
  if (value === "all") {
    if (!selectedKeys.size) {
      loadView(false);
      return;
    }
    selectedKeys.clear();
  } else if (selectedKeys.has(value)) {
    selectedKeys.delete(value);
  } else {
    if (value === "local") {
      for (const key of selectedKeys) if (isDeviceKey(key)) selectedKeys.delete(key);
    } else if (isDeviceKey(value)) selectedKeys.delete("local");
    selectedKeys.add(value);
  }
  syncSelection();
  rebuildChips();
  applyVisibility();
  loadView(false);
}

/* ---------- 数据加载与持久化缓存（与托盘总览共用 usage_data.js） ---------- */

function getCachedAgg(account) {
  return cacheGetAgg(account.id, rangeKey());
}

/** 本地来源在当前跨度下的缓存条目；home 为空时用默认目录（键中为空串）。 */
function getCachedLocal(key, home) {
  return LOCAL_SOURCES[key].getCached(scanKey(), home, key === "local" ? selectedDeviceIds() : undefined);
}

function localPlanMonthlyUsd(key) {
  return accountsPlanMonthlyUsd(getAccounts(), LOCAL_SOURCES[key].tag);
}

/**
 * 当前跨度下拉取 Cursor 账户聚合。force 跳过本地缓存并让后端立即增量同步事件库；
 * full 强制全量重拉（仅「刷新」按钮）。
 */
function fetchAggregate(account, { force = false, full = false } = {}, bounds = rangeBounds()) {
  return fetchCursorAggregate(account, rangeKey(), { ...bounds, force, full });
}

/**
 * 重新拉取已删除账户记录列表（失败时沿用上次结果），并按有无记录重建筛选 chip。
 * 重建可能清掉「已删除」选中项而改变视图（如记录全部清空）：此时切到新视图并返回 true，
 * 调用方不必再继续原视图的加载。
 */
async function refreshDeletedRecords() {
  const seq = ++deletedListSeq;
  try {
    const list = await listDeletedUsage();
    if (seq !== deletedListSeq) return false;
    deletedRecords = Array.isArray(list) ? list : [];
  } catch (error) {
    console.error(translate("trayPanel.couldNotReadRetainedStatisticsForDeleted"), error);
  }
  if (seq !== deletedListSeq) return false;
  deletedDirty = false;
  const before = selectionKey();
  rebuildChips();
  if (selectionKey() === before) return false;
  applyVisibility();
  if (panelVisible) loadView(false);
  return true;
}

/**
 * 总览行「删除统计数据」：确认后彻底删除该已删除账户保留的事件库，然后重新加载总览
 * （事件库在有效期内，重载只是本地切片，不会联网）。
 */
async function onDeleteUsageData(record) {
  const ok = await confirmDialog({
    title: translate("audit.usageDataDelete"),
    body: translate("usage.permanentlyDeleteRetainedUsageStatisticsFor", deletedLabel(record)),
    confirmText: translate("accounts.delete"),
    danger: true,
  });
  if (!ok) return;
  try {
    await removeDeletedUsage(record.accountId);
  } catch (error) {
    setStatus("bad", () => translate("usage.couldNotDeleteStatistics", resetError(error)));
    return;
  }
  deletedRecords = deletedRecords.filter((r) => r.accountId !== record.accountId);
  overviewResults.delete(record.accountId);
  // 独立 key：随后重载视图时的 clearStatus 只清页面级提示，不吞掉这条结果
  toast("ok", () => translate("usage.deletedRetainedStatisticsFor", deletedLabel(record)), { key: "usage-deleted" });
  // 最后一条记录删掉后「已删除」chip 消失，rebuildChips 会清掉该选中项并切换视图
  const before = selectionKey();
  rebuildChips();
  if (selectionKey() !== before) {
    applyVisibility();
    if (panelVisible) loadView(false);
    return;
  }
  if (!isMergedView() || !activeSources().includeDeleted) return;
  renderedAt = 0;
  lastAttemptAt = 0;
  if (panelVisible) loadView(false);
}

/**
 * 总览行「编辑账户」：修改备注，并可单向关闭 API 历史记录；清理后重新切片统计。
 */
async function onEditDeletedAccount(record) {
  const current = record.noteAuto === false ? String(record.note || "").trim() : "";
  let result;
  const value = await editDeletedAccountDialog({
    label: deletedLabel(record),
    note: current,
    ignoreApiModels: !!record.ignoreApiModels,
    apiRemovalApproximate: !!record.apiRemovalApproximate,
    apiRemovalError: record.apiRemovalError,
    save: async value => {
      if (value.note.trim() === current && !value.removeApiUsage) return;
      result = await updateDeletedUsageAccount(record.accountId, value.note, value.removeApiUsage);
    },
  });
  if (value == null || (value.note.trim() === current && !value.removeApiUsage)) return;
  const updated = result.record;
  deletedRecords = deletedRecords.map((r) => (r.accountId === updated.accountId ? updated : r));
  if (value.removeApiUsage) overviewResults.delete(record.accountId);
  const message = value.removeApiUsage
    ? translate("usage.forApiHistoryEventsThisIsPermanent", deletedLabel(updated), updated.apiRemovalApproximate ? translate("usage.removedApproximately") : translate("usage.removed"), result.removedEvents)
    : translate("usage.saved", deletedLabel(updated));
  toast("ok", message, { key: "usage-deleted" });
  if (!isMergedView() || !activeSources().includeDeleted) return;
  if (value.removeApiUsage) {
    renderedAt = 0;
    lastAttemptAt = 0;
    if (panelVisible) loadView(false);
    return;
  }
  renderOverviewTable();
  renderOverviewMerged();
}

/**
 * 总览行「修改套餐」：为已删除账户保留记录指定套餐档位（固定档位下拉，「未知」= 清除）。
 * 在用账户的套餐来自接口刷新不可手改；已删除账户若删除时会话已失效、没记下套餐，在此补填。
 * 保存后就地替换记录并重绘账单表与合并结果（套餐只影响套餐列、合计月费与倍数，数据不变，不重新切片）。
 */
async function onEditDeletedPlan(record) {
  const current = String(record.membershipType || "").trim().toLowerCase();
  const options = [{ value: "", label: translate("usage.unknownExcludedFromFeeComparisons") }, ...cursorPlanChoices()];
  // 接口曾返回过未登记的套餐值：保留为可选项，避免打开弹窗就把它换成「未知」
  if (current && !options.some((o) => o.value === current)) {
    options.splice(1, 0, { value: current, label: translate("usage.current", membershipLabel(current)) });
  }
  let updated;
  const value = await selectDialog({
    title: translate("audit.usageDataPlan"),
    body: translate("usage.chooseAPlanTierForDeletedAccount", deletedLabel(record)),
    confirmText: translate("common.save"),
    select: { label: translate("accounts.plan"), value: current, options },
    save: async value => {
      if (value !== current) updated = await setDeletedUsageMembership(record.accountId, value);
    },
  });
  if (value == null || value === current) return;
  deletedRecords = deletedRecords.map((r) => (r.accountId === updated.accountId ? updated : r));
  const shown = updated.membershipType ? membershipLabel(updated.membershipType) : translate("proxy.unknown");
  toast("ok", () => translate("usage.planSavedNowUses", deletedLabel(updated), shown), { key: "usage-deleted" });
  if (!isMergedView() || !activeSources().includeDeleted) return;
  renderOverviewTable();
  renderOverviewMerged();
}

/**
 * 打开当前范围的逐笔账单；已删除的 Cursor 账户使用保留的事件库。
 * 在用账户在弹窗里清除本地数据后，由 USAGE_LOCAL_CLEARED_EVENT 统一触发视图重载。
 */
function openRawBill({ accountId, label, deleted, kind = "cursor" }) {
  const range = currentRange();
  const mode = period;
  // 打开进行中的自定义时段时，逐笔账单沿用聚合时的实际截止时间。
  let asOf;
  if (mode === "custom") {
    const entry = deleted ? overviewResults.get(accountId) : cacheGetAgg(accountId, rangeKey());
    asOf = entry?.queryEnd ?? undefined;
  }
  const bounds = rangeBounds(range, asOf);
  void openRawEvents({ accountId, label, kind, deleted, ...bounds, rangeText: () => rangeText(range, mode) });
}

/**
 * 某账户的本地用量数据已被清除（本页弹窗或账户页发起）：该账户参与当前视图时作废其结果并重载
 * （事件库已删，重载会立即重新全量拉取）；页面隐藏时清掉 renderedFor，下次显示自然重载。
 */
function onLocalDataCleared(accountId) {
  const involved = selection === accountId || (isMergedView() && activeSources().cursorAccounts.some((a) => a.id === accountId));
  if (!involved) return;
  overviewResults.delete(accountId);
  renderedAt = 0;
  lastAttemptAt = 0;
  if (panelVisible) loadView(false);
  else renderedFor = "";
}

/** 本地扫描使用同一查询范围，其终点为开区间。 */
function scanParams(home, force, { start, end } = rangeBounds()) {
  if (start == null) return { days: null, home, force };
  return {
    key: scanKey(),
    sinceMs: start,
    untilMs: end + 1,
    home,
    force,
  };
}

function fetchLocal(key, home, force, bounds) {
  const options = { ...scanParams(home, force, bounds), ...(key === "local" ? { deviceIds: selectedDeviceIds() } : {}) };
  return LOCAL_SOURCES[key].fetch(options);
}

/** 合并多个账户的聚合结果（同模型逐项累加）。 */
function mergeAggregates(aggs) {
  const models = new Map();
  for (const agg of aggs) {
    for (const m of agg.models || []) {
      const cur = models.get(m.model);
      if (!cur) {
        models.set(m.model, { ...m });
        continue;
      }
      cur.events += m.events;
      cur.inputTokens += m.inputTokens;
      cur.outputTokens += m.outputTokens;
      cur.cacheReadTokens += m.cacheReadTokens;
      cur.cacheWriteTokens += m.cacheWriteTokens;
      cur.totalTokens += m.totalTokens;
      cur.equivalentUsd += m.equivalentUsd;
      cur.inputUsd += m.inputUsd;
      cur.outputUsd += m.outputUsd;
      cur.cacheReadUsd += m.cacheReadUsd;
      cur.cacheWriteUsd += m.cacheWriteUsd;
      cur.priced = cur.priced || m.priced;
    }
  }
  const list = [...models.values()].sort(
    (x, y) => y.equivalentUsd - x.equivalentUsd || y.totalTokens - x.totalTokens
  );
  const sum = (fn) => list.reduce((acc, m) => acc + fn(m), 0);
  const unpriced = list.filter((m) => !m.priced);
  return {
    models: list,
    totalEquivalentUsd: sum((m) => m.equivalentUsd),
    totalTokens: sum((m) => m.totalTokens),
    pricedModels: list.length - unpriced.length,
    unpricedModels: unpriced.length,
    unpricedTokens: unpriced.reduce((acc, m) => acc + m.totalTokens, 0),
    totalInputUsd: sum((m) => m.inputUsd),
    totalOutputUsd: sum((m) => m.outputUsd),
    totalCacheReadUsd: sum((m) => m.cacheReadUsd),
    totalCacheWriteUsd: sum((m) => m.cacheWriteUsd),
  };
}

function renderOverviewTable() {
  const body = el("#usage-overview-body");
  body.replaceChildren();
  const numTd = (text, title) => {
    const td = document.createElement("td");
    td.className = "num";
    td.textContent = text;
    if (title) td.title = title;
    return td;
  };

  const totals = { tokens: 0, equivalent: 0, planUsd: 0, planKnown: false };
  let hasData = false;
  const sources = overviewSourceOrder();
  const codexRows = sources.filter((source) => source.kind === "local").length;
  for (const key of activeSources().localKeys) {
    const price = localPlanMonthlyUsd(key);
    if (price != null) {
      totals.planUsd += price;
      totals.planKnown = true;
    }
  }

  // 一行一个来源：各 Cursor 账户（含已删除账户保留的数据）+ 本地 Codex / Claude 分析，按总 Token 降序；
  // 统计失败但有缓存数据的来源仍显示旧数字（状态列展示错误）。
  // 「数据更新」列为该来源用量数据的获取时间——各来源缓存时间可能不同，逐行展示。
  // 统计中 / 更新中的来源状态格带旋转指示并用强调色，避免与「完成」等静态文案混在一起看不出来。
  // 在用账户行的状态格提供「原始账单」；已删除账户行的名称旁标「已删除」，
  // 状态格放「原始账单」「编辑备注」与「删除统计数据」按钮（actions）。
  const sourceRow = ({
    kind,
    label,
    title,
    deleted,
    stateText,
    stateTitle,
    stateBad,
    statePending,
    at,
    agg,
    planText,
    ratioText,
    actions,
  }) => {
    const tr = document.createElement("tr");
    const nameTd = document.createElement("td");
    const ident = document.createElement("div");
    ident.className = "account-ident";
    const tag = document.createElement("span");
    tag.className = `tag kind-${kind}`;
    tag.textContent = kindLabel(kind);
    const name = document.createElement("span");
    name.className = "account-note";
    name.textContent = label;
    name.title = title || label;
    ident.append(tag, name);
    if (deleted) {
      const deletedTag = document.createElement("span");
      deletedTag.className = "tag deleted";
      deletedTag.textContent = translate("usage.deleted");
      ident.append(deletedTag);
    }
    nameTd.append(ident);
    if (agg?.source === "opencode" && agg.coverageGaps?.length) {
      const note = document.createElement("div");
      note.className = "muted small";
      note.textContent = translate("usage.incompleteHistory");
      nameTd.append(note);
    }

    const stateTd = document.createElement("td");
    if (statePending) {
      const pending = document.createElement("span");
      pending.className = "cell-pending";
      const spinner = document.createElement("span");
      spinner.className = "spinner";
      spinner.setAttribute("aria-hidden", "true");
      pending.append(spinner, stateText);
      stateTd.append(pending);
    } else {
      stateTd.textContent = stateText;
      if (stateBad) {
        stateTd.className = "cell-bad";
        stateTd.title = stateTitle || stateText;
      }
    }
    // 行内操作用紧凑图标按钮（与账户页操作列同款），含义放悬停提示，避免文字按钮撑长状态格
    for (const action of actions || []) {
      const btn = iconAction(action.icon, action.title || action.label);
      btn.classList.add("overview-action");
      btn.addEventListener("click", action.onClick);
      stateTd.append(btn);
    }

    const timeTd = document.createElement("td");
    if (Number.isFinite(at) && at > 0) {
      // 原始时间戳存 dataset，供定时器重算相对文案（否则文本会冻结在渲染时刻，如一直显示「刚刚」）
      timeTd.className = "usage-data-at";
      timeTd.dataset.at = String(at);
      timeTd.textContent = relativeFromUnixSeconds(at / 1000);
      timeTd.title = new Date(at).toLocaleString(locale(), { hour12: false });
    } else {
      timeTd.textContent = "—";
    }

    const planTd = document.createElement("td");
    planTd.textContent = planText || "—";

    if (agg) {
      totals.tokens += agg.totalTokens;
      totals.equivalent += agg.totalEquivalentUsd;
      hasData = true;
      tr.append(
        nameTd,
        stateTd,
        timeTd,
        planTd,
        numTd(fmtTokens(agg.totalTokens), fmtInt(agg.totalTokens)),
        numTd(fmtUsd(agg.totalEquivalentUsd)),
        numTd(ratioText || "—")
      );
    } else {
      tr.append(nameTd, stateTd, timeTd, planTd, numTd("—"), numTd("—"), numTd("—"));
    }
    body.append(tr);
  };

  for (const src of sources) {
    if (src.kind === "cursor") {
      const a = src.account;
      const result = src.result;
      const agg = result && result.agg ? result.agg : null;
      let stateText = "—";
      let stateBad = false;
      const statePending = !!result && result.state === "pending";
      if (statePending) {
        stateText = agg ? translate("trayPanel.updating") : translate("usage.calculating");
      } else if (result && result.state === "error") {
        stateText = agg ? translate("usage.updateFailed", result.error) : result.error;
        stateBad = true;
      } else if (result && result.state === "ok") {
        stateText = translate("settings.done");
      }
      // 月费统一按美元 / 月展示；各时间范围均用所选范围的等价费用除以完整月费。
      const { monthlyUsd: price } = accountPlanInfo(a);
      const planText = price != null ? translate("usage.month2", price) : "—";
      let ratioText = "—";
      if (agg && price > 0) ratioText = `${(agg.totalEquivalentUsd / price).toFixed(1)}×`;
      if (price != null) {
        totals.planUsd += price;
        totals.planKnown = true;
      }
      const label = accountLabel(a);
      sourceRow({
        kind: a.kind,
        label,
        // 同名账户靠悬停提示里的邮箱区分（与筛选 chip 的副行同一来源）
        title: usageIdentity(a).email || label,
        stateText,
        stateBad,
        statePending,
        at: result ? result.at : null,
        agg,
        planText,
        ratioText,
        actions: [
          {
            icon: "bill",
            label: translate("raw.usageEvents"),
            title: translate("usage.usageEventsForThisAccountInThe"),
            onClick: () => openRawBill({ accountId: a.id, kind: a.kind, label: accountLabel(a), deleted: false }),
          },
        ],
      });
    } else if (src.kind === "cursor-deleted") {
      // 已删除账户保留的数据：不再更新，状态列只标错误（切片失败）；套餐取删除时保留的信息
      const record = src.record;
      const result = src.result;
      const agg = result && result.agg ? result.agg : null;
      const stateBad = !!result && result.state === "error";
      const membership = record.membershipType || null;
      const price = planMonthlyUsd(membership);
      const planText = price != null ? translate("usage.month2", price) : "—";
      let ratioText = "—";
      if (agg && price > 0) ratioText = `${(agg.totalEquivalentUsd / price).toFixed(1)}×`;
      if (price != null) {
        totals.planUsd += price;
        totals.planKnown = true;
      }
      sourceRow({
        kind: "cursor",
        label: deletedLabel(record),
        deleted: true,
        // 读取失败时只显示短文案，完整错误放悬停提示，避免撑开 / 裁掉旁边的按钮
        stateText: stateBad ? translate("usage.readFailed") : translate("usage.dataAsOf", fmtDeletedAt(record.deletedAt)),
        stateTitle: stateBad ? result.error : "",
        stateBad,
        statePending: false,
        at: result ? result.at : null,
        agg,
        planText,
        ratioText,
        actions: [
          {
            icon: "bill",
            label: translate("raw.usageEvents"),
            title: translate("usage.retainedUsageEventsForThisAccountIn"),
            onClick: () => openRawBill({ accountId: record.accountId, label: deletedLabel(record), deleted: true }),
          },
          {
            icon: "edit",
            label: translate("audit.accountUpdate"),
            title: translate("usage.editTheNoteOrPermanentlyRemoveApi"),
            onClick: () => void onEditDeletedAccount(record),
          },
          {
            icon: "plan",
            label: translate("audit.usageDataPlan"),
            title: translate("usage.chooseAPlanTierForMonthlyFee"),
            onClick: () => void onEditDeletedPlan(record),
          },
          {
            icon: "delete",
            label: translate("audit.usageDataDelete"),
            title: translate("usage.permanentlyDeleteRetainedStatisticsForThisDeleted"),
            onClick: () => void onDeleteUsageData(record),
          },
        ],
      });
    } else {
      // 用量无法分账户：整个来源的等价费用除以同平台全部已知账户月费。
      const local = src.result;
      const localAgg = src.agg;
      const price = src.kind === "local" && codexRows > 1 ? null : localPlanMonthlyUsd(src.kind);
      let localState = "—";
      let localBad = false;
      const localPending = !!local && local.state === "pending";
      if (localPending) {
        localState = localAgg ? translate("trayPanel.updating") : translate("usage.calculating");
      } else if (local && local.state === "error") {
        localState = localAgg ? translate("usage.updateFailed", local.error) : local.error;
        localBad = true;
      } else if (local && local.state === "ok") {
        localState = src.device ? translate("settings.done") : translate("usage.sessions", local.scan.sessions);
      }
      sourceRow({
        kind: LOCAL_SOURCES[src.kind].tag,
        label: src.label,
        stateText: localState,
        stateBad: localBad,
        statePending: localPending,
        at: local ? local.at : null,
        agg: localAgg,
        planText: price != null ? translate("usage.month2", price) : "—",
        ratioText: localAgg && price > 0
          ? `${(localAgg.totalEquivalentUsd / price).toFixed(1)}×` : "—",
      });
    }
  }

  if (hasData) {
    const tr = document.createElement("tr");
    tr.className = "total-row";
    const label = document.createElement("td");
    label.textContent = translate("snapshot.total");
    const spacer = document.createElement("td");
    const timeSpacer = document.createElement("td");
    const planTd = document.createElement("td");
    planTd.textContent = totals.planKnown ? translate("usage.month2", totals.planUsd) : "—";
    // 未知套餐仅不计入分母，其用量仍包含在全部等价费用中。
    const totalRatio =
      totals.planUsd > 0 ? `${(totals.equivalent / totals.planUsd).toFixed(1)}×` : "—";
    tr.append(
      label,
      spacer,
      timeSpacer,
      planTd,
      numTd(fmtTokens(totals.tokens), fmtInt(totals.tokens)),
      numTd(fmtUsd(totals.equivalent)),
      numTd(totalRatio)
    );
    body.append(tr);
  }
}

/**
 * 用 overviewResults 中当前已有数据（含缓存种子与刚完成的来源）合并渲染结果区。
 * 渐进调用：每个来源完成后都重新合并一次，图表随数据逐步细化。
 * 参与合并的来源由 activeSources 决定（全部总览 / 多选子集 / 仅已删除账户）。
 * 返回合并结果，无任何可用数据时返回 null（不主动隐藏结果区）。
 */
function renderOverviewMerged() {
  const active = activeSources();
  const cursorAccounts = active.cursorAccounts;
  const aggs = [];
  const ats = [];
  const openCodeWorkspaces = [];
  let planUsd = null;
  let cursorCount = 0;
  let deletedCount = 0;
  const takePrice = (price) => {
    if (price != null) planUsd = (planUsd ?? 0) + price;
  };
  const takeCursor = (r) => {
    aggs.push(r.agg);
    if (Number.isFinite(r.at)) ats.push(r.at);
  };
  for (const a of cursorAccounts) {
    takePrice(accountPlanInfo(a).monthlyUsd);
    const r = overviewResults.get(a.id);
    if (!r || !r.agg) continue;
    cursorCount += 1;
    takeCursor(r);
    if (a.kind === "opencode") openCodeWorkspaces.push(r.agg.modelPerformance);
  }
  // 与账单表同一口径：有用量或读取失败时显示；已知月费不依赖这轮读取是否成功。
  if (active.includeDeleted) {
    for (const record of deletedRecords) {
      const r = overviewResults.get(record.accountId);
      if (!r || (r.state !== "error" && !hasUsage(r.agg))) continue;
      takePrice(planMonthlyUsd(record.membershipType));
      if (!r.agg) continue;
      deletedCount += 1;
      takeCursor(r);
    }
  }
  const localNames = [];
  for (const key of active.localKeys) {
    takePrice(localPlanMonthlyUsd(key));
    const local = overviewResults.get(key);
    const scanAgg = local && local.scan ? local.scan.aggregate : null;
    if (!scanAgg) continue;
    aggs.push(scanAgg);
    localNames.push(LOCAL_SOURCES[key].mergedName);
    if (Number.isFinite(local.at)) ats.push(local.at);
  }
  if (!aggs.length) return null;

  const merged = mergeAggregates(aggs);
  const sources = [];
  if (cursorCount && deletedCount) {
    sources.push(translate("usage.activeAccountsPlusDeleted", cursorCount + deletedCount, deletedCount));
  } else if (cursorCount) {
    sources.push(translate("usage.activeAccounts", cursorCount));
  } else if (deletedCount) {
    sources.push(translate("usage.deletedCursorAccounts", deletedCount));
  }
  sources.push(...localNames);
  const tail = translate("usage.ratioEquivalentCostInRangeTotalKnown", isHourlyMode() ? `${hourlyTail()}；` : "");
  const title = selection === "all" ? translate("usage.allSources") : isDeletedSelection() ? translate("usage.deletedAccounts") : translate("usage.selectedSources");
  renderAggregate(merged, {
    modelPerformance: active.localKeys.includes("local") ? overviewResults.get("local")?.scan?.modelPerformance || {} : null,
    openCodePerformance: openCodeWorkspaces.length ? mergeOpenCodePerformance(openCodeWorkspaces) : null,
    plan: { monthlyUsd: planUsd, equivalentUsd: merged.totalEquivalentUsd },
    metaText: translate("usage.combinedEquivalentCostsAtOfficialApiRates", title, rangeText(), sources.join(" + "), tail),
    dailySources: collectDailySources(),
  });
  // 合并视图的数据时间取最早的来源时间（保守口径）
  markUpdated(ats.length ? Math.min(...ats) : Date.now());
  return merged;
}

// 上次总览加载的跨度签名：跨度切换后不复用上一跨度的内存结果作种子（口径不同会串数）
let overviewSpanSig = "";

/**
 * 已删除账户保留的数据：没有 localStorage 缓存，切片是纯本地操作——同跨度的上轮结果作种子
 * （previous），随后为每条记录发起切片，每条完成后重绘账单表与合并结果。总览与「已删除」视图共用。
 */
function startDeletedJobs(previous, seq, bounds) {
  for (const record of deletedRecords) {
    const prev = previous.get(record.accountId);
    overviewResults.set(record.accountId, {
      state: "pending",
      agg: (prev && prev.agg) || null,
      at: prev ? prev.at : record.syncedAt,
      queryEnd: prev?.queryEnd,
    });
  }
  return deletedRecords.map((record) =>
    fetchArchivedAggregate(record.accountId, bounds)
      .then((entry) => {
        if (seq !== loadSeq) return;
        overviewResults.set(record.accountId, { state: "ok", ...entry, queryEnd: bounds.end });
      })
      .catch((error) => {
        if (seq !== loadSeq) return;
        const prev = overviewResults.get(record.accountId) || {};
        overviewResults.set(record.accountId, {
          ...prev, state: "error", error: resetError(error),
        });
      })
      .then(() => {
        if (seq !== loadSeq) return;
        renderOverviewTable();
        renderOverviewMerged();
      })
  );
}

/** 已删除账户切片失败的条数（状态提示用）。 */
function deletedFailedCount() {
  return deletedRecords.filter((record) => {
    const r = overviewResults.get(record.accountId);
    return r && r.state === "error";
  }).length;
}

/**
 * 合并视图加载：全部总览 / 多选子集 / 仅已删除账户共用。参与来源由 activeSources 决定，
 * 每个来源完成后立即合并重绘；「已删除」是整体项，包含全部已删除账户保留的数据。
 */
async function loadOverview(force, seq) {
  const startKey = selectionKey();
  const bounds = rangeBounds();
  const { cursorAccounts, localKeys, includeDeleted } = activeSources();
  el("#usage-overview").hidden = false;
  const spanSig = `${rangeKey()}:${scanKey()}`;
  const previous = spanSig === overviewSpanSig ? new Map(overviewResults) : new Map();
  overviewSpanSig = spanSig;
  overviewResults.clear();

  // 1) 缓存种子：先用缓存（含过期缓存）填充各来源并立即渲染卡片 / 图表 / 明细。
  //    有效期内的来源直接标「完成」，不再进入「更新中…」；全部新鲜时静默完成（不弹提示），
  //    这样账户同步预取过用量后再进本页，看起来就是「不重新统计」。
  const ttl = effectiveTtlMs();
  for (const a of cursorAccounts) {
    const cached = getCachedAgg(a);
    const prev = previous.get(a.id);
    const agg = (cached && cached.agg) || (prev && prev.agg) || null;
    const at = cached ? cached.at : prev && prev.at;
    const fresh = !force && !!cached && Date.now() - cached.at < ttl
      && (a.kind !== "opencode" || (cached.agg.modelPerformance && !cached.agg.timingBackfillPending));
    overviewResults.set(a.id, { state: fresh ? "ok" : "pending", agg, at });
  }
  // 本地扫描来源（Codex / Claude）：缓存种子，与 Cursor 账户同一口径
  for (const key of localKeys) {
    const cachedEntry = getCachedLocal(key, null);
    // GPT 的种子只取当前设备集合的缓存，防止混入上一视图的分项。
    const prev = key === "local" ? null : previous.get(key);
    const scan = (cachedEntry && cachedEntry.scan) || (prev && prev.scan) || null;
    const at = cachedEntry ? cachedEntry.at : prev && prev.at;
    const fresh = !force && !!cachedEntry && !cachedEntry.stale && Date.now() - cachedEntry.at < ttl;
    overviewResults.set(key, { state: fresh ? "ok" : "pending", scan, at });
  }
  renderOverviewTable();
  renderOverviewMerged();
  // 加载进度不再弹 toast：无缓存时骨架屏占位，有缓存时顶部「更新中…」+ 状态列体现
  clearStatus();

  // 已删除账户保留的数据：账户增删后先刷新记录列表（放在缓存种子渲染之后，不耽误首屏）。
  // 刷新会重建 chip 并清理失效选中项（如已删除记录全部清空），视图身份变了就改走新视图的加载
  let deletedJobs = [];
  if (includeDeleted) {
    if (deletedDirty) {
      const switched = await refreshDeletedRecords();
      if (switched || seq !== loadSeq || selectionKey() !== startKey) return;
    }
    deletedJobs = startDeletedJobs(previous, seq, bounds);
  }

  // 2) 本地 Codex / Claude 扫描与各 Cursor 账户并行拉取，每个来源完成后立即合并重绘
  //   （有效期内的来源在 usage_data 中直接命中缓存，不会走网络）
  const scanJobs = localKeys.map((key) =>
    fetchLocal(key, null, force, bounds)
      .then((entry) => {
        if (seq !== loadSeq) return;
        overviewResults.set(key, { state: "ok", scan: entry.scan, at: entry.at });
      })
      .catch((error) => {
        if (seq !== loadSeq) return;
        if (String(error).includes("sync_cancelled")) return;
        const prev = overviewResults.get(key) || {};
        const fallback = error && error.usageCache;
        overviewResults.set(key, {
          state: "error",
          error: resetError(error),
          scan: (fallback && fallback.scan) || prev.scan,
          at: (fallback && fallback.at) || prev.at,
        });
      })
      .then(() => {
        if (seq !== loadSeq) return;
        renderOverviewTable();
        renderOverviewMerged();
      })
  );

  // Cursor 账户：「刷新」按钮（force）强制全量重拉事件库，其余走后端 auto 模式
  let next = 0;
  const lane = async () => {
    while (next < cursorAccounts.length) {
      const acc = cursorAccounts[next];
      next += 1;
      try {
        const entry = await fetchAggregate(acc, { force, full: force }, bounds);
        if (seq !== loadSeq) return;
        overviewResults.set(acc.id, { state: "ok", agg: entry.agg, at: entry.at });
      } catch (error) {
        if (seq !== loadSeq) return;
        const prev = overviewResults.get(acc.id) || {};
        const fallback = error && error.usageCache;
        overviewResults.set(acc.id, {
          state: "error",
          error: resetError(error),
          agg: (fallback && fallback.agg) || prev.agg,
          at: (fallback && fallback.at) || prev.at,
        });
      }
      if (seq !== loadSeq) return;
      renderOverviewTable();
      renderOverviewMerged();
    }
  };
  await Promise.all([
    ...Array.from({ length: Math.min(OVERVIEW_CONCURRENCY, cursorAccounts.length) }, lane),
    ...scanJobs,
    ...deletedJobs,
  ]);
  if (seq !== loadSeq) return;

  renderOverviewTable();
  const merged = renderOverviewMerged();
  const failed = cursorAccounts.filter((a) => {
    const r = overviewResults.get(a.id);
    return r && r.state === "error";
  }).length;
  const deletedFailed = includeDeleted ? deletedFailedCount() : 0;
  const deletedShown =
    includeDeleted && deletedRecords.some((record) => hasUsage((overviewResults.get(record.accountId) || {}).agg));
  const localFailed = localKeys.filter((key) => {
    const local = overviewResults.get(key);
    return local && local.state === "error";
  });

  if (merged) {
    const warns = [];
    if (failed) warns.push(translate("usage.activeAccountsWithErrors", failed));
    if (deletedFailed) warns.push(translate("usage.deletedAccountsWithUnreadableUsage", deletedFailed));
    for (const key of localFailed) warns.push(translate("usage.scanFailed", LOCAL_SOURCES[key].mergedName));
    if (warns.length) setStatus("warn", () => translate("usage.seeTheTableAboveCachedDataIs", warns.join("；")));
    else if (!merged.models.length && !Object.keys(lastAggRender?.opts.modelPerformance || {}).length
      && !lastAggRender?.opts.openCodePerformance?.size) setStatus("warn", () => translate("usage.noUsageRecordsInThisDateRange"));
    else if (selection === "all" && !cursorAccounts.length && !deletedShown) {
      setStatus("", () => translate("usage.noOnlineUsageAccountsAddedTheOverview"));
    } else clearStatus();
    return;
  }
  // 什么都没合并出来：区分「没有来源」「全部失败」与「所选范围内确实没有用量」
  const sourceCount = cursorAccounts.length + localKeys.length + (includeDeleted ? deletedRecords.length : 0);
  if (!sourceCount) setStatus("", () => isDeletedSelection() ? translate("usage.noRetainedStatisticsForDeletedAccounts") : translate("usage.noSourcesToAnalyze"));
  else if (failed + deletedFailed + localFailed.length >= sourceCount) {
    setStatus("bad", () => translate("usage.allSourcesFailedCheckTokensAndLocal"));
  } else setStatus("warn", () => translate("usage.noUsageRecordsInThisDateRange"));
}

function openCodeMeta(account, agg) {
  const first = agg.coverageStart ? new Date(agg.coverageStart).toLocaleString(locale()) : translate("usage.initialSyncIncomplete");
  const coverage = agg.coverageGaps?.length ? translate("usage.historyHasGapsInThisRange") : "";
  const check = agg.reconciliation;
  const reconciliation = check?.state === "pending" ? translate("usage.checkingOfficialSummary")
    : check?.state === "matched" ? translate("usage.officialModelTokenTotalsMatchForUtc", check.date)
    : check?.state === "different" ? translate("usage.totalsDifferFromTheOfficialSummaryFor", check.date)
    : check?.state === "unavailable" || check?.state === "incomplete"
      ? translate("usage.officialSummaryComparisonTemporarilyUnavailable") : "";
  return accountLabel(account) + " · " + rangeText() + translate("usage.workspaceUsageIncludesAllMembersAndService") + first
    + coverage + reconciliation + translate("usage.theFirstSyncCoversThePast30");
}

function renderCursorAccount(account, agg, at) {
  account = getAccounts().find((a) => a.id === account.id) || account;
  if (account.kind === "opencode") {
    renderAggregate(agg, {
      openCodePerformance: mergeOpenCodePerformance([agg.modelPerformance]),
      plan: { monthlyUsd: accountPlanInfo(account).monthlyUsd, equivalentUsd: agg.totalEquivalentUsd },
      metaText: openCodeMeta(account, agg),
      dailySources: [{ label: accountLabel(account), totalTokens: agg.totalTokens, daily: agg.daily || [], hourly: agg.hourly || [] }],
    });
    markUpdated(at);
    if (agg.coverageGaps?.length) setStatus("warn", () => translate("usage.historyIsIncompleteForThisRangeShowing"));
    else if (agg.models.length === 0) setStatus("warn", () => translate("usage.noArchivedOfficialModelCallsInThis"));
    return;
  }
  const price = accountPlanInfo(account).monthlyUsd;
  const tail = translate("usage.ratioEquivalentCostInRangeMonthlyFee", isHourlyMode() ? `${hourlyTail()}；` : "");
  renderAggregate(agg, {
    plan: { monthlyUsd: price, equivalentUsd: agg.totalEquivalentUsd },
    metaText: translate("usage.modelsEquivalentCostsAtOfficialApiRates", accountLabel(account), rangeText(), agg.models.length, tail),
    dailySources: [
      { label: accountLabel(account), totalTokens: agg.totalTokens, daily: agg.daily || [], hourly: agg.hourly || [] },
    ],
  });
  markUpdated(at);
  if (agg.models.length === 0) setStatus("warn", () => translate("usage.noUsageRecordsInThisDateRange"));
}

async function loadCursorAccount(account, force, seq) {
  // 先渲染缓存（含过期缓存），再后台拉取最新数据（进度不弹 toast，见骨架屏与「更新中…」）
  const cached = getCachedAgg(account);
  if (cached) renderCursorAccount(account, cached.agg, cached.at);
  try {
    const entry = await fetchAggregate(account, { force, full: force });
    if (seq !== loadSeq) return;
    clearStatus();
    renderCursorAccount(account, entry.agg, entry.at);
  } catch (error) {
    if (seq !== loadSeq) return;
    const fallback = (error && error.usageCache) || cached;
    if (fallback && fallback.agg) renderCursorAccount(account, fallback.agg, fallback.at);
    setStatus("bad", () => fallback ? translate("usage.updateFailedShowingCachedData", resetError(error)) : translate("usage.calculationFailed", resetError(error)));
  }
}

/** 单个本地来源（本地 Codex / Claude 分析）视图的结果区。 */
function renderLocalScan(key, scan, at) {
  const src = LOCAL_SOURCES[key];
  const rootsText = scan.roots.length ? scan.roots.join("、") : translate("usage.sessionFolderNotFound");
  const codex = key === "local";
  if (codex) {
    overviewResults.set("local", { state: "ok", scan, at });
    el("#usage-overview").hidden = false;
    renderOverviewTable();
  }
  const deviceNames = selectedDeviceIds().map(deviceLabel);
  renderAggregate(scan.aggregate, {
    modelPerformance: codex ? scan.modelPerformance || {} : null,
    plan: { monthlyUsd: localPlanMonthlyUsd(key), equivalentUsd: scan.aggregate.totalEquivalentUsd },
    metaText: key === "local"
      ? translate("usage.sessionsWithUsageCostsAtCurrentRates", src.title, rangeText(),
        new Intl.ListFormat(locale()).format(deviceNames) || translate("usage.allDevices"), scan.sessions)
      : translate("usage.scannedFilesSessionsFolder", src.title, rangeText(), scan.filesScanned, scan.sessions, rootsText),
    dailySources: codex ? collectDailySources() : [
      {
        label: src.label,
        totalTokens: scan.aggregate.totalTokens,
        daily: scan.aggregate.daily || [],
        hourly: scan.aggregate.hourly || [],
      },
    ],
  });
  markUpdated(at);
  if (scan.aggregate.models.length === 0 && !Object.keys(scan.modelPerformance || {}).length) {
    setStatus("warn", () => key === "local" ? src.emptyText : translate("usage.folder", src.emptyText, rootsText));
  }
}

async function loadLocalScan(key, force, seq) {
  const home = localHomeRaw(key) || null;
  // 先渲染缓存（含过期缓存），再后台重新扫描（进度不弹 toast，见骨架屏与「更新中…」）
  const cached = getCachedLocal(key, home);
  if (cached) renderLocalScan(key, cached.scan, cached.at);
  const btn = el(LOCAL_SOURCES[key].scanBtn);
  btn.disabled = true;
  try {
    const entry = await fetchLocal(key, home, force);
    if (seq !== loadSeq) return;
    clearStatus();
    renderLocalScan(key, entry.scan, entry.at);
  } catch (error) {
    if (seq !== loadSeq) return;
    if (String(error).includes("sync_cancelled")) return;
    const fallback = (error && error.usageCache) || cached;
    if (fallback && fallback.scan) renderLocalScan(key, fallback.scan, fallback.at);
    setStatus("bad", () => fallback ? translate("usage.scanFailedShowingCachedData", resetError(error)) : translate("settings.scanFailed", resetError(error)));
  } finally {
    btn.disabled = false;
  }
}

async function loadCurrent(force) {
  // 结果区仍展示着当前选择且未过期时无需重载。
  // 此判断必须在递增 loadSeq 之前：否则一次「无操作」的调用（如重复点击当前 chip）
  // 会作废在途加载却不开启新加载——lanes 提前退出、loading 永远无法复位，
  // 总览行从此冻结在「更新中…」，预取后的缓存重绘也全部被 loading 挡住。
  if (!force && isRenderedFresh()) return;
  cacheDirty = false; // 完整加载本身就会重读缓存
  // 作废所有在途加载，避免旧结果渲染到已切换的视图上
  const seq = ++loadSeq;
  loading = true;
  setLoadingHint(true);
  try {
    if (isMergedView()) {
      await loadOverview(force, seq);
    } else if (isLocalSelection()) {
      await loadLocalScan(selection, force, seq);
    } else {
      const account = currentAccount();
      if (!account) {
        selectedKeys.clear();
        rebuildChips();
        applyVisibility();
        await loadOverview(force, seq);
      } else {
        await loadCursorAccount(account, force, seq);
      }
    }
  } catch (error) {
    // 统计编排本身异常（各来源的拉取失败已在内部消化）——必须可见，
    // 否则表现为状态列永远停在「统计中…」的无声冻结
    console.error(translate("usage.usageCalculationError"), error);
    if (seq === loadSeq) setStatus("bad", () => translate("usage.calculationFailedSelectRefreshToRetry", resetError(error)));
  } finally {
    if (seq === loadSeq) {
      loading = false;
      setLoadingHint(false);
      // 全部失败等场景什么都没渲染出来，不能让骨架屏永远转下去
      if (el("#usage-results").hidden) el("#usage-skeleton").hidden = true;
      // 记录本轮加载完成时间：失败来源不再把整页拖成永久过期（见 isRenderedFresh）
      lastAttemptAt = Date.now();
      if (plansDirty && panelVisible) rerenderFromCache();
    }
  }
}

/** 统计进行中的界面提示：窗口顶部悬浮胶囊（旋转指示 + 文案）显隐，刷新按钮图标同步旋转。 */
function setLoadingHint(on) {
  el("#usage-loading").hidden = !on;
  el("#usage-refresh").classList.toggle("busy", on);
}

/**
 * 统一加载入口：发起加载后按同步段结果决定骨架屏与提示文案——
 * loadCurrent 的同步段会用缓存种子立即渲染（stale-while-revalidate），
 * 走完后结果区仍隐藏说明新视图 / 新跨度无任何缓存，露出骨架占位并提示「统计中…」；
 * 已有旧数据在展示则提示「更新中…」。首个结果渲染（renderAggregate）时骨架自动隐藏。
 */
function loadView(force) {
  const done = loadCurrent(!!force);
  const nothingShown = el("#usage-results").hidden;
  el("#usage-skeleton").hidden = !nothingShown;
  el("#usage-loading-text").textContent = nothingShown ? translate("usage.calculating") : translate("trayPanel.updating");
  return done;
}

let manualRefresh = null;
// 总览只并发加载两行。账户刷新可能先完成，尚未轮到的工作区也已安排全量同步。
const manualOpenCodeIds = new Set();
function refreshUsage() {
  if (manualRefresh) return manualRefresh;
  const initialSelection = selectionKey();
  const active = isMergedView() ? activeSources() : {
    cursorAccounts: currentAccount() ? [currentAccount()] : [],
    localKeys: isLocalSelection() ? [selection] : [],
  };
  for (const account of active.cursorAccounts) {
    if (account.kind === "opencode") manualOpenCodeIds.add(account.id);
  }
  // 同步独立于当前来源和图表加载，状态由同步进度组件展示。
  void syncCodexUsage("manual");
  manualRefresh = loadView(true).finally(() => {
    manualRefresh = null;
    manualOpenCodeIds.clear();
    if (initialSelection !== selectionKey()) {
      renderedFor = "";
      if (panelVisible) loadView(false);
    }
  });
  const kinds = new Set(active.localKeys.map((key) => LOCAL_SOURCES[key].tag));
  const ids = [...new Set([
    ...active.cursorAccounts.map((a) => a.id),
    ...getAccounts().filter((a) => kinds.has(a.kind)).map((a) => a.id),
  ])];
  if (ids.length) void refreshAccounts(ids);
  return manualRefresh;
}

let codexReloadRequested = 0;
let codexReloadTask = null;

/** 本机入库 / 同步完成只更新 GPT，保留其它来源正在进行的加载与已显示的数据。 */
function reloadCodexView() {
  // 读取期间窗口可能被隐藏；再次显示时也必须合并这次写入的缓存。
  cacheDirty = true;
  codexReloadRequested += 1;
  if (codexReloadTask) return codexReloadTask;
  codexReloadTask = Promise.resolve().then(async () => {
    let handled;
    do {
      handled = codexReloadRequested;
      const merged = isMergedView();
      if (merged ? !activeSources().localKeys.includes("local") : selection !== "local") return;
      if (!panelVisible) {
        cacheDirty = true;
        renderedAt = 0;
        lastAttemptAt = 0;
        renderedFor = "";
        return;
      }
      const seq = loadSeq;
      const view = selectionKey();
      const current = () => panelVisible && seq === loadSeq && view === selectionKey() && handled === codexReloadRequested;
      try {
        const entry = await fetchCodexScan({
          ...scanParams(merged ? null : localHomeRaw("local"), true),
          deviceIds: selectedDeviceIds(), archiveOnly: true,
        });
        if (!current()) continue;
        if (merged) {
          overviewResults.set("local", { state: "ok", scan: entry.scan, at: entry.at });
          renderOverviewTable();
          renderOverviewMerged();
        } else renderLocalScan("local", entry.scan, entry.at);
      } catch (error) {
        if (!current() || String(error).includes("sync_cancelled")) continue;
        if (merged) {
          const previous = overviewResults.get("local") || {};
          overviewResults.set("local", { ...previous, state: "error", error: resetError(error) });
          renderOverviewTable();
        } else setStatus("warn", () => translate("usage.couldNotReadGptUsageKeepingThe", resetError(error)));
      }
    } while (handled !== codexReloadRequested);
  }).finally(() => { codexReloadTask = null; });
  return codexReloadTask;
}

/* ---------- 统一刷新：账户刷新联动预取 / 跨窗口缓存联动 ---------- */

/**
 * 把共享缓存里比 overviewResults 更新的条目合并进来（不发起任何拉取）。
 * 只替换获取时间变新的来源，其余（含失败态）保持原状；返回是否有变化。
 */
function applyCacheToOverview() {
  let changed = false;
  const take = (key, cached, field) => {
    if (!cached) return;
    const prev = overviewResults.get(key);
    if (prev && (prev.at > cached.at || (prev.at === cached.at && prev[field] === cached[field]))) return;
    overviewResults.set(key, { state: "ok", [field]: cached[field], at: cached.at });
    changed = true;
  };
  const active = activeSources();
  for (const a of active.cursorAccounts) take(a.id, getCachedAgg(a), "agg");
  for (const key of active.localKeys) take(key, getCachedLocal(key, null), "scan");
  return changed;
}

/**
 * 用共享缓存里的最新条目原地重绘当前视图，不发起任何拉取——后台预取 / 托盘写入到本页的
 * 唯一落点，其它来源不会因此被顺带重新统计。结果区未展示当前视图（隐藏中 / 跨零点后键
 * 变化）时不动，交给随后的 loadView 走常规新鲜度判断。
 */
function rerenderFromCache() {
  if (renderedFor !== selectionKey()) return;
  const planChanged = plansDirty;
  plansDirty = false;
  if (isDeletedSelection()) return; // 数据不在共享缓存里，无需重绘
  if (isMergedView()) {
    const changed = applyCacheToOverview();
    // 状态列总要落地（预取失败的来源从「更新中…」转为错误态），数据没变则不重画卡片与图表
    renderOverviewTable();
    if (changed || planChanged) renderOverviewMerged();
    return;
  }
  if (isLocalSelection()) {
    const cached = getCachedLocal(selection, localHomeRaw(selection) || null);
    if (cached && (cached.at >= renderedAt)) {
      renderLocalScan(selection, cached.scan, cached.at);
    } else if (planChanged && lastAggRender) {
      renderAggregate(lastAggRender.agg, { ...lastAggRender.opts,
        plan: { monthlyUsd: localPlanMonthlyUsd(selection), equivalentUsd: lastAggRender.agg.totalEquivalentUsd } });
      if (selection === "local") renderOverviewTable();
    }
    return;
  }
  const account = currentAccount();
  const cached = account ? getCachedAgg(account) : null;
  if (cached && (cached.at >= renderedAt)) {
    renderCursorAccount(account, cached.agg, cached.at);
  } else if (account && planChanged && lastAggRender) renderCursorAccount(account, lastAggRender.agg, renderedAt);
}

/**
 * 共享缓存有更新（本页预取完成 / 对端窗口写入）后的落点：可见时合并 250ms 从缓存重绘；
 * 隐藏时只记脏标记，下次显示先重绘再走常规新鲜度判断。刻意不作废整页新鲜度——
 * 否则会连带把其它未过期来源一起重新统计（表现为一个账户刷新完、所有行都变「更新中…」）。
 */
function scheduleRerenderFromCache() {
  if (!panelVisible) {
    cacheDirty = true;
    return;
  }
  clearTimeout(rerenderTimer);
  rerenderTimer = setTimeout(() => {
    if (!panelVisible) {
      cacheDirty = true;
      return;
    }
    if (loading) return;
    // 结果区尚未展示当前视图（首次加载全部失败 / 跨零点后今日键变化）：走常规加载，
    // 刚写入的缓存会直接命中，其余来源按新鲜度决定
    if (renderedFor === selectionKey()) rerenderFromCache();
    else loadView(false);
  }, 250);
}

/**
 * 对比上次账户快照：lastRefreshAt 变化且非 0 的为「状态刚刷新过」（触发用量预取）；
 * Cursor 账户的 API 开关变化时重算统计；token 变化的为「凭据刚更换」，旧用量缓存作废
 * （Cursor 的 token 不会自动轮换，变化只可能来自用户编辑）。首批快照只登记。
 */
function diffAccounts(list) {
  const ids = new Set(list.map((a) => a.id));
  for (const id of [...seenAccounts.keys()]) {
    if (!ids.has(id)) seenAccounts.delete(id);
  }
  const refreshed = [];
  const rekeyed = [];
  const refiltered = [];
  for (const a of list) {
    const at = Number(a.lastRefreshAt) || 0;
    const prev = seenAccounts.get(a.id);
    seenAccounts.set(a.id, { at, token: a.token, ignoreApiModels: !!a.ignoreApiModels });
    if (!seenInitialized) continue;
    if (at > 0 && at !== (prev && prev.at)) refreshed.push(a);
    if (prev && a.kind === "cursor" && a.token !== prev.token) rekeyed.push(a);
    if (prev && a.kind === "cursor" && !!a.ignoreApiModels !== prev.ignoreApiModels) refiltered.push(a);
  }
  seenInitialized = true;
  return { refreshed, rekeyed, refiltered };
}

/**
 * 统一刷新的用量侧：不论从哪个入口刷新账户状态（账户页 / 托盘 / 定时 / 本页「刷新」），
 * 都后台按当前跨度强制预取对应来源的用量写入共享缓存，完成后本页只从缓存重绘
 * （rerenderFromCache）——这是定时刷新抵达本页的唯一路径。
 * Cursor / OpenCode 按账户预取；手动刷新沿用本地扫描联动。
 * 账户定时刷新不触发共享日志扫描，共享日志由全局调度独立通知。
 * 缓存足够新（刚被本页或托盘拉过）时跳过；并发去重由 usage_data 的 in-flight 表保证
 * （与本页「刷新」正在进行的强制统计撞车时复用同一请求）。
 * 总览可见且不在加载中时，把预取中的来源标成「更新中…」，失败则显示错误并保留旧数据。
 */
function prefetchUsageFor(accounts, { includeLocal = true, forceLocal = false } = {}) {
  const jobs = [];
  let marked = false;
  // 合并视图可见时把预取中的来源标成「更新中…」（不在所选集合里的来源没有条目，标不上，天然跳过）
  const canMark = panelVisible && !loading && isMergedView() && renderedFor === selectionKey();
  const enqueue = (key, fetchPromise) => {
    const prev = canMark ? overviewResults.get(key) : null;
    const pending = prev ? { ...prev, state: "pending" } : null;
    if (prev) {
      overviewResults.set(key, pending);
      marked = true;
    }
    jobs.push(
      fetchPromise.catch((error) => {
        if (pending && overviewResults.get(key) === pending) {
          overviewResults.set(key, { ...pending, state: "error", error: resetError(error) });
        }
      })
    );
  };
  for (const a of accounts) {
    if (a.kind !== "cursor" && a.kind !== "opencode") continue;
    if (a.kind === "opencode" && manualOpenCodeIds.has(a.id)) continue;
    const cached = cacheGetAgg(a.id, rangeKey());
    if (cached && Date.now() - cached.at < PREFETCH_MIN_AGE_MS) continue;
    // 预取只增量同步事件库（sync），不走「刷新」按钮的全量重拉
    enqueue(a.id, fetchAggregate(a, { force: true }));
  }
  // 全局任务或同类账户手动刷新时重扫；其余手动刷新沿用临近过期时顺带重扫的行为。
  // 60s 内已有新数据时复用，避免同一次 GPT 同步通知重复扫描。
  for (const key of includeLocal ? LOCAL_KEYS : []) {
    const minAge = forceLocal || accounts.some((a) => a.kind === LOCAL_SOURCES[key].tag)
      ? PREFETCH_MIN_AGE_MS
      : Math.max(effectiveTtlMs() - PREFETCH_MIN_AGE_MS, PREFETCH_MIN_AGE_MS);
    const cached = getCachedLocal(key, "");
    if (cached && Date.now() - cached.at < minAge) continue;
    enqueue(key, fetchLocal(key, null, true));
  }
  if (marked) renderOverviewTable();
  if (!jobs.length) return;
  return Promise.allSettled(jobs).then(() => scheduleRerenderFromCache());
}

/** 对端窗口写入的缓存键是否影响当前视图（跨度不同则无需重渲染）。 */
function cacheKeyAffectsCurrentView(key) {
  // 「已删除」视图的数据只来自本地事件库，不受共享缓存影响
  if (isDeletedSelection()) return false;
  if (!key || !key.startsWith(USAGE_CACHE_PREFIX)) return true; // 通配 / 整体清理保守处理
  const rest = key.slice(USAGE_CACHE_PREFIX.length);
  if (rest.startsWith("agg:")) {
    const suffix = `:${rangeKey()}`;
    if (isLocalSelection() || !rest.endsWith(suffix)) return false;
    if (selection === "all") return true;
    // 键形如 agg:<accountId>:<rangeKey>：只有该账户在当前视图里才需要重绘
    const accountId = rest.slice("agg:".length, rest.length - suffix.length);
    return isMultiSelection() ? selectedKeys.has(accountId) : accountId === selection;
  }
  for (const localKey of LOCAL_KEYS) {
    const prefix = LOCAL_SOURCES[localKey].cachePrefix;
    if (!rest.startsWith(prefix)) continue;
    if (!activeSources().localKeys.includes(localKey)) return false;
    if (localKey === "local") return rest === `${prefix}${scanKey()}::${selectedDeviceIds().join(",")}`;
    return rest.slice(prefix.length).startsWith(`${scanKey()}:`);
  }
  return true;
}

/* ---------- 初始化 ---------- */

function clearRangeErrors() {
  for (const field of el("#usage-range-custom").querySelectorAll('[aria-invalid="true"]')) {
    field.setCustomValidity("");
    field.removeAttribute("aria-invalid");
  }
}

function updateRangeLimits(now = new Date()) {
  if (period === "custom") {
    el("#usage-range-start").max = localYmd(now) + "T23:00";
    el("#usage-range-end").max = localHourValue(firstLocalHour(now, 1));
  } else {
    const range = currentRange();
    el("#usage-range-next").disabled = !range || range.until > now;
  }
}

/** 同步已应用的范围。时钟更新只调整上限，保留尚未提交的输入。 */
function syncRangeControls() {
  closeRangePicker?.();
  for (const btn of el("#usage-period").querySelectorAll("[data-period]")) {
    const on = btn.dataset.period === period;
    btn.classList.toggle("active", on);
    btn.setAttribute("aria-selected", on ? "true" : "false");
  }
  const range = currentRange();
  const custom = period === "custom";
  el("#usage-range-nav").hidden = !range || custom;
  el("#usage-range-label").textContent = rangeText();
  updateRangeLimits();
  clearRangeErrors();
  el("#usage-range-custom").hidden = !custom;
  if (custom) {
    el("#usage-range-start").value = localHourValue(range.start);
    el("#usage-range-end").value = localHourValue(range.until);
  }
}

/** 范围变化后的统一收尾：先隐藏结果区再加载（有缓存立即重绘，无缓存露骨架），不残留旧口径的数字。 */
function applyRangeChange() {
  syncRangeControls();
  applyVisibility();
  loadView(false);
}

/** 主窗口从托盘重新打开时回到默认范围（日 / 今天）；已是默认范围则不动。 */
function resetRangeToToday() {
  const today = dayStartMs(0);
  if (period === "day" && anchor.getTime() === today) return;
  period = "day";
  anchor = new Date(today);
  syncRangeControls();
  applyVisibility();
  if (panelVisible) loadView(false);
}

/** 日 / 周 / 月以今天所在周期为起点，自定义沿用上次应用的起止整点。 */
function setPeriod(next) {
  if (!PERIODS.includes(next) || next === period) return;
  period = next;
  if (next === "custom" && !customHours) {
    const now = new Date();
    setCustomHours(addLocalDays(now, -6), nextLocalHour(now));
  }
  if (next !== "custom" && next !== "all") anchor = new Date(dayStartMs(0));
  applyRangeChange();
}

/** 日、周、月按周期翻页，最晚翻到当前周期。 */
function shiftRange(direction) {
  const range = currentRange();
  if (!range || period === "custom") return;
  const now = new Date();
  if (direction > 0 && range.until > now) return;
  if (period === "day") anchor = addLocalDays(anchor, direction);
  else if (period === "week") anchor = addLocalDays(anchor, 7 * direction);
  else anchor = new Date(anchor.getFullYear(), anchor.getMonth() + direction, 1);
  applyRangeChange();
}

function reportRangeError(field, message, ...values) {
  field.setCustomValidity(translate(message, ...values));
  field.setAttribute("aria-invalid", "true");
  field.reportValidity();
  return null;
}

function readRangeEndpoint(field, limitMessage) {
  const value = field.value;
  if (!value) return reportRangeError(field, "usage.selectRangeDateTimes");
  if (!/T\d{2}:00$/.test(value)) return reportRangeError(field, "usage.selectWholeHour");
  const date = parseLocalHour(value);
  if (!date) return reportRangeError(field, "usage.invalidLocalHour");
  if (date > new Date(field.max)) return reportRangeError(field, limitMessage, field.max.slice(11));
  return date;
}

function applyCustomRange() {
  closeRangePicker?.();
  clearRangeErrors();
  const now = new Date();
  updateRangeLimits(now);
  let start = readRangeEndpoint(el("#usage-range-start"), "usage.dateAfterToday");
  if (!start) return;
  let until = readRangeEndpoint(el("#usage-range-end"), "usage.endAfterMidnight");
  if (!until) return;
  if (start > until) [start, until] = [until, start];
  if (start.getTime() === until.getTime()) return reportRangeError(el("#usage-range-end"), "usage.emptyTimeRange");
  if (start > now) return reportRangeError(el("#usage-range-start"), "usage.futureTimeRange");
  setCustomHours(start, until);
  applyRangeChange();
}

export function initUsage() {
  initSourceDisclosure();
  window.addEventListener(OPENCODE_CHECK_EVENT, ({ detail }) => {
    if (selection !== detail.accountId || renderedFor !== selectionKey() || !lastAggRender) return;
    const account = currentAccount();
    if (account?.kind !== "opencode" || lastAggRender.agg.reconciliation?.checkId > detail.reconciliation.checkId) return;
    lastAggRender.agg.reconciliation = detail.reconciliation;
    lastAggRender.opts.metaText = openCodeMeta(account, lastAggRender.agg);
    el("#usage-meta").textContent = lastAggRender.opts.metaText;
  });
  window.addEventListener("uilanguagechange", () => {
    rebuildChips();
    el("#usage-range-label").textContent = rangeText();
    if (isMergedView() && renderedFor === selectionKey()) {
      renderOverviewTable();
      renderOverviewMerged();
    } else if (lastAggRender && !el("#usage-results").hidden) {
      rerenderFromCache();
      if (isDeletedSelection()) renderAggregate(lastAggRender.agg, lastAggRender.opts);
    }
  });
  void refreshCodexDevices().then((switched) => {
    // 首次的存档查询可能比设备清单先完成，立即把图例和账单换成设备名。
    if (switched || !panelVisible || renderedFor !== selectionKey()) return;
    if (isMergedView()) {
      renderOverviewTable();
      renderOverviewMerged();
    } else if (selection === "local") rerenderFromCache();
  });
  el("#usage-codex-clear").addEventListener("click", async () => {
    const ids = selectedDeviceIds();
    if (selection !== "local" || ids.length !== 1) return;
    const [deviceId] = ids;
    const seq = loadSeq;
    const ok = await confirmDialog({
      title: translate("usage.clearThisDeviceSUsageCacheIn"),
      body: translate("usage.clearAllHistorySyncedForThisDevice", deviceLabel(deviceId)),
      confirmText: translate("usage.clearCache"), danger: true,
    });
    if (!ok || seq !== loadSeq || !codexDevices?.has(deviceId)) return;
    try { await invoke("codex_usage_cache_clear", { deviceId }); }
    catch (error) { setStatus("bad", () => syncError(error)); }
  });
  window.addEventListener(CODEX_USAGE_CHANGED_EVENT, (event) => {
    if (["local", "sync"].includes(event.detail?.reason)) {
      void refreshCodexDevices().then((switched) => { if (!switched) return reloadCodexView(); });
      return;
    }
    codexReloadRequested += 1;
    loadSeq += 1;
    loading = false;
    setLoadingHint(false);
    overviewResults.delete("local");
    if (["config", "reset"].includes(event.detail?.reason)) {
      codexDevices = null;
      rebuildChips();
    }
    renderedAt = 0;
    lastAttemptAt = 0;
    renderedFor = "";
    applyVisibility();
    el("#usage-overview").hidden = true;
    const seq = loadSeq;
    void refreshCodexDevices().then(() => { if (panelVisible && seq === loadSeq) loadView(false); });
  });
  el("#usage-refresh").addEventListener("click", refreshUsage);
  // 原始账单：单账户视图下查看该账户在当前时间范围内的逐笔用量事件（弹窗见 raw_events.js）
  el("#usage-raw").addEventListener("click", () => {
    const account = currentAccount();
    if (account) openRawBill({ accountId: account.id, kind: account.kind, label: accountLabel(account), deleted: false });
  });
  window.addEventListener(USAGE_LOCAL_CLEARED_EVENT, (event) => {
    const id = event.detail && event.detail.accountId;
    if (id) onLocalDataCleared(id);
  });
  // 价格表变更（保存 / 重置 / 在线更新）：共享缓存已被 notifyPricingChanged 清空，
  // 当前视图的等价费用是旧价，作废新鲜度后整体重算（后端只按新价重新切片，不联网）
  window.addEventListener(USAGE_PRICING_CHANGED_EVENT, () => {
    renderedAt = 0;
    lastAttemptAt = 0;
    if (panelVisible) loadView(false);
    else renderedFor = "";
  });
  // 生成全量用量快照图片：数据获取（在线 / 本地存档回退）与绘制见 snapshot.js
  const snapshotBtn = el("#usage-snapshot");
  snapshotBtn.addEventListener("click", async () => {
    const account = currentAccount();
    if (!account || snapshotBtn.disabled) return;
    snapshotBtn.disabled = true;
    toast("", () => translate("usage.generatingUsageSnapshot"), { key: "snapshot" });
    try {
      const result = await generateCursorSnapshot(account);
      if (result && result.cancelled) dismissToast("snapshot");
      else toast("ok", () => translate("usage.snapshotSaved", result.path), { key: "snapshot" });
    } catch (error) {
      toast("bad", () => translate("usage.couldNotGenerateSnapshot", resetError(error)), { key: "snapshot" });
    } finally {
      snapshotBtn.disabled = false;
    }
  });
  // 周期导航与自定义日期时间共用同一行，编辑值仅在查询时应用。
  el("#usage-period").addEventListener("click", (event) => {
    const btn = event.target instanceof Element ? event.target.closest("[data-period]") : null;
    if (btn) setPeriod(btn.dataset.period);
  });
  el("#usage-range-prev").addEventListener("click", () => shiftRange(-1));
  el("#usage-range-next").addEventListener("click", () => shiftRange(1));
  el("#usage-range-apply").addEventListener("click", () => applyCustomRange());
  const customControls = el("#usage-range-custom");
  closeRangePicker = initUsageRangePicker();
  customControls.addEventListener("input", clearRangeErrors);
  customControls.addEventListener("keydown", (event) => {
    if (event.key !== "Enter" || !event.target.matches("input")) return;
    event.preventDefault();
    applyCustomRange();
  });
  syncRangeControls();
  // 主窗口关闭到托盘后再打开：时间范围回到今天
  listen("main-window-shown", () => {
    resetRangeToToday();
    scheduleUsageChartResize();
  }).catch(() => {
    /* 非 Tauri 环境无事件桥 */
  });
  for (const key of LOCAL_KEYS) {
    el(LOCAL_SOURCES[key].scanBtn).addEventListener("click", () => {
      if (selection === key) loadView(true);
    });
  }

  onSharedUsageRefresh(() => prefetchUsageFor([], { forceLocal: true }));
  onAccountsChanged((list, { automaticIds = [] } = {}) => {
    syncUsageInterval(getRefreshIntervalMinutes());
    // GPT / Claude 账户增删只改变月费，不改变本地用量来源，不必作废扫描结果。
    const sig = list.filter((a) => a.kind === "cursor" || a.kind === "opencode").map((a) => a.id).join(",");
    const idsChanged = sig !== accountIdsSig;
    const planSig = JSON.stringify(list.map((a) => [a.id, a.kind, accountPlanInfo(a), usageIdentity(a)]));
    if (planSig !== accountPlansSig) {
      accountPlansSig = planSig;
      plansDirty = true;
      cacheDirty = true;
    }
    if (idsChanged) {
      accountIdsSig = sig;
      // 清理已删除账户的聚合缓存（内存 + localStorage）；保留的统计数据由后端事件库承载，
      // 下次加载总览时重新读取已删除记录列表（删除时保留 / 重新添加后接管都会改变该列表）
      purgeMissingAccounts(list);
      deletedDirty = true;
      // 含已删除账户的合并视图会在随后的加载里重读列表；其它视图这里直接刷新，让「已删除」chip 及时出现
      if (!isMergedView() || !activeSources().includeDeleted) void refreshDeletedRecords();
    }
    const { refreshed, rekeyed, refiltered } = diffAccounts(list);
    // 更换凭据或统计开关的账户：用量缓存与总览内存结果一并作废
    // （只在变化那一次做，不反复广播），重新加载时不再拿旧数据垫底
    for (const a of [...rekeyed, ...refiltered]) {
      overviewResults.delete(a.id);
    }
    // 开关变化的缓存由 usage_data 在同步账户列表时清理，托盘共用同一入口。
    for (const a of rekeyed) purgeAccountCache(a.id);
    // 账户增删 / 换凭据 / 切换统计口径时，结果区视为过期
    if (idsChanged || rekeyed.length || refiltered.length) {
      // 旧视图不能参与缓存重绘，否则 markUpdated 会覆盖失效时间并跳过必要的加载。
      renderedFor = "";
      renderedAt = 0;
      lastAttemptAt = 0;
    }
    // 统一刷新：状态刚刷新过的账户（任意入口触发）后台预取其用量
    if (refreshed.length) prefetchUsageFor(refreshed, {
      includeLocal: refreshed.some(account => !automaticIds.includes(account.id)),
    });
    // rebuildChips 会清掉已不存在账户的选中项并重新推导 selection；视图类型变了就切过去
    const before = selectionKey();
    rebuildChips();
    if (selectionKey() !== before) {
      applyVisibility();
      if (panelVisible) loadView(false);
      return;
    }
    // 开关变化立即重载并作废旧口径的在途结果；隐藏期间也避免旧请求重新填回总览。
    if (refiltered.length) {
      if (panelVisible) loadView(false);
      else {
        loadSeq += 1;
        loading = false;
        setLoadingHint(false);
      }
      return;
    }
    if (!panelVisible || loading) return;
    // 月费独立于用量缓存时间，套餐变化也须重绘合计卡片和单来源视图。
    if (plansDirty) rerenderFromCache();
    else if (isMergedView()) renderOverviewTable();
    // 只有结构性变化才重新加载当前视图。状态刷新一律不走这里——否则页面恰好过期时，
    // 一个账户刷新完会把所有未过期来源一起重新统计（表现为所有行同时变「更新中…」）；
    // 刷新带来的数据更新由 prefetchUsageFor → rerenderFromCache 逐行落地。
    if (idsChanged || rekeyed.length) loadView(false);
  });

  window.addEventListener("panelshown", (event) => {
    panelVisible = !!(event.detail && event.detail.id === "usage-panel");
    if (!panelVisible) return;
    fitSourceRows();
    scheduleUsageChartResize();
    if (loading) return;
    // 隐藏期间后台预取 / 托盘写过缓存：先静默换上新数据，再按常规新鲜度决定是否重新加载
    if (cacheDirty) {
      cacheDirty = false;
      rerenderFromCache();
    }
    loadView(false);
  });
  window.addEventListener("resize", scheduleUsageChartResize);
  document.addEventListener("visibilitychange", () => {
    if (!document.hidden) scheduleUsageChartResize();
  });

  // 数字单位切换后，用现有数据即时重绘结果区与总览表
  window.addEventListener("unitchange", () => {
    if (lastAggRender && !el("#usage-results").hidden) {
      renderAggregate(lastAggRender.agg, lastAggRender.opts);
    }
    if (!el("#usage-overview").hidden) renderOverviewTable();
  });

  // 对端窗口（托盘）写入共享用量缓存后：丢掉本窗口内存旧条目，跨度相关时从缓存重渲染。
  // 事件会回送到写入窗口，用 origin 过滤自己的写入避免自触发循环。
  listen(USAGE_CACHE_EVENT, (event) => {
    const payload = event.payload || {};
    if (payload.origin && payload.origin === USAGE_CACHE_ORIGIN) return;
    forgetUsageCacheFromEvent(payload.key);
    if (cacheKeyAffectsCurrentView(payload.key)) scheduleRerenderFromCache();
  }).catch(() => {
    /* 非 Tauri 环境无事件桥，靠 storage 事件兜底 */
  });
  window.addEventListener("storage", (event) => {
    if (!event.key || !event.key.startsWith(USAGE_CACHE_PREFIX)) return;
    forgetUsageCacheFromEvent(event.key);
    if (cacheKeyAffectsCurrentView(event.key)) scheduleRerenderFromCache();
  });

  // 已删除账户保留的统计数据集合有变化（重新添加同一账号后接管 / 备份恢复）：
  // 该通知在 accounts-changed 之后到达，此时按旧列表发起的总览加载可能仍在进行，
  // 直接重新加载（作废在途结果；在途请求由 usage_data 的 in-flight 表去重，不会重复联网）
  listen("usage-archive-changed", () => {
    deletedDirty = true;
    // API 历史可能刚被清理，旧切片不能继续作为加载中的展示数据。
    for (const record of deletedRecords) overviewResults.delete(record.accountId);
    // 含已删除账户的合并视图当场作废重载（加载时会重读记录列表并重建 chip）；
    // 其它视图只刷新列表让「已删除」chip 及时出现或消失，切回时 applyVisibility 会清空 renderedFor 自然重载
    if (!isMergedView() || !activeSources().includeDeleted) {
      void refreshDeletedRecords();
      return;
    }
    loadSeq += 1;
    renderedAt = 0;
    lastAttemptAt = 0;
    if (panelVisible) loadView(false);
    else {
      loading = false;
      setLoadingHint(false);
    }
  }).catch(() => {
    /* 非 Tauri 环境无事件桥 */
  });

  // 总览表「数据更新」列的相对时间随时间流逝定期重算（与账户页节奏一致），
  // 只改时间文本，不整表重绘
  setInterval(() => {
    if (panelVisible && period === "custom") updateRangeLimits();
    for (const cell of el("#usage-overview-body").querySelectorAll(".usage-data-at")) {
      const at = Number(cell.dataset.at);
      if (at > 0) cell.textContent = relativeFromUnixSeconds(at / 1000);
    }
  }, 30_000);

  rebuildChips();
  applyVisibility();
  setUsageCacheTtlMs(getRefreshIntervalMinutes() > 0 ? getRefreshIntervalMinutes() * 60_000 : DEFAULT_TTL_MS);
  // 启动即读取已删除记录列表，让「已删除」chip 不必等到首次打开总览才出现
  void refreshDeletedRecords();
}
