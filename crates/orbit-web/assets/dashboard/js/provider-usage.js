// Provider usage in the top bar: the selected host's readings, one compact chip
// per provider login. A chip opens a dialog with the detail the old title
// tooltip held: every window with its gate and reset, the weekly pressure and
// the crews held back. Hover previews it, focus or click opens it and a click
// or the Pin button keeps it open. The readings ride the host resource poll
// (`provider_limits` and `provider_pressures` in its payload), so they follow
// the selected host and pause with it in a hidden tab.
import { resourcePillTone, el, escCloseButton, formatDateTime, pinnedInfoHint } from './common.js';

const DIALOG_ID = 'provider-usage-dialog';
// One dialog lists every provider; it opens from the `+N more` chip and, on
// narrow bars, from the single summary chip.
const ALL_KEY = '*';
// Beyond this many providers the rest fold into one `+N more` chip.
const MAX_CHIPS = 3;
// A reading within this many points of its limit reads as near it.
const NEAR_POINTS = 10;
// Hover opens after this intent delay, and a pointer that leaves has this long
// to reach the dialog before it closes.
const HOVER_DELAY_MS = 150;
const GRACE_MS = 220;
const DIALOG_WIDTH = 420;

const WINDOW_NAMES = { five_hour: '5-hour', seven_day: '7-day' };
// Shorter windows read first when two are equally used; others keep API order.
const WINDOW_ORDER = { five_hour: 0, seven_day: 1 };
const RANK = { critical: 3, elevated: 2, ok: 1, unknown: 0 };

// What the host's pressure means, from the admission contract: a higher value
// means the weekly allowance expires sooner unused. The number is always shown;
// it changes scheduling only under the opt-in `usage_pressure` crew selection
// and even then it never holds work back.
const PRESSURE_EXPLAINED = 'Above ×1 this provider\'s weekly allowance would expire unused sooner; below ×1 later; at ×1 or with no weekly reading it is neutral. The value is shown for information. It affects scheduling only when workflow.crew_selection is "usage_pressure": then crew pool draws weight higher-pressure crews more, and pull offers tied on priority favor tasks whose pool holds the highest-pressure crew. Under the default static policy, scheduling ignores it. It never holds any work back.';

/// A window id as words: `five_hour` reads `5-hour`, `seven_day_opus` under
/// scope `opus` reads `7-day`, `gemini-argon-wtu-weekly` under scope `argon`
/// reads `gemini · wtu · weekly`. The scope is named by the row, not here.
function windowName(window, scope = '') {
  if (window == null || window === '') return 'usage';
  const id = String(window);
  const base = scope && id.endsWith(`_${scope}`) ? id.slice(0, -scope.length - 1) : id;
  if (base in WINDOW_NAMES) return WINDOW_NAMES[base];
  const words = base.split('-').filter(part => part && part !== scope).map(part => part.replace(/_/g, ' '));
  return words.length ? words.join(' · ') : base.replace(/_/g, ' ');
}

/// A reading is stale when its gate deadline has passed or it was observed
/// on an earlier UTC date. The payload's `stale` wins; an older payload with
/// only `observed_at` uses that UTC date, so same-day readings read as today.
/// `label` is `today` or `Nm|h|d old`.
export function providerReadingAge(reading, now = Date.now()) {
  const observed = reading?.observed_at ? new Date(reading.observed_at) : null;
  const valid = observed && !Number.isNaN(observed.getTime());
  let stale = reading?.stale === true;
  if (reading?.stale !== true && reading?.stale !== false && valid) {
    stale = observed.toISOString().slice(0, 10) < new Date(now).toISOString().slice(0, 10);
  }
  if (!stale) return { label: 'today', stale: false };
  // `Number(null)` is 0: only a real number of seconds counts as an age.
  const ageSeconds = typeof reading?.age_seconds === 'number' ? reading.age_seconds : NaN;
  const seconds = Number.isFinite(ageSeconds)
    ? Math.max(0, Math.floor(ageSeconds))
    : valid ? Math.max(0, Math.floor((now - observed.getTime()) / 1000)) : 0;
  const minutes = Math.floor(seconds / 60);
  const hours = Math.floor(seconds / 3600);
  const amount = minutes < 60 ? `${seconds > 0 && minutes === 0 ? 1 : minutes}m`
    : hours < 48 ? `${hours}h`
    : `${Math.floor(hours / 24)}d`;
  return { label: `${amount} old`, stale: true };
}

function validDate(iso) {
  const at = iso ? new Date(iso) : null;
  return at && !Number.isNaN(at.getTime()) ? at : null;
}

function spanText(seconds) {
  const minutes = Math.floor(seconds / 60);
  const hours = Math.floor(seconds / 3600);
  if (minutes < 1) return 'under a minute';
  if (minutes < 60) return `${minutes}m`;
  if (hours < 24) return `${hours}h`;
  return `${Math.floor(hours / 24)}d ${hours % 24}h`;
}

/// "in 6h" on the dashboard clock; "" for no time. The absolute time stays in
/// the node's title, never inline (STD-07: show each thing once). The direction
/// follows the millisecond delta (not the rounded seconds), so the `in`/`ago`
/// suffix always agrees with the `resets`/`reset` verb callers print with it.
function relativeWhen(iso, now) {
  const at = validDate(iso);
  if (!at) return '';
  const ms = at.getTime() - now;
  const span = spanText(Math.abs(Math.round(ms / 1000)));
  return ms >= 0 ? `in ${span}` : `${span} ago`;
}

/// How one reading reads in the bar and its dialog. `severity` is `critical`
/// at or over the limit (or exhausted or gated), `elevated` within ten points
/// of it, `ok` below that and `unknown` when the provider reported no usage. A
/// provider whose gate is off has no limit to compare to, so 100% is its
/// limit; it stays marked `gatingOff` because nothing is held back on it. A
/// scoped window (a model family) is named by its scope, with the window as
/// its sublabel.
export function describeProviderReading(reading, now = Date.now()) {
  const age = providerReadingAge(reading, now);
  const gatingOff = reading.threshold === 'off';
  const limit = typeof reading.threshold === 'number' ? reading.threshold : 100;
  const gate = typeof reading.threshold === 'number' && reading.gating !== false ? reading.threshold : null;
  const used = Number.isFinite(reading.used_percent) ? reading.used_percent : null;
  const exhausted = reading.exhausted === true;
  const gated = reading.gated === true;
  const severity = gated || exhausted || (used != null && used >= limit) ? 'critical'
    : used == null ? 'unknown'
    : used >= limit - NEAR_POINTS ? 'elevated'
    : 'ok';
  const account = reading.account ? `${reading.provider}/${reading.account}` : reading.provider;
  const scope = reading.scope || '';
  const sub = windowName(reading.window, scope);
  const value = used != null ? `${Math.round(used)}%` : exhausted ? 'full' : '-';
  return {
    provider: `${account}${scope ? ` ${scope}` : ''}`, account, scope,
    name: scope || sub, sub: scope ? sub : '', label: scope ? `${scope} · ${sub}` : sub,
    order: WINDOW_ORDER[reading.window] ?? 2, used, value,
    fill: used != null ? Math.max(0, Math.min(100, used)) : exhausted ? 100 : 0,
    severity, stale: age.stale, ageLabel: age.label, gatingOff, gating: reading.gating !== false,
    noGate: gatingOff || reading.gating === false,
    gate, limit, gated, crews: Array.isArray(reading.crews) ? reading.crews : [],
    until: reading.until || null, observedAt: reading.observed_at || null,
    resetsAt: reading.resets_at || null, partial: reading.partial === true,
  };
}

// Values are supplied by the host read model; no pressure arithmetic runs here.
function pressureValue(pressure) {
  const value = pressure.pressure;
  return `×${value === 0 || (value >= 0.01 && value < 10000) ? Number(value.toFixed(2)) : value}`;
}

const accountLabel = pressure => pressure.account ? `${pressure.provider}/${pressure.account}` : pressure.provider;

const sharesDefaultLogin = pressure => pressure?.shares_default_login === true;

/// Readings grouped by account when pressure is available, otherwise by
/// provider and scope for older hosts. A group's headline reading is chosen
/// from fresh and still-gated readings when any reading is fresh (else all
/// readings), since a gate holds crews back however old its observation is,
/// and from gating windows within those when any exist (else all in that
/// pool), taking the worst severity (then fresh, then the more used window). A
/// group is stale or gating off only when every one of its readings is; each
/// older window still flags itself as `old` in the detail dialog. The host
/// marks per-model crews of one shared credential with `shares_default_login`;
/// only those readings and pressures fold into the provider's row. Any other
/// account with no reading is its own row (`no usage reported`), even when
/// that provider already has one, and a row never takes a pressure from a
/// different account than the readings it shows.
function providerGroups(described, pressures) {
  const sharing = new Set((pressures || []).filter(sharesDefaultLogin).map(accountLabel));
  const groups = new Map();
  const ensure = key => { if (!groups.has(key)) groups.set(key, []); };
  for (const item of described) {
    const key = pressures && sharing.has(item.account) ? item.account.split('/')[0] : (pressures ? item.account : item.provider);
    ensure(key);
    groups.get(key).push(item);
  }
  if (pressures) {
    for (const pressure of pressures) {
      const label = accountLabel(pressure);
      if (groups.has(label)) continue;
      if (sharesDefaultLogin(pressure)) {
        ensure(pressure.provider);
        continue;
      }
      // A bare pressure belongs to the provider row when that row exists.
      // An unflagged account is its own row, never folded into another login.
      if (!pressure.account && groups.has(pressure.provider)) continue;
      ensure(label);
    }
  }
  const byUsage = (a, b) => (b.used ?? -1) - (a.used ?? -1) || a.order - b.order;
  const byHeadlineOrder = (a, b) =>
    Number(a.stale) - Number(b.stale)
    || Number(!a.gating) - Number(!b.gating)
    || byUsage(a, b);
  return [...groups].map(([provider, items]) => {
    items.sort(byHeadlineOrder);
    const current = items.some(item => !item.stale)
      ? items.filter(item => !item.stale || item.gated) : items;
    const gating = current.filter(item => item.gating);
    const headlinePool = gating.length ? gating : current;
    const worst = headlinePool.reduce((a, b) => RANK[b.severity] > RANK[a.severity] ? b : a, headlinePool[0] || null);
    return {
      provider, items, worst,
      pressure: pressureFor(provider, pressures),
      severity: worst?.severity || 'unknown',
      stale: items.length > 0 && items.every(item => item.stale),
      gatingOff: items.length > 0 && items.every(item => item.gatingOff),
    };
  }).sort((a, b) => RANK[b.severity] - RANK[a.severity]);
}

/// The pressure of the login `provider` names. A bare row prefers the
/// account-null pressure, then a `shares_default_login` pressure of that
/// provider. An account row uses only its own unflagged pressure.
function pressureFor(provider, pressures) {
  if (!pressures) return null;
  if (!provider.includes('/')) {
    return pressures.find(value => value.provider === provider && !value.account)
      || pressures.find(value => value.provider === provider && sharesDefaultLogin(value))
      || null;
  }
  const own = pressures.find(value => accountLabel(value) === provider);
  return own && !sharesDefaultLogin(own) ? own : null;
}

function latestTimestamp(values) {
  let best = null;
  let bestMs = -Infinity;
  for (const value of values) {
    const at = validDate(value);
    if (at && at.getTime() > bestMs) {
      bestMs = at.getTime();
      best = { iso: value, at };
    }
  }
  return best;
}

function pillFor(group) {
  const gated = group.items.filter(item => item.gated);
  if (group.items.length === 0) return { tone: 'unknown', text: 'no usage reported' };
  if (gated.length) {
    const until = latestTimestamp(gated.map(item => item.until))?.iso;
    const base = until ? `gated until ${formatDateTime(until)}` : 'gated';
    // A reading can be stale by date while its gate is still active; keep the
    // active gate visible with the age label.
    if (group.stale) return { tone: 'critical', text: `${base} · ${(group.worst || group.items[0]).ageLabel}` };
    return { tone: 'critical', text: base };
  }
  if (group.stale) return { tone: 'stale', text: `stale · ${(group.worst || group.items[0]).ageLabel}` };
  if (group.gatingOff) return { tone: 'off', text: 'gating off' };
  return {
    tone: group.severity,
    text: group.severity === 'critical' ? 'at limit' : group.severity === 'elevated' ? 'near limit'
      : group.severity === 'ok' ? 'within limits' : 'no usage reported',
  };
}

/// "observed 5m ago"; the absolute time stays in the node's title. "" (with
/// no title) when the group holds no readings.
function observedText(group, now) {
  const latest = latestTimestamp(group.items.map(item => item.observedAt));
  if (!latest) return group.items.length ? { text: 'observed at an unknown time', title: '' } : { text: '', title: '' };
  return {
    text: `observed ${spanText(Math.max(0, (now - latest.at.getTime()) / 1000))} ago`,
    title: formatDateTime(latest.iso),
  };
}

function pressureModel(pressure, now) {
  if (!pressure) return null;
  const window = pressure.pressure_window;
  const resetsAt = validDate(window?.resets_at);
  const resets = resetsAt ? relativeWhen(window.resets_at, now) : '';
  const verb = resetsAt && resetsAt.getTime() < now ? 'reset' : 'resets';
  const staticParts = window
    ? [`${windowName(window.window || 'weekly', window.scope || '')}${window.scope ? ` · ${window.scope}` : ''}`,
      Number.isFinite(window.used_percent) ? `${Math.round(window.used_percent)}% used` : ''].filter(Boolean)
    : [];
  const basis = window
    ? [...staticParts, resets ? `${verb} ${resets}` : ''].filter(Boolean).join(' · ')
    : 'No live weekly usage, so this reads neutral.';
  return {
    value: pressureValue(pressure),
    basis,
    basisTitle: resetsAt ? formatDateTime(window.resets_at) : '',
    memoKey: window ? `${staticParts.join(' · ')}|${window.resets_at || ''}` : 'none',
  };
}

function rowModel(item, now) {
  const at = validDate(item.resetsAt);
  const relative = at ? relativeWhen(item.resetsAt, now) : '';
  // The verb uses the same millisecond delta as `relativeWhen`, so a reset a
  // fraction of a second in the past reads `reset … ago`, never `reset in …`.
  return {
    name: item.name, sub: item.sub, value: item.value, fill: item.fill, gate: item.gate, severity: item.severity,
    reset: relative ? `${at.getTime() < now ? 'reset' : 'resets'} ${relative}` : '',
    resetTitle: at ? formatDateTime(item.resetsAt) : '',
    gateText: item.noGate ? 'no gate' : `gate at ${item.limit}%`,
    flags: [item.stale ? 'old' : '', item.gated ? 'gated' : '', item.partial ? 'partial' : ''].filter(Boolean),
    stale: item.stale,
  };
}

/// Everything the bar and the dialogs print, as plain data: the memo that
/// keeps a poll with nothing new from rebuilding the chips under the pointer.
function groupModel(group, now) {
  const worst = group.worst;
  const pill = pillFor(group);
  const held = [...new Set(group.items.filter(item => item.gated).flatMap(item => item.crews))];
  const pressure = pressureModel(group.pressure, now);
  const flag = group.stale ? 'old' : group.gatingOff ? 'no gate' : '';
  const value = worst?.value ?? '-';
  return {
    key: group.provider, title: group.provider, label: `${group.provider} usage`, pill,
    observed: observedText(group, now), pressure, held, rows: group.items.map(item => rowModel(item, now)),
    chip: {
      name: group.provider, value, fill: worst?.fill ?? 0, severity: group.severity, stale: group.stale,
      gatingOff: group.gatingOff, flag, pressure: pressure?.value || '',
      window: worst?.label || '',
      aria: `${group.provider}: ${value} used${worst ? ` in the ${worst.label} window` : ''}${pressure ? `, weekly pressure ${pressure.value}` : ''}${flag ? `, ${flag === 'old' ? 'stale' : 'no gate'}` : ''}`,
    },
  };
}

function allModel(models) {
  return {
    key: ALL_KEY, title: 'Provider usage', label: 'Provider usage, every provider',
    count: `${models.length} provider${models.length === 1 ? '' : 's'}`,
    rows: models.map(model => ({
      name: model.title, value: model.chip.value, fill: model.chip.fill, severity: model.chip.severity,
      window: model.chip.window, flag: model.chip.flag, stale: model.chip.stale, pressure: model.chip.pressure,
    })),
  };
}

function usageSignature(models, everyone) {
  // Exclude relative wall-clock strings ("observed Nm ago", reset countdowns,
  // stale age labels) so unchanged polls leave chips and open dialogs alone.
  return JSON.stringify([
    models.map(model => ({
      key: model.key,
      title: model.title,
      label: model.label,
      pillTone: model.pill.tone,
      pillText: model.chip.stale ? model.pill.text.replace(/(?: · |^stale · )\d+[mhd] old$/, '') : model.pill.text,
      observedAt: model.observed.title,
      observedText: model.observed.title ? null : model.observed.text,
      pressure: model.pressure ? { value: model.pressure.value, key: model.pressure.memoKey } : null,
      held: model.held,
      rows: model.rows.map(({ reset: _reset, ...rest }) => rest),
      chip: model.chip,
    })),
    everyone,
  ]);
}

// ---- Bar chips ------------------------------------------------------------

const withStyle = (node, style) => { node.setAttribute('style', style); return node; };
const flagNode = flag => flag ? [el('span', { class: 'provider-usage-flag', text: flag })] : [];
const on = (node, type, handler) => node?.addEventListener?.(type, handler);

function setHidden(node, hidden) {
  if (hidden) node.setAttribute('hidden', '');
  else node.removeAttribute('hidden');
  node.hidden = hidden;
}

const chipClasses = (chip, kind) => `host-resource provider-usage ${kind} ${chip.severity}${chip.stale ? ' stale' : ''}${chip.gatingOff ? ' gating-off' : ''}`;

// The open dialog. `views` maps a key to its model, `chips` a key to the
// buttons that open it (a provider's own chip; the `+N more` and summary chips
// share the all-providers key).
const ui = {
  key: null, pinned: false, anchor: null, host: null, signature: '', views: new Map(), chips: new Map(),
  pointerInside: false, openTimer: null, closeTimer: null, suppressFocus: false, bound: false, closeButton: null, pinButton: null,
  pressureHint: null, focusedChip: null,
};

function dialogNode() {
  let node = document.getElementById(DIALOG_ID);
  if (!node) {
    node = el('div', { id: DIALOG_ID, class: 'usage-dialog dialog-surface', role: 'dialog' });
    setHidden(node, true);
    document.body?.append(node);
  }
  return node;
}

function usageButton(className, key, label, children) {
  const node = el('button', {
    class: className, type: 'button', 'aria-label': label,
    'aria-haspopup': 'dialog', 'aria-controls': DIALOG_ID,
  }, children);
  node.setAttribute('aria-expanded', 'false');
  node.dataset.usageKey = key;
  if (!ui.chips.has(key)) ui.chips.set(key, []);
  ui.chips.get(key).push(node);
  bindChip(node, key);
  return node;
}

function chipBody(chip, extra = []) {
  return [
    el('span', { class: 'k', text: chip.name }),
    el('span', { class: 'v', text: chip.value }),
    el('span', { class: 'provider-usage-meter', 'aria-hidden': 'true' }, [
      withStyle(el('span', { class: 'provider-usage-meter-fill' }), `width: ${chip.fill}%`),
    ]),
    ...(chip.pressure ? [el('span', { class: 'provider-usage-pressure', text: chip.pressure })] : []),
    ...flagNode(chip.flag),
    ...extra,
  ];
}

// ---- Dialog content -------------------------------------------------------

function meter(fill, gate) {
  return el('span', { class: 'usage-meter', 'aria-hidden': 'true' }, [
    withStyle(el('span', { class: 'usage-meter-fill' }), `width: ${fill}%`),
    ...(gate != null ? [withStyle(el('span', { class: 'usage-meter-tick' }), `left: ${Math.max(0, Math.min(100, gate))}%`)] : []),
  ]);
}

function windowRow(row) {
  return el('div', { class: `usage-row ${row.severity}${row.stale ? ' stale' : ''}`, role: 'listitem' }, [
    el('div', { class: 'usage-row-head' }, [
      el('span', { class: 'usage-row-name', text: row.name }),
      ...(row.sub ? [el('span', { class: 'usage-row-sub', text: row.sub })] : []),
      ...row.flags.map(flag => el('span', { class: 'provider-usage-flag', text: flag })),
      el('span', { class: 'usage-row-value', text: row.value }),
    ]),
    meter(row.fill, row.gate),
    el('div', { class: 'usage-row-foot' }, [
      el('span', { class: 'usage-row-reset', text: row.reset, title: row.resetTitle || null }),
      el('span', { class: 'usage-row-gate', text: row.gateText }),
    ]),
  ]);
}

function providerRow(row) {
  return el('div', { class: `usage-row usage-row-provider ${row.severity}${row.stale ? ' stale' : ''}`, role: 'listitem' }, [
    el('div', { class: 'usage-row-head' }, [
      el('span', { class: 'usage-row-name', text: row.name }),
      ...flagNode(row.flag),
      el('span', { class: 'usage-row-value', text: row.value }),
    ]),
    meter(row.fill, null),
    el('div', { class: 'usage-row-foot' }, [
      el('span', { class: 'usage-row-reset', text: row.window }),
      ...(row.pressure ? [el('span', { class: 'usage-row-gate', text: `pressure ${row.pressure}` })] : []),
    ]),
  ]);
}

function pinButton() {
  const button = el('button', { class: 'usage-pin', type: 'button', 'aria-pressed': ui.pinned ? 'true' : 'false', text: ui.pinned ? 'Unpin' : 'Pin open' });
  on(button, 'click', () => {
    ui.pinned = !ui.pinned;
    button.textContent = ui.pinned ? 'Unpin' : 'Pin open';
    button.setAttribute('aria-pressed', ui.pinned ? 'true' : 'false');
    if (!ui.pinned && !ui.pointerInside) scheduleClose();
  });
  ui.pinButton = button;
  return button;
}

// The weekly-pressure explainer as hover help on the section heading: the
// dialog scrolls and clips, so this is a viewport-pinned hint (not an inline
// paragraph), focusable like every info hint. `preserveAction` keeps the
// dialog's own Escape handling while the hint has focus.
function pressureExplainer() {
  const hint = pinnedInfoHint(PRESSURE_EXPLAINED, { preserveAction: true });
  hint.classList.add('usage-pressure-hint');
  return hint;
}

function providerDialog(view) {
  return [
    el('div', { class: 'usage-head dialog-header' }, [
      el('h2', { text: view.title }),
      el('span', { class: 'pill', 'data-tone': resourcePillTone(view.pill.tone), text: view.pill.text }),
      ...(view.observed.text ? [el('span', { class: 'usage-observed', text: view.observed.text, title: view.observed.title || null })] : []),
    ]),
    ...(view.pressure ? [el('section', { class: 'usage-section usage-pressure' }, [
      el('div', { class: 'usage-section-head' }, [
        el('h3', { class: 'usage-section-title', text: 'Weekly pressure' }, [pressureExplainer()]),
        el('span', { class: 'usage-pressure-value', text: view.pressure.value }),
      ]),
      el('p', { class: 'usage-note usage-basis', text: view.pressure.basis, title: view.pressure.basisTitle || null }),
    ])] : []),
    el('section', { class: 'usage-section' }, [
      el('h3', { class: 'usage-section-title', text: 'Windows' }),
      el('div', { class: 'usage-rows', role: 'list' },
        view.rows.length ? view.rows.map(windowRow) : [el('p', { class: 'usage-note', text: 'No usage windows reported.' })]),
    ]),
    el('div', { class: 'usage-foot dialog-actions' }, [
      el('span', { class: 'usage-foot-text', text: view.held.length ? `Held back: ${view.held.join(', ')}` : 'No crews held back' }),
      pinButton(),
    ]),
  ];
}

function allDialog(view) {
  return [
    el('div', { class: 'usage-head dialog-header' }, [
      el('h2', { text: view.title }),
      el('span', { class: 'usage-observed', text: view.count }),
    ]),
    el('section', { class: 'usage-section' }, [
      el('div', { class: 'usage-rows', role: 'list' }, view.rows.map(providerRow)),
    ]),
    el('div', { class: 'usage-foot dialog-actions' }, [
      el('span', { class: 'usage-foot-text', text: 'Worst first' }),
      pinButton(),
    ]),
  ];
}

// ---- Open and close -------------------------------------------------------

function clearTimers() {
  clearTimeout(ui.openTimer);
  clearTimeout(ui.closeTimer);
  ui.openTimer = null;
  ui.closeTimer = null;
}

/// The button that opens `key` and is on screen: the item chip at 1900px and
/// wider, the summary chip below it.
function visibleChip(key) {
  const nodes = ui.chips.get(key) || [];
  return nodes.find(node => typeof node.getClientRects !== 'function' || node.getClientRects().length) || null;
}

function syncExpanded() {
  for (const [key, nodes] of ui.chips) {
    for (const node of nodes) node.setAttribute('aria-expanded', key === ui.key && node === ui.anchor ? 'true' : 'false');
  }
}

function placeDialog() {
  const dialog = dialogNode();
  const anchor = ui.anchor;
  if (!ui.key || !anchor || typeof anchor.getBoundingClientRect !== 'function') return;
  const box = anchor.getBoundingClientRect();
  const width = Math.min(DIALOG_WIDTH, window.innerWidth - 16);
  const left = Math.max(8, Math.min(box.right - width, window.innerWidth - width - 8));
  const top = Math.round(box.bottom + 4);
  dialog.setAttribute('style', `width: ${width}px; left: ${Math.round(left)}px; top: ${top}px; max-height: ${Math.max(160, Math.round(window.innerHeight - top - 12))}px`);
}

function fillDialog() {
  const view = ui.views.get(ui.key);
  const dialog = dialogNode();
  dialog.setAttribute('role', 'dialog');
  dialog.setAttribute('aria-label', view.label);
  dialog.className = `usage-dialog dialog-surface ${view.key === ALL_KEY ? 'usage-dialog-all' : 'usage-dialog-provider'}`;
  const [header, ...rest] = view.key === ALL_KEY ? allDialog(view) : providerDialog(view);
  const actions = rest.pop();
  ui.closeButton = escCloseButton('Close usage (Esc)', { onClick: () => closeUsage({ restoreFocus: true }) });
  header.append(ui.closeButton);
  dialog.replaceChildren(header, el('div', { class: 'dialog-body' }, rest), actions);
  ui.pressureHint = dialog.querySelector('.usage-pressure-hint');
}

function closeUsage({ restoreFocus = false } = {}) {
  clearTimers();
  const anchor = ui.anchor;
  const hadFocus = dialogNode().contains?.(document.activeElement);
  ui.key = null;
  ui.pinned = false;
  ui.anchor = null;
  ui.pressureHint = null;
  setHidden(dialogNode(), true);
  syncExpanded();
  if (restoreFocus && hadFocus) focusQuietly(anchor);
}

function openUsage(key, anchor, pin) {
  if (!ui.views.has(key) || !anchor) return;
  clearTimers();
  if (ui.key !== key) ui.pinned = false;
  if (pin) ui.pinned = true;
  const refresh = ui.key !== key;
  ui.key = key;
  ui.anchor = anchor;
  if (refresh || !ui.pinButton) fillDialog();
  setHidden(dialogNode(), false);
  placeDialog();
  syncExpanded();
  ui.pinButton?.setAttribute('aria-pressed', ui.pinned ? 'true' : 'false');
  if (ui.pinButton) ui.pinButton.textContent = ui.pinned ? 'Unpin' : 'Pin open';
}

function scheduleClose() {
  clearTimeout(ui.closeTimer);
  ui.closeTimer = setTimeout(() => {
    if (!ui.pointerInside && !ui.pinned) closeUsage();
  }, GRACE_MS);
}

function focusQuietly(node) {
  if (!node || typeof node.focus !== 'function') return;
  ui.suppressFocus = true;
  try { node.focus(); } finally { ui.suppressFocus = false; }
}

const insideUsage = target => !!target?.closest?.('.provider-usage, .usage-dialog');

function bindChip(node, key) {
  const mouse = event => event?.pointerType !== 'touch';
  on(node, 'pointerenter', event => {
    if (!mouse(event)) return;
    ui.pointerInside = true;
    clearTimeout(ui.closeTimer);
    if (ui.key === key || (ui.key && ui.pinned)) return;
    clearTimeout(ui.openTimer);
    ui.openTimer = setTimeout(() => openUsage(key, visibleChip(key) || node, false), HOVER_DELAY_MS);
  });
  on(node, 'pointerleave', event => {
    if (!mouse(event)) return;
    ui.pointerInside = false;
    clearTimeout(ui.openTimer);
    if (ui.key && !ui.pinned) scheduleClose();
  });
  on(node, 'focus', () => {
    ui.focusedChip = node;
    if (!ui.suppressFocus) openUsage(key, node, false);
  });
  on(node, 'blur', event => {
    // A breakpoint hides a focused chip and blurs it; that is not the user leaving,
    // and the resize handler moves focus on.
    if (node.getClientRects?.().length === 0) return;
    if (ui.focusedChip === node) ui.focusedChip = null;
    if (ui.key !== key || ui.pinned || ui.pointerInside) return;
    if (dialogNode().contains?.(event?.relatedTarget)) return;
    closeUsage();
  });
  on(node, 'click', () => {
    clearTimeout(ui.openTimer);
    if (ui.key === key && ui.pinned) closeUsage();
    else openUsage(key, node, true);
  });
  on(node, 'keydown', event => {
    // Tab enters the dialog at its first control, the header's Close button.
    if (event.key !== 'Tab' || event.shiftKey || ui.key !== key || !ui.closeButton) return;
    event.preventDefault?.();
    ui.closeButton.focus?.();
  });
}

function bindOnce() {
  if (ui.bound) return;
  ui.bound = true;
  const dialog = dialogNode();
  setHidden(dialog, true);
  on(dialog, 'pointerenter', event => {
    if (event?.pointerType === 'touch') return;
    ui.pointerInside = true;
    clearTimeout(ui.closeTimer);
  });
  on(dialog, 'pointerleave', event => {
    if (event?.pointerType === 'touch') return;
    ui.pointerInside = false;
    if (!ui.pinned) scheduleClose();
  });
  on(dialog, 'keydown', event => {
    if (event.key !== 'Tab' || !ui.anchor) return;
    const active = document.activeElement;
    // The pressure explainer hint sits between Close and Pin in DOM order, so
    // Tab runs chip → Close → hint → Pin → whatever follows the chip. Tab on the
    // hint itself moves on naturally (Pin is next), as does Shift+Tab (Close is
    // previous).
    const hint = ui.pressureHint?.isConnected ? ui.pressureHint : null;
    if (event.shiftKey) {
      if (active === ui.closeButton) {
        event.preventDefault?.();
        focusQuietly(ui.anchor);
      } else if (active === ui.pinButton) {
        event.preventDefault?.();
        if (hint) hint.focus?.();
        else ui.closeButton?.focus?.();
      }
    } else if (active === ui.closeButton) {
      event.preventDefault?.();
      if (hint) hint.focus?.();
      else ui.pinButton?.focus?.();
    } else if (active === ui.pinButton) {
      // The dialog sits at the end of the body. Hand focus back to its chip and
      // leave the event alone, so the browser's own Tab carries on from there.
      focusQuietly(ui.anchor);
    }
  });
  on(document, 'keydown', event => {
    if (event.key !== 'Escape' || event.defaultPrevented || !ui.key) return;
    event.preventDefault?.();
    closeUsage({ restoreFocus: true });
  });
  on(document, 'click', event => {
    if (ui.key && !insideUsage(event.target)) closeUsage();
  });
  const reposition = () => { if (ui.key) placeDialog(); };
  on(window, 'resize', () => {
    // A breakpoint can swap the chip that opened the dialog for another, and it
    // hides the chip that had focus. The browser may already have moved focus to
    // the body by now, so the chip that had focus is remembered, not read back.
    const lost = ui.focusedChip;
    const active = document.activeElement;
    const focusLost = !!lost?.isConnected && (active === lost || active === document.body);
    if (ui.key) {
      const anchor = visibleChip(ui.key);
      if (!anchor) closeUsage();
      else { ui.anchor = anchor; placeDialog(); syncExpanded(); }
    }
    const next = focusLost ? visibleChip(lost.dataset.usageKey) || visibleChip(ALL_KEY) : null;
    if (next && next !== lost) focusQuietly(next);
  });
  window.addEventListener?.('scroll', reposition, true);
}

// ---- Render ---------------------------------------------------------------

function placeholder(title) {
  return el('span', { class: 'host-resource provider-usage unknown', title, role: 'group', 'aria-label': title }, [
    el('span', { class: 'k', text: 'usage' }),
    el('span', { class: 'v', text: '-' }),
  ]);
}

function hasWordToken(value, targets) {
  if (typeof value !== 'string' || !value) return false;
  return value.toLowerCase().split(/[^a-z0-9]+/).some(part => part && targets.includes(part));
}

function isHiddenAntigravityWindow(provider, scope, windowId) {
  if (provider !== 'antigravity' && provider !== 'agy') return false;
  return hasWordToken(scope, ['claude', 'gpt']) || hasWordToken(windowId, ['3p', 'claude', 'gpt']);
}

const isHiddenProviderReading = reading =>
  isHiddenAntigravityWindow(reading?.provider, reading?.scope, reading?.window);

// compat-until: 2027-01-16 (69bc3e258be7)
// An older host's payload may still carry a hidden Antigravity window as the
// binding pressure_window; reset that entry to neutral without inventing one.
function sanitizeProviderPressure(value) {
  const win = value.pressure_window;
  if (!win || !isHiddenAntigravityWindow(value.provider, win.scope, win.window)) return value;
  return { ...value, pressure: 1, pressure_window: null };
}

/// The chips for `payload.provider_limits`: one button per provider, worst
/// first, showing its name, its worst window's value, a meter and the weekly
/// pressure (`claude 13% ▮ ×1.09`), with the rest folded into `+N more`; below
/// 1900px CSS shows one summary chip instead. Each opens a dialog with the
/// provider's windows; `+N more` and the summary chip open one that lists
/// every provider. Antigravity omits Claude and GPT (`3p-*`) windows before
/// grouping, severity and pressure selection. A stale or gating-off provider
/// says so in a flag. A payload without readings (an older host, a failed
/// poll) keeps one placeholder chip that explains itself in its title, so the
/// bar never loses the group. A poll that changes nothing leaves the chips and
/// an open dialog alone.
export function renderProviderUsage(payload, host = document.getElementById('provider-usage-chips')) {
  if (!host) return;
  const readings = Array.isArray(payload?.provider_limits)
    ? payload.provider_limits.filter(reading => reading && reading.provider && !isHiddenProviderReading(reading)) : null;
  const pressures = Array.isArray(payload?.provider_pressures)
    ? payload.provider_pressures
      .filter(value => value?.provider && Number.isFinite(value.pressure))
      .map(sanitizeProviderPressure)
    : null;
  if ((!readings || readings.length === 0) && !pressures?.length) {
    const title = !payload ? 'Provider usage unavailable: the host resource API did not answer'
      : readings ? 'No provider usage readings on this host'
      : 'Provider usage is not reported by this host';
    closeUsage();
    ui.host = host;
    ui.signature = '';
    ui.views = new Map();
    ui.chips = new Map();
    host.replaceChildren(placeholder(title));
    return;
  }
  const now = Date.now();
  const described = (readings || []).map(reading => describeProviderReading(reading, now));
  const groups = providerGroups(described, pressures);
  const models = groups.map(group => groupModel(group, now));
  const everyone = allModel(models);
  const signature = usageSignature(models, everyone);
  if (ui.host === host && ui.signature === signature) {
    if (!ui.key) ui.views = new Map([...models, everyone].map(model => [model.key, model]));
    return;
  }

  const refocus = document.activeElement?.dataset?.usageKey;
  // Changed readings rebuild the open dialog, and with it the focused control.
  const focusedDialogControl = document.activeElement === ui.closeButton ? 'close'
    : document.activeElement === ui.pinButton ? 'pin'
    : document.activeElement === ui.pressureHint ? 'hint' : null;
  // The rebuilt chips are under the same pointer, but the removed ones never
  // report it leaving.
  ui.pointerInside = !!(ui.key && (ui.anchor?.matches?.(':hover') || dialogNode().matches?.(':hover')));
  ui.host = host;
  ui.signature = signature;
  ui.views = new Map([...models, everyone].map(model => [model.key, model]));
  ui.chips = new Map();
  const more = models.length - MAX_CHIPS;
  const chips = models.slice(0, MAX_CHIPS).map(model =>
    usageButton(chipClasses(model.chip, 'provider-usage-item'), model.key, model.chip.aria, chipBody(model.chip)));
  if (more > 0) {
    chips.push(usageButton('host-resource provider-usage provider-usage-item provider-usage-more unknown', ALL_KEY,
      `${more} more provider${more === 1 ? '' : 's'}: show every provider's usage`, [el('span', { class: 'k', text: `+${more} more` })]));
  }
  const lead = models[0].chip;
  const summary = usageButton(chipClasses(lead, 'provider-usage-summary'), ALL_KEY,
    `Provider usage: ${models.length} provider${models.length === 1 ? '' : 's'}, worst ${lead.aria}`,
    chipBody(lead, models.length > 1 ? [el('span', { class: 'provider-usage-count', text: `+${models.length - 1}` })] : []));
  bindOnce();
  host.replaceChildren(summary, ...chips);
  if (ui.key && ui.views.has(ui.key)) {
    ui.anchor = visibleChip(ui.key);
    if (ui.anchor) {
      fillDialog();
      setHidden(dialogNode(), false);
      placeDialog();
      syncExpanded();
      if (focusedDialogControl === 'close') ui.closeButton?.focus?.();
      else if (focusedDialogControl === 'pin') ui.pinButton?.focus?.();
      else if (focusedDialogControl === 'hint') ui.pressureHint?.focus?.();
    } else closeUsage();
  } else if (ui.key) closeUsage();
  if (refocus && ui.chips.has(refocus)) focusQuietly(ui.chips.get(refocus).find(node => node === visibleChip(refocus)));
}
