// Observe › Fleet: serving-host registry, probes and guarded registry mutations.
import { captureFocus, el, escCloseButton, fetchJson, getHost, onWorkspaceChange, pinnedInfoHint, pressEnrolled, pressHeaders, setRegisteredHosts, requestJson, requestPanel, writeFailureText } from './common.js';
import { readHealth, settledReading } from './fleet-health.js';
import { holdFleetHost, releaseFleetHost } from './fleet-drains.js';
import { fleetButton, fleetFacts, fleetHosts, fleetLiveDrains, fleetDrainSection, fleetRemoteAccessSections } from './fleet-view.js';
import { closeMembershipDrawer, fleetWorkspaces, hostAvailability, resetMembershipView, workspacesBadge } from './fleet-membership.js';
import { recordRoutedHref } from './router.js';

const $ = (id) => document.getElementById(id);

const NO_VALUE = "–";
/// What only a probe reports; a `?probe=false` row borrows these from the
/// last probe of the same host at the same SSH target.
const LIVE_FIELDS = ["reachable", "error", "binary_version", "protocol_fingerprint", "skew", "skew_fields", "workspaces", "task_prefix", "host_os"];

let selectScope = () => {};
let selectedHost = null;
/// Fleet's tabs, in strip order; the selected one rides in the address as
/// `#fleet/<tab>`, so a link or a reload keeps it.
export const FLEET_TABS = ["hosts", "workspaces", "drains", "remote-access"];
const TAB_LABELS = { hosts: "Hosts", workspaces: "Workspaces", drains: "Drains", "remote-access": "Remote access" };
let fleetTab = "workspaces";
/// Below this content width the membership grid gives way to its list. The
/// tab strip does not use it: `fitTabs` shortens it only where it overflows.
const NARROW_WIDTH = 640;
let narrow = false;
let dialog = null;
let noticeTimer = null;

/// The router's view of the tab: a known name selects it, anything else keeps
/// the current one. Returns the selected tab. Leaving Workspaces (browser Back
/// or Forward) closes its drawer, which would otherwise stay modal over the new
/// tab; focus then moves to that tab's button.
export function setFleetTab(name) {
  if (FLEET_TABS.includes(name) && name !== fleetTab) {
    const closed = closeMembershipDrawer();
    fleetTab = name;
    dismissedReveals.clear();
    render();
    if (closed) $(`fleet-tab-${name}`)?.focus();
  }
  return fleetTab;
}

/// Tabs whose full-name reveal Escape dismissed. The strip rebuilds its
/// buttons on every render, so a render-scoped flag would let a refresh
/// resurrect a dismissed bubble under still focus; the set keeps the
/// dismissal until the pointer or keyboard focus leaves the tab, and a tab
/// change clears it because focus moved.
const dismissedReveals = new Set();

function selectTab(name) {
  if (name === fleetTab) return;
  closeMembershipDrawer();
  fleetTab = name;
  dismissedReveals.clear();
  const hash = `#fleet/${name}`;
  if (window.location.hash !== hash) {
    window.history.pushState(window.history.state, "", hash);
    recordRoutedHref();
  }
  render();
  document.getElementById(`fleet-tab-${name}`)?.focus();
}

function placeTabReveal(button) {
  const rect = button.getBoundingClientRect();
  button.style.setProperty("--fleet-reveal-top", `${rect.bottom + 4}px`);
  button.style.setProperty("--fleet-reveal-right", `${Math.max(8, window.innerWidth - rect.right)}px`);
}

export function initFleetView(context) {
  selectScope = context.selectScope;
  onWorkspaceChange(resetHostsView);
  window.addEventListener("scroll", () => {
    for (const tab of document.querySelectorAll('.fleet-tabs .band-tab[data-reveal]:is(:hover, :focus)')) {
      placeTabReveal(tab);
    }
  }, true);
  // The membership grid and the tab strip follow the content width, not the
  // window, so a narrow pane beside the rail gets the list too.
  const body = $("fleet-body");
  if (body && typeof ResizeObserver === "function") {
    new ResizeObserver(() => {
      const next = body.clientWidth > 0 && body.clientWidth < NARROW_WIDTH;
      if (next !== narrow && lastPayload && !editing) render();
      else fitTabs(body.querySelector(".fleet-tabs"));
    }).observe(body);
  }
  // A webfont swap changes the tab labels' width while the pane keeps its size,
  // so the observer above never sees it. Refit whenever a font load finishes:
  // a one-time `fonts.ready` read would miss a load that starts after init.
  document.fonts?.addEventListener("loadingdone", () => fitTabs(body?.querySelector(".fleet-tabs")));
  // Expire a displayed sample even while the next network read is pending.
  setInterval(() => {
    if (document.hidden || !document.querySelector('.tab-pane[data-tab="fleet"].active')) return;
    let expired = false;
    for (const reading of health.values()) {
      const sample = reading.resources;
      if (!sample || sample.stale || !Number.isFinite(sample.max_age_seconds)) continue;
      const age = sample.sample_age_seconds + (Date.now() - reading.receivedAt) / 1000;
      if (age <= sample.max_age_seconds) continue;
      reading.resources = { ...sample, stale: true, verdict_unknown: true, sample_age_seconds: age, reason: 'Resource sample expired; use Reload to request current readings.' };
      expired = true;
    }
    if (expired && !editing) render();
  }, 5000);
}

let lastPayload = null;
let live = new Map();
let probeNext = true;
/// The active probe and its SSH targets; cached refreshes must not cancel it.
let pendingProbe = null;
/// The open editor: `{kind: "add" | "rename" | "remove", id, draft, pending,
/// error, code, dependents}`. Operator state, so a refresh never discards it.
let editing = null;
let notice = "";
/// Per-host resource snapshot and drain capacity, keyed by machine id.
/// Replaced as a whole when a refresh's fan-out finishes.
let health = new Map();
/// Bumped when the view is left or a newer refresh starts, so an older
/// refresh cannot paint over the next one.
let epoch = 0;
/// Bumped when the view is left or a newer health load starts, so an older
/// health fan-out cannot paint over newer health readings.
let healthEpoch = 0;
/// The selected host's `/api/remote-access` reading: `{host, payload}` or
/// `{host, error}`. Replaced by each refresh; dropped when the view is left.
let remoteAccess = null;
let remoteEpoch = 0;
/// "Add a browser": the selected host's last ticket request, `{host, pending}`,
/// `{host, error}` or `{host, payload, at}`. A ticket is a credential for five
/// minutes, so it is dropped with the view and never kept anywhere else.
let addBrowser = null;
let addBrowserEpoch = 0;

/// Forget everything when the view is left, so reopening it probes again.
export function resetHostsView() {
  selectedHost = null;
  if (dialog?.open) dialog.close();
  clearTimeout(noticeTimer);
  epoch += 1;
  healthEpoch += 1;
  remoteEpoch += 1;
  addBrowser = null;
  addBrowserEpoch += 1;
  remoteAccess = null;
  lastPayload = null;
  live = new Map();
  probeNext = true;
  pendingProbe = null;
  editing = null;
  notice = "";
  health = new Map();
  resetMembershipView();
}

export async function fetchAndRenderHosts({ probe = probeNext } = {}) {
  const token = ++epoch;
  const checking = probe ? { targets: new Map() } : null;
  if (probe) pendingProbe = checking;
  try {
    await requestPanel(
      "fleet-body",
      "hosts",
      () => fetchJson("/api/hosts?probe=false"),
      (payload) => {
        if (token !== epoch) return;
        if (checking) {
          checking.targets = new Map((payload.hosts || []).filter((row) => !row.local).map((row) => [row.machine_id, row.ssh]));
          probeNext = false;
        }
        lastPayload = payload;
        setRegisteredHosts(payload && payload.hosts);
        render();
      },
    );
  } catch (error) {
    if (pendingProbe === checking) pendingProbe = null;
    throw error;
  }
  if (token !== epoch) {
    if (checking && pendingProbe === checking) {
      pendingProbe = null;
      probeNext = true;
    }
    return;
  }
  if (checking) {
    try {
      const payload = await fetchJson("/api/hosts");
      if (pendingProbe !== checking) return;
      const targets = new Map((lastPayload.hosts || []).map((row) => [row.machine_id, row.ssh]));
      live = new Map([...live].filter(([id, seen]) => targets.get(id) === seen.ssh));
      remember((payload.hosts || []).filter((row) => targets.get(row.machine_id) === row.ssh));
    } catch (error) {
      if (pendingProbe !== checking) return;
      notice = `Host checks failed: ${error.message}. Use Reload to try again.`;
      probeNext = true;
    }
    pendingProbe = null;
    // Keep the latest cached list: a host may have been renamed, removed or
    // retargeted while the probe ran. Live fields match by id and SSH target.
    render();
  }
  await Promise.all([loadHealth(), loadRemoteAccess()]);
}

/// Read Remote access for the selected host; `fetchJson` routes it through
/// `/api/on/<host>/` when the host picker names another host.
async function loadRemoteAccess() {
  const token = ++remoteEpoch;
  const host = getHost();
  let next;
  try {
    // "Add a browser" reads whether this browser is enrolled, so let a ticket
    // trade from the address bar finish first.
    await pressHeaders();
    next = { host, payload: await fetchJson("/api/remote-access") };
  } catch (error) {
    next = { host, error: error.routeMissing ? "This host's Orbit does not report remote access." : `Remote access unavailable: ${error.message}` };
  }
  if (token !== remoteEpoch) return;
  remoteAccess = next;
  render();
}

/// Mint a ticket on the selected host for another browser: through the
/// forward for a remote host, where that host mints it under its own key.
async function mintTicket() {
  const token = ++addBrowserEpoch;
  const host = getHost();
  addBrowser = { host, pending: true };
  render();
  let next;
  try {
    next = { host, payload: await requestJson("/api/session/ticket", "POST", {}), at: Date.now() };
  } catch (error) {
    next = { host, error: error.routeMissing || error.status === 405 ? "This host's Orbit cannot add a browser yet. Upgrade it, or run orbit web open there." : writeFailureText(error, `No ticket: ${error.message}`) };
  }
  if (token !== addBrowserEpoch) return;
  addBrowser = next;
  render();
}

function dismissTicket() {
  addBrowserEpoch += 1;
  addBrowser = null;
  render();
}

function remember(rows) {
  for (const row of rows) {
    if (row.local || row.reachable == null) continue;
    // A probe that reaches the host resumes fleet reads immediately. One that
    // does not starts the quiet window, so the fleet poll does not ask again.
    if (row.reachable === false) holdFleetHost(row.name);
    else releaseFleetHost(row.name);
    live.set(row.machine_id, { ssh: row.ssh, offline: !!row.offline, fields: Object.fromEntries(LIVE_FIELDS.map((field) => [field, row[field]])) });
  }
}

function withLiveFields(row) {
  if (row.local) return row;
  const seen = live.get(row.machine_id);
  // A reading taken while the host was marked offline is no answer once the
  // mark clears: reusing it would pass a cached report for an unmarked probe
  // that never succeeded.
  const usable = seen?.ssh === row.ssh && (!seen.offline || !!row.offline);
  const fields = row.reachable == null && usable ? seen.fields : {};
  // This view probed the host, but its reading was dropped, so the row says
  // the reading is unavailable rather than that no probe ran.
  const discarded = row.reachable == null && seen?.ssh === row.ssh && !usable;
  return {
    ...row, ...fields,
    task_prefix: row.task_prefix ?? fields.task_prefix,
    checking: pendingProbe?.targets.get(row.machine_id) === row.ssh,
    discarded,
  };
}

// ------------------------------------------------------------------ render

function render() {
  const body = $("fleet-body");
  if (!body || !lastPayload) return;
  narrow = body.clientWidth > 0 && body.clientWidth < NARROW_WIDTH;
  if (!editable()) editing = null;
  const restoreBody = captureFocus(body);
  const restoreControls = captureFocus($("fleet-controls"));
  const grid = body.querySelector('.fleet-grid-wrap');
  const scroll = grid && { left: grid.scrollLeft, top: grid.scrollTop };
  renderControls(lastPayload);
  body.replaceChildren(...view(lastPayload));
  fitTabs(body.querySelector(".fleet-tabs"));
  const nextGrid = body.querySelector('.fleet-grid-wrap');
  if (scroll && nextGrid) {
    nextGrid.scrollLeft = scroll.left;
    nextGrid.scrollTop = scroll.top;
  }
  restoreBody();
  restoreControls();
  renderDialog();
}

function renderControls(payload) {
  const local = (payload.hosts || []).find(row => row.local);
  const add = editable() ? fleetButton("Add host", "Open a dialog to register a remote host on the serving host", () => openEditor({ kind: "add", id: null }), "host-add-open") : null;
  const reload = fleetButton("Reload", pendingProbe ? "Wait for the current host probes to finish" : editing?.pending ? "Wait for the registry change to finish" : "Reread the serving registry and probe every registered host", () => {
    if (editing?.pending) return;
    editing = null;
    notice = "";
    fetchAndRenderHosts({ probe: true }).catch(error => console.error(error));
  }, "fleet-reload");
  reload.disabled = Boolean(pendingProbe || editing?.pending);
  $("fleet-controls")?.replaceChildren(
    el("h1", { text: "Fleet" }),
    pinnedInfoHint(`Registry on ${local?.name || "the serving host"}: ${payload.host_file || "hosts.toml"}. Add, Rename and Remove write only this registry. Selected host: ${getHost() || local?.name || "local"}; the workspace selection does not filter Fleet.`),
    el("div", { class: "fleet-page-actions" }, [add, reload]),
  );
}

function editable() {
  return lastPayload?.host_edit?.authorized === true;
}

function openHost(id) {
  selectedHost = id;
  renderDialog();
}

// One sentence says what is missing; the server's whole reason opens under it.
let readOnlyReasonOpen = false;

function readOnlyNotice(reason) {
  const sentence = "Read-only: changing hosts needs the operator capability.";
  if (!reason) return el("div", { class: "settings-callout warn", text: sentence });
  const details = el("details", { class: "settings-callout warn fleet-readonly" }, [
    el("summary", { text: sentence }),
    el("p", { text: reason }),
  ]);
  details.open = readOnlyReasonOpen;
  details.addEventListener("toggle", () => { readOnlyReasonOpen = details.open; });
  return details;
}

// Page-level content sits above the tab strip, because it is true whichever
// tab is open: the registry banners and one line naming unreachable hosts.
function view(payload) {
  const hosts = (payload.hosts || []).map(withLiveFields);
  const nodes = [];
  if (payload.load_error) nodes.push(loadErrorBanner(payload));
  if (!editable()) nodes.push(readOnlyNotice(payload.host_edit?.reason));
  if (notice) nodes.push(el("div", { class: "host-notice", role: "status" }, [notice, fleetButton("Dismiss", "Dismiss this registry result", () => { notice = ""; render(); })]));
  const down = hosts.filter(row => hostAvailability(row) === "down");
  if (down.length) nodes.push(downNotice(down));
  nodes.push(tabStrip(hosts));
  nodes.push(el("div", { class: "fleet-panel", id: "fleet-panel", role: "tabpanel", "aria-labelledby": `fleet-tab-${fleetTab}` }, tabContent(payload, hosts)));
  return nodes;
}

function downNotice(down) {
  const unreachable = down.every(row => row.reachable === false);
  const parts = [el("span", { class: "fleet-down-lead", text: `${down.length} ${down.length === 1 ? "host" : "hosts"} ${unreachable ? "unreachable" : "unavailable"}` })];
  for (const row of down) {
    const link = el("button", { type: "button", class: "fleet-link", "aria-haspopup": "dialog", "aria-label": `${row.name}: open probe details`, text: row.name });
    link.dataset.key = `down:${row.machine_id}`;
    link.addEventListener("click", () => openHost(row.machine_id));
    parts.push(el("span", { class: "muted", "aria-hidden": "true", text: "·" }), link);
  }
  return el("div", { class: "fleet-down-notice", role: "status" }, parts);
}

function tabStrip(hosts) {
  const badge = workspacesBadge(hosts);
  const drains = fleetLiveDrains(hosts, health);
  const counts = {
    hosts: { text: String(hosts.length) },
    workspaces: badge.suggestions
      ? { text: String(badge.suggestions), long: " suggested", tone: "accent", description: `${badge.suggestions} registrations suggested` }
      : badge.unavailable
        ? { text: "—", description: "Workspace count unavailable" }
        : {
          text: String(badge.workspaces),
          tone: badge.conflicts ? "warning" : null,
          description: [
            badge.partial ? "Workspace count covers only hosts that answered" : null,
            badge.conflicts ? `${badge.conflicts} with an owner conflict` : null,
          ].filter(Boolean).join(" · ") || null,
        },
    drains: drains.items.length && !drains.pending ? { text: String(drains.items.length), long: " live" } : null,
    "remote-access": null,
  };
  const strip = el("div", { class: "band-tabs fleet-tabs", role: "tablist", "aria-label": "Fleet sections" });
  for (const key of FLEET_TABS) {
    const count = counts[key];
    const selected = key === fleetTab;
    const label = key === "remote-access" ? [el("span", { text: "Remote" }), el("span", { class: "fleet-tab-long", text: " access" })] : [TAB_LABELS[key]];
    // The full name, count included, whatever the strip shows at this width.
    const fullName = count ? `${TAB_LABELS[key]} ${count.text}${count.long || ""}` : TAB_LABELS[key];
    const button = el("button", {
      type: "button", role: "tab", id: `fleet-tab-${key}`, class: `band-tab${selected ? " active" : ""}`,
      "aria-selected": String(selected), "aria-controls": "fleet-panel", tabindex: selected ? "0" : "-1",
      "aria-label": fullName,
      "aria-description": count?.description || null,
    }, [
      ...label,
      count ? el("span", { class: `badge mono fleet-tab-count${count.tone ? "" : " plain"}`, "data-tone": count.tone || null }, [count.text, count.long ? el("span", { class: "fleet-tab-long", text: count.long }) : null]) : null,
    ]);
    // A refresh rebuilds the strip; the key lets focus find its tab again.
    button.dataset.key = `tab:${key}`;
    button.dataset.fullName = fullName;
    if (dismissedReveals.has(key)) button.dataset.revealDismissed = "true";
    button.addEventListener("click", () => {
      selectTab(key);
      $(`fleet-tab-${key}`)?.focus();
    });
    button.addEventListener("mouseenter", () => placeTabReveal(button));
    button.addEventListener("focus", () => requestAnimationFrame(() => placeTabReveal(button)));
    // An Escape dismissal lasts until the pointer or keyboard focus leaves the
    // tab, so a later hover or focus shows the full name again.
    const clearDismissal = () => {
      dismissedReveals.delete(key);
      delete button.dataset.revealDismissed;
    };
    button.addEventListener("blur", () => {
      // A refresh removes the focused button before captureFocus focuses its
      // replacement. Let that synchronous rebuild finish before deciding the
      // keyboard focus left this logical tab.
      queueMicrotask(() => {
        if (document.activeElement?.dataset?.key === button.dataset.key) return;
        clearDismissal();
      });
    });
    button.addEventListener("mouseleave", clearDismissal);
    button.addEventListener("keydown", event => {
      if (event.key === "Escape" && button.dataset.reveal) {
        // Keep keyboard focus on the tab so the Left and Right handlers on
        // this same button still select the adjacent tab. Hiding the bubble
        // through `data-reveal-dismissed` (rather than blur) also closes the
        // hover-driven reveal when the pointer stays over the tab.
        event.preventDefault();
        dismissedReveals.add(key);
        button.dataset.revealDismissed = "true";
        return;
      }
      const step = { ArrowRight: 1, ArrowLeft: -1 }[event.key];
      if (!step) return;
      event.preventDefault();
      selectTab(FLEET_TABS[(FLEET_TABS.indexOf(key) + step + FLEET_TABS.length) % FLEET_TABS.length]);
    });
    strip.append(button);
  }
  return strip;
}

// Shorten the strip only as far as its own content needs: full labels and
// counts while they fit, then the long suffixes off, then plain counts off too.
// Only tabs with hidden content need a visual full-name reveal.
function fitTabs(strip) {
  if (!strip || !strip.clientWidth) return;
  const overflows = () => strip.scrollWidth > strip.clientWidth;
  let fit = "full";
  for (const next of ["short", "min"]) {
    strip.dataset.fit = fit;
    if (!overflows()) break;
    fit = next;
  }
  strip.dataset.fit = fit;
  for (const tab of strip.querySelectorAll(".band-tab")) {
    const hidden = [...tab.querySelectorAll(".fleet-tab-long, .fleet-tab-count")]
      .some(part => getComputedStyle(part).display === "none");
    if (hidden) tab.dataset.reveal = tab.dataset.fullName;
    else delete tab.dataset.reveal;
  }
}

function tabContent(payload, hosts) {
  if (fleetTab === "hosts") return [fleetHosts(hosts, health, openHost)];
  if (fleetTab === "drains") return [fleetDrainSection(hosts, health, selectScope)];
  if (fleetTab === "remote-access") {
    const local = hosts.find(row => row.local);
    const selected = getHost() || local?.name || "the serving host";
    // Every dashboard adds a browser for itself. One for another host goes through the
    // forward, which only an operator dashboard may use to write.
    const enrol = !getHost() || editable() ? {
      enrolled: pressEnrolled(),
      ticket: addBrowser?.host === getHost() ? addBrowser : null,
      add: mintTicket,
      dismiss: dismissTicket,
    } : null;
    return fleetRemoteAccessSections(remoteAccess?.host === getHost() ? remoteAccess : null, selected, enrol);
  }
  return fleetWorkspaces(hosts, { register: payload.workspace_register, openHost, rerender: render, narrow });
}

function renderDialog() {
  const row = (lastPayload?.hosts || []).map(withLiveFields).find(row => row.machine_id === selectedHost);
  if (editing && editing.kind !== "add" && !row && !editing.pending) {
    closeFleetDialog();
    return;
  }
  if (!editing && !row) { selectedHost = null; if (dialog?.open) dialog.close(); return; }
  if (!dialog) {
    dialog = el("dialog", { class: "fleet-dialog dialog-surface", id: "fleet-dialog", "aria-labelledby": "fleet-dialog-title" });
    document.body.append(dialog);
    dialog.addEventListener("cancel", event => { event.preventDefault(); if (!editing?.pending) closeFleetDialog(); });
    // A click on the backdrop lands on the dialog itself.
    dialog.addEventListener("click", event => { if (event.target === dialog && !editing?.pending) closeFleetDialog(); });
  }
  const restore = captureFocus(dialog);
  const openDetails = new Set([...dialog.querySelectorAll("details[open]")].map(node => node.querySelector("summary")?.textContent));
  const local = lastPayload.hosts.find(host => host.local);
  const content = el("div", { class: "fleet-dialog-body dialog-body" });
  const title = editing ? `${editing.kind === "add" ? "Add host" : editing.kind === "rename" ? "Rename" : "Remove"}${row ? ` · ${row.name}` : ""}` : row.name;
  let actions = null;
  if (editing && editing.kind !== "add" && !row) {
    content.append(el("p", { class: "config-note", role: "status", text: "Host removed. Waiting for the change to finish." }));
  } else if (editing) {
    content.append(el("span", { class: "muted", text: `Registry on ${local?.name || "the serving host"}` }));
    const editor = editing.kind === "add" ? addSection() : editing.kind === "rename" ? renameEditor(row) : removeEditor(row);
    content.append(editor.body);
    actions = cancelOnEscape(editor.actions);
  } else {
    const names = new Map(lastPayload.hosts.map(host => [host.machine_id, host.name]));
    content.append(el("section", { class: "fleet-dialog-section" }, [
      el("h3", { text: "Facts" }),
      fleetFacts([
        ["Machine ID", row.machine_id], ["SSH", row.ssh || "Local"], ["Task prefix", row.task_prefix || "Unknown"],
        ["Orbit version", row.binary_version || "Unknown"], ["Reachability", reachableCell(row)],
        ["Protocol", row.protocol_fingerprint || (row.discarded ? "Unavailable" : "Not probed")], ["Compatibility", skewCell(row)],
        ["Workspaces", workspacesCell(row, names)],
      ]),
    ]));
    if (row.error) {
      const cause = hostErrorCause(row.error);
      const items = [
        el("h3", { text: "Probe failure" }),
        el("p", { class: "fleet-dialog-error", text: hostError(row) }),
      ];
      if (cause) {
        items.push(el("p", { class: "fleet-dialog-cause", text: `Cause: ${cause}` }));
      }
      // The raw probe output stays behind a disclosure; the line above says
      // what failed in plain words.
      if (typeof row.error.message === "string" && row.error.message.trim()) {
        items.push(el("details", { class: "fleet-probe-output" }, [el("summary", { text: "Probe output" }), el("pre", { class: "fleet-code", text: row.error.message })]));
      }
      content.append(el("section", { class: "fleet-dialog-section" }, items));
    }
    const reading = health.get(row.machine_id);
    const warnings = (reading?.drains || []).filter(drain => drain.pilotWarning || drain.error);
    if (warnings.length) {
      content.append(el("section", { class: "fleet-dialog-section" }, [
        el("h3", { text: "Drain diagnostics" }),
        ...warnings.map(drain => {
          const detail = drain.pilotWarning || (typeof drain.error === "string" ? drain.error : drain.error?.message || "drain unavailable");
          return el("p", { text: `${drain.name}: ${detail}` });
        }),
      ]));
    }
    if (!row.local && editable()) {
      content.append(el("section", { class: "fleet-dialog-section" }, [
        el("h3", { text: `Registry on ${local?.name || "the serving host"}` }),
        actionsCell(row),
      ]));
    }
  }
  const children = [
    el("header", { class: "dialog-header" }, [
      el("h2", { id: "fleet-dialog-title", text: title }),
      escCloseButton("Close host details (Esc)", {
        description: "Close diagnostics and discard unsaved edits",
        onClick: closeFleetDialog,
      }),
    ]),
    content,
  ];
  if (actions) children.push(actions);
  dialog.replaceChildren(...children);
  for (const detail of dialog.querySelectorAll("details")) detail.open = openDetails.has(detail.querySelector("summary")?.textContent);
  if (!dialog.open) dialog.showModal();
  restore();
}

function closeFleetDialog() {
  if (editing?.pending) return;
  const id = selectedHost;
  selectedHost = null;
  editing = null;
  dialog?.close();
  const opener = [...document.querySelectorAll('#fleet-body [data-key]')].find(node => [id, `host:${id}`, `down:${id}`].includes(node.dataset.key));
  (opener || document.querySelector('.host-add-open'))?.focus();
}

function loadErrorBanner(payload) {
  const banner = el("div", { class: "config-review-status alert host-load-error" }, [
    el("span", { class: "config-review-switch", text: `The host file failed to load (${payload.load_error.code})` }),
    el("span", { class: "config-review-reason", text: payload.load_error.message }),
    el("span", {
      class: "config-review-remedy",
      text: "Showing the last valid host file. Correct the file; this view picks it up on the next refresh.",
    }),
  ]);
  banner.setAttribute("role", "alert");
  return banner;
}

function hostError(row) {
  if (!row.error) return "Unknown error occurred.";
  if (row.error.code === "unreachable_destination") {
    return `${row.name} could not be reached. Check the network connection and SSH access to ${row.ssh || row.name}, then use Reload to try again.`;
  }
  if (row.error.code === "process_timeout") {
    return `Probe timed out while connecting to ${row.name}. Check the network connection and SSH access to ${row.ssh || row.name}, then use Reload to try again.`;
  }
  const msg = typeof row.error.message === "string" ? row.error.message.split("\n")[0].trim() : "";
  if (msg && !msg.toLowerCase().includes("ssh:") && !msg.toLowerCase().includes("fatal:")) {
    return `${row.name}: ${msg}`;
  }
  return `${row.name} encountered an error (${row.error.code || "unknown"}). Use Reload to try again.`;
}

function hostErrorCause(error) {
  if (!error) return null;
  switch (error.code) {
    // `unreachable_destination` is a broad class: it covers malformed
    // discovery replies and other transport failures besides timeouts, so no
    // timeout cause is asserted here. Timeout wording is reserved for the
    // structured `process_timeout` classification below (STD-02 §R26: assert
    // only causes the code actually checked).
    case "unreachable_destination":
      return null;
    case "process_timeout":
      return "Connection timed out";
    case "host_identity_mismatch":
      return "Machine ID mismatch";
    case "host_too_old":
      return "Incompatible Orbit version";
    case "unknown_host":
      return "Host is not registered";
    default:
      return error.code ? error.code.replace(/_/g, " ") : null;
  }
}

async function loadHealth() {
  const token = ++healthEpoch;
  const payload = lastPayload;
  if (!payload) return;
  const rows = (payload.hosts || []).map(withLiveFields);
  const entries = new Map();
  const reads = [];
  for (const row of rows) {
    const settled = settledReading(row);
    if (settled) entries.set(row.machine_id, settled);
    else reads.push(row);
  }
  // Publish settled rows now. A read held on another host must not leave an
  // unprobed remote reading telemetry (ORB-25565). Reads keep the prior
  // reading until their own results land, as before.
  if (entries.size) {
    health = new Map([...health, ...entries]);
    render();
  }
  let next = 0;
  await Promise.all(Array.from({ length: Math.min(3, reads.length) }, async () => {
    while (next < reads.length) {
      const row = reads[next++];
      entries.set(row.machine_id, await readHealth(row));
    }
  }));
  if (token !== healthEpoch) return;
  health = new Map(entries);
  render();
}

function reachableCell(row) {
  if (row.local) return el("span", { class: "host-reach ok", text: "this host" });
  if (row.checking) return el("span", { class: "host-reach unknown", text: "checking…" });
  if (row.discarded) return el("span", { class: "host-reach unknown", text: "reading unavailable" });
  if (row.reachable == null) return el("span", { class: "host-reach unknown", text: "not probed" });
  if (row.reachable === false && row.error?.code === "unreachable_destination") return el("span", { class: "host-reach down", text: "could not be reached" });
  if (row.error) {
    return el("span", { class: `host-reach ${row.reachable ? "warn" : "down"}`, text: `${row.reachable ? "answered" : "no"} · ${row.error.code}` });
  }
  return el("span", { class: "host-reach ok", text: "yes" });
}

function skewCell(row) {
  if (!row.skew) return el("span", { class: "host-skew", text: row.reachable ? "none" : NO_VALUE });
  return el("span", { class: "host-skew warn", text: `skew: ${(row.skew_fields || []).join(", ")}` });
}

// `names` maps each host's machine id to its registered name, so a replica
// names its owner as the host file does; an unregistered owner keeps its id.
function workspacesCell(row, names) {
  const workspaces = row.workspaces || [];
  if (!workspaces.length) return el("span", { class: "host-workspaces", text: NO_VALUE });
  return el("span", { class: "host-workspaces" }, workspaces.map((workspace) =>
    el("span", {
      class: "host-workspace",
      text: workspace.role === "replica"
        ? `${workspace.name} (replica of ${names.get(workspace.owner_machine_id) || workspace.owner_machine_id || "unknown"})`
        : `${workspace.name} (owner)`,
    }),
  ));
}

function actionsCell(row) {
  if (row.local || !editable()) return el("span", { class: "host-actions" });
  const busy = editing?.id === row.machine_id;
  const rename = actionButton("Rename", () => openEditor({ kind: "rename", id: row.machine_id, draft: { name: row.name } }), "ghost host-rename");
  const remove = actionButton("Remove", () => openEditor({ kind: "remove", id: row.machine_id }), "ghost host-remove");
  rename.setAttribute("aria-label", `Rename ${row.name}`);
  remove.setAttribute("aria-label", `Remove ${row.name}`);
  rename.setAttribute("aria-expanded", String(busy && editing.kind === "rename"));
  remove.setAttribute("aria-expanded", String(busy && editing.kind === "remove"));
  return el("span", { class: "host-actions" }, [rename, remove]);
}

// ----------------------------------------------------------------- editors

const EDITOR_FORM_ID = "fleet-host-editor-form";

function editorActions(note, buttons) {
  return el("div", { class: "config-editor-foot dialog-actions" }, [
    el("span", { class: "config-note", text: note }),
    el("span", { class: "config-editor-actions" }, buttons),
  ]);
}

function addSection() {
  const section = el("div", { class: "host-add" });
  section.dataset.key = "host-add";
  const ssh = textInput("host-input-ssh", "SSH target", "alias or user@host", editing.draft, "ssh");
  const name = textInput("host-input-name", "Name (optional)", "defaults to the host's machine.name", editing.draft, "name");
  const form = el("form", { id: EDITOR_FORM_ID, class: "config-editor host-editor" }, [
    el("div", { class: "config-editor-head" }, [
      el("span", { class: "settings-section-title", text: "Add a host" }),
      el("span", { class: "config-note", text: "Orbit logs in over SSH, reads the host's identity and writes the entry here. Nothing is written on that host." }),
    ]),
    el("div", { class: "host-fields" }, [ssh.label, name.label]),
    editorError(),
  ]);
  form.addEventListener("submit", (event) => {
    event.preventDefault();
    submitAdd(ssh.read(), name.read());
  });
  section.appendChild(cancelOnEscape(form));
  return {
    body: section,
    actions: editorActions(editing.pending ? "Probing the host…" : "", [
      submitButton(editing.pending ? "Adding…" : "Add", EDITOR_FORM_ID),
      actionButton("Cancel", closeEditor, "ghost"),
    ]),
  };
}

function renameEditor(row) {
  const name = textInput("host-input-name", "New name", row.name, editing.draft, "name");
  const form = el("form", { id: EDITOR_FORM_ID, class: "config-editor host-editor" }, [
    el("div", { class: "host-fields" }, [name.label]),
    editorError(),
  ]);
  form.addEventListener("submit", (event) => {
    event.preventDefault();
    submitRename(row, name.read());
  });
  return {
    body: cancelOnEscape(form),
    actions: editorActions(`Renames the entry only; ${row.machine_id} and its SSH target are unchanged.`, [
      submitButton(editing.pending ? "Saving…" : "Save", EDITOR_FORM_ID),
      actionButton("Cancel", closeEditor, "ghost"),
    ]),
  };
}

function removeEditor(row) {
  const inUse = editing.code === "host_in_use";
  const children = [];
  if (inUse) {
    children.push(el("div", { class: "config-row-error", text: editing.error }));
    const lines = dependentLines(editing.dependents);
    if (lines.length) {
      children.push(el("div", { class: "config-note", text: "These lose their owner route if the entry goes:" }));
      children.push(el("ul", { class: "host-dependents" }, lines.map((line) => el("li", { class: "mono", text: line }))));
    }
  } else {
    children.push(el("div", {
      class: "config-note",
      text: `Remove ${row.name} (${row.machine_id}) from the host file? Nothing on that host changes.`,
    }));
  }
  if (!inUse) children.push(editorError());
  const confirm = el("div", { class: "config-editor host-editor host-remove-confirm" }, children);
  confirm.setAttribute("role", "group");
  confirm.setAttribute("aria-label", `Remove ${row.name}`);
  return {
    body: cancelOnEscape(confirm),
    actions: editorActions(editing.pending ? "Removing…" : "", [
      inUse
        ? actionButton("Force remove", () => submitRemove(row, true), "primary host-confirm danger")
        : actionButton("Remove", () => submitRemove(row, false), "primary host-confirm"),
      actionButton("Cancel", closeEditor, "ghost"),
    ]),
  };
}

function dependentLines(dependents) {
  if (!dependents) return [];
  return [
    ...(dependents.replica_checkouts || []).map((checkout) => `replica checkout ${checkout.workspace_name} (${checkout.workspace_id}) at ${checkout.repo_root}`),
    ...(dependents.pull_drains || []).map((drain) => `${drain.state} pull drain ${drain.run_id} in ${drain.workspace_id}`),
  ];
}

function editorError() {
  return editing?.error ? el("div", { class: "config-row-error", text: editing.error }) : null;
}

function textInput(cls, label, placeholder, draft, field) {
  const input = el("input", { class: `settings-input mono ${cls}` });
  input.type = "text";
  input.placeholder = placeholder;
  input.value = draft[field] ?? "";
  input.disabled = Boolean(editing?.pending);
  input.setAttribute("autocomplete", "off");
  input.setAttribute("spellcheck", "false");
  const sync = () => { draft[field] = input.value; };
  input.addEventListener("input", sync);
  const node = el("label", { class: "host-field" }, [el("span", { class: "config-note", text: label }), input]);
  return { label: node, read: () => (sync(), input.value.trim()) };
}

function actionButton(label, onClick, kind = "") {
  const button = el("button", { class: `settings-btn ${kind}`.trim(), text: label });
  button.type = "button";
  const help = { Rename: "Open the registry name editor", Remove: "Review removal from the serving registry", Cancel: "Discard this registry edit", "Force remove": "Remove this registration despite its dependent replicas and drains" }[label] || label;
  const description = editing?.pending ? "Wait for the registry change to finish" : help;
  button.setAttribute("aria-label", label);
  if (description && description !== label) {
    button.setAttribute("aria-description", description);
  }
  button.disabled = Boolean(editing?.pending);
  button.addEventListener("click", (event) => {
    event.stopPropagation();
    onClick();
  });
  return button;
}

function submitButton(label, formId) {
  const button = el("button", { class: "settings-btn primary host-submit", text: label });
  button.type = "submit";
  if (formId) button.setAttribute("form", formId);
  const description = editing?.pending ? "Wait for the registry change to finish" : "Validate and save this change to the serving registry";
  button.setAttribute("aria-label", label);
  if (description && description !== label) {
    button.setAttribute("aria-description", description);
  }
  button.disabled = Boolean(editing?.pending);
  return button;
}

// ---------------------------------------------------------------- sessions

function openEditor(next) {
  if (editing?.pending) return;
  if (next.id) selectedHost = next.id;
  editing = { error: null, code: null, dependents: null, pending: false, draft: {}, ...next };
  notice = "";
  render();
  focusEditor();
}

function focusEditor() {
  const body = dialog;
  const target = body?.querySelector(".host-editor input") || body?.querySelector(".host-confirm");
  target?.focus?.();
}

function closeEditor() {
  const closing = editing;
  editing = null;
  render();
  returnFocus(closing);
}

/// After an editor closes, focus goes back to the button that opened it, or
/// to Add host when that row is gone.
function returnFocus(session) {
  if (!session) return;
  if (dialog?.open) {
    dialog.querySelector(session.kind === "rename" ? ".host-rename" : ".host-remove")?.focus();
    return;
  }
  $("fleet-controls")?.querySelector(".host-add-open")?.focus();
}

function cancelOnEscape(node) {
  node.addEventListener("keydown", (event) => {
    if (event.key !== "Escape" || editing?.pending) return;
    event.preventDefault();
    event.stopPropagation();
    closeEditor();
  });
  return node;
}

async function mutate(session, request, onSuccess) {
  if (session.pending) return;
  session.pending = true;
  session.error = null;
  render();
  let response;
  try {
    response = await request();
  } catch (error) {
    if (editing !== session) return;
    session.pending = false;
    session.error = error.message;
    session.code = error.code || null;
    session.dependents = error.body?.dependents || null;
    render();
    focusEditor();
    return;
  }
  if (editing !== session) return;
  editing = null;
  notice = onSuccess(response);
  clearTimeout(noticeTimer);
  noticeTimer = setTimeout(() => { notice = ""; render(); }, 10000);
  if (response?.host) remember([response.host]);
  try {
    await fetchAndRenderHosts({ probe: false });
  } catch (error) {
    // The mutation already succeeded; a refresh failure must not be
    // swallowed as if the edit were still open or had failed.
    console.error("Failed to refresh hosts after mutation", error);
    notice = `${notice} Refresh failed: ${error.message}. Use Reload to try again.`;
    render();
  }
  returnFocus(session);
}

function submitAdd(ssh, name) {
  const session = editing;
  if (!session || session.kind !== "add") return;
  if (!ssh) {
    session.error = "Enter an SSH alias or user@host.";
    render();
    focusEditor();
    return;
  }
  const body = name ? { ssh, name } : { ssh };
  mutate(session, () => requestJson("/api/hosts", "POST", body), (change) => {
    return `Added ${change.entry.name} (${change.entry.machine_id}, prefix ${change.entry.task_prefix}).`;
  });
}

function submitRename(row, name) {
  const session = editing;
  if (!session || session.kind !== "rename") return;
  if (!name) {
    session.error = "Enter a name.";
    render();
    focusEditor();
    return;
  }
  mutate(session, () => requestJson(`/api/hosts/${encodeURIComponent(row.machine_id)}`, "PATCH", { name }), (change) =>
    `Renamed ${change.previous_name} to ${change.entry.name}.`);
}

function submitRemove(row, force) {
  const session = editing;
  if (!session || session.kind !== "remove") return;
  const path = `/api/hosts/${encodeURIComponent(row.machine_id)}${force ? "?force=true" : ""}`;
  mutate(session, () => requestJson(path, "DELETE"), (change) => {
    const orphaned = dependentLines(change.orphaned);
    return `Removed ${change.entry.name} (${change.entry.machine_id}).${orphaned.length ? ` These lost their owner route: ${orphaned.join("; ")}.` : ""}`;
  });
}
