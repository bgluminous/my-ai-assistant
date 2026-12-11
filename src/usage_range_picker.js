import { locale, translate } from "./i18n.js";
import { el } from "./shared.js";
import { addLocalDays, localYmd } from "./usage_data.js";

export function hourLabel(hour) {
  return String(hour).padStart(2, "0") + ":00";
}
export function localHourValue(date) {
  return localYmd(date).padStart(10, "0") + "T" + hourLabel(date.getHours());
}
export function parseLocalHour(value) {
  const date = new Date(value);
  // 本地时区可能跳过一小时或半小时，不能接受 Date 静默顺延后的钟面时间。
  return Number.isFinite(date.getTime()) && date.getMinutes() === 0 && localHourValue(date) === value ? date : null;
}
export function firstLocalHour(date, offset) {
  const first = addLocalDays(date, offset);
  if (first.getMinutes() !== 0) first.setHours(first.getHours() + 1, 0, 0, 0);
  return first;
}
function currentLocalHour() {
  const hour = new Date();
  hour.setSeconds(0, 0);
  // 按经过的分钟回退，遇到夏令时跳过半小时也能落在真实的本地整点。
  while (hour.getMinutes() !== 0) {
    hour.setTime(hour.getTime() - hour.getMinutes() * 60_000);
  }
  return hour;
}

// 月历用 UTC 日期排版，选中整点后再按本地时区解析。
const dayMs = 86400000;
const civilDay = key => new Date(key + "T12:00:00Z");
const dayKey = day => day.toISOString().slice(0, 10);
function moveMonth(day, offset) {
  const target = new Date(day);
  target.setUTCMonth(target.getUTCMonth() + offset + 1, 0);
  target.setUTCDate(Math.min(day.getUTCDate(), target.getUTCDate()));
  return target;
}

export function initUsageRangePicker() {
  const panel = el("#usage-range-picker");
  const start = el("#usage-range-start"), end = el("#usage-range-end");
  const days = panel.querySelector(".picker-days"), hours = panel.querySelector(".picker-hours");
  let field = null, selected, cursor;

  const latest = () => field === start ? new Date() : firstLocalHour(new Date(), 1);
  const maxDay = () => civilDay(localYmd(latest()));
  const minDay = civilDay("0001-01-01");
  const clampDay = day => new Date(Math.max(+minDay, Math.min(+maxDay(), +day)));
  function availableHours(key) {
    const limit = latest();
    return Array.from({ length: 24 }, (_, h) => h).filter(h => {
      const date = parseLocalHour(key + "T" + hourLabel(h));
      return date && date <= limit;
    });
  }
  function button(text) {
    const node = document.createElement("button");
    node.type = "button";
    node.textContent = text;
    return node;
  }
  function position() {
    if (!field) return;
    const anchor = field.parentElement.getBoundingClientRect();
    const width = document.documentElement.clientWidth, height = document.documentElement.clientHeight;
    if (anchor.bottom < 0 || anchor.top > height) { close(); return; }
    const above = anchor.top - 14, below = height - anchor.bottom - 14;
    panel.style.maxHeight = "";
    const flip = panel.offsetHeight > below && above > below;
    panel.style.maxHeight = Math.max(1, flip ? above : below) + "px";
    panel.style.left = Math.max(8, Math.min(anchor.left, width - panel.offsetWidth - 8)) + "px";
    panel.style.top = (flip ? anchor.top - panel.offsetHeight - 6 : anchor.bottom + 6) + "px";
  }
  function close(restoreFocus = false) {
    if (!field) return;
    const trigger = field.nextElementSibling;
    field = null;
    panel.hidden = true;
    trigger.setAttribute("aria-expanded", "false");
    if (restoreFocus) trigger.focus({ preventScroll: true });
  }
  function render() {
    const tag = locale();
    const format = options => new Intl.DateTimeFormat(tag, { timeZone: "UTC", ...options }).format;
    const fullDate = format({ dateStyle: "full" });
    const selectedKey = localHourValue(selected).slice(0, 10);
    const cursorKey = dayKey(cursor), today = localYmd(new Date()), max = dayKey(maxDay());
    const first = new Date(cursor);
    first.setUTCDate(1);
    const monday = new Date(+first - (first.getUTCDay() + 6) % 7 * dayMs);
    el("#range-picker-title").textContent = translate(field === start ? "usage.pickerStart" : "usage.pickerEnd");
    el("#range-picker-value").textContent = format({ month: "short", day: "numeric", weekday: "short" })(civilDay(selectedKey))
      + " · " + hourLabel(selected.getHours());
    el("#range-picker-month").textContent = format({ year: "numeric", month: "long" })(cursor);
    panel.querySelector('[data-action="prev"]').disabled = cursorKey.slice(0, 7) === "0001-01";
    panel.querySelector('[data-action="next"]').disabled = cursorKey.slice(0, 7) >= max.slice(0, 7);
    const header = document.createElement("div");
    header.setAttribute("role", "row");
    const shortWeekday = format({ weekday: tag.startsWith("zh") ? "narrow" : "short" });
    const longWeekday = format({ weekday: "long" });
    for (let i = 0; i < 7; i++) {
      const day = new Date(+monday + i * dayMs);
      const cell = document.createElement("span");
      cell.setAttribute("role", "columnheader");
      cell.setAttribute("aria-label", longWeekday(day));
      cell.textContent = shortWeekday(day);
      header.append(cell);
    }
    const rows = [header];
    const rangeStart = start.value.slice(0, 10), rangeEnd = end.value;
    for (let week = 0; week < 6; week++) {
      const row = document.createElement("div");
      row.setAttribute("role", "row");
      for (let col = 0; col < 7; col++) {
        const day = new Date(+monday + (week * 7 + col) * dayMs), key = dayKey(day);
        const cell = document.createElement("span");
        cell.setAttribute("role", "gridcell");
        cell.setAttribute("aria-selected", String(key === selectedKey));
        const b = button(day.getUTCDate());
        b.dataset.day = key;
        b.setAttribute("aria-label", fullDate(day));
        b.tabIndex = key === cursorKey ? 0 : -1;
        b.disabled = day < minDay || key > max;
        b.classList.toggle("outside-month", day.getUTCMonth() !== cursor.getUTCMonth());
        b.classList.toggle("in-range", !!rangeStart && key >= rangeStart && key + "T00:00" < rangeEnd);
        if (key === today) b.setAttribute("aria-current", "date");
        cell.append(b);
        row.append(cell);
      }
      rows.push(row);
    }
    days.replaceChildren(...rows);
    const available = availableHours(selectedKey);
    hours.replaceChildren(...Array.from({ length: 24 }, (_, hour) => {
      const b = button(hourLabel(hour));
      b.dataset.hour = String(hour);
      b.disabled = !available.includes(hour);
      b.tabIndex = hour === selected.getHours() ? 0 : -1;
      b.setAttribute("aria-pressed", String(hour === selected.getHours()));
      return b;
    }));
    position();
  }
  function syncFromInput() {
    selected = parseLocalHour(field.value);
    if (!selected || selected > latest()) selected = currentLocalHour();
    cursor = civilDay(localHourValue(selected).slice(0, 10));
    render();
  }
  function open(input, focusCalendar) {
    if (field !== input) close();
    field = input;
    field.nextElementSibling.setAttribute("aria-expanded", "true");
    panel.hidden = false;
    syncFromInput();
    if (focusCalendar) days.querySelector('[tabindex="0"]')?.focus({ preventScroll: true });
  }
  function write(input, value) {
    input.value = value;
    input.dispatchEvent(new Event("input", { bubbles: true }));
  }
  function finishEndpoint(value) {
    const input = field;
    close();
    write(input, value);
    input.focus({ preventScroll: true });
  }
  for (const input of [start, end]) {
    const trigger = input.nextElementSibling;
    trigger.addEventListener("click", () => field === input ? close(true) : open(input, true));
    input.addEventListener("click", event => { event.preventDefault(); open(input, false); });
    input.addEventListener("input", () => { if (field === input) syncFromInput(); });
    input.addEventListener("keydown", event => {
      if ((event.altKey && event.key === "ArrowDown") || event.key === "F4") {
        event.preventDefault();
        open(input, true);
      }
    });
  }
  panel.addEventListener("click", event => {
    const b = event.target.closest("button");
    if (!field || !b || b.disabled) return;
    if (b.dataset.action === "close") { close(true); return; }
    if (b.dataset.action === "current-hour") {
      finishEndpoint(localHourValue(currentLocalHour()));
    } else if (b.dataset.action === "prev" || b.dataset.action === "next") {
      cursor = clampDay(moveMonth(cursor, b.dataset.action === "prev" ? -1 : 1));
      render();
      if (b.disabled) days.querySelector('[tabindex="0"]')?.focus();
    } else if (b.dataset.day) {
      const allowed = availableHours(b.dataset.day);
      if (!allowed.length) return;
      const hour = allowed.findLast(h => h <= selected.getHours()) ?? allowed[0];
      write(field, b.dataset.day + "T" + hourLabel(hour));
      (event.detail ? days : hours).querySelector('[tabindex="0"]')?.focus({ preventScroll: true });
    } else if (b.dataset.hour != null) {
      const key = localHourValue(selected).slice(0, 10), hour = Number(b.dataset.hour);
      if (!availableHours(key).includes(hour)) { syncFromInput(); return; }
      finishEndpoint(key + "T" + hourLabel(hour));
    } else if (b.dataset.dayOffset != null) {
      const now = new Date(), offset = Number(b.dataset.dayOffset);
      close(true);
      write(start, localHourValue(firstLocalHour(now, offset)));
      write(end, localHourValue(firstLocalHour(now, offset + 1)));
    }
  });
  days.addEventListener("keydown", event => {
    const key = event.target.dataset.day;
    if (!key) return;
    const day = civilDay(key), weekday = (day.getUTCDay() + 6) % 7;
    const steps = { ArrowLeft: -1, ArrowRight: 1, ArrowUp: -7, ArrowDown: 7, Home: -weekday, End: 6 - weekday };
    if (Object.hasOwn(steps, event.key)) cursor = clampDay(new Date(+day + steps[event.key] * dayMs));
    else if (event.key === "PageUp" || event.key === "PageDown") {
      cursor = clampDay(moveMonth(day, (event.key === "PageUp" ? -1 : 1) * (event.shiftKey ? 12 : 1)));
    } else return;
    event.preventDefault();
    render();
    days.querySelector('[tabindex="0"]')?.focus({ preventScroll: true });
  });
  hours.addEventListener("keydown", event => {
    const options = [...hours.querySelectorAll("button")].filter(b => !b.disabled);
    const at = options.indexOf(event.target);
    const steps = { ArrowLeft: -1, ArrowRight: 1, ArrowUp: -4, ArrowDown: 4, Home: -at, End: options.length - 1 - at };
    if (at < 0 || !Object.hasOwn(steps, event.key)) return;
    event.preventDefault();
    const next = options[Math.max(0, Math.min(options.length - 1, at + steps[event.key]))];
    event.target.tabIndex = -1;
    next.tabIndex = 0;
    next.focus();
  });
  function outside(event) {
    if (field && !panel.contains(event.target) && !field.parentElement.contains(event.target)) close();
  }
  document.addEventListener("pointerdown", outside);
  document.addEventListener("focusin", outside);
  document.addEventListener("keydown", event => {
    if (field && event.key === "Escape") { event.preventDefault(); close(true); }
  });
  document.addEventListener("scroll", event => { if (field && !panel.contains(event.target)) position(); }, true);
  window.addEventListener("resize", position);
  window.addEventListener("blur", () => close());
  window.addEventListener("panelshown", () => close());
  window.addEventListener("uilanguagechange", () => close());
  return close;
}
