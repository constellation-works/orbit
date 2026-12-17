// Observe › Fleet: one host's health reading, its resource sample and the
// owner and pull drains of each workspace it reports. hosts.js owns when
// readings are taken and how they are kept.
import { fetchJson } from './common.js';
import { fleetFailureHolds, fleetHostHeld, holdFleetHost, releaseFleetHost } from './fleet-drains.js';
import { fetchHostResourcePayloadFor } from './host-resources.js';

// A row that needs no resource read has its reading now. Such a row is not
// waiting on the fan-out, so loadHealth publishes it before any read starts.
export function settledReading(row) {
  if (row.checking) return { kind: "checking" };
  if (row.reachable === false) return { kind: "unreachable" };
  if (row.reachable == null) return { kind: "unprobed" };
  return null;
}

export async function readHealth(row) {
  const settled = settledReading(row);
  if (settled) return settled;
  const workspaces = Array.isArray(row.workspaces) ? row.workspaces : [];
  const [resources, drains] = await Promise.all([
    fetchHostResourcePayloadFor(row.name, { shareSelected: true, identity: row }).then(
      (body) => ({ resources: body, resourcesError: null }),
      (error) => ({ resources: null, resourcesError: error.message || "resources unavailable" }),
    ),
    readDrains(row.name, workspaces),
  ]);
  return { kind: "ready", receivedAt: Date.now(), ...resources, drains, workspaceCount: workspaces.length };
}

function unreachableDrains(workspaces) {
  return workspaces.map((workspace) => ({
    id: workspace.id,
    name: workspace.name || workspace.id,
    phase: null,
    pull: false,
    pullStopped: false,
    error: "unreachable",
  }));
}

async function readDrains(hostName, workspaces) {
  if (!workspaces.length) return [];
  if (fleetHostHeld(hostName)) return unreachableDrains(workspaces);
  let items;
  let failure;
  try {
    const payload = await fetchJson(`/api/on/${encodeURIComponent(hostName)}/fleet/drains`);
    if (!Array.isArray(payload?.items)) throw new Error("drain unavailable");
    releaseFleetHost(hostName);
    items = new Map(payload.items.map((item) => [item.workspace_id, item]));
  } catch (error) {
    // Older remote dashboards may predate the aggregate endpoint entirely.
    if (error.status === 404) {
      releaseFleetHost(hostName);
      return Promise.all(workspaces.map((workspace) => readLegacyDrain(hostName, workspace)));
    }
    if (fleetFailureHolds(error)) {
      holdFleetHost(hostName);
      return unreachableDrains(workspaces);
    }
    failure = error.message || "drain unavailable";
  }
  return Promise.all(workspaces.map((workspace) => {
    const id = workspace.id;
    const item = items?.get(id);
    // An older remote aggregate cannot describe concurrent drain/pull state, or
    // an owner admission stop apart from a pull stop (its `holds` merges both).
    // Keep its existing readiness API as the compatibility path for that row.
    if (item && !item.error && item.phase !== "unavailable"
      && (item.drain_phase === undefined || typeof item.owner_admissions_stopped !== "boolean")) {
      return readLegacyDrain(hostName, workspace);
    }
    // Missing or malformed rows remain unknown, never silently idle.
    const error = failure || item?.error || (!item?.drain_phase || typeof item.pull_active !== "boolean"
      || typeof item.pull_admissions_stopped !== "boolean" ? "drain unavailable" : null);
    return {
      id,
      name: workspace.name || id,
      phase: error ? null : item.drain_phase,
      pull: !error && item.pull_active,
      pullStopped: !error && item.pull_admissions_stopped,
      ownerStopped: item?.owner_admissions_stopped,
      runId: item?.drain_run_id,
      pullRunId: item?.pull_drain_run_id,
      work: item?.owner_running_tasks,
      pullWork: item?.pull_running_tasks,
      queued: item?.queued_drains || [],
      holds: item?.holds || [],
      topWait: item?.top_wait_reason,
      pilotWarning: item?.task_pilot_warning,
      error,
    };
  }));
}

async function readLegacyDrain(hostName, workspace) {
  const drain = { id: workspace.id, name: workspace.name || workspace.id, phase: null, pull: false, pullStopped: false, error: null };
  try {
    const payload = await fetchJson(`/api/on/${encodeURIComponent(hostName)}/workflows/auto/readiness?workspace=${encodeURIComponent(workspace.id)}`);
    const capacity = payload?.capacity;
    if (!capacity) throw new Error("drain unavailable");
    drain.phase = capacity.drain_phase || (capacity.drain_run_id ? "draining" : "idle");
    drain.pull = Boolean(capacity.pull_drain_run_id);
    drain.pullStopped = capacity.pull_drain_admissions_stopped === true;
    drain.ownerStopped = capacity.admissions_stopped === true;
    drain.runId = capacity.drain_run_id;
    drain.pullRunId = capacity.pull_drain_run_id;
    drain.work = capacity.running_admitted_workers;
    drain.pullWork = capacity.wrapper_leaf_runs;
    drain.queued = capacity.queued_drains || [];
    drain.holds = [capacity.admissions_stopped || drain.pullStopped ? "admissions stopped" : null, capacity.resource_throttle?.reason].filter(Boolean);
  } catch (error) {
    drain.error = error.message || "drain unavailable";
  }
  return drain;
}
