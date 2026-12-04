import { invoke, listen } from "./shared.js";
import { locale, translate } from "./i18n.js";

const mib = 1024 * 1024;
const formatNumber = (value, digits) => new Intl.NumberFormat(locale(), {
  minimumFractionDigits: digits, maximumFractionDigits: digits,
}).format(value);
const size = (bytes) => formatNumber(bytes / mib, 2) + " MiB";
const workPhases = new Set(["running", "choosing"]);
const errors = {
  storage_busy: "storage.busy", storage_full: "storage.full", storage_changed: "storage.changed",
  storage_archive_location: "storage.destination", storage_verify: "storage.invalid",
  storage_unknown_tables: "storage.invalid", storage_invalid: "storage.invalid",
  sync_store_version: "storage.invalid", storage_path: "storage.pathError",
  storage_io: "storage.io", storage_archive: "storage.io",
};
const stages = {
  waiting: "storage.waiting", snapshot: "storage.snapshot", archive: "storage.archiving",
  archiveCheck: "storage.archiveCheck", convert: "storage.convert", compact: "storage.compact",
  verify: "storage.verify", integrity: "storage.integrity", install: "storage.install",
};

export async function initStorageUpgrade(onReady = () => {}) {
  const dialog = document.getElementById("storage-upgrade");
  if (!window.__TAURI__) { onReady(); return; }
  if (!dialog) throw new Error("Missing storage upgrade dialog");
  const at = (id) => dialog.querySelector("#storage-" + id);
  let view;
  let visible = false;
  let dismissed = false;
  let submitting = false;
  let previousFocus;
  let lastPanel;
  let invokerFailed = false;
  let liveProgress = false;

  function render() {
    if (!view || !visible || dismissed || view.phase === "ready") return;
    const working = submitting || workPhases.has(view.phase);
    const complete = view.phase === "complete" && !!view.outcome;
    const panel = working ? "work" : complete ? "result" : "choice";
    const stage = view.progress?.stage;
    const current = complete ? 3 : working && ["verify", "integrity", "install"].includes(stage) ? 2
      : working && ["convert", "compact"].includes(stage) ? 1 : 0;
    const steps = dialog.querySelectorAll(".storage-steps li");
    steps.forEach((step, index) => {
      step.dataset.state = index < current ? "done" : index === current ? "active" : "next";
      if (index === current) step.setAttribute("aria-current", "step");
      else step.removeAttribute("aria-current");
    });
    for (const section of dialog.querySelectorAll("[data-storage-panel]")) {
      section.hidden = section.dataset.storagePanel !== panel;
    }
    dialog.dataset.panel = panel;
    at("title").textContent = translate(complete ? "storage.completeTitle" : "storage.title");
    at("description").textContent = translate(complete ? "storage.finished" : working ? "storage.working" : "storage.intro");
    at("old-size").textContent = size(view.oldBytes || 0);
    at("note").hidden = panel !== "choice";
    const error = at("error");
    error.hidden = view.phase !== "failed" || working;
    at("description").hidden = !error.hidden;
    dialog.setAttribute("aria-describedby", error.hidden ? "storage-description" : "storage-error");
    if (!error.hidden) error.textContent = translate(errors[view.error] || "storage.failed");
    for (const id of ["export", "start"]) at(id).hidden = panel !== "choice";
    at("finish").hidden = !complete;
    if (working) {
      const p = view.progress || {};
      const label = translate(view.phase === "choosing" ? "storage.choosing" : stages[p.stage] || "storage.waiting");
      if (at("stage").textContent !== label) at("stage").textContent = label;
      const measurable = Number.isFinite(p.total) && p.total > 0;
      const pct = measurable ? Math.min(100, 100 * p.done / p.total) : null;
      const bar = at("progress");
      if (measurable) bar.value = pct;
      else bar.removeAttribute("value");
      at("percent").textContent = measurable ? formatNumber(Math.floor(pct), 0) + "%" : "…";
      let detail = "";
      if (measurable) {
        if (["archive", "archiveCheck"].includes(p.stage)) detail = size(p.done) + " / " + size(p.total);
        else detail = translate(["snapshot","install"].includes(p.stage) ? "storage.pages" : "storage.rows",
          formatNumber(p.done, 0), formatNumber(p.total, 0));
      }
      at("count").textContent = detail;
    }
    if (complete) {
      const result = view.outcome;
      const bytes = result.oldBytes - result.newBytes;
      at("saved-label").textContent = translate(bytes >= 0 ? "storage.saved" : "storage.grew");
      at("saved").textContent = size(Math.abs(bytes));
      at("ratio").textContent = result.oldBytes ? formatNumber(Math.abs(bytes) * 100 / result.oldBytes, 1) + "%" : "";
      const max = Math.max(1, result.oldBytes, result.newBytes);
      for (const [key, value] of [["before", result.oldBytes], ["after", result.newBytes]]) {
        at(key).textContent = size(value);
        at(key + "-bar").style.setProperty("--fraction", String(value / max));
      }
      const zip = at("zip");
      zip.hidden = !result.archivePath;
      if (result.archivePath) zip.textContent = translate("storage.zipResult", size(result.archiveBytes), result.archivePath);
    }
    if (!dialog.open) {
      previousFocus = document.activeElement;
      dialog.showModal();
    }
    if (lastPanel !== panel) {
      if (panel === "result") at("finish").focus();
      if (panel === "choice") at("start").focus();
      lastPanel = panel;
    }
  }
  function accept(next) {
    if (!next || (!invokerFailed && view && next.revision < view.revision)) return;
    invokerFailed = false;
    view = next;
    if (view.phase === "ready" && !dismissed) {
      dismissed = true;
      if (dialog.open) dialog.close();
      onReady();
      return;
    }
    render();
  }
  function dismiss() {
    if (submitting || view?.phase !== "complete" || dismissed) return;
    dismissed = true;
    dialog.close();
    if (previousFocus?.isConnected) previousFocus.focus();
    onReady();
  }
  async function start(archive) {
    if (submitting) return;
    submitting = true;
    render();
    const refresh = !liveProgress && window.setInterval(() => {
      void invoke("storage_upgrade_status").then(accept).catch(() => {});
    }, 300);
    try { accept(await invoke("storage_upgrade_start", { archive })); }
    catch (err) {
      invokerFailed = true;
      view = { ...view, phase: "failed", error: String(err) };
    } finally {
      if (refresh) window.clearInterval(refresh);
      submitting = false;
      render();
    }
  }
  at("start").addEventListener("click", () => void start(false));
  at("export").addEventListener("click", () => void start(true));
  at("finish").addEventListener("click", dismiss);
  dialog.addEventListener("keydown", (event) => {
    if (event.key === "Escape") { event.preventDefault(); event.stopPropagation(); dismiss(); }
  });
  dialog.addEventListener("cancel", (event) => { event.preventDefault(); dismiss(); });
  window.addEventListener("uilanguagechange", render);
  window.addEventListener("focus", () => { visible = true; render(); });
  await listen("storage-upgrade-progress", (event) => accept(event.payload))
    .then(() => { liveProgress = true; }).catch(() => {});
  await listen("main-window-shown", () => { visible = true; render(); }).catch(() => {});
  try {
    const [launch, initial] = await Promise.all([invoke("launch_info"), invoke("storage_upgrade_status")]);
    visible ||= !launch.silentStart;
    if (!visible) {
      const win = window.__TAURI__.window?.getCurrentWindow?.();
      visible = !!(await win?.isVisible?.().catch(() => false));
    }
    accept(initial);
  } catch (err) {
    // Inspection failures keep the required wizard open, including after a silent launch.
    visible ||= !(await invoke("launch_info").catch(() => ({}))).silentStart;
    accept({ phase: "failed", revision: 0, error: String(err), oldBytes: 0 });
  }
}
