import { bindText, translate } from "./i18n.js";
import { el, invoke, fillStatus, copyText, toast } from "./shared.js";
import { syncError } from "./sync_errors.js";
import { mountSyncProgress, refreshSyncStatus } from "./sync_progress.js";
export { syncError } from "./sync_errors.js";
export { refreshSyncStatus } from "./sync_progress.js";

let savedForm = "";
let busy = false;
let ready = false;
function form() {
  return {
    serverUrl: el("#gpt-sync-url").value.trim(),
    key: el("#gpt-sync-clear-key").checked ? "" : el("#gpt-sync-key").value.trim() || null,
    useProxy: el("#gpt-sync-use-proxy").checked,
    sourceHome: el("#gpt-sync-home").value.trim(),
    deviceName: el("#gpt-sync-device-name").value.trim(),
  };
}
function setResult(kind, text) { fillStatus(el("#gpt-sync-result"), kind, text); }
export async function loadSyncSettings() {
  ready = false;
  el("#gpt-sync-reset-device").disabled = true;
  try {
    const c = await invoke("codex_usage_sync_get");
    el("#gpt-sync-url").value = c.serverUrl;
    el("#gpt-sync-key").value = "";
    bindText(el("#gpt-sync-key"), () => c.hasKey ? translate("usageSync.keySavedLeaveBlankToKeepIt") : translate("usageSync.enterTheSyncKeyFromTheServer"), "placeholder");
    el("#gpt-sync-clear-key").checked = false;
    el("#gpt-sync-use-proxy").checked = c.useProxy !== false;
    el("#gpt-sync-home").value = c.sourceHome;
    el("#gpt-sync-device-name").value = c.deviceName;
    el("#gpt-sync-device-name").placeholder = c.defaultDeviceName || "";
    el("#gpt-sync-device-id").textContent = c.deviceId;
    el("#gpt-sync-reset-device").disabled = busy || !c.deviceId;
    savedForm = JSON.stringify(form());
    ready = true;
    await refreshSyncStatus();
  } catch (error) { setResult("bad", () => syncError(error)); }
}
export async function saveSyncSettings(onlyIfDirty = false) {
  if (!ready) return true; // 设置未载入时不能用空表单覆盖现有配置。
  if (onlyIfDirty && savedForm === JSON.stringify(form())) return true;
  try {
    await invoke("codex_usage_sync_set", { config: form() });
    await loadSyncSettings();
    setResult("ok", () => translate("usageSync.syncSettingsSaved"));
    return true;
  } catch (error) { setResult("bad", () => syncError(error)); return false; }
}
async function action(task) {
  if (busy) return;
  busy = true;
  el("#gpt-sync-test").disabled = true;
  el("#gpt-sync-reset-device").disabled = true;
  try { await task(); } catch (error) { setResult("bad", () => syncError(error)); }
  finally {
    busy = false;
    el("#gpt-sync-test").disabled = false;
    el("#gpt-sync-reset-device").disabled = !ready || !el("#gpt-sync-device-id").textContent;
    await refreshSyncStatus();
  }
}

function bindSyncHover(badge, button, content) {
  const flyout = content.parentElement;
  let open = false;
  let hovered = false;
  function setOpen(next) {
    if (next === open || (next && badge.hidden)) return;
    open = next;
    flyout.classList.toggle("is-compact", !open);
    button.setAttribute("aria-expanded", String(open));
    if (open) {
      button.setAttribute("aria-describedby", button.getAttribute("aria-controls"));
      position();
    } else {
      button.removeAttribute("aria-describedby");
    }
  }
  function position() {
    if (!open) return;
    const anchor = badge.getBoundingClientRect();
    const viewport = document.documentElement;
    if (!anchor.width || anchor.bottom <= 0 || anchor.top >= viewport.clientHeight) {
      setOpen(false);
      return;
    }
    const margin = 8, width = flyout.offsetWidth;
    const left = Math.max(margin, Math.min(anchor.right - width, viewport.clientWidth - width - margin));
    flyout.style.setProperty("--sync-card-left", (left - anchor.left) + "px");
    const below = viewport.clientHeight - anchor.bottom - margin, above = anchor.top - margin;
    const gap = flyout.offsetHeight - content.offsetHeight;
    const needed = content.scrollHeight + content.offsetHeight - content.clientHeight + gap;
    const flip = below < needed && above > below;
    flyout.classList.toggle("opens-above", flip);
    flyout.style.setProperty("--sync-card-room", Math.max(0, (flip ? above : below) - gap) + "px");
  }
  const close = () => setOpen(false);
  badge.addEventListener("pointerenter", event => {
    hovered = event.pointerType !== "touch";
    if (hovered) setOpen(true);
  });
  badge.addEventListener("pointerleave", event => {
    if (event.pointerType === "touch") return;
    hovered = false;
    const focused = document.activeElement;
    if (!badge.contains(focused) || !focused.matches(":focus-visible")) close();
  });
  badge.addEventListener("focusin", event => {
    if (event.target.matches(":focus-visible")) setOpen(true);
  });
  badge.addEventListener("focusout", event => {
    if (!badge.contains(event.relatedTarget) && (event.relatedTarget || !hovered)) close();
  });
  button.addEventListener("click", () => setOpen(hovered || !open));
  document.addEventListener("pointerdown", event => {
    if (open && !badge.contains(event.target)) close();
  });
  document.addEventListener("keydown", event => {
    if (open && event.key === "Escape") {
      if (flyout.contains(document.activeElement)) button.focus({ preventScroll: true });
      close();
    }
  });
  window.addEventListener("resize", position);
  document.addEventListener("scroll", position, { capture: true, passive: true });
  window.addEventListener("blur", close);
  return { close, position };
}

function mountSyncBadge(badge, content, { compact = false, focusFallback, onView }) {
  const button = badge.querySelector("button");
  const label = button.querySelector(".usage-sync-label");
  const hover = bindSyncHover(badge, button, content);
  const captions = {
    idle: "syncProgress.toolbarReady", success: "syncProgress.toolbarSynced",
    error: "syncProgress.toolbarFailed", running: "syncProgress.gptSyncing",
  };
  mountSyncProgress(content, { compact, onView(view, state, stageLabel) {
    if (view.hidden && badge.contains(document.activeElement)) focusFallback.focus({ preventScroll: true });
    badge.hidden = view.hidden;
    onView(view);
    if (view.hidden) {
      hover.close();
      return;
    }
    const key = state === "paused" ? "syncProgress.toolbarPaused"
      : state === "unavailable" ? "syncProgress.toolbarUnavailable" : captions[view.tone];
    const action = compact ? view.title : stageLabel;
    const caption = view.running && action ? action : translate(key);
    const text = compact && view.error ? caption + " · " + view.error : caption;
    badge.dataset.state = view.tone;
    const showRail = compact ? !!stageLabel : view.running || view.remaining > 0;
    badge.classList.toggle("show-rail", showRail);
    if (label.textContent !== text) label.textContent = text;
    button.setAttribute("aria-label", translate("syncProgress.openDetails", caption));
    hover.position();
  } });
  content.querySelector(".sync-progress-readout").id = button.getAttribute("aria-controls");
  return hover.close;
}

function initUsageSyncStatus() {
  const inline = el("#usage-sync-inline"), inlineAction = inline.querySelector(".usage-sync-action");
  const quantity = inline.querySelector(".usage-sync-quantity");
  const close = mountSyncBadge(el("#usage-sync-badge"), el("#usage-sync-summary"), {
    focusFallback: el("#usage-refresh"),
    onView(view) {
      inline.hidden = view.hidden || !(view.running || view.tone === "error" || view.remaining > 0);
      if (inline.hidden) return;
      const message = view.error || view.title;
      if (inlineAction.textContent !== message) inlineAction.textContent = message;
      if (quantity.textContent !== view.counts) quantity.textContent = view.counts;
      quantity.hidden = !view.counts;
      inline.title = [message, view.counts].filter(Boolean).join("\n");
    },
  });
  window.addEventListener("panelshown", event => { if (event.detail.id !== "usage-panel") close(); });
}

export function initTraySyncStatus() {
  const badge = el("#tray-sync-badge"), quantity = badge.querySelector(".usage-sync-quantity");
  mountSyncBadge(badge, el("#tray-sync-progress"), {
    compact: true, focusFallback: el("#tray-open"),
    onView({ badgeCounts }) {
      if (quantity.textContent !== badgeCounts) quantity.textContent = badgeCounts;
      quantity.hidden = !badgeCounts;
    },
  });
}

export function initSyncSettings(confirmDialog) {
  initUsageSyncStatus();
  mountSyncProgress(el("#gpt-sync-progress"), { showDisabled: true });
  el("#gpt-sync-reset-device").addEventListener("click", () => action(async () => {
    const id = el("#gpt-sync-device-id");
    const deviceId = id.textContent;
    if (!ready || !deviceId) return;
    const ok = await confirmDialog({
      title: translate("usageSync.resetTitle"),
      body: translate("usageSync.resetBody", deviceId),
      confirmText: translate("usageSync.resetConfirm"),
      danger: true,
      focusCancel: true,
    });
    if (!ok || id.textContent !== deviceId) return;
    const next = await invoke("codex_usage_reset_device", { deviceId });
    id.textContent = next.deviceId;
    el("#gpt-sync-device-name").placeholder = next.name;
    toast("ok", () => translate("usageSync.resetDone"), { key: "gpt-sync-reset" });
  }));
  el("#gpt-sync-copy-prompt").addEventListener("click", async () => {
    try {
      await copyText(translate("sync.setupServerPrompt"));
      toast("ok", () => translate("usageSync.setupPromptCopiedPasteItIntoYour"), { key: "gpt-sync-setup" });
    } catch {
      toast("bad", () => translate("usageSync.copyFailedTryAgain"), { key: "gpt-sync-setup" });
    }
  });
  el("#gpt-sync-test").addEventListener("click", () => action(async () => {
    setResult("", () => translate("usageSync.testingConnection"));
    await invoke("codex_usage_sync_test", { config: form() });
    setResult("ok", () => translate("usageSync.accountVerifiedTheServerSupportsV1"));
  }));
}
