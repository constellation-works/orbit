// Fleet reads use each host's local aggregate through the existing one-hop
// forward. At most three requests run at once; a failed host remains a row.
// The panel poll is 30s (polling.js). A snapshot stays fresh across that
// interval, so the next poll does not ask again. The indicator's own timer
// refreshes it on this longer cadence, outside the panel poll.
//
// A remote whose last fleet read failed as unreachable, or whose identity
// probe reported it unreachable, stays registered and is shown as unreachable.
// The poll does not request it again until FLEET_REPROBE_MS has passed. A
// later success, or a probe that reports the host reachable, resumes the
// normal cadence without a restart. `force` refreshes the snapshot and does
// not bypass that hold.
import { fetchJson, getRegisteredHosts, getHost } from './common.js';

export const FLEET_CACHE_MS = 60_000;
// One fleet read of a held remote, well above the 60s poll.
export const FLEET_REPROBE_MS = 10 * 60 * 1000;

let cached = null;
let pending = null;
let cachedAt = 0;
let cachedKey = '';
let partialPayload = null;
const partialListeners = new Set();
// Host name → earliest time a fleet read may try it again.
const quietUntil = new Map();

function publishPartial(rows, sources) {
  const items = [];
  for (let index = 0; index < sources.length; index++) {
    if (rows[index]) items.push(...rows[index]);
    else items.push({ host: sources[index].name, phase: 'loading', pending: true });
  }
  partialPayload = { items };
  for (const listener of [...partialListeners]) {
    try { listener(partialPayload); } catch (error) { console.error(error); }
  }
}

function fleetSources() {
  const hosts = getRegisteredHosts();
  return hosts.length ? hosts : [{ name: getHost() || 'This host', selector: getHost(), fallback: true }];
}

function fleetKey(sources) {
  return JSON.stringify(sources.map(host => [host.name, host.machine_id, host.ssh, host.fallback]));
}

function remoteName(host) {
  if (!host || host.local || host.fallback || !host.name) return '';
  return host.name;
}

// True while `name` is inside its quiet window. A missing or expired hold is false.
export function fleetHostHeld(name, now = Date.now()) {
  const until = quietUntil.get(name);
  return typeof until === 'number' && now < until;
}

// Start or restart the quiet window. The host stays in the registry.
export function holdFleetHost(name, now = Date.now()) {
  if (name) quietUntil.set(name, now + FLEET_REPROBE_MS);
}

// The next fleet read may ask `name` again.
export function releaseFleetHost(name) {
  if (name) quietUntil.delete(name);
}

// A fleet read failed because the remote did not answer. A transport failure
// of this dashboard, and a host that answered with a bad body, are not holds.
export function fleetFailureHolds(error) {
  if (!error || error.networkFailure) return false;
  if (error.code === 'unreachable_destination' || error.code === 'process_timeout') return true;
  return typeof error.message === 'string' && error.message.includes('timed out');
}

function unreachableFleetRow(host) {
  return { host: host.name, phase: 'unreachable', unreachable: true };
}

// Skip a remote already inside its quiet window. A registry row that says the
// host is unreachable starts that window once; after it elapses, this read is
// the re-probe, even when the row still says unreachable.
function quietRemote(host, now) {
  const name = remoteName(host);
  if (!name) return false;
  if (fleetHostHeld(name, now)) return true;
  if (host.reachable === false && !quietUntil.has(name)) {
    holdFleetHost(name, now);
    return true;
  }
  return false;
}

function retainHolds(sources) {
  const names = new Set(sources.map(remoteName).filter(Boolean));
  for (const name of [...quietUntil.keys()]) {
    if (!names.has(name)) quietUntil.delete(name);
  }
}

// The snapshot the panel poll may paint. `fresh` is false once it is older
// than one fleet cadence; callers that already have a snapshot do not refetch.
export function peekFleetDrains() {
  const key = fleetKey(fleetSources());
  if (key !== cachedKey || !cached) return null;
  return { payload: cached, fresh: Date.now() - cachedAt < FLEET_CACHE_MS };
}

export function fetchFleetDrains({ force = false, onPartial = null } = {}) {
  const sources = fleetSources();
  const key = fleetKey(sources);
  if (typeof onPartial === 'function') partialListeners.add(onPartial);
  if (!force && key === cachedKey && cached && Date.now() - cachedAt < FLEET_CACHE_MS) {
    if (typeof onPartial === 'function') partialListeners.delete(onPartial);
    return Promise.resolve(cached);
  }
  if (key === cachedKey && pending) {
    if (partialPayload && typeof onPartial === 'function') {
      try { onPartial(partialPayload); } catch (error) { console.error(error); }
    }
    return pending;
  }
  if (key !== cachedKey) { cached = null; partialPayload = null; }
  cachedKey = key;
  retainHolds(sources);
  const rows = new Array(sources.length);
  publishPartial(rows, sources);
  let next = 0;
  const read = async () => {
    while (next < sources.length) {
      const index = next++;
      const host = sources[index];
      if (quietRemote(host, Date.now())) {
        rows[index] = [unreachableFleetRow(host)];
      } else {
        try {
          const path = host.fallback ? '/api/fleet/drains' : `/api/on/${encodeURIComponent(host.name)}/fleet/drains`;
          const payload = await fetchJson(path);
          if (!Array.isArray(payload?.items)) throw new Error('Fleet drains are unavailable on this host');
          releaseFleetHost(remoteName(host));
          rows[index] = payload.items.map(row => ({ ...row, host: host.name, host_selector: host.fallback ? host.selector : host.name }));
        } catch (error) {
          const name = remoteName(host);
          if (name && fleetFailureHolds(error)) {
            holdFleetHost(name);
            rows[index] = [unreachableFleetRow(host)];
          } else {
            rows[index] = [{ host: host.name, phase: 'unavailable', error: error.message || 'Host unavailable' }];
          }
        }
      }
      if (cachedKey === key) publishPartial(rows, sources);
    }
  };
  const request = Promise.all(Array.from({ length: Math.min(3, sources.length) }, read)).then(() => ({ items: rows.flat() }));
  pending = request;
  return request.then(payload => {
    if (cachedKey === key && pending === request) {
      cached = payload;
      cachedAt = Date.now();
      pending = null;
      partialPayload = null;
      partialListeners.clear();
    }
    return payload;
  });
}
