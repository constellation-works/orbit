import { el, selectedHostName, setRailCountText } from './common.js';
import { FLEET_CACHE_MS, fetchFleetDrains, peekFleetDrains } from './fleet-drains.js';
import { $, selectedWorkspace } from './operations-shared.js';
import { isRailIconMode, onRailModeChange } from './rail-toggle.js';

// A view that waits for the snapshot must not wait on every host: one that
// does not answer holds its read for the whole request timeout. `settleMs`
// bounds that wait; the view then paints the hosts that answered, the rest
// stay `pending`, and the next poll reads the finished snapshot.
export function loadFleetSnapshot({ refreshWhenStale, onPartial = null, settleMs = 0 }) {
  const seen = peekFleetDrains();
  if (seen && (!refreshWhenStale || seen.fresh)) return Promise.resolve(seen.payload);
  if (!settleMs) return fetchFleetDrains({ onPartial });
  let latest = null;
  const full = fetchFleetDrains({
    onPartial: payload => {
      latest = payload;
      if (typeof onPartial === "function") onPartial(payload);
    },
  });
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => resolve(latest || { items: [] }), settleMs);
    full.then(payload => { clearTimeout(timer); resolve(payload); }, error => { clearTimeout(timer); reject(error); });
  });
}

const LIVE_DRAIN_PHASES = ["draining", "pulling", "winding_down"];

// `figure` is the compact fallback for the phone bar when the full held
// reading does not fit inside the Drain slot; `· held` stays on the rail and
// in the accessible name and tooltip.
function railDrainWords({ phase, used, ceiling, held, liveCount }) {
  if (liveCount) {
    const figure = `${liveCount} live`;
    return { text: figure, figure, spoken: `${liveCount} ${liveCount === 1 ? "workspace" : "workspaces"} live` };
  }
  const slots = used != null && ceiling > 0 ? { text: `${used}/${ceiling}`, spoken: `${used} of ${ceiling} slots in use` } : { text: "live", spoken: "" };
  const words = phase === "pulling" ? { text: "pull", spoken: "pull drain" }
    : phase === "winding_down" ? { text: "winding down", spoken: "winding down" }
    : { text: slots.text, spoken: ["draining", slots.spoken].filter(Boolean).join(", ") };
  // The phone bar has no room for "winding down": it shows the count or nothing.
  const figure = phase !== "winding_down" ? words.text : used != null && ceiling > 0 ? `${used}/${ceiling}` : "";
  if (!held) return { ...words, figure };
  return { text: `${words.text} · held`, figure, spoken: `${words.spoken}, new tasks held` };
}

let railDrainFitWired = false;

function wireRailDrainFit() {
  if (railDrainFitWired) return;
  const bar = $("phone-nav");
  if (!bar) return;
  railDrainFitWired = true;
  if (typeof ResizeObserver === "function") {
    new ResizeObserver(fitRailDrainReading).observe(bar);
  }
  document.fonts?.ready.then(fitRailDrainReading);
}

// Keep the full held reading in the phone bar wherever its slot has room
// without clipping or shrinking the label (STD-07 R39).
export function fitRailDrainReading() {
  wireRailDrainFit();
  const state = $("rail-drain-state");
  const link = $("rail-drain");
  if (!state || !link || state.hidden || !link.closest(".phone-nav")) {
    state?.classList.remove("rail-drain-full");
    return;
  }
  const full = state.querySelector(".rail-count-full");
  const compact = state.querySelector(".rail-count-compact");
  if (!full || !compact || full.textContent === compact.textContent || state.dataset.drainState === "winding_down" || !link.clientWidth || !state.getClientRects().length) {
    state.classList.remove("rail-drain-full");
    return;
  }
  state.classList.add("rail-drain-full");
  const style = getComputedStyle(link);
  const room = link.clientWidth - (parseFloat(style.paddingLeft) || 0) - (parseFloat(style.paddingRight) || 0);
  const gap = parseFloat(style.columnGap) || 0;
  const label = link.querySelector(".rail-label");
  const needed = (label ? label.scrollWidth : 0) + (label ? gap : 0) + state.scrollWidth;
  const fits = needed <= room + 0.5
    && state.scrollWidth <= state.clientWidth + 0.5
    && (!label || label.scrollWidth <= label.clientWidth + 0.5)
    && link.scrollWidth <= link.clientWidth + 0.5;
  if (!fits) state.classList.remove("rail-drain-full");
}

// The icon rail shows only Drain's name on hover and focus (STD-07 R41), so
// the reading is also a native title only where the item is not a bare icon.
function syncRailDrainTitle() {
  const state = $("rail-drain-state");
  const link = $("rail-drain");
  if (!state || !link) return;
  if (state.hidden || isRailIconMode()) link.removeAttribute("title");
  else link.title = link.getAttribute("aria-label");
}

onRailModeChange(syncRailDrainTitle);

// The rail's Drain item says whether a drain runs, in dot and words, from any
// view: the selected workspace's, or how many are live under All workspaces.
export function paintRailDrainReading({ phase = "idle", used = null, ceiling = null, held = false, liveCount = 0 }) {
  const state = $("rail-drain-state");
  const link = $("rail-drain");
  if (!state || !link) return;
  const live = Boolean(liveCount) || LIVE_DRAIN_PHASES.includes(phase);
  state.hidden = !live;
  state.classList.toggle("held", live && held);
  if (!live) {
    state.classList.remove("rail-drain-full");
    state.replaceChildren();
    delete state.dataset.drainState;
    link.setAttribute("aria-label", "Drain");
    syncRailDrainTitle();
    return;
  }
  const { text, figure, spoken } = railDrainWords({ phase, used, ceiling, held, liveCount });
  state.dataset.drainState = liveCount ? "draining" : phase;
  setRailCountText(state, text, figure);
  state.prepend(el("span", { class: "drain-dot", "aria-hidden": "true" }));
  link.setAttribute("aria-label", `Drain: ${spoken}`);
  syncRailDrainTitle();
  fitRailDrainReading();
}

function railDrainReadingFromFleet(payload) {
  const rows = (payload?.items || []).filter(row => row.workspace_id && !row.error && !row.pending);
  const workspace = selectedWorkspace();
  if (!workspace) {
    const live = rows.filter(row => LIVE_DRAIN_PHASES.includes(row.phase));
    return { liveCount: new Set(live.map(row => row.workspace_id)).size };
  }
  const host = selectedHostName();
  const row = rows.find(row => row.workspace_id === workspace.id && (row.host_selector == null || row.host_selector === host));
  return row ? { phase: row.phase, used: row.slots_used, ceiling: row.slots_ceiling, held: Boolean(row.holds?.length) } : null;
}

// Repaint from the last fleet read when the selection moves, without asking the hosts.
export function repaintRailDrainFromFleet() {
  paintRailDrainReading(railDrainReadingFromFleet(peekFleetDrains()?.payload) || {});
}

function paintFleetSurfaces(payload) {
  const reading = railDrainReadingFromFleet(payload);
  if (reading) paintRailDrainReading(reading);
}

let fleetRefreshStarted = false;

// One read after hosts are known, then again on the fleet cadence. This is
// not a panel-poll job: a view's 30s refresh must not fan out to every host.

export function startFleetIndicatorRefresh() {
  const refresh = () => {
    return fetchFleetDrains({ force: true, onPartial: payload => paintFleetSurfaces(payload) }).then(payload => {
      const seen = peekFleetDrains();
      if (seen && seen.payload === payload) paintFleetSurfaces(payload);
    });
  };
  const arm = () => {
    const timer = setTimeout(() => {
      if (document.hidden) {
        arm();
        return;
      }
      refresh().catch(error => console.error(error)).finally(arm);
    }, FLEET_CACHE_MS);
    if (typeof timer === "object" && typeof timer.unref === "function") timer.unref();
  };
  if (!fleetRefreshStarted) {
    fleetRefreshStarted = true;
    document.addEventListener("visibilitychange", () => {
      if (document.hidden) return;
      const seen = peekFleetDrains();
      if (seen?.fresh) return;
      refresh().catch(error => console.error(error));
    });
    arm();
  }
  const seen = peekFleetDrains();
  if (seen?.fresh) {
    paintFleetSurfaces(seen.payload);
    return Promise.resolve(seen.payload);
  }
  return fetchFleetDrains({ onPartial: payload => paintFleetSurfaces(payload) }).then(payload => {
    paintFleetSurfaces(payload);
    return payload;
  });
}
