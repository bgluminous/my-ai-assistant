import { invoke, emit, listen } from "./shared.js";

// 主窗口用量页与托盘总览共用的聚合缓存。
// 内存 Map 仅本 WebView 有效；localStorage 同 origin 下主窗口 / 托盘互通。
// Cursor 键：agg:${accountId}:${rangeKey}，rangeKey 为 0（全部）、today:YYYY-MM-DD（进行中的今天，
//   数据随时间增长）、day:YYYY-MM-DD（完整自然日）、range:首日_末日（多个完整自然日）或
//   hours:起点_终点（不完整的自然日，毫秒、终点不含）。托盘只从整日范围取日切片。
//   Cursor 的数据源是后端按账户维护的本地用量事件库：任何区间都由后端从事件库切片，只有事件库
//   过期 / 强制刷新时才联网同步（增量），切换区间不再联网；缓存条目的 at 取事件库的同步时间。
// Codex 键末尾是排序、去重的设备 ID 列表；空串表示全部设备，与托盘共用。
// Claude 键：cscan:${rangeKey}:${home}，rangeKey 同 Codex（本地 Claude Code 会话扫描）。

export const USAGE_CACHE_PREFIX = "usage-cache:v8:";
export const CODEX_SCAN_CACHE_PREFIX = "scan8:";
export const USAGE_CACHE_EVENT = "usage-cache-changed";

// 老版 Cursor 额度统计和旧版 Codex 模型分组合计都需要重新计算。
try {
  for (let i = localStorage.length - 1; i >= 0; i -= 1) {
    const k = localStorage.key(i);
    if (k && (/^usage-cache:v[234567]:/.test(k) || /^usage-cache:v8:scan[2-7]:/.test(k))) {
      localStorage.removeItem(k);
    }
  }
} catch { /* ignore */ }
// 本窗口的写入者标识：广播缓存变更时带上，接收方据此忽略自己窗口的写入
// （事件会回送到发出的窗口，不过滤会造成无意义的重渲染循环）。
export const USAGE_CACHE_ORIGIN = `w-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 8)}`;
export const DEFAULT_USAGE_TTL_MS = 5 * 60_000;
const PEEK_DAY_RANGES = ["7", "30", "0"];
const PEEK_SCAN_RANGES = ["7", "30", "all"];

let ttlMs = DEFAULT_USAGE_TTL_MS;
const memAgg = new Map();
const inflight = new Map();
const accountCacheRevisions = new Map();
let cursorUsageFilters = new Map();
let openCodeAccounts = [];
// 核对属于整个工作区，多个时间范围共用。完成事件可能早于同步命令的返回。
const openCodeChecks = new Map();
export const OPENCODE_CHECK_EVENT = "opencode-reconciled";

function applyOpenCodeCheck(accountId, agg) {
  const latest = openCodeChecks.get(accountId);
  const incoming = agg.reconciliation;
  if (latest && (latest.checkId > (incoming?.checkId || 0)
      || (latest.checkId === incoming?.checkId && latest.state !== "pending"))) {
    agg.reconciliation = latest;
  } else if (incoming?.checkId) {
    openCodeChecks.set(accountId, incoming);
  }
}

/** 每次账户列表变化时同步口径；主窗口与托盘都在读取聚合缓存前调用。 */
export function syncCursorUsageFilters(accounts) {
  openCodeAccounts = accounts.filter(a => a.kind === "opencode");
  const previous = cursorUsageFilters;
  cursorUsageFilters = new Map(
    accounts.filter((a) => a.kind === "cursor").map((a) => [a.id, !!a.ignoreApiModels])
  );
  for (const [id, ignore] of cursorUsageFilters) {
    // 初次加载开启的账户也清掉旧缓存，防止离线保存设置后遗留 API 统计。
    if (previous.get(id) !== ignore && (previous.has(id) || ignore)) purgeAccountCache(id);
  }
}

export function setUsageCacheTtlMs(ms) {
  const n = Number(ms);
  ttlMs = Number.isFinite(n) && n > 0 ? n : DEFAULT_USAGE_TTL_MS;
}

export function isUsageCacheFresh(at) {
  return Number.isFinite(at) && at > 0 && Date.now() - at < ttlMs;
}

function clearUsageMemoryCache() {
  memAgg.clear();
  for (const src of SCAN_SOURCES) src.mem.clear();
}

export function localYmd(d = new Date()) {
  const x = d instanceof Date ? d : new Date(d);
  const p = (n) => String(n).padStart(2, "0");
  return `${x.getFullYear()}-${p(x.getMonth() + 1)}-${p(x.getDate())}`;
}

export function todayStartMs(d = new Date()) {
  const x = d instanceof Date ? d : new Date(d);
  return new Date(x.getFullYear(), x.getMonth(), x.getDate()).getTime();
}

/** 相对今天偏移 offsetDays 天的本地自然日 0 点（按日历日推算，夏令时切换日也正确）。 */
export function dayStartMs(offsetDays = 0, d = new Date()) {
  const x = d instanceof Date ? d : new Date(d);
  return new Date(x.getFullYear(), x.getMonth(), x.getDate() + offsetDays).getTime();
}

/** 本地日历日加减：返回 d 所在日往后 n 天的本地 0 点（Date）。 */
export function addLocalDays(d, n) {
  return new Date(d.getFullYear(), d.getMonth(), d.getDate() + n);
}

/** YYYY-MM-DD -> 该本地日 0 点的 Date。 */
export function parseYmd(ymd) {
  const [y, m, d] = String(ymd).split("-").map(Number);
  return new Date(y, m - 1, d);
}

export function todayRangeKey(ymd = localYmd()) {
  return `today:${ymd}`;
}

/** 已结束的完整自然日的缓存键（与 today: 区分：今天的缓存是进行中的部分数据）。 */
export function dayRangeKey(ymd) {
  return `day:${ymd}`;
}

/** 多日区间的缓存键（首日与末日均含），周 / 月 / 自定义区间按日历区间命名。 */
export function multiDayRangeKey(startYmd, endYmd) {
  return `range:${startYmd}_${endYmd}`;
}

/** 用所选边界命名，进行中的小时不会随查询时刻产生新键。untilMs 为开区间终点。 */
export function usageRangeKey(startMs, untilMs) {
  if (startMs !== todayStartMs(startMs) || untilMs !== todayStartMs(untilMs)) {
    return `hours:${startMs}_${untilMs}`;
  }
  const first = localYmd(startMs);
  const last = localYmd(untilMs - 1);
  if (first !== last) return multiDayRangeKey(first, last);
  return first === localYmd() ? todayRangeKey(first) : dayRangeKey(first);
}

function dailyOn(agg, ymd) {
  const list = agg && Array.isArray(agg.daily) ? agg.daily : [];
  return list.find((d) => d && d.date === ymd) || null;
}

function notifyUsageCache(key) {
  emit(USAGE_CACHE_EVENT, { key, origin: USAGE_CACHE_ORIGIN });
}

function cacheStore(key, entry) {
  const full = USAGE_CACHE_PREFIX + key;
  try { localStorage.setItem(full, JSON.stringify(entry)); } catch { /* ignore */ }
  notifyUsageCache(full);
}

/** 对端写入 localStorage / 广播后，丢掉本窗口内存里的旧条目，下次 peek 从 storage 重读。 */
export function forgetUsageCacheFromEvent(key) {
  if (!key || key === "*" || key === USAGE_CACHE_PREFIX) {
    clearUsageMemoryCache();
    return;
  }
  if (!key.startsWith(USAGE_CACHE_PREFIX)) return;
  const rest = key.slice(USAGE_CACHE_PREFIX.length);
  if (rest.startsWith("agg:")) {
    memAgg.delete(rest.slice(4));
    return;
  }
  for (const src of SCAN_SOURCES) {
    if (rest.startsWith(src.prefix)) {
      src.mem.delete(rest.slice(src.prefix.length));
      return;
    }
  }
}

function cacheLoad(key) {
  try {
    const raw = localStorage.getItem(USAGE_CACHE_PREFIX + key);
    if (!raw) return null;
    const v = JSON.parse(raw);
    return v && Number.isFinite(v.at) ? v : null;
  } catch {
    return null;
  }
}

export function getCachedAgg(accountId, rangeKey) {
  const key = `${accountId}:${rangeKey}`;
  const ignoreApiModels = cursorUsageFilters.get(accountId) || false;
  let entry = memAgg.get(key) || null;
  if (entry && entry.ignoreApiModels !== ignoreApiModels) {
    memAgg.delete(key);
    entry = null;
  }
  if (!entry) {
    const stored = cacheLoad(`agg:${key}`);
    // 同一窗口收到完成通知后仍可复用共享缓存。重启后则从归档重读，不能复活旧的核对中状态。
    const check = stored?.agg?.reconciliation;
    if (stored && stored.ignoreApiModels === ignoreApiModels && stored.agg && Array.isArray(stored.agg.models)
        && (check?.state !== "pending" || openCodeChecks.get(accountId)?.checkId >= check.checkId)) {
      entry = stored;
      memAgg.set(key, entry);
    }
  }
  if (entry?.agg?.source === "opencode") applyOpenCodeCheck(accountId, entry.agg);
  return entry;
}

/** 优先今日键，其次 7/30/全部（用 daily 切片出当天）。 */
export function peekAggForDay(accountId, ymd) {
  const todayKey = todayRangeKey(ymd);
  const today = getCachedAgg(accountId, todayKey);
  if (today) return { entry: today, rangeKey: todayKey };
  for (const rk of PEEK_DAY_RANGES) {
    const entry = getCachedAgg(accountId, rk);
    if (entry && entry.agg) return { entry, rangeKey: rk };
  }
  return null;
}

/**
 * 已结束的自然日（如「昨天」）只能用完整数据：优先 day: 键；其次是在该日结束之后才拉取的
 * 7/30/全部序列（其 daily 切片已包含整天）。当天进行中拉的 today: 键与更早拉取的序列都是
 * 半天数据，不作回退。
 */
function pastDayHit(get, ymd, seriesRanges, hasData) {
  const dayKey = dayRangeKey(ymd);
  const day = get(dayKey);
  if (day) return { entry: day, rangeKey: dayKey };
  const dayEnd = addLocalDays(parseYmd(ymd), 1).getTime();
  for (const rk of seriesRanges) {
    const entry = get(rk);
    if (entry && hasData(entry) && entry.at >= dayEnd) return { entry, rangeKey: rk };
  }
  return null;
}

export function peekAggForPastDay(accountId, ymd) {
  return pastDayHit((rk) => getCachedAgg(accountId, rk), ymd, PEEK_DAY_RANGES, (e) => !!e.agg);
}

/** 优先 30/7/全部的按日序列，供托盘近 7 日柱图；没有再退回今日键。 */
export function peekAggSeries(accountId, ymd) {
  for (const rk of ["30", "7", "0"]) {
    const entry = getCachedAgg(accountId, rk);
    if (entry && entry.agg && Array.isArray(entry.agg.daily) && entry.agg.daily.length) {
      return { entry, rangeKey: rk };
    }
  }
  return peekAggForDay(accountId, ymd);
}

function attachUsageCache(error, cached) {
  const err = error instanceof Error ? error : new Error(String(error));
  if (cached && !err.usageCache) err.usageCache = cached;
  return err;
}

// 单次统计拉取的兜底超时。正常失败由后端 40s/请求超时保证会返回错误；
// 这里防的是命令异常（如 panic）导致 invoke 永不落定：一旦发生，inflight
// 去重会把挂起的 Promise 无限复用，界面永远停在「更新中」且刷新无效。
// 超时后转为普通错误，inflight 随之清理，下次刷新即可重试。
const FETCH_TIMEOUT_MS = 10 * 60_000;

function withTimeout(promise, label) {
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error(`${label}_timeout`)), FETCH_TIMEOUT_MS);
    promise.then(
      (value) => { clearTimeout(timer); resolve(value); },
      (error) => { clearTimeout(timer); reject(error); }
    );
  });
}

/**
 * Cursor 账户在 [start, end] 内的聚合：由后端从该账户的本地事件库切片。
 * - 缺省：本地缓存新鲜直接返回；否则让后端按 auto 模式处理——事件库在有效期内只切片不联网，
 *   过期才增量同步；
 * - force：跳过本地缓存并让后端立即增量同步（账户刷新后的预取、托盘刷新）；
 * - full：强制全量重拉整份事件库（用量页「刷新」按钮）。
 * 后端同步失败但本地事件库有数据时返回旧数据 + syncError：这里照常写入缓存（数据本身可用），
 * 再以带 usageCache 的错误抛出，调用方按「更新失败（仍显示上次数据）」处理。
 */
export function fetchCursorAggregate(account, rangeKey, { start, end, force, full, archiveOnly } = {}) {
  if (account.kind === "opencode") return fetchOpenCodeAggregate(account, rangeKey, { start, end, force, full, archiveOnly });
  if (!cursorUsageFilters.has(account.id)) cursorUsageFilters.set(account.id, !!account.ignoreApiModels);
  const ignoreApiModels = cursorUsageFilters.get(account.id);
  const revision = accountCacheRevisions.get(account.id) || 0;
  const key = `${account.id}:${rangeKey}`;
  const cached = getCachedAgg(account.id, rangeKey);
  if (!force && !full && cached && isUsageCacheFresh(cached.at)) return Promise.resolve(cached);
  // 切换时不能复用旧口径的在途请求。
  const inflightKey = `agg:${key}:api:${ignoreApiModels}:${revision}`;
  if (inflight.has(inflightKey)) return inflight.get(inflightKey);
  const p = withTimeout(
    invoke("cursor_usage_fetch", {
      accountId: account.id,
      sessionToken: account.token,
      start: start ?? null,
      end: end ?? null,
      mode: full ? "full" : force ? "sync" : "auto",
      maxAgeMs: ttlMs,
    }),
    "cursor_usage_fetch"
  )
    .then((result) => {
      const entry = {
        agg: result.agg, at: Number(result.syncedAt) || Date.now(),
        queryEnd: end ?? null, ignoreApiModels: !!result.ignoreApiModels,
      };
      // 旧请求晚于开关变更返回时，不允许覆盖新口径缓存。
      if (entry.ignoreApiModels === cursorUsageFilters.get(account.id)
        && revision === (accountCacheRevisions.get(account.id) || 0)) {
        memAgg.set(key, entry);
        cacheStore(`agg:${key}`, entry);
      }
      if (result.syncError) throw attachUsageCache(new Error(result.syncError), entry);
      return entry;
    })
    .catch((error) => {
      throw attachUsageCache(error, cached);
    })
    .finally(() => inflight.delete(inflightKey));
  inflight.set(inflightKey, p);
  return p;
}

/** OpenCode 以工作区归档，前端继续使用账户 ID 缓存；账户层保证同工作区只有一行。 */
export function fetchOpenCodeAggregate(account, rangeKey, { start, end, force, full, archiveOnly } = {}) {
  const key = account.id + ":" + rangeKey;
  const cached = getCachedAgg(account.id, rangeKey);
  if (!force && !full && cached?.agg.modelPerformance && (archiveOnly || !cached.agg.timingBackfillPending)
      && isUsageCacheFresh(cached.at)) return Promise.resolve(cached);
  const mode = archiveOnly ? "read" : full ? "full" : force ? "sync" : "auto";
  const revision = accountCacheRevisions.get(account.id) || 0;
  const prefix = `opencode:${key}:${revision}:`;
  // 同一统计范围可复用更完整的在途同步。只读请求保持独立，手动全量不降为增量。
  if (mode !== "read" && inflight.has(prefix + "full")) return inflight.get(prefix + "full");
  if (mode === "auto" && inflight.has(prefix + "sync")) return inflight.get(prefix + "sync");
  const inflightKey = prefix + mode;
  if (inflight.has(inflightKey)) return inflight.get(inflightKey);
  const promise = withTimeout(invoke("opencode_usage_fetch", {
    accountId: account.id, start: start ?? null, end: end ?? null,
    mode, maxAgeMs: ttlMs,
  }), "opencode_usage_fetch").then(result => {
    const entry = { agg: result.agg, at: Number(result.syncedAt) || 0, queryEnd: end ?? null, ignoreApiModels: false };
    if (revision === (accountCacheRevisions.get(account.id) || 0)) {
      applyOpenCodeCheck(account.id, entry.agg);
      memAgg.set(key, entry);
      cacheStore("agg:" + key, entry);
    }
    if (result.syncError) throw attachUsageCache(new Error(result.syncError), entry);
    return entry;
  }).catch(error => { throw attachUsageCache(error, cached); }).finally(() => inflight.delete(inflightKey));
  inflight.set(inflightKey, promise);
  return promise;
}

/**
 * 只读切片本地事件库（不联网、不进 localStorage 缓存）：已删除账户保留的用量，以及快照的
 * 本地回退数据源。已删除账户的数据不再变化且切片开销很小，不入缓存也避免被
 * purgeMissingAccounts 当作失效账户清掉。
 */
export function fetchArchivedAggregate(accountId, { start, end } = {}) {
  return withTimeout(
    invoke("cursor_usage_slice", { accountId, start: start ?? null, end: end ?? null }),
    "cursor_usage_slice"
  ).then((result) => ({ agg: result.agg, at: Number(result.syncedAt) || 0 }));
}

/** 已删除账户保留的统计数据列表（账户展示信息 + 事件数，不含事件明细）。 */
export function listDeletedUsage() {
  return invoke("cursor_usage_deleted_list");
}

/** 删除某个已删除账户保留的统计数据。 */
export function removeDeletedUsage(accountId) {
  return invoke("cursor_usage_deleted_remove", { accountId });
}

/** 修改某个已删除账户保留记录的备注（留空恢复自动备注），返回更新后的记录。 */
export function setDeletedUsageNote(accountId, note) {
  return invoke("cursor_usage_deleted_set_note", { accountId, note });
}

/** 编辑已删除账户；removeApiUsage 只执行移除，false 不会恢复已移除的数据。 */
export async function updateDeletedUsageAccount(accountId, note, removeApiUsage) {
  const result = await invoke("cursor_usage_deleted_update", { accountId, note, removeApiUsage });
  if (removeApiUsage) purgeAccountCache(accountId);
  return result;
}

/** 修改某个已删除账户保留记录的套餐档位（留空清除为未知），返回更新后的记录。 */
export function setDeletedUsageMembership(accountId, membershipType) {
  return invoke("cursor_usage_deleted_set_membership", { accountId, membershipType });
}

/**
 * 只读列出账户事件库在范围内的原始用量事件（不联网；在用账户与已删除账户保留的数据均可），
 * 每条附带当前价格表下的归一名、命中的价格键与等价费用。
 */
export function fetchRawEvents(accountId, { start, end, kind = "cursor" } = {}) {
  const command = kind === "opencode" ? "opencode_usage_events" : "cursor_usage_events";
  return withTimeout(invoke(command, { accountId, start: start ?? null, end: end ?? null }), command);
}

/** 本窗口内广播：某账户的本地用量数据已清除，用量页据此重载受影响的视图。 */
export const USAGE_LOCAL_CLEARED_EVENT = "usage-local-cleared";

/** 本窗口内广播：价格表已变更（保存 / 重置 / 在线更新），用量页据此重算当前视图。 */
export const USAGE_PRICING_CHANGED_EVENT = "usage-pricing-changed";

/**
 * 价格表变更后的缓存作废：缓存里存的是按旧价算好的聚合结果（等价费用、命中的价格键），
 * 必须整体丢弃——清掉本窗口内存与 localStorage 里的全部 Cursor / Codex / Claude 条目，
 * 广播让其它窗口（托盘）也丢掉内存条目并重新加载，再通知本窗口的用量页重算。
 * 重算只是后端按新价重新切片 / 重新聚合已解析的日志，事件库在有效期内不会联网。
 */
export function notifyPricingChanged() {
  clearUsageMemoryCache();
  try {
    for (let i = localStorage.length - 1; i >= 0; i -= 1) {
      const k = localStorage.key(i);
      if (k && k.startsWith(USAGE_CACHE_PREFIX)) localStorage.removeItem(k);
    }
  } catch { /* ignore */ }
  notifyUsageCache(USAGE_CACHE_PREFIX);
  window.dispatchEvent(new CustomEvent(USAGE_PRICING_CHANGED_EVENT));
}

/**
 * 清除在用 Cursor 账户的本地用量数据：删掉后端事件库文件，再清掉本机各窗口的聚合缓存
 * （账户与 Token 保留，下次拉取用量时重新全量同步）。返回 { events: 被清除的事件数 }。
 */
export async function clearCursorLocalData(accountId) {
  const result = await invoke("cursor_usage_clear", { accountId });
  purgeAccountCache(accountId);
  window.dispatchEvent(new CustomEvent(USAGE_LOCAL_CLEARED_EVENT, { detail: { accountId } }));
  return result;
}

/** 导出原始账单 CSV：弹系统保存框写盘；取消时 resolve { cancelled: true }。 */
export function exportUsageEventsCsv(fileName, content) {
  return invoke("usage_events_export", { fileName, content });
}

/**
 * 双边界查询按所选范围命名；托盘只传今日零点时沿用进行中的今日键，否则为天数 / all。
 * 调用方也可直接给出 key。
 */
function scanRangeKey(days, sinceMs, untilMs) {
  if (sinceMs != null && Number.isFinite(Number(sinceMs))) {
    const start = Number(sinceMs);
    if (untilMs == null) return start === todayStartMs() ? todayRangeKey(localYmd(start)) : `hours:${start}_open`;
    return usageRangeKey(start, Number(untilMs));
  }
  return days == null || days === 0 ? "all" : String(days);
}

/**
 * Codex 存档 / Claude Code 本地扫描的缓存读取、按日探查与拉取。
 * Codex 额外区分设备筛选，并在同步或清理后只读存档，由同一工厂保留共享缓存行为。
 */
function makeScanSource({ prefix, command, codex = false }) {
  const mem = new Map();
  const hasData = (entry) => !!(entry.scan && entry.scan.aggregate);

  const scanKey = (rangeKey, home, devices) => {
    const scope = Array.isArray(devices) ? [...new Set(devices)].sort().join(",") : devices || "";
    return `${rangeKey}:${home || ""}${codex ? `:${scope}` : ""}`;
  };
  const getCached = (rangeKey, home, devices) => {
    const key = scanKey(rangeKey, home, devices);
    let entry = mem.get(key) || null;
    if (!entry) {
      const stored = cacheLoad(`${prefix}${key}`);
      if (stored && hasData(stored)) {
        entry = stored;
        mem.set(key, entry);
      }
    }
    return entry;
  };

  // 主窗口的周、月、自定义区间也可提供日切片。只选相同采集目录和全部设备的缓存。
  function* coveringRanges(ymd, home) {
    yield* PEEK_SCAN_RANGES;
    if (!codex) return;
    const keys = new Set(mem.keys());
    const storagePrefix = USAGE_CACHE_PREFIX + prefix;
    try {
      for (let i = 0; i < localStorage.length; i++) {
        const key = localStorage.key(i);
        if (key?.startsWith(storagePrefix + "range:")) keys.add(key.slice(storagePrefix.length));
      }
    } catch { /* 仍可使用本窗口的内存缓存 */ }
    for (const key of keys) {
      const range = /^(range:(\d{4}-\d{2}-\d{2})_(\d{4}-\d{2}-\d{2})):/.exec(key);
      if (range && range[2] <= ymd && ymd <= range[3] && key === scanKey(range[1], home)) yield range[1];
    }
  }

  /** 优先今日键，其次从覆盖当天的多日结果切片。 */
  const peekForDay = (ymd, home) => {
    const h = home || "";
    const todayKey = todayRangeKey(ymd);
    const today = getCached(todayKey, h);
    if (today) return { entry: today, rangeKey: todayKey };
    for (const rk of coveringRanges(ymd, h)) {
      const entry = getCached(rk, h);
      if (entry && hasData(entry)) return { entry, rangeKey: rk };
    }
    return null;
  };

  const peekForPastDay = (ymd, home) =>
    pastDayHit((rk) => getCached(rk, home || ""), ymd, coveringRanges(ymd, home), hasData);

  /** 优先 30/7/全部的按日序列，供托盘近 7 日柱图；没有再退回今日键。 */
  const peekSeries = (ymd, home) => {
    const h = home || "";
    for (const rk of ["30", "7", "all"]) {
      const entry = getCached(rk, h);
      if (entry && hasData(entry) && Array.isArray(entry.scan.aggregate.daily) && entry.scan.aggregate.daily.length) {
        return { entry, rangeKey: rk };
      }
    }
    return peekForDay(ymd, h);
  };

  const fetch = ({ key: explicitKey, days, sinceMs, untilMs, home, deviceId, deviceIds, force, archiveOnly = false } = {}) => {
    const h = home || "";
    const rangeKey = explicitKey || scanRangeKey(days, sinceMs, untilMs);
    const devices = deviceIds ?? deviceId;
    const key = scanKey(rangeKey, h, devices);
    const cached = getCached(rangeKey, h, devices);
    if (!force && cached && !cached.stale && isUsageCacheFresh(cached.at)) return Promise.resolve(cached);
    const inflightKey = `${prefix}${key}${archiveOnly ? ":archive" : ""}`;
    if (inflight.has(inflightKey)) return inflight.get(inflightKey);
    const revision = codexRevision;
    const configRevision = codexConfigRevision;
    if (codex && force && !archiveOnly) codexArchiveOnly = false;
    const scanCommand = codex && (archiveOnly || codexArchiveOnly) ? "codex_usage_query" : command;
    const p = withTimeout(
      invoke(scanCommand, {
        days: days == null || days === 0 ? null : days,
        sinceMs: sinceMs ?? null,
        untilMs: untilMs ?? null,
        ...(rangeKey.startsWith("hours:") ? { requireTimestamp: true } : {}),
        home: h || null,
        ...(codex ? { deviceId: deviceId || null, deviceIds: deviceIds ?? null } : {}),
      }),
      command
    )
      .then((scan) => {
        if (codex && configRevision !== codexConfigRevision) throw new Error("sync_cancelled");
        // 同一空间在读取期间又有数据落库时跟进最新存档，不回退旧数据，也不重复扫描。
        if (codex && revision !== codexRevision) return fetch({
          key: rangeKey, days, sinceMs, untilMs, home, deviceId, deviceIds, force: true, archiveOnly: true,
        });
        const entry = { scan, at: Date.now() };
        mem.set(key, entry);
        cacheStore(`${prefix}${key}`, entry);
        return entry;
      }, (error) => {
        if (codex && configRevision !== codexConfigRevision) throw new Error("sync_cancelled");
        if (codex && revision !== codexRevision) return fetch({
          key: rangeKey, days, sinceMs, untilMs, home, deviceId, deviceIds, force: true, archiveOnly: true,
        });
        throw attachUsageCache(error, cached);
      })
      .finally(() => { if (inflight.get(inflightKey) === p) inflight.delete(inflightKey); });
    inflight.set(inflightKey, p);
    return p;
  };

  return { mem, prefix, getCached, peekForDay, peekForPastDay, peekSeries, fetch };
}

let codexRevision = 0;
let codexConfigRevision = 0;
let codexArchiveOnly = false;
let codexSynchronization = null;
export const CODEX_USAGE_CHANGED_EVENT = "codex-usage-view-changed";
const codexScan = makeScanSource({ prefix: CODEX_SCAN_CACHE_PREFIX, command: "codex_scan_sessions", codex: true });
const claudeScan = makeScanSource({ prefix: "cscan:", command: "claude_scan_sessions" });
const SCAN_SOURCES = [codexScan, claudeScan];

function invalidateCodex(reason) {
  codexRevision += 1;
  const dataChanged = reason === "local" || reason === "sync";
  if (!dataChanged) {
    codexConfigRevision += 1;
    codexSynchronization = null;
  }
  codexArchiveOnly = reason === "clear" || dataChanged;
  if (dataChanged) {
    for (const [key, entry] of codexScan.mem) codexScan.mem.set(key, { ...entry, stale: true });
  } else codexScan.mem.clear();
  for (const key of [...inflight.keys()]) if (key.startsWith(codexScan.prefix)) inflight.delete(key);
  try {
    for (let i = localStorage.length - 1; i >= 0; i -= 1) {
      const key = localStorage.key(i);
      if (!key || (!key.startsWith(`${USAGE_CACHE_PREFIX}scan:`) && !key.startsWith(`${USAGE_CACHE_PREFIX}${codexScan.prefix}`))) continue;
      if (dataChanged) {
        const entry = cacheLoad(key.slice(USAGE_CACHE_PREFIX.length));
        if (entry) localStorage.setItem(key, JSON.stringify({ ...entry, stale: true }));
      } else localStorage.removeItem(key);
    }
  } catch { /* 缓存不可用不影响存档 */ }
  window.dispatchEvent(new CustomEvent(CODEX_USAGE_CHANGED_EVENT, { detail: { reason } }));
}
// 启动时不复用上次进程的 GPT 汇总，确保服务器配置/备份变更后不会短暂混入旧空间。
invalidateCodex("startup");
listen("codex-usage-changed", (e) => invalidateCodex(e.payload && e.payload.reason)).catch(() => {});

export const getCachedScan = codexScan.getCached;
export const peekScanForDay = codexScan.peekForDay;
export const peekScanForPastDay = codexScan.peekForPastDay;
export const peekScanSeries = codexScan.peekSeries;
export const fetchCodexScan = codexScan.fetch;

/** 只有明确的刷新入口调用远端同步；缓存通知和统计切片不会调用此入口。 */
export function syncCodexUsage(trigger = "manual") {
  if (codexSynchronization) return codexSynchronization;
  const revision = codexConfigRevision;
  const pending = withTimeout(invoke("codex_usage_sync_now", { trigger }), "codex_usage_sync")
    .then((status) => {
      if (revision !== codexConfigRevision) throw new Error("sync_cancelled");
      return { status, error: status.error ? new Error(status.error) : null };
    })
    .catch((error) => ({ error: revision !== codexConfigRevision ? new Error("sync_cancelled") : error }))
    .finally(() => { if (codexSynchronization === pending) codexSynchronization = null; });
  codexSynchronization = pending;
  return pending;
}

export const getCachedClaudeScan = claudeScan.getCached;
export const peekClaudeScanForDay = claudeScan.peekForDay;
export const peekClaudeScanForPastDay = claudeScan.peekForPastDay;
export const peekClaudeScanSeries = claudeScan.peekSeries;
export const fetchClaudeScan = claudeScan.fetch;

export function purgeAccountCache(accountId) {
  openCodeChecks.delete(accountId);
  // 连续开关后即便又回到原状态，也不能让清理前的在途请求恢复旧统计。
  accountCacheRevisions.set(accountId, (accountCacheRevisions.get(accountId) || 0) + 1);
  const memPrefix = `${accountId}:`;
  for (const key of [...memAgg.keys()]) {
    if (key.startsWith(memPrefix)) memAgg.delete(key);
  }
  try {
    const prefix = `${USAGE_CACHE_PREFIX}agg:${accountId}:`;
    for (let i = localStorage.length - 1; i >= 0; i -= 1) {
      const k = localStorage.key(i);
      if (k && k.startsWith(prefix)) localStorage.removeItem(k);
    }
  } catch { /* ignore */ }
  notifyUsageCache(USAGE_CACHE_PREFIX);
}

/** 从含范围前缀的内存键取回账户 id，账户 id 本身也可以含冒号。 */
function aggAccountIdFromMemKey(key) {
  const m = /:(?:today|day|range|hours):/.exec(key);
  if (m) return key.slice(0, m.index);
  const last = key.lastIndexOf(":");
  return last >= 0 ? key.slice(0, last) : key;
}

export function purgeMissingAccounts(list) {
  const ids = new Set((list || []).map((a) => a.id));
  for (const id of openCodeChecks.keys()) if (!ids.has(id)) openCodeChecks.delete(id);
  for (const key of [...memAgg.keys()]) {
    if (!ids.has(aggAccountIdFromMemKey(key))) memAgg.delete(key);
  }
  try {
    const prefix = `${USAGE_CACHE_PREFIX}agg:`;
    for (let i = localStorage.length - 1; i >= 0; i -= 1) {
      const k = localStorage.key(i);
      if (!k || !k.startsWith(prefix)) continue;
      const rest = k.slice(prefix.length);
      if (!ids.has(aggAccountIdFromMemKey(rest))) localStorage.removeItem(k);
    }
  } catch { /* ignore */ }
  notifyUsageCache(USAGE_CACHE_PREFIX);
}

/** 单日键（today: / day:）：聚合范围就是那一天，合计即当日合计。 */
function isSingleDayKey(rangeKey) {
  return /^(?:today|day):/.test(String(rangeKey || ""));
}

/** 从任意范围的聚合里切出某一天的 token / 等价费用（无按日数据时，仅单日键可用合计）。 */
export function sliceDay(agg, ymd, rangeKey) {
  if (!agg) return { tokens: 0, usd: 0 };
  const day = dailyOn(agg, ymd);
  if (day) return { tokens: Number(day.tokens) || 0, usd: Number(day.equivalentUsd) || 0 };
  if (isSingleDayKey(rangeKey)) {
    return { tokens: Number(agg.totalTokens) || 0, usd: Number(agg.totalEquivalentUsd) || 0 };
  }
  return { tokens: 0, usd: 0 };
}

/** 当天各模型用量：优先 daily[].models，单日键则退回合计 models。 */
export function modelsOnDay(agg, ymd, rangeKey) {
  if (!agg) return [];
  const day = dailyOn(agg, ymd);
  if (day && Array.isArray(day.models) && day.models.length) {
    return day.models
      .map((m) => ({
        model: m.model,
        tokens: Number(m.tokens) || 0,
        usd: Number(m.equivalentUsd) || 0,
      }))
      .filter((m) => m.tokens > 0);
  }
  if (isSingleDayKey(rangeKey) && Array.isArray(agg.models)) {
    return agg.models
      .map((m) => ({
        model: m.model,
        tokens: Number(m.totalTokens) || 0,
        usd: Number(m.equivalentUsd) || 0,
      }))
      .filter((m) => m.tokens > 0);
  }
  return [];
}

/** 各项速度都由同一批有效样本的总 Token 和总输出时长计算。 */
export function modelOutputSpeeds(stats) {
  const { modelOutputTokens, modelOutputMs, modelResponses, contentTokens, outputMs, messages } = stats || {};
  const measure = (tokens, ms, samples = 0) => ({
    rate: samples > 0 && ms > 0 && Number.isFinite(tokens) ? tokens * 1000 / ms : null,
    samples,
  });
  return {
    model: measure(modelOutputTokens, modelOutputMs, modelResponses),
    reply: measure(contentTokens, outputMs, messages),
  };
}

/** 每个工作区提供毫秒频数。合并后取中间两项，得到选定工作区所有请求的 P50。 */
export function mergeOpenCodePerformance(workspaces) {
  const models = new Map();
  for (const workspace of workspaces) {
    for (const [model, sample] of Object.entries(workspace || {})) {
      let row = models.get(model);
      if (!row) {
        row = { modelOutputTokens: 0, modelOutputMs: 0, modelResponses: 0, estimatedResponses: 0,
          turns: 0, firstTokenMs: 0, firstTokenMedianMs: null, counts: new Map() };
        models.set(model, row);
      }
      row.modelOutputTokens += sample.modelOutputTokens;
      row.modelOutputMs += sample.modelOutputMs;
      row.modelResponses += sample.modelResponses;
      row.estimatedResponses += sample.estimatedResponses;
      for (const [key, count] of Object.entries(sample.firstTokenCounts)) {
        const ms = Number(key);
        row.counts.set(ms, (row.counts.get(ms) || 0) + count);
        row.turns += count;
        row.firstTokenMs += ms * count;
      }
    }
  }
  for (const row of models.values()) {
    const lower = Math.floor((row.turns - 1) / 2);
    const upper = Math.floor(row.turns / 2);
    let seen = 0, lowerMs;
    for (const ms of [...row.counts.keys()].sort((a, b) => a - b)) {
      seen += row.counts.get(ms);
      if (seen > lower && lowerMs === undefined) lowerMs = ms;
      if (seen > upper) {
        row.firstTokenMedianMs = (lowerMs + ms) / 2;
        break;
      }
    }
    delete row.counts;
  }
  return models;
}

// 恢复归档后既有账户 ID 不变，也必须丢弃旧聚合；正常分页同步由其调用者写入新缓存。
listen("opencode-usage-changed", event => {
  const { workspaceId, accountId, reconciliation } = event.payload || {};
  if (workspaceId) {
    if (!reconciliation?.checkId || !openCodeAccounts.some(a => a.id === accountId && a.token === workspaceId)) return;
    if (openCodeChecks.get(accountId)?.checkId > reconciliation.checkId) return;
    openCodeChecks.set(accountId, reconciliation);
    // 只改核对状态，保留用量、查询范围和缓存时间，不启动新的统计。
    for (const [key, entry] of memAgg) {
      if (aggAccountIdFromMemKey(key) === accountId) applyOpenCodeCheck(accountId, entry.agg);
    }
    window.dispatchEvent(new CustomEvent(OPENCODE_CHECK_EVENT, { detail: { accountId, reconciliation } }));
    return;
  }
  for (const account of openCodeAccounts) purgeAccountCache(account.id);
}).catch(() => {});
