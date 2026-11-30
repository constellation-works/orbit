// Observe › Fleet presentation. Registry mutation and probe state stay in hosts.js.
import { el, fetchJson, formatDateTime, pinnedInfoHint, hostScope, relativeTime, requestJson, runHref, runsHref, submissionNoticeLines } from './common.js';
import { describeResource, hostVerdict } from './host-resources.js';

export function fleetButton(label, help, click, cls = '') {
  const attrs = { type: 'button', class: `settings-btn ${cls}`.trim(), text: label };
  const ariaLabel = label || help;
  if (ariaLabel) attrs['aria-label'] = ariaLabel;
  if (help && help !== label && help !== ariaLabel) {
    attrs['aria-description'] = help;
  }
  const button = el('button', attrs);
  if (click) button.addEventListener('click', click);
  return button;
}

export function fleetFacts(rows) {
  return el('dl', { class: 'fleet-facts' }, rows.map(([label, value]) => el('div', {}, [
    el('dt', { text: label }), el('dd', {}, [value ?? 'Unknown']),
  ])));
}

/// A host's health reading is still pending until hosts.js lands it: there is
/// no entry for it yet, or its probe is in flight (`checking`). hosts.js lands
/// rows that need no resource read before the fan-out, so only a host whose
/// read is outstanding is pending. Only a settled reading may state that a host
/// has no drain or no telemetry.
const readingPending = reading => !reading || reading.kind === 'checking';

const expandedLists = new Set();
function section(title, content, help = null, summary = null) {
  let more = null;
  if (content.children.length > 7) {
    const rest = content.cloneNode(false);
    while (content.children.length > 6) rest.append(content.children[6]);
    more = el('details', { class: 'fleet-more' }, [el('summary', { text: `Show ${rest.children.length} more` }), rest]);
    more.open = expandedLists.has(title);
    more.addEventListener('toggle', () => { if (more.open) expandedLists.add(title); else expandedLists.delete(title); });
  }
  return el('section', { class: 'fleet-section' }, [
    el('header', { class: 'fleet-section-head' }, [el('h2', { text: title }), help ? pinnedInfoHint(help) : null, summary ? el('span', { class: 'fleet-section-summary muted', text: summary }) : null]), content, more,
  ]);
}

function resourceMeter(payload, resource, os, loading) {
  const reading = describeResource(payload, resource);
  const label = resource === 'cpu' ? (!payload || reading.utilization ? 'CPU' : 'Load') : { memory: 'Mem', disk: 'Disk', io: 'I/O' }[resource];
  const unknown = reading.value === '-';
  if (loading) reading.detail = 'Reading telemetry…';
  if (resource === 'io' && unknown && os === 'macos') reading.detail = 'I/O pressure unavailable on macOS; Linux PSI full avg60 is not reported.';
  return el('div', { class: `fleet-metric ${reading.severity}`, 'aria-label': `${label}: ${unknown ? reading.detail : reading.value + reading.suffix}` }, [
    el('span', { text: label }),
    el('span', { class: `fleet-track${unknown ? ' unknown' : ''}`, 'aria-hidden': 'true' }, [el('span', { style: { width: `${reading.fill}%` } })]),
    el('span', { class: 'mono', text: unknown ? '—' : reading.value }),
  ]);
}

export function fleetHostCards(hosts, health, openHost) {
  const grid = el('div', { class: 'fleet-host-grid' });
  // Divisors prevent an orphan card when the inventory has an odd size.
  grid.dataset.columns = hosts.length % 3 === 0 ? '3' : hosts.length % 2 === 0 ? '2' : '1';
  for (const row of hosts) {
    const reading = health.get(row.machine_id);
    const payload = row.reachable && !row.checking ? reading?.resources : null;
    const loading = readingPending(reading);
    const verdict = hostVerdict(payload);
    const state = row.checking ? 'Checking' : row.reachable === false ? 'Unreachable' : row.reachable ? (row.error ? 'Answered' : reading?.resourcesError ? 'Last reached' : 'Online') : 'Unprobed';
    const card = el('button', {
      type: 'button', class: 'card fleet-host-card',
      'aria-label': `Inspect ${row.name}, diagnostics and registry actions`,
    });
    card.addEventListener('click', () => openHost(row.machine_id));
    card.dataset.key = row.machine_id;
    card.setAttribute('aria-haspopup', 'dialog');
    card.append(
      el('div', { class: 'fleet-card-head' }, [
        el('h3', {}, [row.name, row.local ? el('span', { class: 'host-local', text: ' [local]' }) : null]),
        el('span', { class: `fleet-state ${row.reachable ? 'ok' : 'unknown'}`, text: state }),
      ]),
      el('div', { class: 'fleet-metrics' }, ['cpu', 'memory', 'disk', 'io'].map(resource => resourceMeter(payload, resource, row.host_os, loading))),
      fleetFacts([['Machine ID', row.machine_id], ['SSH', row.ssh || (row.local ? 'Local' : 'Unknown')], ['Prefix', row.task_prefix || 'Unknown'], ['Orbit', row.binary_version || 'Unknown']]),
      el('span', { class: `fleet-card-health${verdict.status === 'held' ? ' warn' : ''}`, text: row.checking ? 'Probe in progress' : row.reachable === false ? 'Probe failed · inspect details' : loading ? 'Reading telemetry…' : !payload ? reading?.resourcesError || 'Telemetry unavailable' : `${payload.stale ? 'Stale' : 'Sampled'} ${verdict.age} · admission ${verdict.status}` }),
    );
    grid.append(card);
  }
  return section('Hosts', grid, `${hosts.length} registered. Select a host for protocol, workspace, health and registry details. I/O is Linux PSI full avg60; unavailable readings are never zero.`);
}

// Quote each value as a shell argument, including names supplied by a remote host.
const shellArg = value => `'${String(value).replaceAll("'", "'\\''")}'`;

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
  const visible = () => state.body?.isConnected && !state.body.closest('details:not([open])');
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
    Object.assign(state, { attempt, phase: 'starting', error: null, result: null, live: null, ended: null });
    state.show();
    requestJson(`/api/on-id/${encodeURIComponent(target.machine_id)}/workflows/auto?workspace=${encodeURIComponent(workspaceId)}`, 'POST', { for_duration: PULL_WINDOW, pull: selector })
      .then(result => { if (state.attempt === attempt) Object.assign(state, { phase: 'started', result }); })
      .catch(error => {
        if (state.attempt !== attempt) return;
        if (pullOutcomeUnknown(error)) Object.assign(state, { phase: 'unknown', error: error.message || 'No response was received' });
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
        el('p', { class: 'fleet-membership-conflict', role: 'alert', text: `Outcome unknown: ${state.error}. ${target.name} may have started the pull; this request was not retried.` }),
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

// A replica cell opens that host's own report, read through the forward by
// machine ID: the row's alias may name another host once it has been renamed
// or reassigned, so the alias could read that host's answer instead. Each
// opening reads it again; a re-render restores the open cell and its result.
function replicaCell(host, workspaceId, ownerMachineId, register, conflict = false) {
  const key = `${host.machine_id}\u0000${workspaceId}`;
  const state = readiness.get(key) || { open: false };
  readiness.set(key, state);
  const body = el('div', { 'aria-live': 'polite' });
  // The latest render's cell is the one a pending read updates.
  state.show = () => {
    const selector = host.machine_id && workspaceId && ownerMachineId ? `${ownerMachineId}/${workspaceId}` : '';
    if (state.payload) body.replaceChildren(readinessReport(state.payload), pullStart(host, workspaceId, host.machine_id && workspaceId ? (state.payload.pull_selector || selector) : '', register, conflict));
    else if (state.error) {
      const nodes = [el('p', { class: 'fleet-membership-conflict', text: state.error.message || 'Readiness unavailable' })];
      // The target's own refusals say the controls cannot work for this
      // workspace, and its start would resolve the same binding and refuse it. A
      // route-missing 404 or a transient read failure says nothing about the
      // workspace, so those keep the fallback.
      if (!PULL_WITHHELD_CODES.has(state.error.code)) nodes.push(pullStart(host, workspaceId, selector, register, conflict));
      body.replaceChildren(...nodes);
    }
    else body.replaceChildren(el('p', { class: 'muted', text: 'Reading readiness…' }));
  };
  const details = el('details', {}, [el('summary', { text: 'replica' }), body]);
  details.open = state.open;
  details.addEventListener('toggle', () => {
    // Restoring the open state on a re-render is not a new opening.
    if (details.open === state.open) return;
    state.open = details.open;
    if (!details.open) return;
    const read = (state.read || 0) + 1;
    Object.assign(state, { read, payload: null, error: null });
    state.show();
    fetchJson(`/api/on-id/${encodeURIComponent(host.machine_id)}/workspaces/${encodeURIComponent(workspaceId)}/replica-readiness`)
      .then(payload => { if (state.read === read) state.payload = payload; })
      .catch(error => { if (state.read === read) state.error = error; })
      .finally(() => { if (state.read === read) state.show(); });
  });
  state.show();
  return el('td', {}, [details]);
}

// The register form of a `not registered` cell, keyed like readiness so a
// re-render keeps its inputs and result. The request goes to the target's own
// dashboard through the forward, addressed by machine ID: the target's alias
// may move to another host while a request is in flight, and the check, the
// registration and the readiness read after it must all reach the same host.
const registrations = new Map();
const WRITE_LABELS = {
  host_entry: 'a host entry for the owner',
  registry: 'the workspace and checkout rows',
  coordination: 'the coordination binding',
  orbit_dir: 'the .orbit/ seed',
  gitignore: 'one .orbit/ line in .gitignore, a tracked file',
};

function registerForm(target, owner, source, workspaceId, register) {
  const key = `${target.machine_id}\u0000${workspaceId}`;
  const state = registrations.get(key) || { open: false, root: null, ownerSsh: '', phase: 'idle' };
  registrations.set(key, state);
  const allowed = register?.authorized === true;
  const body = el('div', { class: 'fleet-register', 'aria-live': 'polite' });
  const forward = path => `/api/on-id/${encodeURIComponent(target.machine_id)}/${path}`;
  const request = dryRun => {
    const payload = {
      root: state.root,
      owner: owner.machine_id,
      workspace: { id: workspaceId, name: source.name, base_branch: source.base_branch, ship_mode: source.ship_mode, git_remote: state.remote },
      dry_run: dryRun,
    };
    if (state.ownerSsh.trim()) payload.owner_ssh = state.ownerSsh.trim();
    return requestJson(forward('workspaces'), 'POST', payload);
  };
  const run = (phase, work) => {
    const attempt = (state.attempt || 0) + 1;
    Object.assign(state, { attempt, phase, error: null });
    state.show();
    work()
      .then(result => { if (state.attempt === attempt) Object.assign(state, result); })
      .catch(error => { if (state.attempt === attempt) Object.assign(state, { phase: state.root === null ? 'idle' : 'edit', error: error.message || 'Request failed' }); })
      .finally(() => { if (state.attempt === attempt) state.show(); });
  };
  const check = () => run('checking', async () => ({ phase: 'review', plan: await request(true) }));
  const confirm = () => run('registering', async () => {
    const done = await request(false);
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
  });
  const input = (label, field, placeholder) => {
    const node = el('input', { type: 'text', class: 'settings-input', 'aria-label': label, placeholder });
    node.value = state[field] || '';
    node.disabled = !allowed || state.phase === 'checking' || state.phase === 'registering' || state.phase === 'done';
    node.addEventListener('input', () => {
      state[field] = node.value;
      // A changed request needs a new check before it is sent.
      if (state.phase === 'review') { state.phase = 'edit'; state.plan = null; state.show(); }
    });
    return el('label', {}, [el('span', { text: label }), node]);
  };
  const plan = result => {
    const writes = (result.writes || []).map(item => WRITE_LABELS[item] || item);
    const lines = [
      el('p', { text: result.outcome === 'already_registered' ? `${result.root} is already registered with these values; nothing will be written.` : `Registers ${result.root} as a replica of ${owner.name}, writing ${writes.join(', ')}.` }),
    ];
    if (result.host_entry === 'missing') lines.push(el('p', { class: 'muted', text: `${target.name} has no host entry for ${owner.name}. Give its SSH target to add one, or the readiness owner-host row fails until \`orbit host add\` runs there.` }));
    return el('div', {}, lines);
  };
  state.show = () => {
    const nodes = [];
    if (!allowed) nodes.push(el('p', { class: 'muted', text: `Read-only: ${register?.reason || 'registering requires the operator session'}` }));
    if (state.phase === 'loading') nodes.push(el('p', { class: 'muted', text: "Reading the owner's checkout…" }));
    if (state.root !== null) {
      nodes.push(input('Checkout path', 'root', '~/path/to/checkout'));
      nodes.push(input('Owner SSH target (optional)', 'ownerSsh', `ssh target ${target.name} uses for ${owner.name}`));
    }
    if (state.error) nodes.push(el('p', { class: 'fleet-membership-conflict', text: state.error }));
    if (state.phase === 'checking') nodes.push(el('p', { class: 'muted', text: 'Checking…' }));
    if (state.phase === 'review' && state.plan) nodes.push(plan(state.plan));
    if (state.phase === 'registering') nodes.push(el('p', { class: 'muted', text: 'Registering…' }));
    if (state.phase === 'done') {
      nodes.push(el('p', { text: state.done.outcome === 'registered' ? `Registered ${state.done.root}${state.done.host_entry_added ? `, with a host entry for ${owner.name}` : ''}.` : `${state.done.root} was already registered.` }));
      nodes.push(state.report ? readinessReport(state.report) : el('p', { class: 'fleet-membership-conflict', text: state.reportError }));
      // The target's typed refusal of the workspace would refuse its start the
      // same way, so the command and Start are withheld, as in the replica cell.
      if (!PULL_WITHHELD_CODES.has(state.reportCode)) nodes.push(pullStart(target, workspaceId, state.report?.pull_selector || `${owner.machine_id}/${workspaceId}`, register));
    }
    if (state.root !== null && state.phase !== 'done') {
      const reviewed = state.phase === 'review' && state.plan;
      const nothing = reviewed && state.plan.outcome === 'already_registered';
      const button = fleetButton(reviewed && !nothing ? 'Register' : 'Check', reviewed ? 'Register this checkout as a replica' : 'Check what registering writes, without writing', reviewed && !nothing ? confirm : check);
      button.disabled = !allowed || !state.root?.trim() || state.phase === 'checking' || state.phase === 'registering' || Boolean(nothing);
      nodes.push(button);
    }
    body.replaceChildren(...nodes);
  };
  const details = el('details', {}, [el('summary', { text: 'Register…' }), body]);
  details.open = state.open;
  details.addEventListener('toggle', () => {
    if (details.open === state.open) return;
    state.open = details.open;
    if (!details.open) return;
    if (state.root !== null || state.phase === 'loading') { state.show(); return; }
    run('loading', async () => {
      const listed = await fetchJson(`/api/on-id/${encodeURIComponent(owner.machine_id)}/workspaces`);
      const ownerRow = (Array.isArray(listed) ? listed : []).find(row => row.id === workspaceId);
      if (!ownerRow?.git_remote) throw new Error(`${owner.name} reports no remote for this workspace; register it from a terminal on ${target.name}.`);
      // The owner lists a path under its home as `~/…`, which the target
      // resolves under its own home directory.
      return { phase: 'edit', root: ownerRow.root || '', remote: ownerRow.git_remote };
    });
  });
  state.show();
  return details;
}

export function fleetMembership(hosts, register = null) {
  const rows = new Map();
  for (const host of hosts) {
    for (const workspace of host.workspaces || []) {
      if (!rows.has(workspace.id)) rows.set(workspace.id, { name: workspace.name, members: new Map() });
      rows.get(workspace.id).members.set(host.machine_id, workspace);
    }
  }
  const table = el('table', { class: 'fleet-membership-table' });
  table.append(el('thead', {}, [el('tr', {}, [el('th', { scope: 'col', text: 'Workspace' }), ...hosts.map(host => el('th', { scope: 'col' }, [host.name, host.offline ? el('div', { class: 'muted', text: 'marked offline' }) : null]))])]));
  const body = el('tbody');
  for (const [id, row] of [...rows].sort((a, b) => a[1].name.localeCompare(b[1].name))) {
    const owners = hosts.filter(host => row.members.get(host.machine_id)?.role === 'owner');
    const conflict = owners.length > 1 || [...row.members.values()].some(member => member.role === 'replica' && !row.members.has(member.owner_machine_id));
    const owner = owners.length === 1 ? owners[0] : null;
    const source = owner && row.members.get(owner.machine_id);
    const cells = hosts.map(host => {
      const member = row.members.get(host.machine_id);
      if (member?.role === 'replica') return replicaCell(host, id, member.owner_machine_id, register, conflict);
      if (member) return el('td', { text: member.role });
      if (host.offline || (!host.local && (host.reachable !== true || host.error))) {
        return el('td', {}, [el('span', { text: 'unknown' }), host.offline ? null : el('div', { class: 'muted', text: host.error?.message || (host.checking ? 'Checking connection' : 'Host unavailable') })]);
      }
      const cell = el('td', {}, [el('span', { text: 'not registered' })]);
      if (!conflict && owner && source.base_branch && source.ship_mode) {
        const command = `orbit workspace init --role replica --name ${shellArg(source.name)} --owner ${shellArg(owner.machine_id)} --base-branch ${shellArg(source.base_branch)} --ship-mode ${shellArg(source.ship_mode)}`;
        cell.append(el('p', { text: 'Run in the checkout on this host:' }), el('code', { text: command }), registerForm(host, owner, source, id, register));
      } else if (!conflict) {
        cell.append(el('p', { text: 'Owner details unavailable.' }));
      }
      return cell;
    });
    body.append(el('tr', {}, [el('th', { scope: 'row' }, [row.name || id, conflict ? el('div', { class: 'fleet-membership-conflict', text: 'Conflict' }) : null]), ...cells]));
  }
  table.append(body);
  const content = el('div', { class: 'card fleet-membership-scroll', tabindex: '0', role: 'region', 'aria-label': 'Workspace membership' }, [table]);
  if (!rows.size) content.append(el('p', { text: 'No workspaces reported.' }));
  return section('Workspace membership', content);
}

export function fleetDrainSection(hosts, health, selectScope) {
  const list = el('div', { class: 'card card-flush fleet-work-list' });
  let pending = false;
  for (const host of hosts) {
    const reading = health.get(host.machine_id);
    if (readingPending(reading)) { pending = true; continue; }
    if (reading.kind !== 'ready') continue;
    for (const row of reading.drains || []) {
      const drains = [
        ...(row.phase && row.phase !== 'idle' ? [{ phase: row.phase, mode: 'Owner drain', stopped: row.ownerStopped, run: row.runId, work: row.work }] : []),
        ...(row.pull ? [{ phase: row.pullStopped ? 'Admissions stopped' : 'pulling', mode: 'Pull drain', stopped: row.pullStopped, run: row.pullRunId, work: row.pullWork }] : []),
      ];
      for (const drain of drains) {
        const button = fleetButton('', `Open ${row.name} on ${host.name} for work, drain controls and admission details`, () => selectScope(host.local ? null : host.name, row.id), 'fleet-work-row');
        button.append(
          el('span', { class: 'fleet-primary' }, [el('span', { text: row.name }), el('span', { class: 'muted', text: `${drain.mode}${drain.run ? ` · ${drain.run}` : ''}` })]),
          el('span', { text: host.name }),
          el('span', { class: `fleet-state ${drain.stopped || row.holds?.length ? 'held' : drain.phase}`, text: drain.phase.replaceAll('_', ' ') }),
        );
        const detail = [drain.error, drain.stopped ? 'admissions stopped' : null, ...(row.holds || []).filter(hold => hold !== 'admissions stopped'), Number.isFinite(drain.work) ? `${drain.work} working` : null, row.topWait ? `Waiting: ${row.topWait.replaceAll('_', ' ')}` : null].filter(Boolean);
        if (detail.length) button.append(el('span', { class: 'fleet-work-detail', text: detail.join(' · ') }));
        list.append(button);
      }
    }
  }
  if (!list.childElementCount) list.append(el('p', { class: 'muted', text: pending ? 'Checking drains…' : 'No live drains.' }));
  return section('Drains', list);
}

const SETTINGS_LINK = '#config/machine?key=machine.web.trusted_hosts';
const REFUSAL_LABELS = {
  no_identity: 'No Tailscale login',
  invalid_identity: 'Unreadable login',
  unlisted_login: 'Login not listed',
  origin_mismatch: 'Origin mismatch',
  sec_fetch_site: 'Cross-site request',
};

function remoteWarning(warning) {
  const url = `https://${warning.host}`;
  if (warning.code === 'serve_host_not_trusted') return `Serve sends ${url} here, but it is not a trusted host: every request is refused.`;
  if (warning.code === 'trusted_host_not_served') return `No Serve handler sends ${url} to this dashboard.`;
  if (warning.code === 'funnel_enabled') return `Funnel is on for ${url}. Funnel requests carry no login and are refused.`;
  return `${warning.code}: ${warning.host}`;
}

function serveFact(tailscale, port) {
  if (tailscale?.state === 'missing') return 'tailscale not on PATH';
  if (tailscale?.state !== 'ok') return tailscale?.error || 'Unknown';
  const here = (tailscale.handlers || []).filter(handler => handler.to_dashboard);
  if (!here.length) return port ? `No handler for :${port}` : 'No handler for this dashboard';
  return el('div', {}, here.map(handler => el('div', { text: `${handler.url} → :${port}${handler.funnel ? ' · Funnel on' : ''}` })));
}

/// Observe › Fleet › Remote access for the selected host: the trusted-host
/// policy, the Tailscale Serve check and what came through since start.
/// `reading` is `{payload}` or `{error}`; null while the first read is out.
export function fleetRemoteAccessSections(reading, hostName) {
  const help = `Requests to ${hostName} through Tailscale Serve. Trusted hosts and logins are read when orbit web serve starts; connections and refusals are kept in memory and reset on restart. Loopback requests are not counted.`;
  const card = el('div', { class: 'card fleet-remote-card' });
  if (!reading) {
    card.append(el('p', { class: 'muted', text: 'Checking remote access…' }));
    return [section('Remote access', card, help)];
  }
  if (reading.error) {
    card.append(el('p', { class: 'muted', text: reading.error }));
    return [section('Remote access', card, help)];
  }
  const body = reading.payload;
  const warnings = (body.warnings || []).map(remoteWarning);
  if (body.configured_policy_error) warnings.push('Saved trusted hosts need at least one allowed Tailscale login. Add a login in Settings › Machine before restarting.');
  else if (body.restart_required) warnings.push('Config changed since start. Restart orbit web serve to apply it.');
  if (body.config_error) warnings.push(`Config unreadable: ${body.config_error}`);
  const status = (body.warnings || []).length ? 'Misconfigured' : body.enabled ? 'On' : 'Off';
  const settingsLink = body.configured_policy_error
    ? '#config/machine?key=machine.web.trusted_logins'
    : SETTINGS_LINK;
  const settings = el('a', { text: 'Settings › Machine' });
  settings.href = settingsLink;
  const facts = [['Status', el('span', { class: `fleet-state ${status === 'On' ? 'ok' : status === 'Off' ? 'unknown' : 'held'}`, text: status })]];
  if (body.enabled) {
    facts.push(['Trusted', el('div', {}, (body.trusted_hosts || []).map(host => {
      const link = el('a', { text: host.url, target: '_blank', rel: 'noopener noreferrer' });
      link.href = host.url;
      return el('div', {}, [link]);
    }))]);
    facts.push(['Logins', (body.trusted_logins || []).join(', ')]);
  } else {
    facts.push(['Set up', el('span', {}, ['Trusted hosts and logins in ', settings])]);
  }
  facts.push(['Serve', serveFact(body.tailscale, body.dashboard_port)]);
  card.append(fleetFacts(facts));
  for (const text of warnings) card.append(el('p', { class: 'fleet-remote-warning', text }));
  if (body.enabled) {
    const edit = el('a', { text: 'Edit in Settings › Machine' });
    edit.href = settingsLink;
    card.append(el('p', { class: 'fleet-remote-edit' }, [edit]));
  }
  const nodes = [section('Remote access', card, help)];
  const connections = body.connections || {};
  const devices = connections.devices || [];
  const refusals = body.refusals?.items || [];
  if (!body.enabled && !devices.length && !refusals.length) return nodes;

  const since = connections.tracking_since ? `since ${formatDateTime(connections.tracking_since)}` : 'since start';
  const list = el('div', { class: 'card card-flush fleet-remote-list' });
  for (const device of devices) {
    list.append(el('div', { class: 'fleet-remote-row' }, [
      el('span', { class: 'fleet-primary' }, [el('span', { text: device.device || device.ip || 'Unknown device' }), el('span', { class: 'muted mono', text: device.device ? device.ip : '' })]),
      el('span', { text: device.login }),
      el('span', { class: 'mono', text: `${device.open_streams} live · ${device.requests_15m} req` }),
      el('span', { class: 'muted', text: relativeTime(device.last_seen) || formatDateTime(device.last_seen) }),
    ]));
  }
  if (!devices.length) list.append(el('p', { class: 'muted', text: `No connections ${since}.` }));
  nodes.push(section('Remote connections', list,
    `Devices by the tailnet IP Serve forwards for, named by tailscale whois. "live" counts open event streams; "req" counts requests in the last ${connections.window_minutes ?? 15} min. In memory ${since}.`,
    `${connections.open_streams ?? 0} live · ${connections.active_devices ?? 0} active`));

  const refused = el('div', { class: 'card card-flush fleet-remote-list' });
  for (const item of refusals) {
    refused.append(el('div', { class: 'fleet-remote-row fleet-remote-refusal' }, [
      el('span', { class: 'fleet-primary' }, [el('span', { text: REFUSAL_LABELS[item.reason] || item.reason }), el('span', { class: 'muted', text: item.login || '' })]),
      el('span', { class: 'mono', text: `${item.count_24h}` }),
      el('span', { class: 'muted', text: relativeTime(item.last_at) || formatDateTime(item.last_at) }),
    ]));
  }
  if (!refusals.length) refused.append(el('p', { class: 'muted', text: `No refusals in ${body.refusals?.window_hours ?? 24} h.` }));
  nodes.push(section('Remote refusals', refused,
    'Requests to a trusted host that were refused, by reason, over the last 24 h. Only an unlisted login keeps the login attempted.',
    `${body.refusals?.total ?? 0} in ${body.refusals?.window_hours ?? 24} h`));
  return nodes;
}
