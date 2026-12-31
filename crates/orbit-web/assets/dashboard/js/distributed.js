// The owner's claims as the dashboard reads them, the requests that decide on
// submitted work, and where an attempt ran (ORB-12516). Pure vanilla JS ES
// module, no build step. delivery-panel.js shows them in the task detail.
//
// An unknown machine stays unknown: a run recorded before execution provenance
// existed is never taken for the owner's. Every request carries the exact
// identity the operator was shown, and the owner decides authority,
// currentness and merge certainty again inside the transaction.

import { el, fetchJson, postJson, isAggregateView, getRegisteredHosts, getWorkspace, getWorkspaceRevision, hostScope, runHref } from './common.js';

const CONSOLE_PATH = "/api/distributed/claims";

// Share a task-scoped read for CONSOLE_TTL_MS. After that the payload can
// still paint the warning while a fresh read loads. Bound both uses by keeping
// just the last 50 reads in this workspace visit.
export const CONSOLE_TTL_MS = 10000;
const CONSOLE_LIMIT = 50;
const cachedConsoles = new Map();
const inflightConsoles = new Map();
let generation = 0;

/// Drop the memoized read. Called after any owner action and by the workspace
/// selector, since claim state is per-workspace.
export function invalidateDistributedConsole() {
  cachedConsoles.clear();
  inflightConsoles.clear();
  generation += 1;
}

/// Counts the drops, so that what was said about one read can be told from
/// what a later one shows.
export function consoleGeneration() {
  return generation;
}

function freshConsole(taskId) {
  const entry = consoleForVisit(taskId);
  return entry && Date.now() - entry.at < CONSOLE_TTL_MS ? entry.payload : null;
}

function consoleForVisit(taskId) {
  const entry = cachedConsoles.get(String(taskId));
  return entry?.revision === getWorkspaceRevision() ? entry : null;
}

export function peekDistributedConsole(taskId) {
  return freshConsole(taskId);
}

export function loadDistributedConsole({ taskId, force = false } = {}) {
  // Claim state is per-workspace. The aggregate view has no concrete workspace
  // to scope to — the endpoint would 400 — so answer as "nothing here" rather
  // than painting a failure across every task detail.
  if (isAggregateView() || !taskId) return Promise.resolve(null);
  if (force) invalidateDistributedConsole();
  const key = String(taskId);
  const fresh = freshConsole(key);
  if (fresh) return Promise.resolve(fresh);
  if (!inflightConsoles.has(key)) {
    // Revision plus request identity: a response issued for workspace A must
    // not populate the memo after a switch (or a forced re-read) the way
    // requestPanel rejects A→B→A and overlapping refreshes.
    const revision = getWorkspaceRevision();
    // One task's whole history, settled claims in full: the panel renders
    // them, and the endpoint's default (active, compact) would hide them.
    const request = fetchJson(`${CONSOLE_PATH}?task=${encodeURIComponent(key)}&state=all&detail=true`)
      .then((payload) => {
        const body = payload || {};
        if (inflightConsoles.get(key) !== request || revision !== getWorkspaceRevision()) {
          return body;
        }
        cachedConsoles.delete(key);
        cachedConsoles.set(key, { payload: body, at: Date.now(), revision });
        while (cachedConsoles.size > CONSOLE_LIMIT) {
          cachedConsoles.delete(cachedConsoles.keys().next().value);
        }
        inflightConsoles.delete(key);
        return body;
      })
      .catch((error) => {
        if (inflightConsoles.get(key) === request) inflightConsoles.delete(key);
        throw error;
      });
    inflightConsoles.set(key, request);
  }
  return inflightConsoles.get(key);
}

export function claimsForTask(payload, taskId) {
  const claims = payload && Array.isArray(payload.claims) ? payload.claims : [];
  return claims.filter((claim) => claim && claim.task_id === taskId);
}

/// What a console payload says about one task: its claims, what the operator may
/// do, and the owner's `distributed_completion` setting. A replica has no claims.
export function taskConsole(payload, taskId) {
  return {
    owner: payload?.owner_workspace && payload.owner_delivery ? ownerAttempt(taskId, payload.owner_delivery) : null,
    ownerRead: payload?.owner_workspace === true && Array.isArray(payload.claims),
    claims: payload?.owner_workspace === false ? [] : claimsForTask(payload, taskId),
    capabilities: payload?.capabilities || {},
    completion: payload?.distributed_completion || null,
  };
}

/// The task's console from the last read in this workspace visit, however old,
/// or `null` when there has been none. For painting only, never for deciding.
export function lastKnownConsole(taskId) {
  if (isAggregateView() || !taskId) return null;
  const entry = consoleForVisit(taskId);
  return entry ? taskConsole(entry.payload, taskId) : null;
}

// --- execution location ----------------------------------------------------

/// A concise execution location, or an explicit unknown.
export function formatExecutionLocation(location) {
  if (!location || location.known !== true || !location.machine_id) {
    return "unknown — recorded before execution provenance was tracked";
  }
  const machineId = String(location.machine_id);
  const shortId = machineId.length > 7 ? `${machineId.slice(0, 7)}…` : machineId;
  const label = location.machine_name || shortId;
  return `on ${label}`;
}

/// The registered host row an execution machine names, or null when the host
/// file does not register that machine.
export function registeredMachineHost(location) {
  if (!location || location.known !== true || !location.machine_id) return null;
  return getRegisteredHosts().find((row) => row.machine_id === location.machine_id) || null;
}

/// The execution-provenance cell shared by the run meta grid and the task
/// detail's run line. Given the run (`{runId, workspace}`) and an execution
/// machine the serving host's host file registers, "on <machine>" links to
/// that run on that host [ORB-14680]; an unregistered machine stays text.
export function buildExecutionProvenance(location, run = null) {
  const known = !!(location && location.known === true && location.machine_id);
  const host = known && run && run.runId ? registeredMachineHost(location) : null;
  if (host) {
    const link = el("a", {
      class: "exec-origin remote-run-link",
      text: formatExecutionLocation(location),
      title: `Open run ${run.runId} on ${host.name}`,
    });
    link.href = runHref(run.runId, { host: hostScope(host), workspace: run.workspace || getWorkspace() });
    link.addEventListener("click", (event) => event.stopPropagation());
    return link;
  }
  return el("span", {
    class: known ? "exec-origin" : "exec-origin unknown",
    text: formatExecutionLocation(location),
    title: known
      ? (location.machine_name
        ? `Execution machine: ${location.machine_name} (${location.machine_id})`
        : `Execution machine id: ${location.machine_id}`)
      : "No execution machine was recorded for this row. Unknown is not the owner.",
  });
}

/// A replay identity for one decision. A retried POST with the same value
/// replays the stored outcome instead of recording a second one.
export function newRequestId() {
  const random = Math.random().toString(36).slice(2, 10);
  return `dash-${Date.now().toString(36)}-${random}`;
}

// Adapt a native delivery for the shared cards only; it never enters the claim list.
function ownerAttempt(taskId, owner) {
  const v = owner.version;
  const hasCard = Boolean(v || owner.approved || owner.refused || owner.withdrawn || owner.uncertain);
  const blocked = Boolean(owner.approved || owner.refused || owner.withdrawn || owner.uncertain);
  return {
    task_id: taskId, owner, has_card: hasCard, hold_approved: Boolean(owner.approved),
    held_pull_request: blocked ? null : v,
    executed_on: { known: Boolean(v), machine_id: v?.machine },
    bound_run: { run_id: v?.hold?.run_id },
    bound_run_navigable: true, recover_targets: v && !blocked ? ["backlog"] : [],
  };
}

function ownerRequest(claim, withdraw, requestId, reason) {
  return {
    path: `/api/distributed/owner/${encodeURIComponent(claim.task_id)}/approval`,
    body: { version: claim.owner.version, withdraw, reason, request_id: requestId || newRequestId() },
  };
}

function expectedCandidate(claim) {
  const candidate = (claim.handoff && claim.handoff.candidate) || {};
  return {
    expected_candidate_commit: (candidate.candidate && candidate.candidate.commit) || "",
    expected_base_commit: (candidate.base && candidate.base.commit) || "",
  };
}

/// `workspace` scopes the durable replay key. For you passes the item's own
/// workspace and Delivery the selected one, so a lost reply retries one key.
export function approveHandoff(claim, requestId, submit = postJson, workspace = getWorkspace()) {
  const request = handoffApprovalRequest(claim, requestId);
  const shown = claim.held_pull_request;
  if (!shown) return submit(request.path, request.body);
  const identity = [workspace, request.path, expectedCandidate(claim), shown];
  return withReplayKey("approval", identity, request.body.request_id,
    (key) => submit(request.path, { ...request.body, request_id: key }));
}

/// The owner approval a review task's handed-off claim needs: the endpoint
/// and the exact candidate the operator is approving.
export function handoffApprovalRequest(claim, requestId) {
  if (claim.owner) return ownerRequest(claim, false, requestId);
  return {
    path: `/api/distributed/handoffs/${encodeURIComponent(claim.handoff.handoff_id)}/approve`,
    body: { ...expectedCandidate(claim), held_pull_request: claim.held_pull_request, request_id: requestId || newRequestId() },
  };
}

// What a plain "approve" on a review task says when its handoff no longer
// awaits approval. The server's own summary is preferred; these only cover a
// payload without one, and each is true of exactly its state.
const DECIDED_REFUSALS = {
  authorized: "completion authority is already recorded for this handoff; the owner landing job completes the task",
  revoked: "completion authority for this handoff was withdrawn; the task stays in review",
  completed: "this handoff already landed; the merge completed the task",
};

/// How a plain "approve" on a review task must be carried out when this
/// workspace holds a claim for it. The owner refuses an unscoped status write
/// while a claim protects the task, so approving a delivered handoff goes
/// through the handoff approval instead. `null` means no claim is involved
/// and the ordinary approval applies.
export async function claimedReviewApproval(taskId) {
  const payload = await loadDistributedConsole({ taskId, force: true });
  const live = claimsForTask(payload, taskId).filter(
    (claim) => claim.phase === "handed_off" || claim.unsettled,
  );
  if (live.length === 0) return null;
  const handedOff = live.find((claim) => claim.phase === "handed_off" && claim.handoff);
  if (!handedOff) {
    return { refusal: "this task's distributed claim has not handed off yet; see Delivery in the task detail" };
  }
  const authority = handedOff.handoff.authority || {};
  if (authority.state === "not_authorized") return { claim: handedOff };
  return {
    refusal: authority.summary || DECIDED_REFUSALS[authority.state] || `this handoff is already ${String(authority.state || "decided").replace(/_/g, " ")}`,
  };
}

export function retryHandoff(claim, reason, requestId) {
  // Keep the exact replay identity across panel rebuilds and browser restarts.
  // If durable browser storage is unavailable, no request has been sent yet.
  const identity = JSON.stringify([getWorkspace(), claim.handoff.handoff_id,
    expectedCandidate(claim), claim.handoff.landing.attempt, claim.handoff.landing.state, reason]);
  return withReplayKey("retry", identity, requestId, (key) =>
    postJson(`/api/distributed/handoffs/${encodeURIComponent(claim.handoff.handoff_id)}/retry`, {
      ...expectedCandidate(claim),
      expected_latest_attempt: claim.handoff.landing.attempt,
      expected_latest_state: claim.handoff.landing.state,
      reason: reason || "",
      request_key: key,
    }));
}

function withReplayKey(action, identity, requestId, submit) {
  const storageKey = `orbit-handoff-${action}:${typeof identity === "string" ? identity : JSON.stringify(identity)}`;
  let durableKey;
  let retainedKey = false;
  try {
    const storedKey = localStorage.getItem(storageKey);
    retainedKey = !!storedKey;
    durableKey = storedKey || requestId || newRequestId();
    // Never evict another retry key to make room: settled retries remove
    // their own key below, so any other key still present is unresolved
    // (lost reply or in flight) and its identity must survive. If the
    // store cannot hold this key, no request is sent yet.
    localStorage.setItem(storageKey, durableKey);
  } catch (_) {
    return Promise.reject(new Error("Allow browser storage so Orbit can safely retry this decision."));
  }
  const removeKey = () => {
    try { localStorage.removeItem(storageKey); } catch (_) { /* already gone */ }
  };
  // Only an authoritative outcome settles this identity. A successful reply
  // resolves the receipt, and a definitive HTTP refusal (400/409 and other
  // 4xx below) proves this key recorded no dispatch to replay: the owner
  // checks such refusals before or instead of reserving a receipt, so its
  // key can go. Everything else is uncertain and keeps the key for an
  // identical replay: a fetch failure has no HTTP status, while an unreadable
  // successful response body carries its 2xx status and accepted flag. Either
  // may follow a received request; a 408/429/5xx reply does
  // not prove no reservation happened, and an authorization refusal
  // (401/403/404) on a retained key is checked before the receipt lookup,
  // so it says nothing about an earlier uncertain attempt. The same holds
  // for the typed `workspace_unavailable` refusal: the workspace extractor
  // answers it before the handler (and its receipt lookup) runs, and the
  // workspace may only be temporarily inactive in the registry, so it
  // proves nothing about an earlier uncertain attempt's receipt.
  const settled = (error) => {
    const status = error && typeof error.status === "number" ? error.status : null;
    if (status === null) return false;
    if (status === 408 || status === 429 || status >= 500) return false;
    if (retainedKey && (status === 401 || status === 403 || status === 404)) return false;
    if (retainedKey && error.code === "workspace_unavailable") return false;
    return status >= 400 && status < 500;
  };
  return submit(durableKey).then(
    (result) => { removeKey(); return result; },
    (error) => { if (settled(error)) removeKey(); throw error; },
  );
}

export function revokeHandoff(claim, reason, requestId) {
  if (claim.owner) {
    const req = ownerRequest(claim, true, requestId, reason);
    return postJson(req.path, req.body);
  }
  return postJson(`/api/distributed/handoffs/${encodeURIComponent(claim.handoff.handoff_id)}/revoke`, {
    ...expectedCandidate(claim),
    reason: reason || "",
    request_id: requestId || newRequestId(),
  });
}

export function recoverClaim(claim, reason, status, requestId) {
  return postJson(`/api/distributed/claims/${encodeURIComponent(claim.claim_id)}/recover`, {
    expected_phase: claim.phase,
    status,
    reason: reason || "",
    request_id: requestId || newRequestId(),
  });
}
