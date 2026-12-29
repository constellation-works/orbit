// ---------------------------------------------------------------------------
// Durations use one compact format across dashboard views.

export function fmtDuration(value) {
  if (value == null || value === "") return "-";
  const ms = Number(value);
  if (!Number.isFinite(ms) || ms < 0) return "-";
  if (ms < 1000) return `${Math.round(ms)}ms`;
  if (ms < 60000) return `${(ms / 1000).toFixed(1)}s`;
  if (ms < 3600000) return `${Math.floor(ms / 60000)}m ${Math.floor((ms % 60000) / 1000)}s`;
  if (ms < 86400000) return `${Math.floor(ms / 3600000)}h ${Math.floor((ms % 3600000) / 60000)}m`;
  return `${Math.floor(ms / 86400000)}d ${Math.floor((ms % 86400000) / 3600000)}h`;
}

// Running records without a final duration show elapsed time at each refresh.
// Completed records and records with unreadable start times keep stored values.
export function elapsedDurationInfo(record, durationMs = record?.duration_ms, now = Date.now()) {
  if ((durationMs == null || durationMs <= 0) && record?.state === "running" && record.started_at) {
    const started = new Date(record.started_at).getTime();
    if (Number.isFinite(started)) return { durationMs: Math.max(0, now - started), isLive: true };
  }
  return { durationMs, isLive: false };
}

// Timestamps. The dashboard reads one clock, UTC unless this browser has
// chosen Local. An absolute instant renders as 24-hour time with its zone
// abbreviation, a relative age carries that absolute instant in its title,
// and values defined in UTC (cron schedules, the Reliability window) stay
// on formatUtcDateTime / formatUtcRange, always labelled UTC. Choosing the
// other zone repaints what `clockStamp` marked in place and rebuilds any
// keyed node whose reading changed (`syncNodes`).

function toDate(value) {
  if (value == null || value === "") return null;
  const date = value instanceof Date ? value : new Date(value);
  return Number.isNaN(date.getTime()) ? null : date;
}

const pad2 = (n) => String(n).padStart(2, "0");

function dateParts(date, utc) {
  return utc
    ? { y: date.getUTCFullYear(), mo: date.getUTCMonth() + 1, d: date.getUTCDate(), h: date.getUTCHours(), mi: date.getUTCMinutes(), s: date.getUTCSeconds() }
    : { y: date.getFullYear(), mo: date.getMonth() + 1, d: date.getDate(), h: date.getHours(), mi: date.getMinutes(), s: date.getSeconds() };
}

function clockText(p, seconds) {
  return `${pad2(p.h)}:${pad2(p.mi)}${seconds ? `:${pad2(p.s)}` : ""}`;
}

function dateTimeText(p, seconds) {
  return `${p.y}-${pad2(p.mo)}-${pad2(p.d)} ${clockText(p, seconds)}`;
}

/// The browser's zone abbreviation at `value` ("PDT", "UTC", or "GMT+2"
/// where the locale has no abbreviation), so daylight saving is reflected.
export function zoneName(value = new Date()) {
  const date = toDate(value) || new Date();
  return new Intl.DateTimeFormat("en-US", { timeZoneName: "short" })
    .formatToParts(date)
    .find((part) => part.type === "timeZoneName")?.value || "UTC";
}

// Per browser, so a dashboard time can be lined up with a CLI timestamp
// without converting by hand. Unset storage and a storage refusal both
// stay on UTC.
const CLOCK_ZONE_KEY = "orbit.dashboard.clock";
const clockZoneListeners = new Set();

function storedClockZone() {
  try {
    const stored = window.localStorage.getItem(CLOCK_ZONE_KEY);
    if (stored === "utc" || stored === "local") return stored;
  } catch (_) {
    // Private mode and the vm fixtures have no storage; the default stands.
  }
  return "utc";
}

export let clockZone = storedClockZone();

export function getClockZone() {
  return clockZone;
}

/// Selects `utc` or `local`. Returns true when the choice changed.
/// An unknown value is ignored.
export function setClockZone(zone) {
  if (zone !== "utc" && zone !== "local") return false;
  if (zone === clockZone) return false;
  clockZone = zone;
  try {
    window.localStorage.setItem(CLOCK_ZONE_KEY, zone);
  } catch (_) {
    // The choice still applies to this page when storage is refused.
  }
  repaintClockStamps();
  for (const listener of clockZoneListeners) {
    try {
      listener(zone);
    } catch (error) {
      console.error(error);
    }
  }
  return true;
}

export function onClockZoneChange(listener) {
  clockZoneListeners.add(listener);
  return () => clockZoneListeners.delete(listener);
}

/// Marks `node` as showing `value` through `formatDateTime`, in its text or
/// with `title: true` its title, so a UTC/Local switch repaints it in place.
/// A view that keeps a node across renders (an unchanged task detail, one
/// holding a draft) then reads the new zone without a rebuild that would drop
/// its drafts, focus and disclosures. Returns `node`.
export function clockStamp(node, value, { title = false } = {}) {
  if (!node || !toDate(value)) return node;
  node.dataset.clockAt = String(value);
  if (title) node.dataset.clockIn = "title";
  return node;
}

function repaintClockStamps() {
  if (typeof document === "undefined" || typeof document.querySelectorAll !== "function") return;
  for (const node of document.querySelectorAll("[data-clock-at]")) {
    const text = formatDateTime(node.dataset.clockAt);
    if (node.dataset.clockIn === "title") node.title = text;
    else node.textContent = text;
  }
}

function clockIsUtc() {
  return clockZone === "utc";
}

function activeZoneName(date) {
  return clockIsUtc() ? "UTC" : zoneName(date);
}

/// "2026-10-07 06:31 UTC", or the browser's zone when Local is selected.
/// Unparseable input is returned as given, empty as "-".
export function formatDateTime(value, { seconds = false } = {}) {
  const date = toDate(value);
  if (!date) return value == null || value === "" ? "-" : String(value);
  return `${dateTimeText(dateParts(date, clockIsUtc()), seconds)} ${activeZoneName(date)}`;
}

/// "23 min ago", "in 2 h", "just now"; null for a missing or unparseable time.
export function relativeTime(value, now = Date.now()) {
  if (!value) return null;
  const at = new Date(value).getTime();
  if (Number.isNaN(at)) return null;
  const diff = at - now;
  const abs = Math.abs(diff);
  if (abs < 45_000) return diff > 0 ? "in under a minute" : "just now";
  let text;
  if (abs < 86_400_000) {
    // Round the total once; rounding the remainder can carry into a "60 min".
    const totalMinutes = Math.round(abs / 60_000);
    const hours = Math.floor(totalMinutes / 60);
    const minutes = totalMinutes % 60;
    if (hours === 0) text = `${minutes} min`;
    else text = minutes ? `${hours} h ${minutes} min` : `${hours} h`;
  } else {
    text = `${Math.round(abs / 86_400_000)} d`;
  }
  return diff > 0 ? `in ${text}` : `${text} ago`;
}

/// "2026-10-07" on the dashboard clock's calendar.
export function formatDate(value) {
  const date = toDate(value);
  if (!date) return value == null || value === "" ? "-" : String(value);
  const parts = dateParts(date, clockIsUtc());
  return `${parts.y}-${pad2(parts.mo)}-${pad2(parts.d)}`;
}

/// A day heading on the dashboard clock's calendar, "Sat, Oct 24"; a day in
/// another year carries it ("Sat, Oct 24, 2025").
export function formatDayHeading(value) {
  const date = toDate(value);
  if (!date) return value == null || value === "" ? "-" : String(value);
  const utc = clockIsUtc();
  const parts = dateParts(date, utc);
  const thisYear = dateParts(new Date(), utc).y;
  // The calendar day is already resolved on the dashboard clock, so it is
  // spelled from a UTC date built from those parts.
  return new Intl.DateTimeFormat("en-US", {
    timeZone: "UTC",
    weekday: "short",
    month: "short",
    day: "numeric",
    ...(parts.y === thisYear ? {} : { year: "numeric" }),
  }).format(new Date(Date.UTC(parts.y, parts.mo - 1, parts.d)));
}

/// A wall-clock time on the dashboard clock, "06:32:57 UTC"; `zone: false`
/// drops the zone for dense columns whose title or header carries it.
export function formatClock(value, { seconds = true, zone = true } = {}) {
  const date = toDate(value);
  if (!date) return value == null || value === "" ? "" : String(value);
  const text = clockText(dateParts(date, clockIsUtc()), seconds);
  return zone ? `${text} ${activeZoneName(date)}` : text;
}

/// "2026-10-07 06:33 UTC", for values whose meaning is defined in UTC.
export function formatUtcDateTime(value, { seconds = false } = {}) {
  const date = toDate(value);
  if (!date) return value == null || value === "" ? "-" : String(value);
  return `${dateTimeText(dateParts(date, true), seconds)} UTC`;
}

/// "2026-10-06 06:33 → 2026-10-07 06:33 UTC"; "" when either end is unreadable.
export function formatUtcRange(since, until) {
  const start = toDate(since);
  const end = toDate(until);
  if (!start || !end) return "";
  return `${dateTimeText(dateParts(start, true), false)} → ${dateTimeText(dateParts(end, true), false)} UTC`;
}

/// A compact age ("42s", "5m", "3h", "2d"); pair it with `formatDateTime` in
/// the element's title.
export function formatAge(value, now = Date.now()) {
  const date = toDate(value);
  if (!date) return value == null || value === "" ? "-" : String(value);
  const diff = Math.max(0, (now - date.getTime()) / 1000);
  if (diff < 60) return `${Math.floor(diff)}s`;
  if (diff < 3600) return `${Math.floor(diff / 60)}m`;
  if (diff < 86400) return `${Math.floor(diff / 3600)}h`;
  return `${Math.floor(diff / 86400)}d`;
}
