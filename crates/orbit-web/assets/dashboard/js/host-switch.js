// Host switcher [ORB-14680]: show another registered host's dashboard through
// the serving host's `/api/on/<host>/…` forward.
//
// The picker sits above the workspace picker and lists every host alphabetically
// by name, the serving host among them, from `/api/hosts?probe=false` (so opening
// it never probes). `?host=` names the selection; with none, the last choice this
// browser made is used while that host is still registered. The selected
// host's state is read from `/api/hosts/<host>/connection` when it is selected
// and on each refresh. A host that cannot be shown replaces every panel with
// one host-level state; version skew and refused writes are persistent notes.
// common.js owns the selection and rewrites every API path for it.

import {
  compareDisplayNames,
  compareIds,
  el,
  fetchJson,
  findRegisteredHostByMachineId,
  getHost,
  getHostRevision,
  getRegisteredHosts,
  getServingHost,
  hostDisplayName,
  hostLabel,
  hostWriteRefusal,
  onRegisteredHostsChange,
  registeredHostToken,
  resolveRegisteredHost,
  setHost,
  setHostUnavailable,
  setHostWrites,
  setRegisteredHosts,
} from './common.js';
import { resetHostResources } from './host-resources.js';

const $ = (id) => document.getElementById(id);

const REMEMBERED_HOST_KEY = "orbit.dashboard.host";

/// Codes the forward answers for the host itself rather than for one request.
/// Any panel failing with one of these means the host cannot be shown.
const HOST_LEVEL_CODES = new Set([
  "unknown_host",
  "ambiguous_destination",
  "unreachable_destination",
  "process_timeout",
  "host_identity_mismatch",
  "host_too_old",
]);

const FAILURE_HEADLINES = {
  unknown_host: "is not a registered host",
  ambiguous_destination: "matches more than one host",
  unreachable_destination: "is unreachable",
  process_timeout: "did not answer in time",
  host_identity_mismatch: "is not the machine its host file names",
  host_too_old: "runs a dashboard too old to show here",
};

let failure = null;
let connection = null;
let onSelect = () => {};
onRegisteredHostsChange((previous) => {
  const selected = getHost();
  const old = resolveRegisteredHost(selected, previous).host;
  const renamed = old && findRegisteredHostByMachineId(old.machine_id);
  buildPicker();
  renderHostChrome();
  if (renamed && !renamed.local && renamed.name !== old.name) {
    queueMicrotask(() => { if (getHost() === selected) onSelect(registeredHostToken(renamed)); });
  }
});

function rememberedHost() {
  try {
    return window.localStorage.getItem(REMEMBERED_HOST_KEY);
  } catch (_) {
    return null;
  }
}

function rememberHost(name) {
  try {
    if (name) window.localStorage.setItem(REMEMBERED_HOST_KEY, name);
    else window.localStorage.removeItem(REMEMBERED_HOST_KEY);
  } catch (_) {
    // A browser without storage still switches; it just will not remember.
  }
}

/// Read the serving host's host file, pick the initial host and build the
/// picker. The URL always wins; a remembered host only fills a bare URL, and
/// is forgotten once it is no longer registered. `select` is called with the
/// chosen name (null for the serving host) when the operator switches.
export async function initHostSwitcher({ select }) {
  onSelect = select;
  // A failed read is not evidence a host was deregistered, so it must not
  // forget the remembered host below.
  let hostsKnown = false;
  try {
    const payload = await fetchJson("/api/hosts?probe=false");
    setRegisteredHosts(payload && payload.hosts);
    hostsKnown = true;
  } catch (error) {
    console.error("Failed to read registered hosts", error);
    setRegisteredHosts([]);
  }
  const params = new URLSearchParams(window.location.search);
  // An explicit empty host selects the serving host, including native tray
  // and notification links, rather than restoring a remembered remote.
  if (params.has("host")) {
    setHost(params.get("host"));
  } else {
    const remembered = rememberedHost();
    const { host, ambiguous } = resolveRegisteredHost(remembered);
    if (remembered && hostsKnown && !ambiguous && (!host || host.local)) rememberHost(null);
    setHost(host || ambiguous ? remembered : null);
  }
  buildPicker();
  renderHostChrome();
}

/// Switch to `name` (null or the serving host's name for the serving host),
/// remember it, and say so. Returns false when nothing changed.
export function chooseHost(name) {
  if (!setHost(name)) return false;
  rememberHost(getHost());
  connection = null;
  clearHostFailure();
  resetHostResources();
  buildPicker();
  renderHostChrome();
  announce(`Showing ${hostDisplayName()}`);
  return true;
}

function buildPicker() {
  const container = $("rail-host");
  if (!container) return;
  // ORB-17652: the visible "Host" label below is hidden on phones, so the
  // select also carries its name directly — the same mechanism as the
  // workspace picker's "Workspace" name, keeping the two pickers labelled
  // consistently at every width.
  const serving = getServingHost();
  const servingName = serving ? serving.name : "This host";
  const current = getHost();
  const servingHostLabel = `${servingName} (serving host)`;
  const select = el("select", {
    class: "workspace-select host-select",
    title: current || servingHostLabel,
    "aria-label": current ? `Host: ${current}` : `Host: ${servingHostLabel}`,
  });
  select.id = "host-select";
  // Option text is the full host name, so the open list, keyboard
  // navigation and each option's accessible name distinguish hosts that
  // share a prefix and suffix (STD-07 §R32). The native select stays
  // compact when closed because its rail-constrained width clips the
  // selected text (STD-07 §R37); the option value addresses the named host.
  // Every host, the serving host included, is listed alphabetically by name.
  // The serving host's option keeps the empty value.
  const choices = [{ name: servingName, value: "" }];
  for (const row of getRegisteredHosts()) {
    if (row.local) continue;
    choices.push({ name: row.name, value: registeredHostToken(row) });
  }
  if (current && !choices.some((choice) => choice.value === current)) {
    const { ambiguous } = resolveRegisteredHost(current);
    const state = ambiguous ? "ambiguous" : "not registered";
    choices.push({ name: current, value: current, text: `${current} (${state})` });
  }
  choices.sort((left, right) => compareDisplayNames(left.name, right.name) || compareIds(left.value, right.value));
  for (const choice of choices) {
    const option = el("option", { text: choice.text || choice.name });
    option.value = choice.value;
    select.appendChild(option);
  }
  select.value = current || "";
  select.addEventListener("change", () => onSelect(select.value || null));
  const label = el("label", { class: "rail-scope-label", text: "Host" });
  label.htmlFor = "host-select";
  const control = el("div", { class: "host-picker-control" });
  control.appendChild(select);
  if (!current) control.appendChild(el("span", { class: "badge", text: "Serving" }));
  container.replaceChildren(label, control);
}

/// Name the selected host on the provider-usage group, the resource dialog
/// and the rail connection line, and keep the picker in step with it.
export function renderHostChrome() {
  const name = hostDisplayName();
  const group = $("host-resource-group");
  if (group) {
    group.setAttribute("aria-label", `Provider usage of ${name}`);
    group.classList.toggle("remote", !!getHost());
  }
  const detailName = $("host-detail-name");
  if (detailName) detailName.textContent = name;
  const panel = $("host-detail");
  if (panel) panel.setAttribute("aria-label", `${name} resources`);
  const conn = $("conn-host");
  if (conn) conn.textContent = name;
  const select = $("host-select");
  if (select) select.value = getHost() || "";
  renderBanners();
}

function announce(text) {
  const region = $("host-announcer");
  if (region) region.textContent = text;
}

/// Read the selected host's connection state. True when it can be shown; on
/// the serving host there is nothing to read. An unreachable host is a 200
/// with `reachable: false`; a failed read of the route itself is treated the
/// same, with its own code. A read that a host switch retired, including a
/// return to the same host, answers false and records nothing.
export async function checkHostConnection() {
  const host = getHost();
  const revision = getHostRevision();
  if (!host) {
    clearHostFailure();
    return true;
  }
  let state;
  try {
    state = await fetchJson(`/api/hosts/${encodeURIComponent(host)}/connection`);
  } catch (error) {
    state = { reachable: false, error: { code: error.code || "connection_state_unavailable", message: error.message } };
  }
  if (revision !== getHostRevision()) return false;
  connection = state;
  setHostWrites(state && state.forward_writes);
  if (!state || state.reachable !== true) {
    const error = (state && state.error) || {};
    showHostFailure({ code: error.code || "unreachable_destination", message: error.message || `${host} is unreachable` });
    return false;
  }
  clearHostFailure();
  return true;
}

/// The host-level failure a panel error stands for, or null when the error
/// belongs to that panel alone.
export function hostLevelFailure(error) {
  if (!getHost() || !error || !HOST_LEVEL_CODES.has(error.code)) return null;
  return { code: error.code, message: error.message || error.code };
}

/// Replace every panel with one state naming the host, the code and the
/// message. The picker stays in the rail and the state offers a way back.
export function showHostFailure(next) {
  const changed = !failure || failure.code !== next.code || failure.message !== next.message;
  failure = next;
  setHostUnavailable(true);
  const main = document.querySelector(".main-col");
  if (main) main.classList.add("host-unavailable");
  const section = $("host-state");
  if (!section) return;
  section.hidden = false;
  if (!changed && section.childElementCount) return;
  const host = getHost();
  const serving = getServingHost();
  const back = el("button", { class: "host-state-back", text: `Back to ${serving ? serving.name : "the serving host"}` });
  back.type = "button";
  back.addEventListener("click", () => onSelect(null));
  const retry = el("button", { class: "host-state-retry", text: "Retry" });
  retry.type = "button";
  retry.addEventListener("click", () => onSelect(host));
  const title = el("h2", { text: `${host} ${FAILURE_HEADLINES[next.code] || "cannot be shown"}` });
  title.id = "host-state-title";
  const guidance = next.code === "ambiguous_destination"
    ? "Pick a host above to continue."
    : `Panels for ${host} return when it can be reached. Pick another host above, or go back to the host serving this dashboard.`;
  section.replaceChildren(
    title,
    el("p", {}, [el("span", { class: "host-state-code", text: next.code }), `: ${next.message}`]),
    el("p", { text: guidance }),
    el("div", { class: "host-state-actions" }, [retry, back]),
  );
  announce(`${host} ${FAILURE_HEADLINES[next.code] || "cannot be shown"}: ${next.code}`);
  renderBanners();
}

function clearHostFailure() {
  if (!getHost()) {
    connection = null;
    setHostWrites(null);
  }
  setHostUnavailable(false);
  const main = document.querySelector(".main-col");
  if (main) main.classList.remove("host-unavailable");
  const section = $("host-state");
  if (section) {
    section.hidden = true;
    section.replaceChildren();
  }
  failure = null;
  renderBanners();
}

function versionText(version, fingerprint) {
  const parts = [version ? `orbit ${version}` : "an unknown version"];
  if (fingerprint) parts.push(`protocol ${fingerprint}`);
  return parts.join(", ");
}

// Skew is reported, never refused, so it is a persistent note above the
// panels. Refused writes say why every write control on this host is off.
function renderBanners() {
  const skew = $("host-skew");
  if (skew) {
    const serving = getRegisteredHosts().find((row) => row.local);
    const show = !!(getHost() && !failure && connection && connection.skew);
    skew.hidden = !show;
    skew.textContent = show
      ? `Version skew: ${hostLabel()} runs ${versionText(connection.binary_version, connection.protocol_fingerprint)}; `
        + `${serving ? serving.name : "the serving host"} runs ${versionText(serving && serving.binary_version, serving && serving.protocol_fingerprint)}. `
        + "Views and actions follow what that host supports."
      : "";
  }
  const readOnly = $("host-read-only");
  if (readOnly) {
    const refusal = failure ? "" : hostWriteRefusal();
    readOnly.hidden = !refusal;
    readOnly.textContent = refusal;
  }
}
