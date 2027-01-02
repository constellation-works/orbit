// Observe › Fleet › Workspaces: the replica readiness report, the pull start and
// the register form a membership drawer opens. Each keeps its state per machine
// ID and workspace, so a re-render or a reopened drawer keeps its result.
import { el, fetchJson, pinnedInfoHint, hostScope, requestJson, runHref, runsHref, submissionNoticeLines, writeUnknownWords } from './common.js';
import { fleetButton } from './fleet-view.js';

// Quote each value as a shell argument, including names supplied by a remote host.
export const shellArg = value => `'${String(value).replaceAll("'", "'\\''")}'`;

// Whether a listed `git_remote` can be sent to replica registration. Listing
// redaction keeps credentials off the wire, and a value that is still a Git
// remote (including `https://***@host/repo.git`) compares with the checkout.
// Placeholders and other unparseable redactions are not that remote.
function replicaRemoteUsable(remote) {
  if (typeof remote !== 'string' || !remote || remote !== remote.trim()) return false;
  if (remote === '***' || remote === '<local-path>') return false;
  if (remote.includes('://')) return urlRemoteUsable(remote);
  return scpRemoteUsable(remote);
}

function repositoryPath(path) {
  return String(path || '')
    .replace(/^\/+|\/+$/g, '')
    .replace(/\.git$/i, '')
    .replace(/^\/+|\/+$/g, '');
}

function urlRemoteUsable(remote) {
  let url;
  try {
    url = new URL(remote);
  } catch {
    return false;
  }
  if (!['http:', 'https:', 'ssh:', 'git:'].includes(url.protocol) || !url.hostname) return false;
  return Boolean(repositoryPath(url.pathname));
}

function scpRemoteUsable(remote) {
  let hostPath = remote;
  const at = remote.indexOf('@');
  if (at !== -1) {
    const username = remote.slice(0, at);
    const rest = remote.slice(at + 1);
    if ((!username.includes('/') || username.includes(':')) && rest.includes(':')) hostPath = rest;
  }
  const colon = hostPath.indexOf(':');
  if (colon === -1) return false;
  const host = hostPath.slice(0, colon);
  const path = hostPath.slice(colon + 1);
  if (!host || host.includes('/') || host.includes('@') || path.startsWith('/') || !repositoryPath(path)) {
    return false;
  }
  return true;
}

// Replica readiness per opened cell, keyed by machine identity and workspace,
// so an alias reassignment cannot carry one host's state to another.
const readiness = new Map();
const READINESS_TONES = { pass: 'success', warn: 'warning', fail: 'danger', skipped: 'muted' };

function readinessReport(payload) {
  const rows = Array.isArray(payload?.rows) ? payload.rows : [];
  if (!rows.length) return el('p', { class: 'muted', text: 'The host reported no readiness rows.' });
  return el('dl', { class: 'fleet-readiness' }, rows.map(row => el('div', {}, [
    el('dt', {}, [row.name, ' ', el('span', { class: 'pill', 'data-tone': READINESS_TONES[row.state] || 'unknown', text: row.state || 'unknown' })]),
    el('dd', {}, [row.message, row.fix ? el('code', { text: row.fix }) : null]),
  ])));
}

// A replica does no work until a pull drain runs on it, and registering never
// starts one. This step shows the command and sends the pull start the
// dashboard already has (`POST /api/workflows/auto` with a `pull` selector) to
// the target, through the forward or locally. The POST addresses the target by
// machine ID, not its mutable name, so a rename or an alias reassigned to
// another host while the tab is open cannot send the drain elsewhere; a
// removed machine is refused. State is keyed like readiness so a re-render
// keeps the result; the latest render's node is the one updated.
const pulls = new Map();
const PULL_WINDOW = '1h';

// Whether a rejected pull start proves nothing was submitted. A pre-flight
// refusal never sent the request, and a 4xx is the owner's explicit refusal
// (`start_refused`, a bad selector) before any run exists. A rejection with
// no status (a lost response or body) or a 5xx, including the forward's 502
// `process_timeout` and `unreachable_destination`, can follow a request the
// target already accepted: it persists the run before it formats the receipt.
// The start offers no request identity to replay, so a second submission
// would queue a second window behind the first (STD-03 §R31).
const PULL_PREFLIGHT_CODES = new Set(['stale_workspace_visit', 'authorization_denied']);
function pullOutcomeUnknown(error) {
  if (error?.accepted) return true;
  const status = typeof error?.status === 'number' ? error.status : null;
  if (status === null) return !PULL_PREFLIGHT_CODES.has(error?.code);
  return status === 408 || status === 429 || status >= 500;
}

// An accepted start is a bounded run: the window closes, or the run fails or
// is stopped, and it settles. While it is `started` the control reads the run
// through the same forward and, once it is no longer live, turns the phase to
// `settled`: the result stays as a receipt and Start returns, with no page
// reload. A failed read leaves the phase as it was and the next poll retries;
// polling pauses while its disclosure is closed or its render leaves the page.
// Reopening or re-rendering a `started` phase reads at once.
const PULL_LIVE_STATES = new Set(['pending', 'running', 'retrying']);
const PULL_POLL_MS = 15000;

async function readPullRun(target, workspaceId, runId) {
  const detail = await fetchJson(`/api/on-id/${encodeURIComponent(target.machine_id)}/runs/${encodeURIComponent(runId)}?workspace=${encodeURIComponent(workspaceId)}`);
  const run = detail?.run || detail;
  return typeof run?.state === 'string' && run.state ? run.state : null;
}

function watchPull(state, target, workspaceId) {
  const runId = state.result?.run_id;
  const attempt = state.attempt;
  const current = () => state.phase === 'started' && state.attempt === attempt;
  const visible = () => state.body?.isConnected === true;
  const refresh = async () => {
    if (!runId || state.reading || !current() || !visible()) return;
    state.reading = true;
    try {
      const seen = await readPullRun(target, workspaceId, runId);
      if (!current() || !seen) return;
      if (PULL_LIVE_STATES.has(seen)) {
        if (state.live !== seen) { state.live = seen; state.show(); }
      } else {
        Object.assign(state, { phase: 'settled', ended: seen });
        state.show();
      }
    } catch (error) {
      console.error(error);
    } finally {
      state.reading = false;
    }
  };
  if (state.watching === attempt) {
    if (!state.reading) queueMicrotask(refresh);
    return;
  }
  state.watching = attempt;
  const poll = async () => {
    if (state.watching !== attempt) return;
    if (!current() || !visible()) { state.watching = null; return; }
    await refresh();
    if (state.watching !== attempt) return;
    if (!current() || !visible()) { state.watching = null; return; }
    setTimeout(poll, PULL_POLL_MS);
  };
  // The control is built before its caller attaches it to the disclosure.
  queueMicrotask(poll);
}

// A conflicting row offers no action: a replica is checked against its own
// listed owner, which cannot see the second claimant, so Start is withheld.
function pullStart(target, workspaceId, selector, register, conflict = false) {
  if (conflict) return el('p', { class: 'muted', text: 'Conflict: resolve the owner claim before starting a pull.' });
  const key = `${target.machine_id}\u0000${workspaceId}`;
  const state = pulls.get(key) || { phase: 'idle' };
  pulls.set(key, state);
  const body = el('div', { class: 'fleet-pull', 'aria-live': 'polite' });
  state.body = body;
  const reason = register?.authorized !== true
    ? `Read-only: ${register?.reason || 'starting a pull drain requires the operator session'}`
    : selector ? '' : "The owner's selector is unavailable, so the pull cannot start from here.";
  const start = () => {
    // One submission at a time: a pending start cannot be repeated by a second click.
    if (state.phase === 'starting') return;
    const attempt = (state.attempt || 0) + 1;
    Object.assign(state, { attempt, phase: 'starting', error: null, unconfirmed: false, result: null, live: null, ended: null });
    state.show();
    requestJson(`/api/on-id/${encodeURIComponent(target.machine_id)}/workflows/auto?workspace=${encodeURIComponent(workspaceId)}`, 'POST', { for_duration: PULL_WINDOW, pull: selector })
      .then(result => { if (state.attempt === attempt) Object.assign(state, { phase: 'started', result }); })
      .catch(error => {
        if (state.attempt !== attempt) return;
        if (pullOutcomeUnknown(error)) Object.assign(state, { phase: 'unknown', error: error.message || 'No response was received', unconfirmed: Boolean(error.unconfirmed), traceId: error.traceId });
        else Object.assign(state, { phase: 'idle', error: error.message || 'The pull did not start' });
      })
      .finally(() => { if (state.attempt === attempt) state.show(); });
  };
  state.show = () => {
    const nodes = [];
    // The current checkout selects the replica without a name-or-ID collision.
    if (selector) nodes.push(el('p', { text: 'Registering does not start a drain. On this host, change to this replica checkout and run, or use Start:' }), el('code', { text: `orbit run auto --pull ${shellArg(selector)} --for ${PULL_WINDOW}` }));
    if (reason) nodes.push(el('p', { class: 'muted', text: reason }));
    if (state.error && state.phase !== 'unknown') nodes.push(el('p', { class: 'fleet-membership-conflict', text: `Not started: ${state.error}` }));
    const runId = state.result?.run_id;
    // The start receipt's warning and note lines, the same projection the Tasks
    // dock shows, so a validation-gate drift on the first pull is not lost. They
    // sit behind a warn icon on the receipt line, whose bubble is out of flow, so
    // gaining or losing them never moves the rows below (STD-07 R5). The line
    // reserves the icon's gutter either way, so its wrapping does not change.
    const receipt = children => {
      const lines = submissionNoticeLines(state.result);
      const hint = lines.length ? pinnedInfoHint(lines.join('\n')) : null;
      if (hint) {
        hint.classList.add('warn', 'fleet-notice-hint');
        const bubble = hint.querySelector('.info-hint-text');
        // Only put the scroll area in the tab order while its notice is open.
        hint.addEventListener('focus', () => { bubble.tabIndex = 0; });
        bubble.addEventListener('touchstart', () => { bubble.focus({ preventScroll: true }); }, { passive: true });
        hint.addEventListener('focusout', event => {
          if (!hint.contains(event.relatedTarget)) bubble.tabIndex = -1;
        });
      }
      return el('p', { class: 'fleet-pull-receipt' }, [...children, hint]);
    };
    const acknowledge = () => {
      const history = el('a', { text: `Run history on ${target.name}` });
      history.href = runsHref({ host: hostScope(target), workspace: null, historyWorkspace: workspaceId, runState: 'all', windowOverride: 'all' });
      const button = fleetButton('I checked, start again', `Allow another pull start on ${target.name} after checking its run history`, () => {
        Object.assign(state, { phase: 'idle', error: null });
        state.show();
      });
      return [history, button];
    };
    if (state.phase === 'unknown') {
      const [history, button] = acknowledge();
      nodes.push(
        el('p', { class: 'fleet-membership-conflict', role: 'alert', text: state.unconfirmed
          ? writeUnknownWords(`${target.name} may have started the pull.`, state.traceId)
          : `Outcome unknown: ${state.error}. ${target.name} may have started the pull; this request was not retried.` }),
        el('p', {}, ['Check ', history, ' before starting again; a second start queues another window behind the first.']),
        button,
      );
    } else if (state.phase === 'started') {
      const link = runId ? el('a', { text: runId }) : null;
      if (link) link.href = runHref(runId, { host: hostScope(target), workspace: workspaceId });
      nodes.push(receipt([`Run ${runId ? '' : '(no run id) '}${state.live || state.result?.state || 'submitted'}, pulling from ${state.result?.selector || selector}. `, link]));
      if (runId) watchPull(state, target, workspaceId);
      else {
        // Without a run id the run cannot be read, so it cannot be seen to settle.
        const [history, button] = acknowledge();
        nodes.push(el('p', {}, ['Its end cannot be read here. Check ', history, ' before starting again.']), button);
      }
    } else {
      if (state.phase === 'settled') {
        const link = runId ? el('a', { text: runId }) : null;
        if (link) link.href = runHref(runId, { host: hostScope(target), workspace: workspaceId });
        nodes.push(receipt([`Last run${runId ? ' ' : ''}`, link, ` ${state.ended === 'success' ? 'finished' : state.ended}. It is no longer pulling.`]));
      }
      const button = fleetButton(state.phase === 'starting' ? 'Starting…' : `Start pulling (${PULL_WINDOW})`, `Start a pull drain on ${target.name}`, start);
      button.disabled = Boolean(reason) || state.phase === 'starting';
      nodes.push(button);
    }
    body.replaceChildren(...nodes);
  };
  state.show();
  return body;
}

// Readiness refusals that withhold the pull command and Start: a typed
// non-replica checkout, a workspace the target no longer registers, and one it
// holds inactive.
const PULL_WITHHELD_CODES = new Set(['not_replica_checkout', 'unknown_workspace', 'workspace_unavailable']);

// A replica drawer reads that host's own report through the forward by machine
// ID: the row's alias may name another host once it has been renamed or
// reassigned, so the alias could read that host's answer instead. Each opening
// of the drawer reads it again (`activate`); a re-render keeps the result.
export function replicaPanel(host, workspaceId, ownerMachineId, register, conflict = false, activate = false) {
  const key = `${host.machine_id}\u0000${workspaceId}`;
  const state = readiness.get(key) || {};
  readiness.set(key, state);
  const body = el('div', { class: 'fleet-replica', 'aria-live': 'polite' });
  const read = () => {
    const attempt = (state.read || 0) + 1;
    Object.assign(state, { read: attempt, reading: true, payload: null, error: null });
    state.show();
    fetchJson(`/api/on-id/${encodeURIComponent(host.machine_id)}/workspaces/${encodeURIComponent(workspaceId)}/replica-readiness`)
      .then(payload => { if (state.read === attempt) state.payload = payload; })
      .catch(error => { if (state.read === attempt) state.error = error; })
      .finally(() => { if (state.read === attempt) { state.reading = false; state.show(); } });
  };
  // The latest render's panel is the one a pending read updates.
  state.show = () => {
    const selector = host.machine_id && workspaceId && ownerMachineId ? `${ownerMachineId}/${workspaceId}` : '';
    const again = fleetButton(state.reading ? 'Checking…' : 'Check again', `Read the readiness report from ${host.name} again`, read);
    again.disabled = Boolean(state.reading);
    const nodes = [];
    if (state.payload) {
      nodes.push(readinessReport(state.payload), again);
      // The replica drawer's Conflict section already explains why pulls are
      // withheld; keep that note out of the Readiness section.
      if (!conflict) {
        const pullSelector = host.machine_id && workspaceId ? state.payload.pull_selector || selector : '';
        nodes.push(pullStart(host, workspaceId, pullSelector, register));
      }
    } else if (state.error) {
      nodes.push(el('p', { class: 'fleet-membership-conflict', text: state.error.message || 'Readiness unavailable' }), again);
      // The target's own refusals say the controls cannot work for this
      // workspace, and its start would resolve the same binding and refuse it. A
      // route-missing 404 or a transient read failure says nothing about the
      // workspace, so those keep the fallback.
      if (!PULL_WITHHELD_CODES.has(state.error.code) && !conflict) {
        nodes.push(pullStart(host, workspaceId, selector, register));
      }
    } else nodes.push(el('p', { class: 'muted', text: 'Reading readiness…' }));
    body.replaceChildren(...nodes);
  };
  if (activate || (!state.read && !state.reading)) read();
  else state.show();
  return body;
}

// The register form of an unregistered cell, keyed like readiness so a
// re-render or a reopened drawer keeps its inputs and result. The request goes
// to the target's own dashboard through the forward, addressed by machine ID:
// the target's alias may move to another host while a request is in flight,
// and the check, the registration and the readiness read after it must all
// reach the same host.
const registrations = new Map();
const WRITE_LABELS = {
  host_entry: 'a host entry for the owner',
  registry: 'the workspace and checkout rows',
  coordination: 'the coordination binding',
  orbit_dir: 'the .orbit/ seed',
  gitignore: 'one .orbit/ line in .gitignore, a tracked file',
};

/// The owner and source a registration for this cell was submitted with, while
/// it is in flight or finished; null otherwise. The receipt keeps rendering
/// from this snapshot, so it survives the drawer closing and reopening and the
/// row losing its unique owner.
export function submittedRegistration(machineId, workspaceId) {
  const state = registrations.get(`${machineId}\u0000${workspaceId}`);
  return (state?.phase === 'registering' || state?.phase === 'done') && state.sent ? state.sent : null;
}

/// A pending or accepted pull outlives registration: removing a workspace
/// keeps its local state and does not stop the run (STD-03 §R31).
function pullUnresolved(state) {
  return state?.phase === 'starting' || state?.phase === 'unknown' || state?.phase === 'started';
}

/// Drops a registration's receipt and readiness, so the cell offers a fresh
/// registration. A pull start with an unresolved outcome or a live receipt is
/// kept, so a re-registered cell does not offer Start until the run settles or
/// its unknown outcome is acknowledged.
function retireRegistration(key) {
  registrations.delete(key);
  readiness.delete(key);
  if (!pullUnresolved(pulls.get(key))) pulls.delete(key);
}

/// Retires a registration once the target is seen to have lost it.
/// `seen(machineId, workspaceId)` reports what the latest answering probe shows:
/// `'replica'` when the target carries the workspace as a replica, `'absent'`
/// when the target answered without it, anything else when it cannot tell.
/// A registration is first observed as a replica, and only a later absence
/// retires it, so a target that has yet to report its registration (delayed
/// reporting, a conflict, a repeated Not here) keeps its receipt. A finished
/// registration retires at once. While readiness is being read after the
/// registration write succeeds, an absence is marked lost and retires when the
/// receipt settles, without another probe; a later replica report clears the
/// mark. Probes before that write settles belong to the earlier checkout and
/// are ignored. Retiring withdraws the old readiness and Start.
export function reconcileRegistrations(seen) {
  for (const [key, state] of registrations) {
    if (state.phase !== 'registering' && state.phase !== 'done') continue;
    if (state.phase === 'registering' && !state.writeComplete) continue;
    const answer = seen(state.machineId, state.workspaceId);
    if (answer === 'replica') Object.assign(state, { observed: true, lost: false });
    else if (answer === 'absent' && state.observed) {
      if (state.phase === 'done') retireRegistration(key);
      else state.lost = true;
    }
  }
}

export function registerForm(target, owner, source, workspaceId, register, activate = false, conflict = false, onPhase = () => {}, onRetired = () => {}) {
  const key = `${target.machine_id}\u0000${workspaceId}`;
  const state = registrations.get(key) || { root: null, ownerSsh: '', phase: 'idle', machineId: target.machine_id, workspaceId };
  registrations.set(key, state);
  // The latest render's callback is the one a settling registration calls.
  state.onRetired = onRetired;
  const allowed = register?.authorized === true;
  const body = el('div', { class: 'fleet-register', 'aria-live': 'polite' });
  const forward = path => `/api/on-id/${encodeURIComponent(target.machine_id)}/${path}`;
  // The request as the form stands now. A check freezes one of these, and the
  // registration sends that frozen copy, so Register submits exactly what the
  // check reviewed with only `dry_run` changed.
  const snapshot = () => ({ owner, source, root: state.root, remote: state.remote, ownerSsh: state.ownerSsh.trim() });
  const payloadOf = (snap, dryRun) => {
    const payload = {
      root: snap.root,
      owner: snap.owner.machine_id,
      workspace: { id: workspaceId, name: snap.source.name, base_branch: snap.source.base_branch, ship_mode: snap.source.ship_mode, git_remote: snap.remote },
      dry_run: dryRun,
    };
    if (snap.ownerSsh) payload.owner_ssh = snap.ownerSsh;
    return payload;
  };
  const requestKey = snap => JSON.stringify(payloadOf(snap, false));
  const send = (snap, dryRun) => requestJson(forward('workspaces'), 'POST', payloadOf(snap, dryRun));
  // A reviewed plan stands only while the request it checked is still the one
  // the form would send: a roster refresh can change the owner or the workspace
  // details underneath it.
  const reviewCurrent = () => state.phase === 'review' && Boolean(state.plan) && state.checkedKey === requestKey(snapshot());
  const run = (phase, work) => {
    const attempt = (state.attempt || 0) + 1;
    Object.assign(state, { attempt, phase, error: null });
    state.show();
    work()
      .then(result => {
        if (state.attempt !== attempt) return;
        Object.assign(state, result);
        // The target was seen to lose this registration while its readiness was
        // being read, so the settled receipt is already obsolete.
        if (state.phase === 'done' && state.lost) { state.retired = true; retireRegistration(key); }
      })
      .catch(error => { if (state.attempt === attempt) Object.assign(state, { phase: state.root === null ? 'idle' : 'edit', error: error.message || 'Request failed' }); })
      .finally(() => {
        if (state.attempt !== attempt) return;
        if (state.retired) state.onRetired();
        else state.show();
      });
  };
  const check = () => {
    const snap = snapshot();
    const checkedKey = requestKey(snap);
    // Withdraw any earlier review while this check is in flight.
    Object.assign(state, { plan: null, checkedKey: null, checked: null });
    run('checking', async () => ({ phase: 'review', plan: await send(snap, true), checkedKey, checked: snap }));
  };
  const confirm = () => {
    if (!reviewCurrent()) { state.show(); return; }
    const snap = state.checked;
    // The receipt renders from what was submitted, whatever the row says later.
    state.sent = { owner: snap.owner, source: snap.source };
    Object.assign(state, { writeComplete: false, observed: false, lost: false });
    run('registering', () => submit(snap));
  };
  const submit = async snap => {
    const done = await send(snap, false);
    // A successful write starts a new observation window. Probes from while
    // the target was validating and preparing this checkout cannot retire it.
    Object.assign(state, { writeComplete: true, observed: false, lost: false });
    let report = null;
    let reportError = null;
    let reportCode = null;
    try {
      report = await fetchJson(forward(`workspaces/${encodeURIComponent(workspaceId)}/replica-readiness`));
    } catch (error) {
      reportError = error.message || 'Readiness unavailable';
      // The typed code decides whether the pull command and Start are withheld.
      reportCode = error.code || null;
    }
    return { phase: 'done', done, report, reportError, reportCode };
  };
  const input = (label, field, placeholder) => {
    const node = el('input', { type: 'text', class: 'settings-input', 'aria-label': label, placeholder });
    node.value = state[field] || '';
    node.disabled = !allowed || state.phase === 'checking' || state.phase === 'registering' || state.phase === 'done';
    node.addEventListener('input', () => {
      state[field] = node.value;
      // A changed request needs a new check before it is sent.
      if (state.phase === 'review') { state.phase = 'edit'; state.plan = null; state.checkedKey = null; state.checked = null; state.show(); }
    });
    return el('label', {}, [el('span', { text: label }), node]);
  };
  const plan = (result, reviewedOwner) => {
    const writes = (result.writes || []).map(item => WRITE_LABELS[item] || item);
    const lines = [
      el('p', { text: result.outcome === 'already_registered' ? `${result.root} is already registered with these values; nothing will be written.` : `Registers ${result.root} as a replica of ${reviewedOwner.name}, writing ${writes.join(', ')}.` }),
    ];
    if (result.host_entry === 'missing') lines.push(el('p', { class: 'muted', text: `${target.name} has no host entry for ${reviewedOwner.name}. Give its SSH target to add one, or the readiness owner-host row fails until \`orbit host add\` runs there.` }));
    return el('div', {}, lines);
  };
  state.show = () => {
    onPhase(state.phase);
    const nodes = [];
    if (!allowed) nodes.push(el('p', { class: 'muted', text: `Read-only: ${register?.reason || 'registering requires the operator session'}` }));
    if (state.phase === 'loading') nodes.push(el('p', { class: 'muted', text: "Reading the owner's checkout…" }));
    if (state.root !== null) {
      nodes.push(input('Checkout path', 'root', '~/path/to/checkout'));
      nodes.push(input('Owner SSH target (optional)', 'ownerSsh', `ssh target ${target.name} uses for ${owner.name}`));
    }
    if (state.error) nodes.push(el('p', { class: 'fleet-membership-conflict', text: state.error }));
    if (state.phase === 'checking') nodes.push(el('p', { class: 'muted', text: 'Checking…' }));
    const reviewed = reviewCurrent();
    if (reviewed) nodes.push(plan(state.plan, state.checked.owner));
    else if (state.phase === 'review' && state.plan) nodes.push(el('p', { class: 'muted', text: 'The owner or workspace details changed since this check. Check again before registering.' }));
    if (state.phase === 'registering') nodes.push(el('p', { class: 'muted', text: 'Registering…' }));
    if (state.phase === 'done') {
      const sentOwner = state.sent?.owner || owner;
      nodes.push(el('p', { text: state.done.outcome === 'registered' ? `Registered ${state.done.root}${state.done.host_entry_added ? `, with a host entry for ${sentOwner.name}` : ''}.` : `${state.done.root} was already registered.` }));
      nodes.push(state.report ? readinessReport(state.report) : el('p', { class: 'fleet-membership-conflict', text: state.reportError }));
      // The target's typed refusal of the workspace would refuse its start the
      // same way, so the command and Start are withheld, as in the replica cell.
      // A conflicting row still needs its recovery note beside the refusal:
      // pullStart's conflict note only renders on the kept path, so a withheld
      // conflict would otherwise show no reason to resolve the owner claim.
      if (!PULL_WITHHELD_CODES.has(state.reportCode)) nodes.push(pullStart(target, workspaceId, state.report?.pull_selector || `${sentOwner.machine_id}/${workspaceId}`, register, conflict));
      else if (conflict) nodes.push(el('p', { class: 'muted', text: 'Conflict: resolve the owner claim before starting a pull.' }));
    }
    if (state.root !== null && state.phase !== 'done') {
      const nothing = reviewed && state.plan.outcome === 'already_registered';
      const button = fleetButton(reviewed && !nothing ? 'Register' : 'Check', reviewed ? 'Register this checkout as a replica' : 'Check what registering writes, without writing', reviewed && !nothing ? confirm : check);
      button.disabled = !allowed || !state.root?.trim() || state.phase === 'checking' || state.phase === 'registering' || Boolean(nothing);
      nodes.push(button);
    }
    body.replaceChildren(...nodes);
  };
  // Opening the drawer reads the owner's checkout until one read lands; a
  // re-render never reads again, so a failed read waits for the next opening.
  if (state.root === null && state.phase !== 'loading' && (activate || !state.loaded)) {
    state.loaded = true;
    run('loading', async () => {
      const listed = await fetchJson(`/api/on-id/${encodeURIComponent(owner.machine_id)}/workspaces`);
      const ownerRow = (Array.isArray(listed) ? listed : []).find(row => row.id === workspaceId);
      const remote = typeof ownerRow?.git_remote === 'string' ? ownerRow.git_remote.trim() : '';
      if (!remote) throw new Error(`${owner.name} reports no remote for this workspace; register it from a terminal on ${target.name}.`);
      // A truthy placeholder (`***`, `<local-path>`) or other unparseable
      // redaction is not a remote the target can match. Stop here instead of
      // submitting it and receiving `origin_mismatch`.
      if (!replicaRemoteUsable(remote)) throw new Error(`${owner.name} reports a redacted or unusable remote for this workspace; register it from a terminal on ${target.name}.`);
      // The owner lists a path under its home as `~/…`, which the target
      // resolves under its own home directory.
      return { phase: 'edit', root: ownerRow.root || '', remote };
    });
  } else state.show();
  return body;
}
