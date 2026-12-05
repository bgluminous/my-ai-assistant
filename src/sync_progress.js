import { locale, translate } from "./i18n.js";
import { invoke, listen } from "./shared.js";
import { syncError } from "./sync_errors.js";

// 每个窗口共用一次订阅；快照序号来自后端，迟到的查询不能覆盖新的事件。
let current = null;
let currentStep = -1;
let listening = null;
let reading = null;
const subscribers = new Set();
const mounted = new WeakMap();

function accept(status) {
  if (!status || typeof status.state !== "string") return;
  if (current && (status.sequence ?? 0) < (current.sequence ?? 0)) return;
  const round = status.progress?.roundId;
  const previousRound = current?.progress?.roundId;
  if (round != null && previousRound != null && round < previousRound) return;
  const step = stepFromSnapshot(status);
  const sameRound = round != null && round === previousRound;
  currentStep = sameRound && status.state !== "disabled" ? Math.max(currentStep, step) : step;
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

const steps = [
  { label: "syncProgress.stepCollect", phases: ["waiting", "scanning"] },
  { label: "syncProgress.stepStore", phases: ["storing"] },
  { label: "syncProgress.stepExchange", phases: ["connecting", "uploading", "downloading", "serviceTiers", "modelPerformance", "recovering"] },
  { label: "syncProgress.stepComplete", phases: [] },
];

function stepFromSnapshot({ state, progress }) {
  if (!progress || state === "disabled") return -1;
  if (state === "idle") return progress.phase === "completed" ? steps.length - 1 : -1;
  const phase = progress.failedDuring || progress.phase;
  const step = steps.findIndex(step => step.phases.includes(phase));
  if (step >= 0 || state === "running") return step;
  // Older terminal snapshots retain counts but may not identify the interrupted phase.
  switch (progress.detail?.kind) {
    case "discovering": case "feedback": return 0;
    case "saving": return 1;
    case "upload": case "download": return 2;
    default: return -1;
  }
}

function describeStage(p, compact) {
  const d = p?.detail;
  const title = translate(phases[p?.phase] || "syncProgress.gptSyncing");
  if (d?.kind === "discovering") return {
    title: translate("syncProgress.findingFiles"), counts: translate("syncProgress.foundFiles", number(d.done)),
  };
  if (d?.kind === "files" || d?.kind === "feedback") {
    const feedback = d.kind === "feedback";
    const countKey = feedback ? "syncProgress.threads"
      : (p.failedDuring || p.phase) === "scanning" ? "syncProgress.scannedFiles" : "syncProgress.files";
    return {
      title: feedback ? translate("syncProgress.readingFeedback") : title,
      counts: d.total ? translate(countKey, number(d.done), number(d.total))
        : translate("syncProgress.noFiles"),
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
    return { title: heading, counts };
  }
  // A snapshot received without details still carries the original usage counters.
  if (p?.phase === "uploading") return {
    title, counts: p.uploadTotal ? translate("syncProgress.records", number(p.uploadedRecords), number(p.uploadTotal))
      : translate("syncProgress.noPendingUploadsRegisteringDevice"),
  };
  if (p?.phase === "downloading") return { title, counts: translate("syncProgress.recordsPages", number(p.downloadedRecords), number(p.downloadedPages)) };
  return { title, timed: true };
}

/** 计数表示本次尝试中已确认或落库的同步记录，不是新增 Token 或去重后的用量。 */
export function syncProgressView(status, { compact = false, showDisabled = false, now = Date.now() } = {}) {
  const p = status.progress;
  const running = status.state === "running";
  const unavailable = status.state === "unavailable";
  const failed = status.state === "error" || status.state === "paused";
  const completed = status.state === "idle" && p?.phase === "completed";
  const remaining = completed ? Math.max(0, (p.finishedAt || 0) + 5000 - now) : 0;
  const disabled = status.state === "disabled";
  let title = disabled ? translate("syncProgress.disabledCollectingLocallyOnly") : translate("syncProgress.gptSyncReady");
  let counts = "";
  let badgeCounts = "";
  let elapsedSince = null;
  if (unavailable) {
    title = translate("syncProgress.gptSyncStatusTemporarilyUnavailable");
  } else if (running) {
    const stage = describeStage(p, compact);
    title = stage.title;
    counts = stage.counts || "";
    elapsedSince = stage.timed ? p?.stageStartedAt : null;
  } else if (failed || completed) {
    const titleKey = completed ? phases.completed
      : status.state === "paused" ? "syncProgress.gptSyncPaused" : "syncProgress.gptSyncFailedWaitingToRetry";
    title = translate(titleKey);
    if (p) {
      const uploaded = number(p.uploadedRecords), downloaded = number(p.downloadedRecords);
      counts = translate("syncProgress.uploadedDownloaded", uploaded, downloaded);
      if (compact && completed) badgeCounts = translate("syncProgress.uploadedDownloadedCompact", uploaded, downloaded);
    }
    if (failed && p?.detail?.kind === "download") {
      const d = p.detail;
      counts = compact ? translate("syncProgress.recordsPages", number(d.received), number(d.pages))
        : translate("syncProgress.savedBeforeFailure", translate(streamLabels[d.stream]), number(d.received), number(d.pages));
    } else if (failed && p?.detail?.kind === "upload") {
      const d = p.detail;
      counts = compact ? translate("syncProgress.uploadsConfirmed", number(d.done))
        : translate("syncProgress.confirmedBeforeFailure", translate(streamLabels[d.stream]), number(d.done));
    } else if (failed && p?.detail && p.detail.kind !== "saving") {
      counts = describeStage(p, compact).counts || counts;
    }
  }
  return {
    hidden: disabled ? !showDisabled : compact && !running && !failed && !unavailable && !remaining,
    title, counts, badgeCounts: badgeCounts || counts, running, remaining, elapsedSince,
    waitingForNetwork: running && steps[2].phases.includes(p?.phase),
    tone: failed || unavailable ? "error" : completed ? "success" : running ? "running" : "idle",
    details: unavailable ? "" : disabled ? translate("syncProgress.configureTheServerAndSyncKeyTo")
      : translate("syncProgress.pendingUploadsLastSuccess", number(status.pendingRecords), time(status.lastSuccessAt)),
    error: (failed || unavailable) && status.error ? syncError(status.error) : "",
  };
}

/** 仅渲染状态，不启动同步、不使统计缓存失效；关闭面板不影响后台任务。 */
export function mountSyncProgress(node, options = {}) {
  if (!node) return () => {};
  if (mounted.has(node)) return mounted.get(node);
  node.classList.add("sync-progress");
  node.innerHTML = `<div class="sync-progress-rail" role="progressbar" aria-valuemin="1" aria-valuemax="${steps.length}" hidden>
      <div class="sync-progress-track" aria-hidden="true"><span class="sync-progress-fill"></span></div>
      <div class="sync-progress-steps" aria-hidden="true">${steps.map(() =>
        '<span class="sync-step"><i class="sync-step-mark"></i><span class="sync-step-label"></span></span>'
      ).join("")}</div>
    </div>
    <div class="sync-progress-readout">
      <div class="sync-progress-line">
        <strong class="sync-progress-title" role="status" aria-live="polite" aria-atomic="true"></strong>
        <span class="sync-progress-elapsed" role="timer" aria-live="off" hidden></span>
      </div>
      <p class="sync-progress-error" role="status" aria-live="polite" hidden></p>
      <div class="sync-progress-counts" hidden></div>
      <p class="sync-progress-details" hidden></p>
    </div>`;
  const find = (name) => node.querySelector(`.sync-progress-${name}`);
  const title = find("title"), counts = find("counts"), rail = find("rail");
  const markers = [...rail.querySelectorAll(".sync-step")];
  const elapsed = find("elapsed"), readout = find("readout");
  const details = find("details"), error = find("error");
  let timer = null;
  let disposed = false;
  let lastStatus = null;
  let displayedRound = null;
  let displayedStep = -1;
  function render(status) {
    lastStatus = status;
    clearTimeout(timer);
    timer = null;
    const view = syncProgressView(status, options);
    node.hidden = view.hidden;
    node.dataset.state = view.tone;
    if (title.textContent !== view.title) title.textContent = view.title;
    if (counts.textContent !== view.counts) counts.textContent = view.counts;
    counts.hidden = !view.counts;
    const round = status.progress?.roundId;
    const newRound = round !== displayedRound;
    if (newRound || rail.hidden || view.tone === "error") rail.classList.remove("can-advance");
    else if (currentStep > displayedStep) rail.classList.add("can-advance");
    rail.classList.toggle("waiting", view.waitingForNetwork);
    rail.hidden = currentStep < 0;
    if (!rail.hidden) {
      rail.style.setProperty("--sync-fill", String(currentStep / (steps.length - 1)));
      // Commit a round reset even when the next snapshot arrives in the same frame.
      if (newRound && displayedStep >= 0) rail.getBoundingClientRect();
      rail.setAttribute("aria-label", translate("settings.gptUsageSync"));
      rail.setAttribute("aria-valuenow", String(currentStep + 1));
      rail.setAttribute("aria-valuetext", translate(steps[currentStep].label) + " · " + view.title);
      markers.forEach((marker, i) => {
        marker.dataset.state = i < currentStep ? "past" : i === currentStep ? "current" : "next";
        const label = marker.lastElementChild, text = translate(steps[i].label);
        if (label.textContent !== text) label.textContent = text;
      });
    }
    displayedRound = round;
    displayedStep = currentStep;
    details.textContent = view.details;
    details.hidden = !!options.compact || !view.details;
    if (error.textContent !== view.error) error.textContent = view.error;
    if (options.compact) error.title = view.error;
    error.hidden = !view.error;
    if (view.error) readout.setAttribute("tabindex", "0");
    else readout.removeAttribute("tabindex");
    elapsed.hidden = !view.elapsedSince;
    if (view.elapsedSince) {
      const updateClock = () => {
        const ms = Math.max(0, Date.now() - view.elapsedSince);
        elapsed.textContent = translate("syncProgress.elapsedSeconds", number(Math.floor(ms / 1000)));
        timer = setTimeout(updateClock, 1000 - ms % 1000);
      };
      updateClock();
    } else if ((options.compact || options.onView) && view.remaining > 0) {
      timer = setTimeout(() => render(current), view.remaining);
    }
    options.onView?.(view, status.state, steps[currentStep] ? translate(steps[currentStep].label) : "");
  }
  const relabel = () => { if (lastStatus) render(lastStatus); };
  globalThis.window?.addEventListener?.("uilanguagechange", relabel);
  subscribers.add(render);
  if (current) render(current);
  else node.hidden = true;
  void refreshSyncStatus().catch((failure) => {
    if (disposed || current) return;
    render({ state: "unavailable", error: failure });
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
