import { initializeLanguage } from "./i18n.js";
import { invoke, listen } from "./shared.js";

await initializeLanguage();
if (document.getElementById("tray-list")) {
  if (window.__TAURI__) {
    let unlock;
    const completed = new Promise((resolve) => { unlock = resolve; });
    const unlisten = await listen("storage-upgrade-progress", ({ payload }) => {
      if (["ready", "complete"].includes(payload.phase)) unlock();
    }).catch(() => () => {});
    const check = async () => {
      const view = await invoke("storage_upgrade_status");
      if (["ready", "complete"].includes(view.phase)) unlock();
    };
    const onFocus = () => { void check().catch(() => {}); };
    window.addEventListener("focus", onFocus);
    try {
      await check().catch(() => {});
      await completed;
    } finally {
      unlisten();
      window.removeEventListener("focus", onFocus);
    }
  }
  await import("./tray_panel.js");
} else await import("./main.js");
