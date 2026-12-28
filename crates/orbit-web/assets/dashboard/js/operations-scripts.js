// Automation › Scripts: each workspace script's grant state, the diff since
// the last grant and its open grant request. Granting is an operator-session
// action bound to the digest the operator reviewed here.

import { captureWorkspaceVisit, el, fetchJson, requestJson, requestPanel, writeFailureText } from './common.js';
import { actionReason, explainUnavailable, feedback, registerOperationsReset, setRailSubtabCount } from './operations-shared.js';

const STATE_LABELS = {
  granted: "granted",
  stale: "stale",
  ungranted: "ungranted",
  revoked: "revoked",
  orphaned: "orphaned",
  witness_refused: "witness refused",
};

const short = digest => (digest ? String(digest).slice(0, 12) : "-");
const scriptDiffOpen = new Map();
const scriptDiffScroll = new Map();
const pendingGrants = new Set();
// Keys whose grant POST has not returned. A list that lands during that POST
// must not drop them: duplicate-submit protection lasts for the POST only.
const grantPostsInFlight = new Set();
let lastScriptsPayload = null;
// Disclosure state, pending grants and the rail count belong to the workspace that was read.
registerOperationsReset(() => {
  scriptDiffOpen.clear();
  scriptDiffScroll.clear();
  pendingGrants.clear();
  grantPostsInFlight.clear();
  lastScriptsPayload = null;
  setRailSubtabCount("rail-count-ops-scripts", "");
});

// A successful list is this visit's picture of every script. Drop guards whose
// POST already finished so a later revocation of the same digest can be granted
// again. A readback that failed or was superseded never reaches its own
// callback; the next list that does paint is what releases it.
function releaseSettledGrantGuards() {
  for (const key of [...pendingGrants]) {
    if (!grantPostsInFlight.has(key)) pendingGrants.delete(key);
  }
}

function capabilityText(caps) {
  if (!caps) return "none";
  const parts = [`network\u00a0${caps.network || "none"}`, `host\u00a0${caps.host_role || "owner"}`];
  if (caps.read_roots?.length) parts.push(`read\u00a0${caps.read_roots.join(", ")}`);
  if (caps.write_roots?.length) parts.push(`write\u00a0${caps.write_roots.join(", ")}`);
  if (caps.env_pass?.length) parts.push(`env\u00a0${caps.env_pass.join(", ")}`);
  if (caps.timeout_seconds != null) parts.push(`timeout\u00a0${caps.timeout_seconds}s`);
  if (caps.output_max_files != null) parts.push(`≤${caps.output_max_files}\u00a0outputs`);
  if (caps.output_max_file_bytes != null) parts.push(`≤${caps.output_max_file_bytes}\u00a0B/output`);
  // A name stays with its value, and the mark closes its line.
  return parts.join("\u00a0· ");
}

function fact(label, value) {
  return el("div", { class: "script-fact" }, [
    el("span", { class: "script-fact-label", text: label }),
    el("span", { class: "script-fact-value", text: value }),
  ]);
}

function diffBlock(script) {
  if (!script.diff) return null;
  const lines = script.diff.split("\n").map(line => {
    const kind = line.startsWith("+++") || line.startsWith("---") ? "head"
      : line.startsWith("+") ? "add"
      : line.startsWith("-") ? "del"
      : line.startsWith("@@") ? "hunk" : "ctx";
    return el("span", { class: `script-diff-${kind}`, text: `${line}\n` });
  });
  const pre = el("pre", {}, lines);
  const details = el("details", { class: "script-diff" }, [
    el("summary", { text: script.granted_digest ? "Diff since the granted bytes" : "Files to grant" }),
    pre,
  ]);
  details.open = scriptDiffOpen.has(script.name) ? scriptDiffOpen.get(script.name) : script.state !== "granted";
  details.addEventListener("toggle", () => scriptDiffOpen.set(script.name, details.open));
  pre.addEventListener("scroll", () => scriptDiffScroll.set(script.name, pre.scrollTop), { passive: true });
  requestAnimationFrame(() => { const s = scriptDiffScroll.get(script.name); if (s) pre.scrollTop = s; });
  return details;
}

function grantButton(payload, script) {
  if (script.state === "granted" || !script.current_digest || script.state === "orphaned") return null;
  const grantKey = `${script.name}:${script.current_digest}`;
  const button = el("button", { class: "operation-button", type: "button", text: `Grant ${short(script.current_digest)}` });
  const reason = actionReason(payload, "grant");
  if (reason) {
    button.disabled = true;
    return explainUnavailable(button, reason);
  }
  if (pendingGrants.has(grantKey)) button.disabled = true;
  button.addEventListener("click", async () => {
    if (pendingGrants.has(grantKey)) return;
    // Pin the host and workspace the operator reviewed: the request stays
    // bound to this visit even when the operator switches scope mid-flight,
    // and a late reply never paints or refreshes another visit (A→B→A is a
    // new visit, so returning to the same id is still stale).
    const visit = captureWorkspaceVisit();
    pendingGrants.add(grantKey);
    grantPostsInFlight.add(grantKey);
    button.disabled = true;
    const grantPath = `/api/scripts/${encodeURIComponent(script.name)}/grant`;
    const grantBody = { digest: script.current_digest };
    try {
      // The server records the grant before it constructs HTTP 200, and this panel never
      // reads the reply: only the status decides, so a dropped reply body is not a refusal.
      await requestJson(grantPath, "POST", grantBody, visit, { ignoreSuccessBody: true });
    } catch (error) {
      if (visit.isCurrent()) {
        pendingGrants.delete(grantKey);
        grantPostsInFlight.delete(grantKey);
      }
      if (!visit.isCurrent() || error?.code === "stale_workspace_visit") return;
      if (button.isConnected) button.disabled = false;
      else if (lastScriptsPayload) renderScripts(lastScriptsPayload);
      feedback("script-operation-feedback", "error", writeFailureText(error, `Grant refused: ${error.message || error}`));
      return;
    }
    // A stale visit must not alter a matching grant in the current visit.
    if (!visit.isCurrent()) return;
    // The POST has settled. Later list renders may drop this guard; one that
    // is still in flight, for another script, stays until its own POST returns.
    grantPostsInFlight.delete(grantKey);
    feedback("script-operation-feedback", "success", `Granted ${script.name} at ${short(script.current_digest)}.`);
    try {
      await fetchAndRenderScripts({ beforeRender: () => { if (visit.isCurrent()) pendingGrants.delete(grantKey); } });
    } catch (error) {
      // A successful grant followed by a failed readback keeps the grant
      // outcome: the refresh failure is a separate warning, not a refusal.
      // The guard stays until a later successful list paints this visit, so
      // the same digest can be granted again once that list shows it revoked.
      // Mirrors runOperation's refresh-failure message.
      if (!visit.isCurrent()) return;
      document.getElementById("script-operation-feedback")?.appendChild(el("span", {
        text: `\nRefresh failed: ${error.message || error}. The grant succeeded; refresh before granting again.`,
      }));
    }
  });
  return button;
}

function scriptCard(payload, script) {
  const state = el("span", { class: "pill", text: STATE_LABELS[script.state] || script.state });
  state.dataset.status = script.state === "granted" ? "done" : script.state === "stale" ? "blocked" : "todo";
  const facts = [
    fact("Entry", script.entry || "-"),
    fact("Current digest", short(script.current_digest)),
    fact("Granted digest", short(script.granted_digest)),
  ];
  if (script.stale_commit) facts.push(fact("Changed by", script.stale_commit));
  facts.push(fact("Requests", capabilityText(script.requested)));
  facts.push(fact("Grant holds", capabilityText(script.granted)));
  if (script.grant?.grantor) facts.push(fact("Granted by", `${script.grant.grantor} (${script.grant.provenance || "-"})`));
  const request = script.open_request;
  const requestRow = request
    ? el("div", { class: "script-request" }, [
        el("span", { class: "script-fact-label", text: "Open request" }),
        el("span", { class: "script-fact-value", text: `${request.id} on ${request.task_id}: ${request.summary || request.question || ""}` }),
      ])
    : null;
  return el("article", { class: "card card-dense script-card", "aria-label": `Script ${script.name}` }, [
    el("header", { class: "script-card-head" }, [
      el("span", { class: "script-name", text: script.name }),
      state,
      grantButton(payload, script),
    ]),
    script.detail ? el("p", { class: "script-detail", text: script.detail }) : null,
    el("div", { class: "script-facts" }, facts),
    requestRow,
    diffBlock(script),
  ]);
}

function renderScripts(payload) {
  const body = document.getElementById("scripts-body");
  const count = document.getElementById("scripts-count");
  if (!body) return;
  lastScriptsPayload = payload;
  const scripts = payload?.scripts || [];
  const pending = scripts.filter(script => script.state !== "granted").length;
  if (count) count.textContent = String(scripts.length);
  setRailSubtabCount("rail-count-ops-scripts", pending ? String(pending) : "");
  body.replaceChildren();
  if (!scripts.length) {
    body.append(el("div", { class: "empty-state", text: "No workspace scripts. Add a manifest under .orbit/resources/scripts/ to declare one." }));
    return;
  }
  for (const script of scripts) body.append(scriptCard(payload, script));
}

export async function fetchAndRenderScripts({ beforeRender = null } = {}) {
  await requestPanel("scripts-body", "scripts", () => fetchJson("/api/scripts"), payload => {
    beforeRender?.();
    // Includes a refresh that superseded the grant's own readback: that read
    // never runs its callback, and this one is the panel's current picture.
    releaseSettledGrantGuards();
    renderScripts(payload);
  }, "scripts-count");
}
