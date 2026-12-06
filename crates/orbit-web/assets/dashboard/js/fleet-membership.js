// Observe › Fleet › Workspaces: which host carries which workspace, the
// registrations Fleet suggests, and the drawer that holds each cell's actions.
// The rows are the hosts' own `GET /api/hosts` workspace lists; nothing here
// writes except the register form and the pull start the drawer opens.
import { captureFocus, copyWithFeedback, el, escCloseButton, fetchJson } from './common.js';
import { FLEET_COMPACT_AFTER, fleetButton, fleetFacts, fleetSection } from './fleet-view.js';
import { reconcileRegistrations, registerForm, replicaPanel, submittedRegistration, shellArg } from './fleet-replica.js';

/// A fleet of at most this many hosts suggests every registrable gap.
export const SUGGEST_SMALL_FLEET = 3;
/// In a larger fleet a gap is suggested once this share of the host's
/// reachable name-family peers already carries the workspace.
export const SUGGEST_FAMILY_SHARE = 0.75;

/// A host's name family is its name without a trailing `-<number>`, so
/// `mac-mini-1` and `mac-mini-2` group as `mac-mini`.
export const hostFamily = name => String(name).replace(/-\d+$/, '');
const shortName = name => /-(\d+)$/.exec(name)?.[1] ?? name;
const plural = (n, one, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;
const byName = (a, b) => a.name.localeCompare(b.name, undefined, { numeric: true });

/// How far a host's membership can be read: `local` and `ok` hosts answered;
/// a `down` host was probed and failed, as is the serving host when its own
/// workspace catalog could not be read (its empty list is no absence);
/// `offline` is marked offline by the operator; `pending` is being probed or
/// has no current reading: never probed, or a reading dropped with its offline
/// mark (`discarded`). Both stay unknown.
export function hostAvailability(host) {
  if (host.local) return host.error ? 'down' : 'local';
  if (host.offline) return 'offline';
  if (host.checking || host.reachable == null) return 'pending';
  if (host.reachable === false || host.error) return 'down';
  return 'ok';
}
const answered = state => state === 'local' || state === 'ok';

const STATE_WORDS = {
  owner: 'owner',
  replica: 'replica',
  conflict: 'conflict: more than one owner',
  suggest: 'not registered, suggested',
  none: 'not registered',
  unknown: 'unknown',
};
const LEGEND = [['owner', 'Owner'], ['replica', 'Replica'], ['suggest', 'Suggested'], ['conflict', 'Conflict'], ['unknown', 'Unknown'], ['none', 'Not here']];
const CARRIES = new Set(['owner', 'replica', 'conflict']);

/// Builds the membership model: one row per workspace with each host's cell
/// state, and the suggested registrations. A gap is suggested only when the
/// host answered, the row has exactly one owner whose row supplies the base
/// branch and ship mode, and either the fleet has at most
/// `SUGGEST_SMALL_FLEET` hosts or at least `SUGGEST_FAMILY_SHARE` of the
/// host's answering name-family peers already carry the workspace.
export function membershipModel(hosts) {
  const availability = new Map(hosts.map(host => [host.machine_id, hostAvailability(host)]));
  const rows = new Map();
  for (const host of hosts) {
    // A host whose probe failed reports nothing current; its cells stay unknown.
    if (availability.get(host.machine_id) === 'down') continue;
    for (const workspace of host.workspaces || []) {
      if (!rows.has(workspace.id)) rows.set(workspace.id, { id: workspace.id, name: workspace.name || workspace.id, members: new Map() });
      rows.get(workspace.id).members.set(host.machine_id, workspace);
    }
  }
  const suggestions = [];
  for (const row of rows.values()) {
    row.owners = hosts.filter(host => row.members.get(host.machine_id)?.role === 'owner');
    row.conflict = row.owners.length > 1 || [...row.members.values()].some(member => member.role === 'replica' && !row.members.has(member.owner_machine_id));
    row.owner = row.owners.length === 1 ? row.owners[0] : null;
    row.source = row.owner ? row.members.get(row.owner.machine_id) : null;
    row.registrable = !row.conflict && Boolean(row.owner && row.source?.base_branch && row.source?.ship_mode);
    row.cells = new Map();
    for (const host of hosts) {
      const state = availability.get(host.machine_id);
      const member = row.members.get(host.machine_id);
      let cell;
      if (state === 'down') cell = 'unknown';
      else if (member?.role === 'owner') cell = row.owners.length > 1 ? 'conflict' : 'owner';
      else if (member) cell = 'replica';
      else if (!answered(state)) cell = 'unknown';
      else cell = row.registrable && suggested(hosts, availability, row, host) ? 'suggest' : 'none';
      row.cells.set(host.machine_id, cell);
      if (cell === 'suggest') suggestions.push({ row, host });
    }
    row.carriers = [...row.cells.values()].filter(cell => CARRIES.has(cell)).length;
  }
  const sorted = [...rows.values()].sort((a, b) => (b.conflict - a.conflict) || a.name.localeCompare(b.name));
  return { hosts, availability, rows: sorted, byId: rows, suggestions, conflicts: sorted.filter(row => row.conflict) };
}

function suggested(hosts, availability, row, host) {
  if (hosts.length <= SUGGEST_SMALL_FLEET) return true;
  const kin = hostFamily(host.name);
  const peers = hosts.filter(peer => peer !== host && hostFamily(peer.name) === kin && answered(availability.get(peer.machine_id)));
  if (!peers.length) return false;
  return peers.filter(peer => row.members.has(peer.machine_id)).length / peers.length >= SUGGEST_FAMILY_SHARE;
}

export function registerCommand(row) {
  return `orbit workspace init --role replica --name ${shellArg(row.source.name || row.name)} --owner ${shellArg(row.owner.machine_id)} --base-branch ${shellArg(row.source.base_branch)} --ship-mode ${shellArg(row.source.ship_mode)}`;
}

// Each host's own workspace list (`root`, `git_remote`), read once per view
// through the forward by machine ID, for checkout paths in the single-host
// list and the copied script. Dropped when the view is left.
const listings = new Map();
function listing(machineId, onLoad) {
  let entry = listings.get(machineId);
  if (entry) return entry;
  entry = { state: 'loading', rows: new Map() };
  listings.set(machineId, entry);
  fetchJson(`/api/on-id/${encodeURIComponent(machineId)}/workspaces`)
    .then(list => { entry.rows = new Map((Array.isArray(list) ? list : []).map(item => [item.id, item])); entry.state = 'ready'; })
    .catch(() => { entry.state = 'error'; })
    .finally(() => { if (listings.get(machineId) === entry) onLoad?.(); });
  return entry;
}
const checkoutOf = (machineId, workspaceId) => listings.get(machineId)?.rows.get(workspaceId)?.root || null;
// The Owner drawer names the checkout it renders under the drawer's own home:
// an entry is started on demand so opening the cell loads it, `…` while the
// read is in flight and `Unknown` once it settles without a path. The entry
// lives in the module-level cache, so a normal refresh keeps a loaded path.
const checkoutText = (machineId, workspaceId, onLoad) => {
  const entry = listings.get(machineId) || listing(machineId, onLoad);
  return entry.rows.get(workspaceId)?.root || (entry.state === 'loading' ? '…' : 'Unknown');
};

const commented = text => String(text).split(/\r\n|\r|\n/).map(line => `# ${line}`).join('\n');

/// The batch script. One copy serves every selected host, so each host's
/// registrations sit behind a guard on `FLEET_HOST`: with it unset, or set to
/// another host's name, the script runs nothing. A registration with a known
/// checkout runs in a subshell that changes to it (the owner's path, which the
/// target resolves under its own home, as the register form assumes) and
/// registers there; if the change fails, nothing registers. One whose
/// checkout is unknown is only a comment, so it can never run in the current
/// or a previous directory.
export function suggestionScript(items) {
  const byHost = new Map();
  for (const item of items) {
    if (!byHost.has(item.host.name)) byHost.set(item.host.name, []);
    byHost.get(item.host.name).push(item);
  }
  const blocks = [...byHost].map(([name, list]) => {
    const live = [];
    const unresolved = [];
    for (const { row } of list) {
      const root = checkoutOf(row.owner.machine_id, row.id);
      if (root) live.push(`  ( cd ${shellArg(root).replace(/^'~\//, "~/'")} && ${registerCommand(row)} )`);
      else unresolved.push(commented(`${row.name}: checkout path unknown. Change to its checkout on ${name}, then run:\n${registerCommand(row)}`));
    }
    const lines = [commented(`on ${name}`)];
    if (live.length) lines.push(`if [ "\${FLEET_HOST-}" = ${shellArg(name)} ]; then`, ...live, 'fi');
    return [...lines, ...unresolved].join('\n');
  });
  const header = commented('Run on each host with FLEET_HOST set to that host\'s name, as in: FLEET_HOST=<name> sh script.sh\nA host\'s block runs only when FLEET_HOST names it, so nothing registers on another host.');
  return [header, ...blocks].join('\n\n');
}

// ------------------------------------------------------------------ view state

/// Toolbar choices survive re-renders; the drawer names what it shows by
/// identity so a re-render rebuilds it from the latest rows.
const ui = { filter: 'all', query: '', layout: 'grid' };
let drawer = null;
let dialog = null;
let latest = null;
const reviewChecked = new Set();
const suggestionKey = item => `${item.host.machine_id}\u0000${item.row.id}`;

export function resetMembershipView() {
  listings.clear();
  reviewChecked.clear();
  closeDrawer(false);
}

/// Closes the drawer without restoring focus, for when its tab goes away.
/// Returns whether one was open, so the caller can place focus itself.
export function closeMembershipDrawer() {
  const wasOpen = Boolean(drawer);
  closeDrawer(false);
  return wasOpen;
}

/// The Workspaces tab. `ctx` carries `register` (the payload's
/// `workspace_register`), `openHost(machineId)`, `rerender()` and `narrow`.
export function fleetWorkspaces(hosts, ctx) {
  const model = membershipModel(hosts);
  retireLostRegistrations(model);
  latest = { model, ctx };
  for (const item of model.suggestions) listing(item.row.owner.machine_id, ctx.rerender);
  const nodes = hosts.length <= 1 ? [singleHost(model, ctx)] : [
    model.suggestions.length ? suggestionBar(model) : null,
    membership(model, ctx),
  ];
  renderDrawer();
  return nodes.filter(Boolean);
}

/// What a submitted registration's target shows now: a replica (including a
/// report that arrived while the target was marked offline), absent (the
/// target answered a probe without the workspace) or unknown (it has not
/// answered, or carries the workspace another way). Every Fleet render runs
/// this on its fresh probe data, whichever tab is open, so a replica seen and
/// later gone is noticed even when the Workspaces tab is not showing.
function retireLostRegistrations(model) {
  reconcileRegistrations((machineId, workspaceId) => {
    const role = model.byId.get(workspaceId)?.members.get(machineId)?.role;
    // A marked-offline host is still probed, and a replica report from that
    // probe is a positive observation, so it counts before the availability
    // gate. An offline or unreachable result without such a report stays
    // unknown and keeps the receipt.
    if (role === 'replica') return 'replica';
    if (!answered(model.availability.get(machineId))) return 'unknown';
    return role ? 'unknown' : 'absent';
  });
}

/// The Workspaces tab badge: the suggestion count when there is one, else the
/// workspace count.
export function workspacesBadge(hosts) {
  const model = membershipModel(hosts);
  retireLostRegistrations(model);
  const unknown = !model.hosts.length || model.hosts.some(host => !answered(model.availability.get(host.machine_id)));
  const unavailable = model.rows.length === 0 && unknown;
  return {
    suggestions: model.suggestions.length,
    workspaces: unavailable ? null : model.rows.length,
    unavailable,
    partial: !unavailable && unknown,
    conflicts: model.conflicts.length,
  };
}

function glyph(state) {
  return el('span', { class: `fleet-glyph ${state}`, 'aria-hidden': 'true' });
}

// ---------------------------------------------------------------- one host

function singleHost(model, ctx) {
  const host = model.hosts[0];
  const unavailable = !host || !answered(model.availability.get(host.machine_id));
  const list = el('div', { class: 'card card-flush fleet-rows fleet-local-rows', role: 'list' }, [
    el('div', { class: 'fleet-row-head', 'aria-hidden': 'true' }, ['Workspace', 'Role', 'Base · ship', 'Checkout'].map(text => el('span', { text }))),
  ]);
  if (host) listing(host.machine_id, ctx.rerender);
  for (const row of model.rows) {
    const member = row.members.get(host.machine_id);
    const button = el('button', { type: 'button', class: 'fleet-row', role: 'listitem', 'aria-haspopup': 'dialog', 'aria-label': `${row.name}, ${member.role}. Open details` });
    button.dataset.key = `cell:${row.id}`;
    button.addEventListener('click', () => openDrawer({ kind: 'cell', workspaceId: row.id, machineId: host.machine_id }, button.dataset.key));
    const entry = listings.get(host.machine_id);
    button.append(
      el('span', { text: row.name }),
      el('span', {}, [el('span', { class: 'pill', 'data-tone': member.role === 'owner' ? 'accent' : null, text: member.role })]),
      el('span', { class: 'mono muted', text: `${member.base_branch || 'main'} · ${member.ship_mode || 'pr'}` }),
      el('span', { class: 'mono muted', text: entry?.rows.get(row.id)?.root || (entry?.state === 'loading' ? '…' : '—') }),
    );
    list.append(button);
  }
  if (!model.rows.length) {
    list.append(el('p', {
      class: 'fleet-empty',
      text: unavailable ? 'Workspace catalog unavailable.' : 'No workspaces reported.',
    }));
  }
  list.append(el('p', { class: 'fleet-empty', text: 'No other hosts. Replicas appear here once a host is added.' }));
  const summary = unavailable
    ? 'Unavailable'
    : plural(model.rows.length, 'workspace');
  return fleetSection('Workspaces', list, {
    summary: `${summary}${host ? ` on ${host.name}` : ''}`,
    collapse: false,
  });
}

// ------------------------------------------------------------ suggestions

function suggestionBar(model) {
  const counts = new Map();
  for (const { host } of model.suggestions) counts.set(host.name, (counts.get(host.name) || 0) + 1);
  const who = [...counts].sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0], undefined, { numeric: true })).map(([name, n]) => `${name} ×${n}`).join(' · ');
  const copy = fleetButton('Copy commands', 'Copy every suggested registration as a script, with a FLEET_HOST guard per host', event => copyWithFeedback(event.currentTarget, suggestionScript(model.suggestions)));
  const review = fleetButton('Review', 'Choose which suggested registrations to copy', () => openDrawer({ kind: 'suggestions' }, 'suggestions-review'), 'primary');
  review.dataset.key = 'suggestions-review';
  return el('div', { class: 'fleet-suggest-bar', role: 'region', 'aria-label': 'Suggested registrations' }, [
    glyph('suggest'),
    el('span', { class: 'fleet-suggest-lead', text: `${plural(model.suggestions.length, 'registration')} suggested` }),
    el('span', { class: 'fleet-suggest-who muted', text: who }),
    el('span', { class: 'fleet-suggest-actions' }, [copy, review]),
  ]);
}

// -------------------------------------------------------------- membership

function membership(model, ctx) {
  const counts = {
    all: model.rows.length,
    suggest: model.rows.filter(row => [...row.cells.values()].includes('suggest')).length,
    conflict: model.conflicts.length,
  };
  if (ui.filter !== 'all' && !counts[ui.filter]) ui.filter = 'all';
  const layout = ctx.narrow ? 'list' : ui.layout;
  const results = el('div', { class: 'fleet-membership-results' });
  const paint = () => results.replaceChildren(...membershipResults(model, ctx, layout));
  const search = el('input', { type: 'search', class: 'settings-input fleet-search', placeholder: 'Filter workspaces or hosts', 'aria-label': 'Filter workspaces or hosts', autocomplete: 'off', spellcheck: 'false' });
  search.value = ui.query;
  search.addEventListener('input', () => { ui.query = search.value; paint(); });
  const chip = (key, label) => {
    if (key !== 'all' && !counts[key]) return null;
    const button = el('button', { type: 'button', class: 'chip', 'aria-pressed': String(ui.filter === key) }, [label, el('span', { class: 'fleet-chip-count mono', text: String(counts[key]) })]);
    button.addEventListener('click', () => { ui.filter = key; ctx.rerender(); });
    return button;
  };
  const layoutButton = (key, label) => {
    const button = el('button', { type: 'button', 'aria-pressed': String(layout === key), text: label });
    button.addEventListener('click', () => { ui.layout = key; ctx.rerender(); });
    return button;
  };
  const toolbar = el('div', { class: 'fleet-toolbar' }, [
    search,
    el('div', { class: 'fleet-chips', role: 'group', 'aria-label': 'Show' }, [chip('all', 'All'), chip('suggest', 'Has suggestions'), chip('conflict', 'Conflicts')]),
    ctx.narrow ? null : el('div', { class: 'fleet-seg', role: 'group', 'aria-label': 'Layout' }, [layoutButton('grid', 'Grid'), layoutButton('list', 'List')]),
  ]);
  const present = new Set(model.rows.flatMap(row => [...row.cells.values()]));
  const legend = el('div', { class: 'fleet-legend', 'aria-label': 'Legend' }, LEGEND.filter(([state]) => present.has(state)).map(([state, label]) => el('span', {}, [glyph(state), label])));
  paint();
  const replicas = model.rows.reduce((n, row) => n + [...row.cells.values()].filter(cell => cell === 'replica').length, 0);
  const summary = [plural(model.rows.length, 'workspace'), plural(model.hosts.length, 'host'), replicas ? plural(replicas, 'replica') : null, model.conflicts.length ? plural(model.conflicts.length, 'conflict') : null].filter(Boolean).join(' · ');
  return fleetSection('Workspace membership', el('div', { class: 'fleet-membership' }, [toolbar, legend, results]), {
    help: 'Which hosts carry each workspace. Select a cell for readiness, the pull command and registration, a workspace for its hosts, or a host for its probe details.',
    summary, collapse: false,
  });
}

function filtered(model) {
  const query = ui.query.trim().toLowerCase();
  let rows = model.rows;
  let hosts = model.hosts;
  if (query) {
    const rowMatch = rows.filter(row => row.name.toLowerCase().includes(query));
    const hostMatch = hosts.filter(host => host.name.toLowerCase().includes(query));
    rows = rowMatch.length ? rowMatch : hostMatch.length ? rows : [];
    if (hostMatch.length) hosts = hostMatch;
  }
  if (ui.filter === 'suggest') rows = rows.filter(row => hosts.some(host => row.cells.get(host.machine_id) === 'suggest'));
  if (ui.filter === 'conflict') rows = rows.filter(row => row.conflict);
  hosts = [...hosts].sort((a, b) => hostFamily(a.name).localeCompare(hostFamily(b.name)) || byName(a, b));
  return { rows, hosts };
}

function membershipResults(model, ctx, layout) {
  const { rows, hosts } = filtered(model);
  if (!rows.length) {
    const text = !model.rows.length ? 'No workspaces reported.' : ui.query.trim() ? `No workspace or host matches "${ui.query.trim()}".` : 'No workspace matches this filter.';
    return [el('div', { class: 'card fleet-empty-card' }, [el('p', { class: 'fleet-empty', text })])];
  }
  return [layout === 'grid' ? grid(model, ctx, rows, hosts) : list(model, rows, hosts)];
}

function cellButton(row, host, state) {
  const key = `cell:${row.id}\u0000${host.machine_id}`;
  const button = el('button', { type: 'button', class: 'fleet-cell', 'aria-haspopup': 'dialog', 'aria-label': `${row.name} on ${host.name}: ${STATE_WORDS[state]}` }, [glyph(state)]);
  button.dataset.key = key;
  button.addEventListener('click', () => openDrawer({ kind: 'cell', workspaceId: row.id, machineId: host.machine_id }, key));
  return button;
}

function grid(model, ctx, rows, hosts) {
  // Up to FLEET_COMPACT_AFTER hosts the columns carry full names; past that
  // they group under their name family with the short suffix below it.
  const compact = hosts.length > FLEET_COMPACT_AFTER;
  const table = el('table', { class: `fleet-grid${compact ? ' compact' : ''}` });
  const availability = host => model.availability.get(host.machine_id);
  const famStart = index => index === 0 || hostFamily(hosts[index - 1].name) !== hostFamily(hosts[index].name);
  const hostClass = (host, index) => ['fleet-hostcol', famStart(index) ? 'famstart' : '', availability(host) === 'down' ? 'down' : '', availability(host) === 'offline' ? 'offline' : '', host.local ? 'local' : ''].filter(Boolean).join(' ');
  const head = [];
  if (compact) {
    const families = [];
    for (const host of hosts) {
      const name = hostFamily(host.name);
      if (families.at(-1)?.name === name) families.at(-1).n += 1;
      else families.push({ name, n: 1 });
    }
    head.push(el('tr', { class: 'fam' }, [
      el('th', { class: 'corner', rowspan: '2', scope: 'col', text: 'Workspace' }),
      ...families.map(({ name, n }) => el('th', { class: 'family', colspan: String(n), scope: 'colgroup', text: name })),
      el('th', { class: 'sum', rowspan: '2', scope: 'col', text: 'Hosts' }),
    ]));
  }
  const numbers = el('tr', { class: 'num' }, compact ? [] : [el('th', { class: 'corner', scope: 'col', text: 'Workspace' })]);
  hosts.forEach((host, index) => {
    const state = availability(host);
    const status = state === 'down' ? (host.local ? ', workspace list unreadable' : ', unreachable') : state === 'offline' ? ', marked offline' : state === 'pending' ? (host.discarded ? ', reading unavailable' : ', not yet probed') : host.local ? ', local' : '';
    const label = compact ? shortName(host.name) : host.name;
    // A marked-offline host says so in its header, so the mark is not color alone.
    const mark = state === 'offline' ? el('span', { class: 'fleet-hostoffline', 'aria-hidden': 'true', text: 'offline' }) : el('span', { class: 'fleet-hostdot', 'aria-hidden': 'true' });
    const button = el('button', { type: 'button', 'aria-haspopup': 'dialog', 'aria-label': `${host.name}${status}. Open host details` }, [
      el('span', { class: 'fleet-hostname', text: label }), mark,
    ]);
    // A shortened label reveals the full host name on hover, focus and touch.
    if (label !== host.name) button.dataset.full = host.name;
    button.dataset.key = `host:${host.machine_id}`;
    button.addEventListener('click', () => ctx.openHost(host.machine_id));
    numbers.append(el('th', { class: hostClass(host, index), scope: 'col', 'data-col': String(index) }, [button]));
  });
  if (!compact) numbers.append(el('th', { class: 'sum', scope: 'col', text: 'Hosts' }));
  head.push(numbers);
  table.append(el('thead', {}, head));
  const body = el('tbody');
  for (const row of rows) {
    const name = el('button', { type: 'button', 'aria-haspopup': 'dialog', 'aria-label': `${row.name}${row.conflict ? ', conflict' : ''}. Open workspace hosts`, text: row.name });
    name.dataset.key = `row:${row.id}`;
    name.addEventListener('click', () => openDrawer({ kind: 'workspace', workspaceId: row.id }, name.dataset.key));
    const tr = el('tr', {}, [el('th', { scope: 'row' }, [name, row.conflict ? el('span', { class: 'fleet-conflict-tag', 'aria-hidden': 'true', text: 'conflict' }) : null])]);
    hosts.forEach((host, index) => {
      const state = row.cells.get(host.machine_id);
      const td = el('td', { class: hostClass(host, index).replace('fleet-hostcol', 'fleet-cellcol'), 'data-col': String(index) });
      if (state === 'unknown') {
        const hidden = el('span', { class: 'visually-hidden', text: `${row.name} on ${host.name}: unknown` });
        // An unreachable column keeps its hatch; every other unknown cell shows the Unknown glyph.
        td.append(availability(host) === 'down' ? hidden : el('span', { class: 'fleet-cell-unknown' }, [glyph('unknown'), hidden]));
      } else td.append(cellButton(row, host, state));
      tr.append(td);
    });
    tr.append(el('td', { class: 'sum mono', text: String(row.carriers) }));
    body.append(tr);
  }
  table.append(body);
  const foot = el('tr', {}, [el('th', { scope: 'row', text: 'Workspaces' })]);
  hosts.forEach((host, index) => {
    const state = availability(host);
    const known = state !== 'down' && (answered(state) || Array.isArray(host.workspaces) && host.workspaces.length);
    const n = model.rows.filter(row => CARRIES.has(row.cells.get(host.machine_id))).length;
    foot.append(el('td', { class: hostClass(host, index).replace('fleet-hostcol', 'fleet-cellcol'), 'data-col': String(index), text: known ? String(n) : '?' }));
  });
  foot.append(el('td', { class: 'sum' }));
  table.append(el('tfoot', {}, [foot]));
  // Hovering a cell highlights its host column.
  table.addEventListener('mouseover', event => {
    const cell = event.target.closest('[data-col]');
    for (const node of table.querySelectorAll('.hl')) node.classList.remove('hl');
    if (cell) for (const node of table.querySelectorAll(`[data-col="${cell.dataset.col}"]`)) node.classList.add('hl');
  });
  table.addEventListener('mouseleave', () => { for (const node of table.querySelectorAll('.hl')) node.classList.remove('hl'); });
  return el('div', { class: 'card card-flush fleet-grid-wrap', tabindex: '0', role: 'region', 'aria-label': 'Workspace membership grid' }, [table]);
}

function list(model, rows, hosts) {
  const node = el('div', { class: 'card card-flush fleet-rows fleet-ws-rows', role: 'list' }, [
    el('div', { class: 'fleet-row-head', 'aria-hidden': 'true' }, [el('span', { text: 'Workspace' }), el('span', { text: 'Hosts' }), el('span', { class: 'fleet-num', text: 'Copies' })]),
  ]);
  for (const row of rows) {
    const chips = el('span', { class: 'fleet-hostchips' });
    for (const state of ['conflict', 'owner', 'replica', 'suggest']) {
      for (const host of hosts) {
        if (row.cells.get(host.machine_id) === state) chips.append(el('span', { 'aria-label': `${host.name}: ${STATE_WORDS[state]}` }, [glyph(state), host.name]));
      }
    }
    const unknown = hosts.filter(host => row.cells.get(host.machine_id) === 'unknown').length;
    if (unknown) chips.append(el('span', { class: 'muted' }, [glyph('unknown'), `${unknown} unknown`]));
    const button = el('button', { type: 'button', class: 'fleet-row', role: 'listitem', 'aria-haspopup': 'dialog' }, [
      el('span', { class: 'fleet-primary' }, [el('span', { text: row.name }), row.conflict ? el('span', { class: 'fleet-conflict-tag', text: 'conflict' }) : null]),
      chips,
      el('span', { class: 'mono muted fleet-num', text: String(row.carriers) }),
    ]);
    button.dataset.key = `row:${row.id}`;
    button.addEventListener('click', () => openDrawer({ kind: 'workspace', workspaceId: row.id }, button.dataset.key));
    node.append(button);
  }
  return node;
}

// ------------------------------------------------------------------ drawer

function openDrawer(next, opener) {
  drawer = { ...next, opener, fresh: true };
  if (next.kind === 'suggestions') {
    reviewChecked.clear();
    for (const item of latest?.model.suggestions || []) reviewChecked.add(suggestionKey(item));
  }
  if (next.kind === 'cell' && latest) {
    // The cell's state when opened; only a submitted registration keeps it
    // (see `cellDrawer`), so its result stays on screen once the cell changes.
    drawer.mode = latest.model.byId.get(next.workspaceId)?.cells.get(next.machineId) || null;
  }
  renderDrawer();
}

function closeDrawer(restoreFocus = true) {
  const opener = drawer?.opener;
  drawer = null;
  if (dialog?.open) dialog.close();
  dialog?.replaceChildren();
  if (restoreFocus && opener) document.querySelector(`[data-key="${CSS.escape(opener)}"]`)?.focus();
}

function renderDrawer() {
  if (!drawer) return;
  if (!latest) { closeDrawer(false); return; }
  const built = drawerContent(latest.model, latest.ctx);
  if (!built) { closeDrawer(false); return; }
  if (!dialog) {
    dialog = el('dialog', { class: 'fleet-dialog dialog-surface', id: 'fleet-membership-drawer', 'aria-labelledby': 'fleet-membership-drawer-title' });
    document.body.append(dialog);
    dialog.addEventListener('cancel', event => { event.preventDefault(); closeDrawer(); });
    // A click on the backdrop lands on the dialog itself.
    dialog.addEventListener('click', event => { if (event.target === dialog) closeDrawer(); });
  }
  const restore = captureFocus(dialog);
  const openDetails = new Set([...dialog.querySelectorAll('details[open]')].map(node => node.querySelector('summary')?.textContent));
  dialog.replaceChildren(
    el('header', { class: 'dialog-header' }, [
      el('h2', { id: 'fleet-membership-drawer-title', text: built.title }),
      built.tag,
      escCloseButton(`Close ${built.title} (Esc)`, { onClick: () => closeDrawer() }),
    ]),
    el('div', { class: 'fleet-dialog-body dialog-body' }, built.sections),
  );
  for (const detail of dialog.querySelectorAll('details')) detail.open = detail.open || openDetails.has(detail.querySelector('summary')?.textContent);
  const fresh = drawer.fresh;
  drawer.fresh = false;
  if (!dialog.open) dialog.showModal();
  // A newly opened view starts at its close button; a re-render keeps focus.
  if (fresh) dialog.querySelector('.esc-close')?.focus();
  else restore();
}

const drawerSection = (title, children, actions = null) => el('section', { class: 'fleet-dialog-section' }, [
  el('h3', {}, [el('span', { text: title }), actions ? el('span', { class: 'fleet-dialog-actions' }, actions) : null]),
  ...[].concat(children).filter(Boolean),
]);
const pill = (text, tone = null) => el('span', { class: 'pill', 'data-tone': tone, text });

function drawerContent(model, ctx) {
  if (drawer.kind === 'suggestions') return model.suggestions.length ? suggestionsDrawer(model) : null;
  const row = model.byId.get(drawer.workspaceId);
  if (!row) return null;
  if (drawer.kind === 'workspace') return workspaceDrawer(model, row);
  const host = model.hosts.find(item => item.machine_id === drawer.machineId);
  if (!host) return null;
  return cellDrawer(model, ctx, row, host);
}

function workspaceDrawer(model, row) {
  const order = { conflict: 0, owner: 1, replica: 2, suggest: 3, none: 4, unknown: 5 };
  const hosts = [...model.hosts].sort((a, b) => order[row.cells.get(a.machine_id)] - order[row.cells.get(b.machine_id)] || byName(a, b));
  const items = hosts.map(host => {
    const state = row.cells.get(host.machine_id);
    const open = state === 'unknown' ? el('span') : fleetButton('Open', `Open ${row.name} on ${host.name}`, () => openDrawer({ kind: 'cell', workspaceId: row.id, machineId: host.machine_id }, drawer?.opener));
    return el('div', { class: 'fleet-drawer-item' }, [glyph(state), el('span', { class: 'fleet-primary' }, [el('span', { text: host.name }), el('span', { class: 'muted', text: STATE_WORDS[state] })]), open]);
  });
  return {
    title: row.name,
    tag: row.conflict ? pill('conflict', 'warning') : null,
    sections: [
      drawerSection('Workspace', fleetFacts([
        ['Owner', row.owners.map(host => host.name).join(', ') || 'Unknown'],
        ['Base branch', row.source?.base_branch || 'Unknown'],
        ['Ship mode', row.source?.ship_mode || 'Unknown'],
        ['Copies', String(row.carriers)],
      ])),
      drawerSection('Hosts', el('div', { class: 'fleet-drawer-list' }, items)),
    ],
  };
}

function cellDrawer(model, ctx, row, host) {
  // A submitted registration keeps its form and result while the cell turns
  // into a replica; any other drawer follows the cell's current state, so an
  // obsolete command and form are withdrawn.
  const sent = (drawer.mode === 'suggest' || drawer.mode === 'none') ? submittedRegistration(host.machine_id, row.id) : null;
  const mode = sent ? drawer.mode : row.cells.get(host.machine_id);
  const member = row.members.get(host.machine_id);
  const title = `${row.name} · ${host.name}`;
  const ownerNames = row.owners.map(item => item.name).join(' and ');
  if (mode === 'owner' || mode === 'conflict') {
    const replicas = model.hosts.filter(item => row.members.get(item.machine_id)?.role === 'replica').map(item => item.name);
    const sections = [drawerSection('Owner', fleetFacts([
      ['Base branch', member?.base_branch || 'Unknown'],
      ['Ship mode', member?.ship_mode || 'Unknown'],
      ['Checkout', checkoutText(host.machine_id, row.id, ctx.rerender)],
      ['Replicas', replicas.join(', ') || 'None'],
    ]))];
    if (row.conflict) sections.unshift(drawerSection('Conflict', el('p', { text: `${ownerNames || 'More than one host'} claim to own ${row.name}. Fleet offers no registration and withholds the pull controls for this workspace until one owner remains.` })));
    return { title, tag: pill(mode === 'conflict' ? 'conflict' : 'owner', mode === 'conflict' ? 'warning' : 'accent'), sections };
  }
  if (mode === 'replica') {
    const owner = model.hosts.find(item => item.machine_id === member?.owner_machine_id);
    const sections = [];
    if (row.conflict) sections.push(drawerSection('Conflict', el('p', { text: 'Conflict: resolve the owner claim before starting a pull.' })));
    sections.push(drawerSection('Readiness', member
      ? replicaPanel(host, row.id, member.owner_machine_id, ctx.register, row.conflict, drawer.fresh)
      : el('p', { class: 'muted', text: `${host.name} no longer reports this replica.` })));
    return { title, tag: pill(`replica of ${owner?.name || member?.owner_machine_id || 'unknown'}`), sections };
  }
  if (mode === 'unknown') {
    const state = model.availability.get(host.machine_id);
    const text = state === 'offline' ? `${host.name} is marked offline and did not report this workspace.` : state === 'pending' ? (host.discarded ? `${host.name}'s reading is unavailable, so its membership is unknown.` : `${host.name} has not answered a probe yet.`) : `${host.name} ${host.local ? 'could not read its workspace list' : 'could not be reached'}, so its membership is unknown.`;
    return { title, tag: pill('unknown', 'unknown'), sections: [drawerSection('Unknown', [el('p', { text }), fleetButton('Open host', `Open ${host.name}'s probe details`, () => { closeDrawer(false); ctx.openHost(host.machine_id); })])] };
  }
  // An unregistered host: the command and the register form, unless a
  // conflict or missing owner details withhold both.
  // The retained form reports the submission's own progress and outcome. The
  // opening mode is only a prior roster observation, not its current status.
  if (sent) return { title, tag: null, sections: [drawerSection('Register here', registerForm(host, sent.owner, sent.source, row.id, ctx.register, drawer.fresh, row.conflict || !row.owner || !row.source, () => {}, renderDrawer))] };
  const tag = pill(mode === 'suggest' ? 'suggested' : 'not registered', mode === 'suggest' ? 'accent' : null);
  if (row.conflict) return { title, tag, sections: [drawerSection('Conflict', el('p', { text: `${ownerNames ? `${ownerNames} claim to own ${row.name}` : `A replica of ${row.name} names an owner that does not report it`}. Resolve the owner claim before registering another host.` }))] };
  if (!row.registrable) return { title, tag, sections: [drawerSection('Not registered', el('p', { text: 'Owner details unavailable.' }))] };
  const command = registerCommand(row);
  const copy = fleetButton('Copy', 'Copy the register command', event => copyWithFeedback(event.currentTarget, command));
  return {
    title, tag,
    sections: [
      drawerSection('Register from a terminal', [el('p', { text: `Run in the ${row.name} checkout on ${host.name}:` }), el('pre', { class: 'fleet-code', text: command })], [copy]),
      drawerSection('Register here', registerForm(host, row.owner, row.source, row.id, ctx.register, drawer.fresh, false, phase => { tag.style.display = phase === 'registering' || phase === 'done' ? 'none' : ''; }, renderDrawer)),
    ],
  };
}

function suggestionsDrawer(model) {
  const items = model.suggestions;
  const live = new Set(items.map(suggestionKey));
  for (const key of [...reviewChecked]) if (!live.has(key)) reviewChecked.delete(key);
  const selected = () => items.filter(item => reviewChecked.has(suggestionKey(item)));
  const copy = fleetButton('', 'Copy the selected registrations as a script, with a FLEET_HOST guard per host', event => copyWithFeedback(event.currentTarget, suggestionScript(selected())), 'primary');
  const sync = () => {
    const n = selected().length;
    copy.textContent = `Copy ${n} selected`;
    copy.setAttribute('aria-label', `Copy ${n} selected`);
    copy.disabled = !n;
  };
  const byHost = new Map();
  for (const item of items) {
    if (!byHost.has(item.host.machine_id)) byHost.set(item.host.machine_id, []);
    byHost.get(item.host.machine_id).push(item);
  }
  const groups = [...byHost.values()].sort((a, b) => b.length - a.length || byName(a[0].host, b[0].host)).map(group => {
    const host = group[0].host;
    const all = el('input', { type: 'checkbox', 'aria-label': `Select every suggestion on ${host.name}` });
    const boxes = [];
    const refresh = () => {
      const n = group.filter(item => reviewChecked.has(suggestionKey(item))).length;
      all.checked = n === group.length;
      all.indeterminate = n > 0 && n < group.length;
    };
    all.addEventListener('change', () => {
      for (const item of group) { if (all.checked) reviewChecked.add(suggestionKey(item)); else reviewChecked.delete(suggestionKey(item)); }
      for (const box of boxes) box.checked = all.checked;
      sync();
    });
    const rows = group.map(item => {
      const box = el('input', { type: 'checkbox', 'aria-label': `${item.row.name} on ${host.name}` });
      box.checked = reviewChecked.has(suggestionKey(item));
      box.addEventListener('change', () => { if (box.checked) reviewChecked.add(suggestionKey(item)); else reviewChecked.delete(suggestionKey(item)); refresh(); sync(); });
      boxes.push(box);
      const open = fleetButton('Open', `Open the register form for ${item.row.name} on ${host.name}`, () => openDrawer({ kind: 'cell', workspaceId: item.row.id, machineId: host.machine_id }, drawer?.opener));
      return el('div', { class: 'fleet-drawer-item' }, [box, el('span', { class: 'fleet-primary' }, [el('span', { text: item.row.name }), el('span', { class: 'muted', text: `replica of ${item.row.owner.name} · ${item.row.source.base_branch}` })]), open]);
    });
    refresh();
    return el('div', { class: 'fleet-drawer-group' }, [el('h4', {}, [all, el('span', { text: host.name }), el('span', { class: 'muted mono', text: String(group.length) })]), ...rows]);
  });
  sync();
  return {
    title: `${plural(items.length, 'registration')} suggested`,
    tag: null,
    sections: [
      drawerSection('By host', [el('p', { class: 'muted', text: 'Copy the script and run it on each host with FLEET_HOST set to that host\'s name; a host runs only its own block. A workspace whose checkout is unknown stays a comment. Or open a form to register from here.' }), ...groups], [copy]),
      el('details', { class: 'fleet-script' }, [el('summary', { text: 'Preview script' }), el('pre', { class: 'fleet-code', text: suggestionScript(items) })]),
    ],
  };
}
