// Orbit dashboard diagnostics-domain (errors table and incidents). Metrics
// renders its own full-width view from metrics.js.
// Pure vanilla JS, split into ES modules with no build step.
//
// lastDiagnostics and activeDiagSubtab live in app.js (mutated by the fetch
// closures in activeRefreshJobs, which are kept in app.js per scope). They are
// exposed read-only via the diagnosticsContext() factory in app.js, passed as
// the argument to render entry points. This mirrors the taskContext() /
// auditContext() pattern. Simpler getter approach wins here.
//
// Uses `el`, `syncNodes` from `./common.js` (re-defines $ locally, as other
// extracted modules do).
//
// Cross helpers (setActiveTab, navigateToRun) are provided via ctx. The row
// click uses setActiveTab (preserving the ?step= query for run-detail
// pre-expansion) rather than navigateToRun, so it matches the pre-split behavior.

import { panelCanRender, resetPanel, el, syncNodes, getHostRevision, getWindow, getWorkspace, getWorkspaceRevision, onWorkspaceChange, isAggregateView, formatAge, formatDateTime, listItems, bindRunLink, truncate } from './common.js';
import { renderIncidents } from './incidents.js';
import { holdRowFocus, listPair, listRow, phoneRows } from './list-row.js';

const $ = (id) => document.getElementById(id);

let agentDiagnosticsOpen = false;
// Message disclosures rebuilt by a poll. Keyed by the error row, so an
// expanded message stays open when the table node is replaced.
const openErrorMessages = new Set();

onWorkspaceChange(() => {
  openErrorMessages.clear();
  errorsPageStart = 0;
  errorsPageScope = "";
  lastErrorsCtx = null;
});

// Ordinary errors are paged in the browser. The fetch cap stays a separate
// control (Load more errors).
const ERRORS_PAGE_SIZE = 8;
let errorsPageStart = 0;
let errorsPageScope = "";
let lastErrorsCtx = null;

function shortenWorktreePaths(message) {
  return String(message || "").replace(/(?:\/[\w.@~+-]+)+\/\.orbit\/state\/worktrees\/[^\s/:"'<>]+\/?/g, "[worktree]/");
}

function recoverableAgentDiagnostic(row) {
  if (row.source !== "agent-stderr") return false;
  const lines = String(row.message || "").split("\n").filter(Boolean);
  // Codex logs patch verification under `codex_core::tools::router` (the tool
  // name only appears in the message) and model refresh timeouts under
  // `codex_models_manager::manager`.
  const target = row.target || "";
  const patchTarget = /tools::router|apply_patch/i.test(target);
  const modelTarget = /models?_manager/i.test(target);
  return lines.length > 0 && lines.every(message =>
    (patchTarget && /apply_patch verification failed|Failed to find expected lines/i.test(message))
    || (modelTarget && /request timed out/i.test(message)));
}

function hasCtx(ctx, key) {
  return ctx && typeof ctx[key] === "function";
}

// A relative age names its absolute instant in the cell's title.
function relativeCell(v, td) {
  if (td && v) td.title = formatDateTime(v);
  return formatAge(v);
}

// `actor_identity` is the persisted ActorIdentity enum: a flat label string,
// or the tagged `{"human": "..."}` / `{"agent": {"model": "..."}}` shape used
// for the labels a flat string cannot represent. Both render as one label.
function actorIdentityLabel(v) {
  if (v == null) return "";
  if (typeof v !== "object") return String(v);
  if (typeof v.human === "string") return v.human;
  const agent = v.agent || {};
  return agent.model || agent.name || "";
}

function errorRunLabel(row) {
  if (row.job_run) return row.job_run;
  if (row.affiliation === "unaffiliated") return "unaffiliated";
  return "-";
}

function runDashboardLink(runId, workspaceId) {
  const link = el("a", { class: "mono", text: runId, title: `Open ${runId}` });
  bindRunLink(link, runId, { workspace: workspaceId || getWorkspace() });
  return link;
}

// The feed bounds each message and flags a cut one `truncated` [ORB-15527].
// The owning run keeps the full text: its step error and run events.
function truncatedMessageNote(row, ctx) {
  if (row.truncated !== true) return null;
  if (!row.job_run) {
    return el("p", { class: "error-message-note", text: "The feed shows the start of this long message; the process log keeps the rest." });
  }
  const workspaceId = row.workspace_id || getWorkspace();
  const link = runDashboardLink(row.job_run, workspaceId);
  link.textContent = "Open the run";
  return el("p", { class: "error-message-note" }, ["The feed shows the start of this long message. ", link, " for the full text."]);
}

function errorDisclosureKey(row) {
  return [
    row.ts || "",
    row.source || "",
    row.job_run || row.affiliation || "",
    row.step ?? "",
    row.target || "",
    row.message || "",
  ].join("\u0000");
}

function errorMessageDisclosure(value, row, ctx, td) {
  const full = value || "";
  const shortened = shortenWorktreePaths(full);
  td.title = row.target ? `${row.target}: ${full}` : full;
  const key = errorDisclosureKey(row);
  const details = el("details", { class: "error-message" });
  if (openErrorMessages.has(key)) details.open = true;
  details.addEventListener("toggle", () => {
    if (!details.isConnected) return;
    if (details.open) openErrorMessages.add(key);
    else openErrorMessages.delete(key);
  });
  details.addEventListener("click", event => event.stopPropagation());
  const summary = el("summary");
  summary.appendChild(el("span", {
    class: "error-message-preview",
    text: truncate(shortened, 220),
  }));
  details.appendChild(summary);
  details.appendChild(el("div", { class: "error-message-full", text: full }));
  const note = truncatedMessageNote(row, ctx);
  if (note) details.appendChild(note);
  return details;
}

function errorColumnHasData(rows, key) {
  if (key === "recovered") return rows.some(row => row.recovered === true);
  return rows.some(row => {
    const value = row[key];
    return value != null && value !== false && String(value).trim() !== "" && String(value).trim() !== "-";
  });
}

// More errors may exist when a source stopped short of the window start, or
// when the feed filled its row cap (which leaves `coverage_since` at `since`).
function loadMoreErrorsLink(payload, ctx) {
  const url = new URL(window.location.href);
  const configured = Number.parseInt(url.searchParams.get("diag") || "50", 10);
  const current = Number.isInteger(configured) && configured > 0 ? configured : 50;
  if (!errorsCoverageLabel(payload) && listItems(payload).length < current) return null;
  const next = Math.min(current + 50, 200);
  if (next <= current) return null;
  url.searchParams.set("diag", String(next));
  const link = el("a", {
    class: "diagnostics-load-more",
    title: `Load up to ${next} error events`,
    "aria-label": "Load more errors",
  }, [
    el("span", { class: "diag-count-full", text: "Load more errors" }),
    el("span", { class: "diag-count-compact", text: "Load more" }),
  ]);
  link.href = url.href;
  link.addEventListener("click", event => {
    event.stopPropagation();
    if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey || event.button !== 0) return;
    if (!hasCtx(ctx, "loadMoreErrors")) return;
    event.preventDefault();
    ctx.loadMoreErrors(next);
  });
  return link;
}

function getDiagErrorsColumns(ctx) {
  return [
    { key: "ts", label: "time", num: false, render: (v, _row, td) => relativeCell(v, td) },
    { key: "source", label: "source", num: false },
    {
      key: "job_run",
      label: "run",
      num: false,
      render: (_v, row) => {
        const runId = row.job_run;
        if (!runId) return errorRunLabel(row);
        const workspaceId = row.workspace_id || getWorkspace();
        const link = runDashboardLink(runId, workspaceId);
        return link;
      },
    },
    { key: "provider", label: "provider", num: false, render: (v) => v || "-" },
    { key: "step", label: "step", num: false, render: (v) => v || "-" },
    { key: "target", label: "target", num: false, render: (v) => v || "-" },
    { key: "recovered", label: "recovery", num: false, render: (v) => v ? "recovered — run succeeded" : "-" },
    {
      key: "message",
      label: "message",
      num: false,
      cellClass: "stderr",
      render: (v, row, td) => errorMessageDisclosure(v, row, ctx, td),
    },
  ];
}

// A run link from a phone row goes to the failed step, as a click on the wide
// row does. In another workspace it opens the run.
function errorRunLink(row, ctx) {
  const link = el("a", { class: "mono operation-run-link", text: row.job_run, title: `Open ${row.job_run}` });
  const workspace = row.workspace_id || getWorkspace();
  if (row.step_index != null && workspace === getWorkspace() && hasCtx(ctx, "setActiveTab")) {
    link.addEventListener("click", (event) => {
      if (event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
      event.preventDefault();
      ctx.setActiveTab(`runs/${encodeURIComponent(row.job_run)}?step=${encodeURIComponent(row.step_index)}`);
    });
  }
  bindRunLink(link, row.job_run, { workspace });
  return link;
}

// The phone form of one error: what went wrong and its age, then where. The
// server's sentence stands first where it has one, else the recorded message.
function errorPhoneRow(row, ctx) {
  const raw = String(row.message || "").trim();
  const words = row.error_sentence || truncate(shortenWorktreePaths(raw), 220);
  // Given whole in the opened row unless the title shows all of it. A title is
  // cut to two lines and folds a line break into a space, so a long, shortened or
  // multi-line message is given here; a short one-line message opens whole in the
  // title instead (openWhole).
  const whole = raw && (Boolean(row.error_sentence) || row.truncated === true || raw.length > 60 || words !== raw || raw.includes("\n"));
  const key = JSON.stringify([row.workspace_id || getWorkspace(), errorDisclosureKey(row)]);
  const node = listRow({
    key: `error:${key}`,
    title: words || "No message recorded",
    wholeTitle: Boolean(row.error_sentence),
    openWhole: !whole,
    figure: row.ts ? formatAge(row.ts) : null,
    facts: [row.step, row.source, row.recovered === true ? "recovered" : null],
    body: [
      whole ? el("div", { class: "error-message-full", text: raw }) : null,
      truncatedMessageNote(row, ctx),
      listPair("Run", row.job_run ? errorRunLink(row, ctx) : el("span", { text: row.affiliation === "unaffiliated" ? "unaffiliated" : "Not recorded" })),
      row.target ? listPair("Target", el("span", { class: "mono", text: row.target })) : null,
      row.provider ? listPair("Provider", el("span", { text: row.provider })) : null,
    ],
  });
  node.dataset.key = key;
  // As the table rows do: rebuilt when the shown age advances.
  node.dataset.hash = `${JSON.stringify(row)}|${row.ts ? formatAge(row.ts) : ''}`;
  return node;
}

function renderDiagnosticsTable(rows, columns, ctx, emptyText, { cards = false, body = $("diag-body") } = {}) {
  
  if (!rows || rows.length === 0) {
    syncNodes(body, [el("div", { class: "empty-state" }, [
      el("div", { class: "icon", text: "✧" }),
      el("div", { class: "text", text: emptyText || "No entries in this window." })
    ])]);
    return;
  }

  if (phoneRows.matches) {
    let list = body.querySelector(":scope > .diag-rows");
    if (!list) {
      list = el("div", { class: "diag-rows" });
      syncNodes(body, [list]);
    }
    syncNodes(list, rows.map((row) => errorPhoneRow(row, ctx)));
    return;
  }
  
  let table = body.querySelector("table.scoreboard-table");
  let tbody;
  const tableSig = `${cards ? "cards:" : ""}${columns.map(c => c.key).join("-")}`;
  if (!table || table.dataset.sig !== tableSig) {
    table = el("table", { class: `scoreboard-table${cards ? " diag-table" : ""}` });
    table.dataset.sig = tableSig;
    const thead = el("thead");
    const headRow = el("tr");
    for (const col of columns) {
      headRow.appendChild(el("th", { class: col.num ? "num" : "", text: col.label }));
    }
    thead.appendChild(headRow);
    table.appendChild(thead);
    tbody = el("tbody");
    table.appendChild(tbody);
    syncNodes(body, [table]);
  } else {
    tbody = table.querySelector("tbody");
  }

  const frag = document.createDocumentFragment();
  for (let i = 0; i < rows.length; i++) {
    const row = rows[i];
    const tr = el("tr");
    for (const col of columns) {
      const baseClass =
        (col.num ? "num" : "") + (col.cellClass ? ` ${col.cellClass}` : "") + ` c-${col.key}`;
      const td = el("td", { class: baseClass });
      const v = row[col.key];
      const rendered = col.render ? col.render(v, row, td) : v == null ? "" : String(v);
      if (rendered && typeof rendered === "object" && rendered.nodeType) td.appendChild(rendered);
      else td.appendChild(document.createTextNode(rendered));
      tr.appendChild(td);
    }
    tr.dataset.key = `diag-${row.ts || ''}-${row.job_run || row.affiliation || ''}-${row.step || i}-${row.command || actorIdentityLabel(row.actor_identity) || ''}`;
    // Include the displayed relative age so syncNodes rebuilds the row when
    // the age advances instead of reusing the first-render age forever.
    tr.dataset.hash = `${JSON.stringify(row)}|${row.ts ? formatAge(row.ts) : ''}`;
    if (row.affiliation === "unaffiliated") {
      tr.classList.add("unaffiliated");
    }
    if (row.job_run) {
      tr.classList.add("clickable");
      tr.title = "Open owning run";
      tr.addEventListener("click", () => {
        const stepQuery = row.step_index == null ? "" : `?step=${encodeURIComponent(row.step_index)}`;
        if (hasCtx(ctx, "setActiveTab")) {
          ctx.setActiveTab(`runs/${encodeURIComponent(row.job_run)}${stepQuery}`);
        }
      });
    }
    frag.appendChild(tr);
  }
  
  syncNodes(tbody, Array.from(frag.children));
}

// The Errors feed reports where its sources were actually read from. When that
// is later than the window start (or the window is `all`), the header says so
// instead of implying the whole window was searched.
function errorsCoverageLabel(payload) {
  const coverage = Date.parse(payload && payload.coverage_since);
  if (Number.isNaN(coverage)) return "";
  const since = Date.parse(payload.since);
  if (!Number.isNaN(since) && coverage <= since) return "";
  return `covers since ${formatDateTime(payload.coverage_since)}`;
}

function syncErrorsPageScope() {
  const scope = `${getHostRevision()}|${getWorkspaceRevision()}|${getWindow()}`;
  if (scope === errorsPageScope) return;
  errorsPageScope = scope;
  errorsPageStart = 0;
  openErrorMessages.clear();
  // A reused row would keep its <details> open after the memory is cleared.
  const body = $("diag-body");
  if (!body) return;
  for (const details of body.querySelectorAll("details.error-message")) details.open = false;
}

function pruneOpenErrorMessages(rows) {
  if (openErrorMessages.size === 0) return;
  const activeKeys = new Set(rows.map(errorDisclosureKey));
  for (const key of openErrorMessages) {
    if (!activeKeys.has(key)) openErrorMessages.delete(key);
  }
}

function errorsMain(body) {
  for (const child of body.children) {
    if (child.classList && child.classList.contains("diagnostics-errors-main")) return child;
  }
  return el("div", { class: "diagnostics-errors-main" });
}

function alignErrorsPageStart(length, size) {
  if (length <= 0) return 0;
  const last = Math.floor((length - 1) / size) * size;
  const aligned = Math.floor(Math.max(0, errorsPageStart) / size) * size;
  return Math.min(aligned, last);
}

function focusErrorsPageButton(direction) {
  const body = $("diag-body");
  if (!body) return;
  const preferred = direction
    ? body.querySelector(`.diagnostics-errors-page-button[data-page="${direction}"]:not(:disabled)`)
    : null;
  const target = preferred || body.querySelector(".diagnostics-errors-page-button:not(:disabled)");
  if (!target) return;
  try {
    target.focus({ preventScroll: true });
  } catch (_) {
    target.focus();
  }
}

function moveErrorsPage(direction) {
  errorsPageStart += direction === "next" ? ERRORS_PAGE_SIZE : -ERRORS_PAGE_SIZE;
  if (lastErrorsCtx) renderDiagnostics(lastErrorsCtx);
  // The click removes the button that received it. Focus the replacement
  // after the browser has finished leaving the detached control.
  requestAnimationFrame(() => focusErrorsPageButton(direction));
}

function errorsPageButton(label, direction, disabled) {
  const button = el("button", {
    class: "diagnostics-errors-page-button",
    type: "button",
    text: label,
    "aria-label": direction === "next" ? "Next errors" : "Previous errors",
  });
  button.disabled = disabled;
  button.dataset.page = direction;
  button.addEventListener("click", () => {
    if (button.disabled) return;
    moveErrorsPage(direction);
  });
  return button;
}

// The pager stays outside the table body: renderDiagnosticsTable replaces
// that element's children, which would drop the controls on the next paint.
function errorsPageControls(ordinary, start, end) {
  const nav = el("nav", { class: "diagnostics-errors-pager", "aria-label": "Error pages" });
  nav.append(
    errorsPageButton("Previous", "previous", start === 0),
    el("span", {
      class: "diagnostics-errors-page-status",
      role: "status",
      text: `Showing ${start + 1}–${end} of ${ordinary.length}`,
    }),
    errorsPageButton("Next", "next", end >= ordinary.length),
  );
  return nav;
}

// The pager owns the range ("Showing a–b of N", STD-07 R16); the header
// states only the total ordinary errors and the window. The folded
// agent-diagnostics rows keep their own label in the disclosure below.
function errorsCountText(ordinary) {
  return `${ordinary.length} error events · window ${getWindow()}`;
}

// Phone-width form of the same header text; CSS swaps the two so the row
// stays on one line without ellipsis (STD-07 R39).
function errorsCountCompactText(ordinary) {
  return `${ordinary.length} errors · ${getWindow()}`;
}

phoneRows.addEventListener("change", () => {
  if (!lastErrorsCtx || isAggregateView()) return;
  const sub = lastErrorsCtx.getActiveDiagSubtab ? lastErrorsCtx.getActiveDiagSubtab() : "errors";
  if (sub === "errors") renderDiagnostics(lastErrorsCtx);
});

function renderDiagnostics(ctx = {}) {
  const sub = ctx.getActiveDiagSubtab ? ctx.getActiveDiagSubtab() : "errors";
  const last = ctx.getLastDiagnostics ? ctx.getLastDiagnostics() : { errors: [], incidents: null };

  if (!panelCanRender("diag-body")) return;
  if (ctx.getLastDiagnostics && last[sub] == null) {
    resetPanel("diag-body", "diag-count");
    return;
  }

  if (sub === "incidents") {
    renderIncidents(last.incidents || {}, ctx);
    return;
  }

  const rows = listItems(last.errors);
  lastErrorsCtx = ctx;
  syncErrorsPageScope();
  pruneOpenErrorMessages(rows);
  const ordinary = rows.filter(row => !recoverableAgentDiagnostic(row));
  const size = ERRORS_PAGE_SIZE;
  const paged = ordinary.length > size;
  const start = paged ? alignErrorsPageStart(ordinary.length, size) : 0;
  errorsPageStart = start;
  const end = paged ? Math.min(start + size, ordinary.length) : ordinary.length;
  const count = $("diag-count");
  const coverage = errorsCoverageLabel(last.errors);
  // `covers since` is secondary: it lives in the panel body and the header
  // tooltip, never in the single-line header.
  const summary = errorsCountText(ordinary);
  const tooltip = `${summary}${coverage ? ` · ${coverage}` : ""}`;
  count.replaceChildren(el("span", { class: "diag-count-summary", title: tooltip }, [
    el("span", { class: "diag-count-full", text: summary }),
    el("span", { class: "diag-count-compact", text: errorsCountCompactText(ordinary) }),
  ]));
  count.title = coverage
    ? "Most recent step and event failures; log retention or the stderr read cap leaves the start of the selected window unread. Capped by the diag URL parameter (default 50)."
    : "Most recent step and event failures in the selected window; capped by the diag URL parameter (default 50).";
  const loadMore = loadMoreErrorsLink(last.errors, ctx);
  if (loadMore) {
    count.appendChild(loadMore);
  }
  const columns = getDiagErrorsColumns(ctx).filter(column =>
    ["ts", "source", "job_run", "message"].includes(column.key) || errorColumnHasData(rows, column.key));
  const diagBody = $("diag-body");
  const restoreRowFocus = holdRowFocus(diagBody);
  const main = errorsMain(diagBody);
  const internal = rows.filter(recoverableAgentDiagnostic);
  renderDiagnosticsTable(paged ? ordinary.slice(start, end) : ordinary, columns, ctx,
    rows.length ? "No other error events in this window." : "No error events in this window.", { cards: true, body: main });
  const children = [];
  if (coverage) children.push(el("p", { class: "diagnostics-errors-coverage", text: coverage }));
  if (paged) children.push(errorsPageControls(ordinary, start, end));
  children.push(main);
  if (internal.length) {
    const details = el("details", { class: "agent-diagnostics" });
    details.open = agentDiagnosticsOpen;
    details.addEventListener("toggle", () => { if (details.isConnected) agentDiagnosticsOpen = details.open; });
    details.appendChild(el("summary", { text: `Agent diagnostics (${internal.length}) · patch verification and model timeouts` }));
    const content = el("div");
    renderDiagnosticsTable(internal, columns, ctx, "", { cards: true, body: content });
    details.appendChild(content);
    children.push(details);
  }
  syncNodes(diagBody, children);
  restoreRowFocus();
}

export { renderDiagnostics };
