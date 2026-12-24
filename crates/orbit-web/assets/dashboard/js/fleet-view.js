// Observe › Fleet presentation. Registry mutation and probe state stay in hosts.js.
import { copyWithFeedback, el, formatDateTime, pinnedInfoHint, relativeTime } from './common.js';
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
/// One Fleet section: a heading, an optional info hint and summary, then its
/// content. A list past seven rows shows six and folds the rest behind
/// "Show N more" unless `collapse` is false.
export function fleetSection(title, content, { help = null, summary = null, collapse = true } = {}) {
  let more = null;
  if (collapse && content.children.length > 7) {
    const rest = content.cloneNode(false);
    while (content.children.length > 6) rest.append(content.children[6]);
    more = el('details', { class: 'fleet-more' }, [el('summary', { text: `Show ${rest.children.length} more` }), rest]);
    more.open = expandedLists.has(title);
    more.addEventListener('toggle', () => { if (more.open) expandedLists.add(title); else expandedLists.delete(title); });
  }
  return el('section', { class: 'fleet-section' }, [
    el('header', { class: 'fleet-section-head' }, [el('h2', { text: title }), help ? pinnedInfoHint(help) : null, summary ? el('span', { class: 'fleet-section-summary muted', title: summary, text: summary }) : null]), content, more,
  ]);
}
const section = (title, content, help = null, summary = null) => fleetSection(title, content, { help, summary });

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

/// Past this many hosts the Hosts tab lists one dense row per host instead of
/// cards, and the membership grid groups its columns by name family.
export const FLEET_COMPACT_AFTER = 6;

function hostState(row, reading) {
  if (row.checking) return ['Checking', 'unknown'];
  if (row.reachable === false) return ['Unreachable', 'down'];
  if (row.reachable) return [row.error ? 'Answered' : reading?.resourcesError ? 'Last reached' : 'Online', 'ok'];
  return [row.discarded ? 'No reading' : 'Unprobed', 'unknown'];
}

function healthLine(row, reading, payload, loading, verdict) {
  if (row.checking) return 'Probe in progress';
  if (row.reachable === false) return 'Probe failed · inspect details';
  if (loading) return 'Reading telemetry…';
  if (!payload) return reading?.resourcesError || 'Telemetry unavailable';
  return `${payload.stale ? 'Stale' : 'Sampled'} ${verdict.age} · admission ${verdict.status}`;
}

/// The Hosts tab: one card per host, or past `FLEET_COMPACT_AFTER` hosts one
/// row per host with the same facts in one shared column grid, unreachable
/// hosts first.
export function fleetHosts(hosts, health, openHost) {
  const compact = hosts.length > FLEET_COMPACT_AFTER;
  const content = compact ? hostRows(hosts, health, openHost) : hostCards(hosts, health, openHost);
  const down = hosts.filter(row => !row.local && row.reachable === false).length;
  const summary = `${hosts.length} registered${down ? ` · ${down} unreachable` : ''}`;
  return fleetSection('Hosts', content, {
    help: 'Select a host for protocol, workspace, probe and registry details. I/O is Linux PSI full avg60; unavailable readings are never zero.',
    summary, collapse: false,
  });
}

function hostCards(hosts, health, openHost) {
  const grid = el('div', { class: 'fleet-host-grid' });
  // Divisors prevent an orphan card when the inventory has an odd size.
  grid.dataset.columns = hosts.length % 3 === 0 ? '3' : hosts.length % 2 === 0 ? '2' : '1';
  for (const row of hosts) {
    const reading = health.get(row.machine_id);
    const payload = row.reachable && !row.checking ? reading?.resources : null;
    const loading = readingPending(reading);
    const verdict = hostVerdict(payload);
    const [state, tone] = hostState(row, reading);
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
        el('span', { class: `fleet-state ${tone}`, text: state }),
      ]),
      el('div', { class: 'fleet-metrics' }, ['cpu', 'memory', 'disk', 'io'].map(resource => resourceMeter(payload, resource, row.host_os, loading))),
      fleetFacts([['Machine ID', row.machine_id], ['SSH', row.ssh || (row.local ? 'Local' : 'Unknown')], ['Prefix', row.task_prefix || 'Unknown'], ['Orbit', row.binary_version || 'Unknown']]),
      el('span', { class: `fleet-card-health${verdict.status === 'held' ? ' warn' : ''}`, text: healthLine(row, reading, payload, loading, verdict) }),
    );
    grid.append(card);
  }
  return grid;
}

function miniMeter(payload, resource, os, loading) {
  const reading = describeResource(payload, resource);
  const unknown = reading.value === '-';
  const label = resource === 'cpu' && !unknown && !reading.utilization ? 'Load' : { cpu: 'CPU', memory: 'Memory', disk: 'Disk', io: 'I/O' }[resource];
  const detail = loading ? 'Reading telemetry…' : resource === 'io' && unknown && os === 'macos' ? 'unavailable on macOS' : reading.detail;
  return el('span', { class: `fleet-mini ${resource === 'cpu' ? 'fleet-mini-cpu ' : ''}${reading.severity}`, 'aria-label': `${label}: ${unknown ? detail || 'unavailable' : reading.value + reading.suffix}` }, [
    el('span', { class: 'fleet-mini-label', 'aria-hidden': 'true', text: label }),
    el('span', { class: `fleet-track${unknown ? ' unknown' : ''}`, 'aria-hidden': 'true' }, [el('span', { style: { width: `${reading.fill}%` } })]),
    el('span', { class: 'mono', 'aria-hidden': 'true', text: unknown ? '—' : reading.value + reading.suffix }),
  ]);
}

function hostRows(hosts, health, openHost) {
  const list = el('div', { class: 'card card-flush fleet-rows fleet-host-rows', role: 'list' }, [
    el('div', { class: 'fleet-row-head', 'aria-hidden': 'true' }, ['Host', 'State', 'CPU', 'Mem', 'Disk', 'I/O', 'Orbit', 'Prefix'].map(text => el('span', { text }))),
  ]);
  const down = row => !row.local && row.reachable === false;
  const order = [...hosts].sort((a, b) => (down(b) - down(a)) || a.name.localeCompare(b.name, undefined, { numeric: true }));
  for (const row of order) {
    const reading = health.get(row.machine_id);
    const payload = row.reachable && !row.checking ? reading?.resources : null;
    const loading = readingPending(reading);
    const [state, tone] = hostState(row, reading);
    const telemetry = row.checking ? 'Probe in progress' : row.reachable === false ? 'Probe failed'
      : !row.reachable ? 'Telemetry unavailable' : loading ? 'Reading telemetry…' : !payload ? 'Telemetry unavailable' : null;
    const metrics = ['cpu', 'memory', 'disk', 'io'].map(resource => miniMeter(payload, resource, row.host_os, loading));
    const details = telemetry || metrics.map(metric => metric.getAttribute('aria-label')).join(', ');
    const button = el('button', { type: 'button', class: 'fleet-row', role: 'listitem', 'aria-haspopup': 'dialog', 'aria-label': `Inspect ${row.name}, ${state}, ${details}` });
    button.dataset.key = row.machine_id;
    button.addEventListener('click', () => openHost(row.machine_id));
    button.append(
      el('span', {}, [row.name, row.local ? el('span', { class: 'host-local', text: ' [local]' }) : null]),
      el('span', { class: `fleet-state ${tone}`, text: state }),
      ...(telemetry ? [el('span', { class: 'fleet-telemetry-state', text: telemetry })] : metrics),
      el('span', { class: 'mono muted fleet-host-meta', text: row.binary_version || '—' }),
      el('span', { class: 'mono muted fleet-host-meta', text: row.task_prefix || '—' }),
    );
    list.append(button);
  }
  return list;
}

/// The live owner and pull drains the settled host readings report, and
/// whether any reading is still pending.
export function fleetLiveDrains(hosts, health) {
  const items = [];
  let pending = false;
  for (const host of hosts) {
    const reading = health.get(host.machine_id);
    if (readingPending(reading)) { pending = true; continue; }
    if (reading.kind !== 'ready') continue;
    for (const row of reading.drains || []) {
      if (row.phase && row.phase !== 'idle') items.push({ host, row, drain: { phase: row.phase, mode: 'Owner drain', stopped: row.ownerStopped, run: row.runId, work: row.work } });
      if (row.pull) items.push({ host, row, drain: { phase: row.pullStopped ? 'Admissions stopped' : 'pulling', mode: 'Pull drain', stopped: row.pullStopped, run: row.pullRunId, work: row.pullWork } });
    }
  }
  return { items, pending };
}

export function fleetDrainSection(hosts, health, selectScope) {
  const list = el('div', { class: 'card card-flush fleet-work-list' });
  const { items, pending } = fleetLiveDrains(hosts, health);
  for (const { host, row, drain } of items) {
    const holds = (row.holds || []).filter(hold => hold !== 'admissions stopped');
    const button = fleetButton('', `Open ${row.name} on ${host.name} for work, drain controls and admission details`, () => selectScope(host.local ? null : host.name, row.id), 'fleet-work-row');
    button.append(
      el('span', { class: 'fleet-primary' }, [el('span', { text: row.name }), el('span', { class: 'muted', text: `${drain.mode}${drain.run ? ` · ${drain.run}` : ''}` })]),
      el('span', { text: host.name }),
      el('span', { class: `fleet-state ${drain.stopped || holds.length ? 'held' : drain.phase}`, text: drain.phase.replaceAll('_', ' ') }),
    );
    const detail = [drain.stopped && drain.phase !== 'Admissions stopped' ? 'admissions stopped' : null, ...holds, Number.isFinite(drain.work) ? `${drain.work} working` : null, row.topWait ? `Waiting: ${row.topWait.replaceAll('_', ' ')}` : null].filter(Boolean);
    if (detail.length) button.append(el('span', { class: 'fleet-work-detail', text: detail.join(' · ') }));
    list.append(button);
  }
  if (!list.childElementCount) list.append(el('p', { class: 'muted', text: pending ? 'Checking drains…' : 'No live drains.' }));
  // The list is its whole tab, so it shows in full: a held or stopped drain
  // must not fold out of view.
  return fleetSection('Drains', list, { summary: items.length ? `${items.length} live` : null, collapse: false });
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

const SVG = 'http://www.w3.org/2000/svg';

/// The code a phone scans for `qr`, `{size, path}` from the server: dark
/// modules on a light field in every theme, since scanners expect that.
function ticketCode(qr) {
  const svg = document.createElementNS(SVG, 'svg');
  svg.setAttribute('viewBox', `0 0 ${qr.size} ${qr.size}`);
  svg.setAttribute('class', 'fleet-enrol-code');
  svg.setAttribute('role', 'img');
  svg.setAttribute('aria-label', 'Code to scan for the ticket URL');
  svg.setAttribute('shape-rendering', 'crispEdges');
  const field = document.createElementNS(SVG, 'rect');
  field.setAttribute('width', String(qr.size));
  field.setAttribute('height', String(qr.size));
  field.setAttribute('fill', '#fff');
  const modules = document.createElementNS(SVG, 'path');
  modules.setAttribute('d', qr.path);
  modules.setAttribute('fill', '#000');
  svg.append(field, modules);
  return svg;
}

/// "Add a browser": a ticket another browser, such as a phone, opens or scans
/// to enrol on `hostName`. `enrol` is `{enrolled, ticket, add, dismiss}`:
/// whether this browser holds a press token, and the last ticket request as
/// `{pending}`, `{error}` or `{payload, at}` for this host, or null.
function addBrowserSection(hostName, enrol) {
  const help = `A ticket enrols one more browser to press on ${hostName}. Open the URL in it, or scan the code with a phone, within five minutes. It works once.`;
  const card = el('div', { class: 'card fleet-remote-card' });
  if (!enrol.enrolled) {
    card.append(el('p', { class: 'muted', text: 'This browser is not enrolled, or its enrolment has expired (it lasts eight hours), so it cannot write here or add another. Run orbit web open on the host that serves this dashboard.' }));
    return fleetSection('Add a browser', card, { help });
  }
  const ticket = enrol.ticket;
  const payload = ticket?.payload;
  if (!payload) {
    if (ticket?.error) card.append(el('p', { class: 'fleet-remote-warning', text: ticket.error }));
    const add = fleetButton(ticket?.pending ? 'Minting…' : 'Add a browser', null, enrol.add);
    add.disabled = Boolean(ticket?.pending);
    card.append(el('div', { class: 'fleet-enrol-actions' }, [add]));
    return fleetSection('Add a browser', card, { help });
  }
  const expires = new Date(ticket.at + payload.expires_in_seconds * 1000);
  const expired = Date.now() >= expires.getTime();
  const url = el('code', { class: 'mono fleet-enrol-url', text: payload.url });
  const copy = fleetButton('Copy URL', null, () => copyWithFeedback(copy, payload.url));
  const notes = [
    el('p', { class: expired ? 'fleet-remote-warning' : 'muted', text: expired ? 'Expired. Mint a new ticket.' : `Works once, until ${formatDateTime(expires.toISOString())}.` }),
  ];
  if (!payload.trusted_host) {
    notes.push(el('p', { class: 'fleet-remote-warning', text: `${hostName} has no trusted host name, so this URL opens only on ${hostName} itself. For a phone, set machine.web.trusted_hosts there.` }));
  }
  card.append(el('div', { class: 'fleet-enrol' }, [
    expired ? null : ticketCode(payload.qr),
    el('div', { class: 'fleet-enrol-detail' }, [
      url,
      ...notes,
      el('div', { class: 'fleet-enrol-actions' }, [
        expired ? null : copy,
        fleetButton('New ticket', null, enrol.add),
        fleetButton('Done', null, enrol.dismiss),
      ]),
    ]),
  ]));
  return fleetSection('Add a browser', card, { help });
}

/// Observe › Fleet › Remote access for the selected host: the trusted-host
/// policy, the Tailscale Serve check and what came through since start, then
/// "Add a browser" when `enrol` is given (an operator dashboard).
/// `reading` is `{payload}` or `{error}`; null while the first read is out.
export function fleetRemoteAccessSections(reading, hostName, enrol = null) {
  const sections = remoteAccessSections(reading, hostName);
  if (enrol) sections.splice(1, 0, addBrowserSection(hostName, enrol));
  return sections;
}

function remoteAccessSections(reading, hostName) {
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
  const pair = [];
  pair.push(section('Remote connections', list,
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
  pair.push(section('Remote refusals', refused,
    'Requests to a trusted host that were refused, by reason, over the last 24 h. Only an unlisted login keeps the login attempted.',
    `${body.refusals?.total ?? 0} in ${body.refusals?.window_hours ?? 24} h`));
  nodes.push(el('div', { class: 'fleet-pair' }, pair));
  return nodes;
}
