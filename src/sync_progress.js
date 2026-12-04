import { locale, translate } from "./i18n.js";
import { invoke, listen } from "./shared.js";
import { syncError } from "./sync_errors.js";

// 每个窗口共用一次订阅；快照序号来自后端，迟到的查询不能覆盖新的事件。
let current = null;
let listening = null;
let reading = null;
const subscribers = new Set();
const mounted = new WeakMap();

function accept(status) {
  if (!status || typeof status.state !== "string") return;
  if (current && (status.sequence ?? 0) < (current.sequence ?? 0)) return;
  current = status;
  for (const update of subscribers) update(status);
}
function ensureListening() {
  if (!listening) {
    listening = (async () => {
      await listen("codex-usage-sync-status", (event) => {
        if (event.payload?.state) accept(event.payload);
        else void refreshSyncStatus().catch(() => {});
      });
      await listen("codex-usage-changed", () => { void refreshSyncStatus().catch(() => {}); });
    })().catch((error) => { listening = null; throw error; });
  }
  return listening;
}
export function refreshSyncStatus() {
  if (!reading) {
    reading = (async () => {
      await ensureListening();
      accept(await invoke("codex_usage_sync_status"));
      return current;
    })().finally(() => { reading = null; });
  }
  return reading;
}

const phases = {
  waiting: "syncProgress.gptWaitingToSync", scanning: "syncProgress.gptScanningLocalFiles", storing: "syncProgress.gptPreparingData",
  connecting: "syncProgress.gptConnectingToServer", uploading: "syncProgress.gptUploading", downloading: "syncProgress.gptDownloading",
  serviceTiers: "syncProgress.gptSyncingServiceTiers",
  modelPerformance: "syncProgress.gptSyncingPerformance",
  recovering: "syncProgress.gptResyncing", completed: "syncProgress.gptSyncComplete", failed: "syncProgress.gptSyncFailed",
};
const number = (value) => Number(value || 0).toLocaleString(locale());
const time = (value) => value ? new Date(value).toLocaleString(locale(), { hour12: false }) : translate("syncProgress.noSuccessfulSyncYet");

const streamLabels = {
  usage: "syncProgress.streamUsage", serviceTiers: "syncProgress.streamTiers",
  tierSamples: "syncProgress.streamTierSamples", performance: "syncProgress.streamPerformance",
  modelOutputSpeed: "syncProgress.streamModelOutput",
};
const percentOf = (done, total) => total > 0 ? Math.min(100, Math.floor(done * 100 / total)) : null;

function describeStage(p, compact) {
  const d = p?.detail;
  const title = translate(phases[p?.phase] || "syncProgress.gptSyncing");
  if (d?.kind === "discovering") return {
    title: translate("syncProgress.findingFiles"), counts: translate("syncProgress.foundFiles", number(d.done)),
  };
  if (d?.kind === "files" || d?.kind === "feedback") {
    const feedback = d.kind === "feedback";
    return {
      title: feedback ? translate("syncProgress.readingFeedback") : title,
      counts: d.total ? translate(feedback ? "syncProgress.threads" : "syncProgress.files", number(d.done), number(d.total))
        : translate("syncProgress.noFiles"),
      percent: percentOf(d.done, d.total),
    };
  }
  if (d?.kind === "saving") return { title: translate("syncProgress.saving"), timed: true };
  if (d?.kind === "upload" || d?.kind === "download") {
    const name = translate(streamLabels[d.stream]);
    const upload = d.kind === "upload";
    const heading = translate(upload ? "syncProgress.uploadingStream" : "syncProgress.downloadingStream", name);
    if (upload) return {
      title: heading,
      counts: d.total ? translate("syncProgress.records", number(d.done), number(d.total))
        : translate(d.stream === "usage" ? "syncProgress.noPendingUploadsRegisteringDevice" : "syncProgress.noPendingItems"),
      percent: percentOf(d.done, d.total),
    };
    if (!d.pages) return { title: heading, counts: translate("syncProgress.waitingForPage"), timed: true };
    if (d.total == null) return { title: heading, counts: translate("syncProgress.recordsPages", number(d.received), number(d.pages)) };
    if (d.total === 0) return { title: heading, counts: translate("syncProgress.upToDate") };
    const done = number(d.processed), total = number(d.total);
    let counts;
    if (d.stream === "usage") {
      counts = compact ? translate("syncProgress.checkedChangesCompact", done, total, number(d.received))
        : translate("syncProgress.checkedChanges", done, total, number(d.received), number(d.pages));
    } else {
      counts = compact ? translate("syncProgress.records", done, total)
        : translate("syncProgress.downloadedOfTotal", done, total, number(d.pages));
    }
    return { title: heading, counts, percent: percentOf(d.processed, d.total) };
  }
  // A snapshot received without details still carries the original usage counters.
  if (p?.phase === "uploading") return {
    title, counts: p.uploadTotal ? translate("syncProgress.records", number(p.uploadedRecords), number(p.uploadTotal))
      : translate("syncProgress.noPendingUploadsRegisteringDevice"),
    percent: percentOf(p.uploadedRecords, p.uploadTotal),
  };
  if (p?.phase === "downloading") return { title, counts: translate("syncProgress.recordsPages", number(p.downloadedRecords), number(p.downloadedPages)) };
  return { title, timed: true };
}

/** 计数表示本次尝试中已确认或落库的同步记录，不是新增 Token 或去重后的用量。 */
export function syncProgressView(status, { compact = false, showDisabled = false, now = Date.now() } = {}) {
  const p = status.progress;
  const running = status.state === "running";
  const failed = status.state === "error" || status.state === "paused";
  const completed = status.state === "idle" && p?.phase === "completed";
  const remaining = completed ? Math.max(0, (p.finishedAt || 0) + 5000 - now) : 0;
  const disabled = status.state === "disabled";
  let title = disabled ? translate("syncProgress.disabledCollectingLocallyOnly") : translate("syncProgress.gptSyncReady");
  let counts = "";
  let percent = null;
  let elapsedSince = null;
  if (running) {
    const stage = describeStage(p, compact);
    title = stage.title;
    counts = stage.counts || "";
    percent = stage.percent ?? null;
    elapsedSince = stage.timed ? p?.stageStartedAt : null;
  } else if (failed || completed) {
    const titleKey = completed ? phases.completed
      : status.state === "paused" ? "syncProgress.gptSyncPaused" : "syncProgress.gptSyncFailedWaitingToRetry";
    title = translate(titleKey);
    if (p) counts = translate("syncProgress.uploadedDownloaded", number(p.uploadedRecords), number(p.downloadedRecords));
    if (failed && p?.detail?.kind === "download") {
      const d = p.detail;
      counts = translate("syncProgress.savedBeforeFailure", translate(streamLabels[d.stream]), number(d.received), number(d.pages));
    } else if (failed && p?.detail?.kind === "upload") {
      const d = p.detail;
      counts = translate("syncProgress.confirmedBeforeFailure", translate(streamLabels[d.stream]), number(d.done));
    }
  }
  return {
    hidden: disabled ? !showDisabled : compact && !running && !failed && !remaining,
    title, counts, percent, running, remaining, elapsedSince,
    tone: failed ? "error" : completed ? "success" : running ? "running" : "idle",
    details: disabled ? translate("syncProgress.configureTheServerAndSyncKeyTo")
      : translate("syncProgress.pendingUploadsLastSuccess", number(status.pendingRecords), time(status.lastSuccessAt)),
    error: failed && status.error ? syncError(status.error) : "",
  };
}

/** 仅渲染状态，不启动同步、不使统计缓存失效；关闭面板不影响后台任务。 */
export function mountSyncProgress(node, options = {}) {
  if (!node) return () => {};
  if (mounted.has(node)) return mounted.get(node);
  node.classList.add("sync-progress");
  node.classList.toggle("sync-progress-compact", !!options.compact);
  node.innerHTML = `<div class="sync-progress-line">
    <span class="sync-progress-dot" aria-hidden="true"></span>
    <span class="sync-progress-status" role="status" aria-live="polite" aria-atomic="true">
      <span class="sync-progress-title"></span><span class="sync-progress-counts"></span></span>
    <span class="sync-progress-elapsed" role="timer" aria-live="off" hidden></span>
    <span class="sync-progress-percent"></span></div>
    <progress class="sync-progress-bar" max="100"></progress>
    <p class="sync-progress-details"></p><p class="sync-progress-error" role="status" aria-live="polite"></p>`;
  const find = (name) => node.querySelector(`.sync-progress-${name}`);
  const title = find("title"), counts = find("counts"), percent = find("percent"), bar = find("bar");
  const elapsed = find("elapsed");
  const details = find("details"), error = find("error");
  let timer = null;
  let disposed = false;
  function render(status) {
    clearTimeout(timer);
    timer = null;
    const view = syncProgressView(status, options);
    node.hidden = view.hidden;
    node.dataset.state = view.tone;
    title.textContent = view.title;
    counts.textContent = view.counts;
    counts.hidden = !view.counts;
    percent.textContent = view.percent == null ? "" : `${view.percent}%`;
    percent.hidden = view.percent == null;
    bar.hidden = !view.running;
    bar.setAttribute("aria-label", view.title);
    if (view.percent == null) bar.removeAttribute("value");
    else bar.setAttribute("value", String(view.percent));
    details.textContent = view.details;
    details.hidden = !!options.compact;
    error.textContent = view.error;
    error.hidden = !view.error;
    elapsed.hidden = !view.elapsedSince;
    if (view.elapsedSince) {
      const updateClock = () => {
        const ms = Math.max(0, Date.now() - view.elapsedSince);
        elapsed.textContent = translate("syncProgress.elapsedSeconds", number(Math.floor(ms / 1000)));
        timer = setTimeout(updateClock, 1000 - ms % 1000);
      };
      updateClock();
    } else if (options.compact && view.remaining > 0) {
      timer = setTimeout(() => render(current), view.remaining);
    }
  }
  const relabel = () => { if (current) render(current); };
  globalThis.window?.addEventListener?.("uilanguagechange", relabel);
  subscribers.add(render);
  if (current) render(current);
  else node.hidden = true;
  void refreshSyncStatus().catch((failure) => {
    if (disposed || current) return;
    node.hidden = false;
    node.dataset.state = "error";
    title.textContent = translate("syncProgress.gptSyncStatusTemporarilyUnavailable");
    bar.hidden = true;
    error.textContent = syncError(failure);
  });
  const dispose = () => {
    disposed = true;
    clearTimeout(timer);
    globalThis.window?.removeEventListener?.("uilanguagechange", relabel);
    subscribers.delete(render);
    mounted.delete(node);
  };
  mounted.set(node, dispose);
  return dispose;
}
