import { bindText, errorCode, translate } from "./i18n.js";
import { createModal } from "./modal.js";
import { el, fillStatus, invoke, listen, resetError } from "./shared.js";

let dialog;
let active;
let pausedCursor;
let noticeTimer;

export function clientNotice(kind, text) {
  const box = el("#client-path-status");
  clearTimeout(noticeTimer);
  box.hidden = true;
  if (!text) return;
  fillStatus(box, kind, text);
  if (kind === "ok" || kind === "warn") noticeTimer = setTimeout(() => { box.hidden = true; }, 6000);
}

function beginSearch(client) {
  clientNotice();
  // 配置和快速探测沿用各自的字段名。全盘扫描统一使用 desktopExePath、cliExePath。
  const fields = { desktopExePath: client.fields[client.desktopKey] };
  if (client.cliKey) fields.cliExePath = client.fields[client.cliKey];
  const initial = {};
  for (const [key, selector] of Object.entries(fields)) initial[key] = el(selector).value;
  active = { client, fields, initial, found: {}, progress: {}, id: null };
  return active;
}

function applyPaths(job, paths) {
  // 每类只接收首个结果。保留搜索期间的编辑，不操作数据库和数据目录。
  for (const [key, selector] of Object.entries(job.fields)) {
    if (!paths?.[key] || job.found[key]) continue;
    job.found[key] = paths[key];
    const input = el(selector);
    if (input.value === job.initial[key]) input.value = paths[key];
  }
}

function resultText(job, quick = false) {
  const { client, found } = job;
  if (!client.cliKey) {
    if (found.desktopExePath) return translate("settings.clientFound", client.desktop);
    if (job.resumeId != null) return translate("settings.noFurtherMatches");
    return quick ? translate("settings.clientTryFullScan", client.name) : translate("settings.cursorNotFoundEnterTheFullPath");
  }
  if (found.desktopExePath && found.cliExePath) return translate("settings.clientBothFound", client.desktop, client.cli);
  if (found.desktopExePath || found.cliExePath) return translate("settings.clientOneFound", found.desktopExePath ? client.desktop : client.cli);
  return quick && client.fullScan
    ? translate("settings.clientTryPairScan", client.desktop, client.cli)
    : translate("settings.clientNoneFound", client.desktop, client.cli);
}

async function detect(client) {
  if (pausedCursor != null) {
    release(pausedCursor);
    setPausedCursor(null);
  }
  const job = beginSearch(client);
  const buttons = document.querySelectorAll(".client-search-heading button");
  for (const button of buttons) button.disabled = true;
  clientNotice("", () => translate("settings.searchingForLocal", client.name));
  try {
    const result = await invoke(client.kind + "_client_detect");
    if (active !== job) return;
    applyPaths(job, { desktopExePath: result?.[client.desktopKey], cliExePath: result?.[client.cliKey] });
    clientNotice(Object.keys(job.found).length ? "ok" : "warn", () => resultText(job, true));
  } catch (error) {
    if (active === job) clientNotice("bad", () => translate("settings.searchFailed", resetError(error)));
  } finally {
    if (active === job) {
      active = null;
      for (const button of buttons) button.disabled = false;
    }
  }
}

function render(job, phase, error) {
  const running = phase === "running";
  const { client, progress, found } = job;
  const { drive, depth, scanned } = progress;
  bindText(el("#client-scan-location"), () => drive
    ? translate("settings.clientScanLocation", drive, depth)
    : client.fullScan ? translate("settings.clientFixedDrives") : translate("settings.scanning"));
  bindText(el("#client-scan-count"), () => translate("settings.clientScanned", (scanned || 0).toLocaleString()));
  // 仅在找到程序或任务状态变化时更新结果和读屏提示。
  const count = Object.keys(found).length;
  const announcement = phase + count;
  if (job.announcement === announcement) return;
  job.announcement = announcement;
  dialog.root.dataset.phase = phase === "done" && !count ? "empty" : phase;
  for (const key of Object.keys(job.fields)) {
    const row = el('#client-scan-modal [data-result="' + key + '"]');
    const path = found[key];
    row.classList.toggle("found", !!path);
    row.title = path || "";
    bindText(row, () => {
      if (path) return client.cliKey ? translate("settings.clientLocated", path.slice(0, 2)) : path;
      if (running) return translate("settings.scanning");
      return phase === "done" ? translate("settings.clientNotFound") : translate("settings.clientStopped");
    });
  }
  bindText(el("#client-scan-message"), () => {
    if (phase === "failed") return errorCode(error) === "client_scan_no_roots"
      ? translate("settings.clientNoDrives") : translate("settings.scanFailed", resetError(error));
    if (phase === "cancelled") return count
      ? translate("settings.clientCancelledKept") : translate("settings.scanCancelled");
    if (!running || count === Object.keys(job.fields).length) return resultText(job);
    if (found.desktopExePath) return translate("settings.clientLookingFor", client.desktop, client.cli);
    if (found.cliExePath) return translate("settings.clientLookingFor", client.cli, client.desktop);
    return client.fullScan ? translate("settings.clientScanning") : translate("settings.scanningForCursor");
  });
  const action = el("#client-scan-action");
  el("#client-scan-back").hidden = running;
  action.classList.toggle("primary", !running);
  action.classList.toggle("secondary", running);
  bindText(action, () => running ? translate("settings.clientCancel")
    : progress.canContinue ? translate("settings.findNext") : translate("settings.clientAgain"));
}

function stopListening(job) {
  if (!job.unlisten) return;
  const unlisten = job.unlisten;
  job.unlisten = null;
  void Promise.resolve(unlisten()).catch(() => {});
}

function release(scanId) {
  if (scanId != null) void invoke("client_scan_cancel", { scanId }).catch(() => {});
}

function setPausedCursor(id) {
  pausedCursor = id;
  const full = el("#cursor-scan");
  const useQuick = full.hidden;
  const button = useQuick ? el("#cursor-detect") : full;
  bindText(button, () => id != null ? translate("settings.findNext")
    : useQuick ? translate("settings.findAutomatically") : translate("settings.clientFullScan"));
}

function cancel() {
  const job = active;
  if (!job) return;
  active = null;
  stopListening(job);
  release(job.id);
  release(job.resumeId);
  render(job, "cancelled");
}

async function scan(client) {
  const job = beginSearch(client);
  if (!client.cliKey) job.resumeId = pausedCursor;
  else release(pausedCursor);
  setPausedCursor(null);
  bindText(el("#client-scan-title"), () => client.fullScan
    ? translate("settings.clientScanTitle", client.name) : translate("settings.clientSearchTitle", client.name));
  el("#client-scan-desktop").textContent = client.desktop;
  el("#client-scan-cli-row").hidden = !client.cliKey;
  el("#client-scan-cli").textContent = client.cli || "";
  render(job, "running");
  dialog.open();
  el("#client-scan-action").focus();
  try {
    const scanId = await invoke("client_scan_prepare");
    if (active !== job) return;
    job.id = scanId;
    job.unlisten = await listen("client-scan-progress", ({ payload }) => {
      if (active !== job || payload?.scanId !== scanId) return;
      job.progress = payload;
      applyPaths(job, payload);
      render(job, "running");
    });
    if (active !== job) return;
    const result = await invoke("client_scan_run", { scanId, client: client.kind, resumeId: job.resumeId ?? null });
    if (active !== job) return;
    job.progress = result;
    applyPaths(job, result);
    if (result.canContinue && !result.cancelled) setPausedCursor(scanId);
    render(job, result.cancelled ? "cancelled" : "done");
  } catch (error) {
    if (active === job) {
      release(job.resumeId);
      render(job, "failed", error);
    }
  } finally {
    stopListening(job);
    if (active === job) active = null;
  }
}

export function resetClientSearch() {
  dialog?.close();
  active = null;
  release(pausedCursor);
  setPausedCursor(null);
  for (const button of document.querySelectorAll(".client-search-heading button")) button.disabled = false;
  clientNotice();
}

export function initClientSearch(clients, isBusy) {
  let selected;
  dialog = createModal(el("#client-scan-modal"), { mode: () => "view", onClose: cancel });
  for (const client of clients) {
    const quick = el("#" + client.kind + "-detect");
    const full = el("#" + client.kind + "-scan");
    const start = () => {
      if (isBusy() || active) return;
      selected = client;
      void scan(client);
    };
    quick.addEventListener("click", () => {
      // 仅在明确不支持固定盘搜索时沿用 Cursor 的目录查找。能力未知时只快速探测。
      if (!client.cliKey && client.fullScan === false) return start();
      if (!isBusy() && !active) void detect(client);
    });
    full.addEventListener("click", start);
  }
  el("#client-scan-action").addEventListener("click", () => {
    if (active) cancel();
    else void scan(selected);
  });
  void invoke("client_scan_targets").then(targets => {
    if (!Array.isArray(targets)) return;
    for (const client of clients) {
      client.fullScan = targets.includes(client.kind);
      el("#" + client.kind + "-scan").hidden = !client.fullScan;
    }
  }).catch(() => {}); // 浏览器预览或不支持全盘查找时保留原快捷入口
}
