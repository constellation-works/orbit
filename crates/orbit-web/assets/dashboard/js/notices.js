// Notices dock tab and the fleet-notice banner.
//
// Reads `GET /api/notices` (open notices plus the last 24h of closed and
// expired ones) and writes through `POST /api/notices` and
// `POST /api/notices/<id>/close`, the dashboard routes over the same core
// post/close as `orbit.notice.post` / `orbit.notice.close`. Every title,
// body, reason and label is inserted with `el()` / textContent, never as
// HTML, so a notice that contains markup reads as text.
//
// The list lives in the Tasks dock, between Drain and Residents: open notices first, led by
// warnings (operator asks), then recently closed ones under a "Recently
// closed" heading. The server leaves residents' status lines out of this
// payload; the Residents tab shows each on its mandate's row. A row scans as
// severity, title, scope and age or expiry; its body opens from the row,
// and Close asks for its reason only once chosen. An open notice with a linked
// task also shows that task's state, on its banner line and on its row. Posting
// is a modal dialog with title, severity and body up front. `#notices` opens
// this tab.

import { bindTaskLink, captureWorkspaceVisit, el, enableRovingRows, fetchJson, formatDateTime, getHost, getHostRevision, getServingHost, getWorkspace, getWorkspaceRevision, isAggregateView, makeRowDisclosure, onWorkspaceChange, pinnedInfoHint, requestJson, requestPanel, setBadgeDescription, syncNodes } from './common.js';
import { PHONE_SHEET_QUERY } from './task-shared.js';

const $ = (id) => document.getElementById(id);
const text = (value) => (typeof value === "string" ? value : "");

function noticesPath() {
  return isAggregateView() ? "/api/notices?workspace=all" : "/api/notices";
}

// One /api/notices read serves the banner, the dock count and the Notices
// panel, which all render from the same payload. Concurrent callers always
// join the read in flight. Scheduled polls may also reuse a completed read
// for half the 30s poll interval, so the banner and panel share one request
// within the ten-request poll budget. Explicit refreshes always start a new
// read. A failed read is never reused, and a host or workspace switch changes
// the key, so no payload crosses scopes. Post/close mutations clear the read.
const NOTICES_READ_SHARE_MS = 15_000;
let noticesRead = null;

// One fence for every banner and dock-count paint, whichever caller (the
// banner poll, the Notices panel or the combined chrome read) brought the
// payload. Each read is numbered when it starts and remembers the host and
// workspace it read. A paint never goes back to an older read than the last
// one painted, and a post or close retires every read of an overlapping scope
// started before it, so a response captured before the write cannot restore
// what the write changed even when it arrives last. A workspace notice's write
// fences only the scopes it changed: its own host and workspace, and that
// host's aggregate read. A global notice is visible in every workspace of its
// host, so its write fences that host's aggregate and every workspace read; so
// does a post that narrowed a global notice to workspace scope, which every
// workspace of the host had listed. An update that stays workspace-scoped does
// not.
// A write on one host never rejects a read of another, and a write whose visit
// the operator has left still fences the scope it wrote.
let noticeReadSeq = 0;
let paintedNoticeSeq = 0;
// Scope key (see noticeScopeKey) -> { scope, floor }: the first read number the scope admits.
const noticeWriteFloors = new Map();
const noticeReads = new WeakMap();

// A host and workspace as the notices API addresses them. The serving host is
// the empty name however the page spells it; `workspace: null` is the
// aggregate read, which spans every workspace of the host.
function noticeScope(host, workspace, aggregate = false) {
  const name = host || "";
  return { host: name === (getServingHost()?.name || "") ? "" : name, workspace: aggregate ? null : workspace || "" };
}

function currentNoticeScope() {
  return noticeScope(getHost(), getWorkspace(), isAggregateView());
}

function noticeScopesOverlap(a, b) {
  return a.host === b.host && (a.workspace === null || b.workspace === null || a.workspace === b.workspace);
}

// The scope a post or close changed: its visit's workspace, or every workspace
// of the host when the notice is global (the aggregate scope of that host).
function writtenNoticeScope(visit, isGlobal) {
  return noticeScope(visit.host, visit.workspace, isGlobal);
}

// The scope a post changed. The reply's `narrowed` flag is the server's word
// that the post turned a global notice into a workspace one, which every
// workspace of the host listed as global; a post that stayed in its workspace
// (a new notice, or an update that left its scope alone) changed only that
// workspace and the host aggregate. A global post or notice is host-wide, and
// so is an unreadable reply or one without the flag: the scope is unknown, so
// the host is fenced.
function postedNoticeScope(visit, input, reply) {
  const global = input.scope === "global" || reply?.notice?.scope === "global";
  return writtenNoticeScope(visit, global || reply?.narrowed !== false);
}

// JSON keeps the aggregate's null workspace distinct from any workspace name.
function noticeScopeKey(scope) {
  return JSON.stringify([scope.host, scope.workspace]);
}

// A post or close of `written` stands whether or not the visit that sent it is
// still shown: drop the shared read if it overlaps, and refuse every earlier read
// of the scope it wrote.
function retireNoticeReads(written) {
  if (noticesRead && noticeScopesOverlap(noticesRead.scope, written)) noticesRead = null;
  noticeWriteFloors.set(noticeScopeKey(written), { scope: written, floor: noticeReadSeq + 1 });
}

// Whether the page now shows the scope a write changed, even in a later visit.
function showsWrittenScope(written) {
  return noticeScopesOverlap(currentNoticeScope(), written);
}

// Whether a payload may paint the banner and count; records it when it may.
// A payload this module did not read (none today) is not fenced.
function admitBannerPaint(payload) {
  const read = payload && typeof payload === "object" ? noticeReads.get(payload) : undefined;
  if (read === undefined) return true;
  if (read.seq < paintedNoticeSeq) return false;
  for (const { scope, floor } of noticeWriteFloors.values()) {
    if (read.seq < floor && noticeScopesOverlap(scope, read.scope)) return false;
  }
  paintedNoticeSeq = read.seq;
  return true;
}

function fetchNotices({ shareRecent = false, read: request = null } = {}) {
  const key = `${getHostRevision()}:${getWorkspaceRevision()}:${noticesPath()}`;
  if (!request && noticesRead?.key === key
    && (noticesRead.pending || (shareRecent && Date.now() - noticesRead.at < NOTICES_READ_SHARE_MS))) {
    return noticesRead.promise;
  }
  const read = { key, scope: currentNoticeScope(), pending: true, at: 0, promise: null };
  const seq = ++noticeReadSeq;
  read.promise = (request || fetchJson(noticesPath())).then(
    (payload) => {
      read.pending = false;
      read.at = Date.now();
      if (payload && typeof payload === "object" && !noticeReads.has(payload)) noticeReads.set(payload, { seq, scope: read.scope });
      return payload;
    },
    (error) => {
      read.pending = false;
      if (noticesRead === read) noticesRead = null;
      throw error;
    },
  );
  noticesRead = read;
  return read.promise;
}

function ageLabel(notice, now = Date.now()) {
  const opened = Date.parse(text(notice?.opened_at));
  if (!Number.isFinite(opened)) return "";
  const seconds = Math.max(0, Math.floor((now - opened) / 1000));
  if (seconds < 3600) return `${Math.floor(seconds / 60)}m old`;
  if (seconds < 86400) return `${Math.floor(seconds / 3600)}h old`;
  return `${Math.floor(seconds / 86400)}d old`;
}

function expiryLabel(notice, now = Date.now()) {
  const expires = Date.parse(text(notice?.expires_at));
  if (!Number.isFinite(expires)) return "";
  const seconds = Math.floor((expires - now) / 1000);
  if (seconds <= 0) return "expired";
  if (seconds < 3600) return `expires in ${Math.max(1, Math.floor(seconds / 60))}m`;
  if (seconds < 86400) return `expires in ${Math.floor(seconds / 3600)}h`;
  return `expires in ${Math.floor(seconds / 86400)}d`;
}

// What an open notice says about its linked task, from the task's status alone;
// any status not named here reads as `task <status>`.
const LINKED_STATE_LABELS = {
  "in-progress": "work under way",
  review: "repair in review",
  unknown: "task status unknown",
};

function linkedState(notice) {
  const status = text(notice?.linked_task?.status);
  if (notice?.status !== "open" || !status) return null;
  return { status, label: LINKED_STATE_LABELS[status] || `task ${status}` };
}

// The linked task may live in another workspace than the one shown.
function bindLinkedTask(link, linked) {
  const workspace = text(linked.workspace_id);
  return bindTaskLink(link, linked.id, workspace ? { workspace } : {});
}

// A repair in review links to its task, which waits for someone to confirm it.
function linkedStatePill(notice) {
  const state = linkedState(notice);
  if (!state) return null;
  const inReview = state.status === "review";
  const pill = el(inReview ? "a" : "span", { class: "pill notice-linked-state", text: state.label });
  pill.dataset.status = state.status;
  if (inReview) {
    bindLinkedTask(pill, notice.linked_task);
    pill.setAttribute("aria-label", `${state.label}: task ${notice.linked_task.id}`);
  }
  return pill;
}

// A task's status changes without a new notice revision, so rows hash it too.
function linkedKey(notice) {
  return [text(notice?.linked_task?.id), text(notice?.linked_task?.workspace_id), linkedState(notice)?.status || ""];
}

function noticeKindPill(kind) {
  const tone = { warn: "warning", incident: "danger", maintenance: "warning", partial: "unknown" }[kind];
  return el("span", { class: "pill", "data-tone": tone, text: kind || "notice" });
}

function noticeLink(notice, openCount) {
  const label = openCount > 1 ? `Notices (${openCount})` : "Notices";
  const link = el("a", { class: "notice-banner-link", text: label });
  link.href = "#notices";
  link.title = text(notice?.id);
  return link;
}

// The Notices tab's state pill. A count only while notices are open, so an
// empty span drops the pill. An incomplete read with nothing open says
// "partial" instead of looking like a confirmed empty fleet, and stays a hollow
// ring where the pill shrinks to a dot. The tab's name spells the state out.
function setDockNoticeCount(count, reasons = []) {
  const state = $("dock-notices-state");
  if (!state) return;
  const open = Number.isFinite(count) ? count : 0;
  const degraded = reasons.filter(Boolean);
  // The count sits inside the dock tab's button: its caveat is the button's
  // description, never a native tooltip on the badge (STD-07 §R41).
  state.removeAttribute("aria-label");
  state.dataset.coverage = open === 0 && degraded.length ? "partial" : "";
  const summary = [open > 0 ? `${open} open` : "", degraded.length ? "partial coverage" : ""].filter(Boolean).join(", ");
  const tab = $("dock-tab-notices");
  if (tab) {
    if (summary) tab.setAttribute("aria-label", `Notices: ${summary}`);
    else tab.removeAttribute("aria-label");
  }
  if (open > 0) {
    state.replaceChildren(String(open), el("span", { class: "dock-count-word", text: " open" }));
    setBadgeDescription(state, degraded.length
      ? `${open} open in the workspaces that were read. Coverage is incomplete: ${degraded.join("; ")}`
      : "");
    return;
  }
  if (degraded.length) {
    state.textContent = "partial";
    setBadgeDescription(state, `Coverage is incomplete: ${degraded.join("; ")}`);
    return;
  }
  state.textContent = "";
  setBadgeDescription(state, "");
}

function hideNoticeBanner() {
  const banner = $("notice-banner");
  if (!banner) return;
  banner.hidden = true;
  banner.replaceChildren();
}

// The banner and its dock count belong to the workspace visit that read them.
// A scope switch clears both, so a read still in flight for the previous scope
// cannot restore them, and a failed read for the new scope shows none of them.
onWorkspaceChange(() => {
  setDockNoticeCount(0);
  bannerPayload = null;
  hideNoticeBanner();
});

// On a phone each banner row is one line until it is opened. A row stays as the
// reader left it while the same notice is shown; another one starts folded.
const openedBanner = new Set();
const phoneBanner = window.matchMedia(PHONE_SHEET_QUERY);
let bannerPayload = null;
phoneBanner.addEventListener("change", () => {
  if (bannerPayload) paintBanner(bannerPayload);
});

// Wide, a row is its severity, title, facts and links on one wrapping line. On
// a phone the severity and title are one button and the rest follows it once
// opened, so no link stands inside a button.
function bannerRow(key, attrs, kind, title, facts, links) {
  const meta = el("span", { class: "notice-banner-meta", text: facts });
  if (!phoneBanner.matches) {
    const row = el("div", attrs, [
      noticeKindPill(kind), el("span", { class: "notice-banner-title", text: title }), meta, ...links,
    ]);
    row.dataset.key = key;
    return row;
  }
  const open = openedBanner.has(key);
  const detail = el("div", { class: "notice-banner-detail", id: `${key}-detail` }, [meta, ...links]);
  detail.hidden = !open;
  const button = el("button", {
    class: "notice-banner-toggle", type: "button", "aria-expanded": String(open), "aria-controls": detail.id,
  }, [
    noticeKindPill(kind),
    el("span", { class: "notice-banner-title", text: title }),
    el("span", { class: "notice-banner-mark", "aria-hidden": "true" }),
  ]);
  button.addEventListener("click", () => {
    const next = button.getAttribute("aria-expanded") !== "true";
    button.setAttribute("aria-expanded", String(next));
    detail.hidden = !next;
    if (next) openedBanner.add(key);
    else openedBanner.delete(key);
  });
  const row = el("div", attrs, [button, detail]);
  row.dataset.key = key;
  return row;
}

export function renderNoticeBanner(payload) {
  const banner = $("notice-banner");
  if (!banner) return;
  if (!admitBannerPaint(payload)) return;
  setDockNoticeCount(Array.isArray(payload?.open) ? payload.open.length : 0, degradedReasons(payload));
  bannerPayload = payload;
  paintBanner(payload);
}

// For you leaves out of its own line what the banner shows, so it hears of a paint.
let bannerListener = null;
export function onBannerPaint(listener) {
  bannerListener = listener;
}

function paintBanner(payload) {
  paintBannerRows(payload);
  bannerListener?.();
}

function paintBannerRows(payload) {
  const banner = $("notice-banner");
  const reasons = degradedReasons(payload);
  const openCount = Array.isArray(payload?.open) ? payload.open.length : 0;
  const notices = Array.isArray(payload?.banner) ? payload.banner : [];
  if (!notices.length && !reasons.length) {
    openedBanner.clear();
    hideNoticeBanner();
    return;
  }
  const now = Date.now();
  // Keep incidents prominent even when the API sorts warnings first. The
  // Notices link opens the complete list, including informational notices.
  const lead = notices.find((notice) => notice.kind === "incident") || notices[0];
  const rows = lead ? [lead].map((notice) => {
    const row = bannerRow(
      `banner-${text(notice.id)}`,
      { class: `notice-banner-row notice-${text(notice.kind)}` },
      text(notice.kind),
      text(notice.title),
      [text(notice.scope), ageLabel(notice, now), expiryLabel(notice, now)].filter(Boolean).join(" · "),
      [linkedStatePill(notice), noticeLink(notice, openCount)],
    );
    row.dataset.hash = JSON.stringify([phoneBanner.matches, notice.revision, text(notice.kind), text(notice.title), text(notice.scope), ageLabel(notice, now), expiryLabel(notice, now), openCount, linkedKey(notice)]);
    return row;
  }) : [];
  if (reasons.length) rows.unshift(coverageBannerRow(reasons, notices.length > 0));
  for (const key of openedBanner) {
    if (!rows.some((row) => row.dataset.key === key)) openedBanner.delete(key);
  }
  banner.hidden = false;
  const held = banner.contains(document.activeElement)
    ? document.activeElement.closest(".notice-banner-row")?.dataset.key : null;
  syncNodes(banner, rows);
  // A rebuilt row whose links changed may not get the focus back by position.
  if (held && document.activeElement === document.body) {
    Array.from(banner.children).find((row) => row.dataset.key === held)
      ?.querySelector(".notice-banner-toggle")?.focus({ preventScroll: true });
  }
}

export async function fetchAndRenderNoticeBanner({ shareRecent = false, read = null } = {}) {
  const banner = $("notice-banner");
  if (!banner) return;
  const revision = getWorkspaceRevision();
  let payload;
  try {
    payload = await fetchNotices({ shareRecent, read });
  } catch (_) {
    // A failed read keeps the banner of its own visit. A failed read from a
    // visit the operator has left changes nothing.
    return;
  }
  // A reply from a visit the operator has left must not replace this one's banner or count.
  if (revision === getWorkspaceRevision()) renderNoticeBanner(payload);
}

const OPERATOR_REQUIRED = "An operator session is required to post or close notices.";
const WORKSPACE_REQUIRED = "Select one workspace to post or close notices.";
const PAGE_HINT = `Fleet notices in the shown workspaces: open ones, and those closed or expired in the last 24 hours. Warnings, which ask something of you, come first. A resident's status line is on its row under Residents. ${OPERATOR_REQUIRED}`;
const SEVERITY_ORDER = ["warn", "incident", "maintenance", "info"];

// What the operator has done on this page. Rows are rebuilt from the last
// payload, so opening a row or choosing Close needs no read and a refresh
// keeps them, a half-typed close reason included. A scope switch starts over.
let lastPayload = null;
const openedNotices = new Set();
// The row asking for its reason: { id, isGlobal, draft, error, pending, visit }. The object
// is the close session. A write's completion touches the page only while the
// same object is still `closing` and its visit is current, so a reply for a
// session that was replaced or left (a workspace switch, A -> B -> A) can never
// clear, relabel or refocus the newer session's reason.
let closing = null;

onWorkspaceChange(() => {
  lastPayload = null;
  openedNotices.clear();
  closing = null;
});

const noticesOf = (payload, list) => (Array.isArray(payload?.[list]) ? payload[list] : []);
const canWriteNotices = (payload) => payload?.can_write === true && !isAggregateView();

// Reasons the server could not read every workspace. Only a non-empty list
// means the payload is partial; a missing or empty array is a complete read.
function degradedReasons(payload) {
  if (!Array.isArray(payload?.degraded)) return [];
  return payload.degraded.map((reason) => text(reason).trim()).filter(Boolean);
}

function coverageLead(hasNotices) {
  return hasNotices
    ? "Coverage is incomplete. The notices shown are only those that could be read."
    : "Coverage is incomplete. Unread workspaces may still have notices.";
}

function coverageBannerRow(reasons, hasNotices) {
  const lead = coverageLead(hasNotices);
  const link = el("a", { class: "notice-banner-link", text: "Notices" });
  link.href = "#notices";
  const row = bannerRow(
    "banner-coverage",
    { class: "notice-banner-row notice-coverage-banner", role: "status" },
    "partial",
    lead,
    reasons.join(" · "),
    [link],
  );
  row.dataset.hash = JSON.stringify([phoneBanner.matches, lead, ...reasons]);
  return row;
}

function coverageNote(reasons, hasNotices) {
  const lead = coverageLead(hasNotices);
  const node = el("div", { class: "notice-coverage", role: "status" }, [
    el("p", { class: "notice-coverage-lead", text: lead }),
    ...reasons.map((reason) => el("p", { class: "notice-coverage-reason", text: reason })),
  ]);
  node.dataset.key = "notices-coverage";
  node.dataset.hash = JSON.stringify([lead, ...reasons]);
  return node;
}

// Warnings first in either list, then incidents; within a severity the server's order stands.
function severityRank(notice) {
  const rank = SEVERITY_ORDER.indexOf(text(notice?.kind));
  return rank < 0 ? SEVERITY_ORDER.length : rank;
}

function bySeverity(notices) {
  return [...notices].sort((a, b) => severityRank(a) - severityRank(b));
}

// Compact age since an ended notice ended, mirroring ageLabel's single-unit
// buckets so the dock matches the banner ("5m ago", "5h ago", "2d ago").
function endedAgo(value, now) {
  const at = Date.parse(text(value));
  if (!Number.isFinite(at)) return "";
  const seconds = Math.max(0, Math.floor((now - at) / 1000));
  if (seconds < 3600) return `${Math.floor(seconds / 60)}m ago`;
  if (seconds < 86400) return `${Math.floor(seconds / 3600)}h ago`;
  return `${Math.floor(seconds / 86400)}d ago`;
}

// The row's one time: how soon an open notice lapses when that is within a day,
// otherwise how old it is; for an ended notice, when it ended. Open rows reuse
// the banner's compact labels so both read the same.
function rowTime(notice, now) {
  if (notice?.status !== "open") {
    const ago = endedAgo(notice?.ended_at, now);
    return `${notice?.status === "expired" ? "expired" : "closed"}${ago ? ` ${ago}` : ""}`;
  }
  const expires = Date.parse(text(notice?.expires_at));
  if (Number.isFinite(expires) && expires - now < 86_400_000) {
    return expiryLabel(notice, now) || ageLabel(notice, now) || "";
  }
  return ageLabel(notice, now) || "";
}

function endedText(notice) {
  if (notice?.status === "expired") return `expired at ${formatDateTime(text(notice.expires_at))}`;
  if (text(notice?.ended_label)) return text(notice.ended_label);
  return notice?.status === "closed" ? "closed" : "";
}

function factList(notice) {
  const author = text(notice?.author?.class);
  const facts = [`Opened ${formatDateTime(text(notice?.opened_at))}${author ? ` by ${author}` : ""}`];
  if (notice?.status === "open") facts.push(`Expires ${formatDateTime(text(notice?.expires_at))}`);
  // The first report is the post itself.
  if (Number(notice?.reports?.count) > 1) facts.push(`${notice.reports.count} reports`);
  const list = el("div", { class: "notice-facts" }, facts.map((fact) => el("span", { text: fact })));
  const linked = text(notice?.linked_task?.id);
  if (linked) {
    const link = el("a", { text: `Task ${linked}` });
    bindLinkedTask(link, notice.linked_task);
    list.append(link);
  }
  return list;
}

function repaintNoticeList() {
  if (lastPayload) paintNoticeList(lastPayload);
}

function focusRowControl(id, selector) {
  for (const row of document.querySelectorAll("#notices-body .notice-row")) {
    if (row.dataset.key === `notice-${id}`) row.querySelector(selector)?.focus();
  }
}

// While a close is in flight the row waits for its answer: nothing here may
// replace `closing`, or a refusal would have no row to report on.
function toggleNotice(id) {
  if (closing?.pending) return;
  if (closing?.id === id) {
    closing = null;
    openedNotices.delete(id);
  } else if (!openedNotices.delete(id)) {
    openedNotices.add(id);
  }
  repaintNoticeList();
}

function chooseClose(id, isGlobal) {
  if (closing?.pending) return;
  closing = { id, isGlobal, draft: "", error: "", pending: false, visit: captureWorkspaceVisit() };
  repaintNoticeList();
  focusRowControl(id, ".notice-close-reason");
  // Focus alone would stop at the input, leaving its actions below the fold.
  document.activeElement?.closest?.(".notice-close-form")?.scrollIntoView({ block: "nearest" });
}

function cancelClose() {
  if (closing?.pending) return;
  const id = closing?.id;
  closing = null;
  repaintNoticeList();
  focusRowControl(id, ".notice-close-open");
}

async function closeChosenNotice(session) {
  const id = session.id;
  const reason = session.draft.trim();
  if (!reason) {
    session.error = "Enter a reason.";
    repaintNoticeList();
    focusRowControl(id, ".notice-close-reason");
    return;
  }
  session.pending = true;
  session.error = "";
  repaintNoticeList();
  const isCurrentSession = () => closing === session && session.visit.isCurrent();
  const written = writtenNoticeScope(session.visit, session.isGlobal);
  try {
    await requestJson(`/api/notices/${encodeURIComponent(id)}/close`, "POST", { reason }, session.visit);
  } catch (error) {
    if (!isCurrentSession()) return; // The scope or session changed meanwhile.
    session.pending = false;
    session.error = String(error?.message || error);
    repaintNoticeList();
    focusRowControl(id, ".notice-close-reason");
    return;
  }
  // The write stands whichever session asked, so the shared read is dropped. A
  // reply for a session that has been replaced or left leaves the page alone: the
  // newer session owns the draft, the open rows and the focus.
  retireNoticeReads(written);
  if (!isCurrentSession()) {
    // A later visit of the written scope read before the write finished, so
    // its banner was refused above: read it again.
    if (session.visit.isCurrent() || showsWrittenScope(written)) await refreshNoticesAfterWrite();
    return;
  }
  // Only replace focus lost with this form. A control the operator has already
  // moved to owns its focus, and any focus chosen during the refresh does too.
  const focused = document.activeElement;
  let restoreCloseFocus = focused === document.body
    || focused?.closest(".notice-close-form")?.closest(".notice-row")?.dataset.key === `notice-${id}`;
  const supersedeCloseFocus = () => { restoreCloseFocus = false; };
  document.addEventListener("focusin", supersedeCloseFocus);
  closing = null;
  openedNotices.delete(id);
  try {
    await refreshNoticesAfterWrite();
  } finally {
    document.removeEventListener("focusin", supersedeCloseFocus);
  }
  if (!session.visit.isCurrent() || closing || !restoreCloseFocus) return;
  // The closed row took the operator's focus with it.
  document.querySelector("#notices-body .notice-row-toggle")?.focus();
}

// A failed re-read after a successful write leaves its error in the panel's
// status note (`requestPanel`); the write itself stands.
function refreshNoticesAfterWrite() {
  return fetchAndRenderNotices().catch((error) => console.error(error));
}

function closeReasonForm(notice) {
  const id = text(notice.id);
  const session = closing;
  const reason = el("input", { class: "notice-close-reason", type: "text" });
  reason.placeholder = "Why is this over?";
  reason.maxLength = 240;
  reason.required = true;
  reason.value = closing.draft;
  reason.setAttribute("aria-label", `Close reason for ${text(notice.title)}`);
  reason.addEventListener("input", () => { session.draft = reason.value; });
  const submit = el("button", { class: "action save notice-close-submit", type: "submit", text: "Close notice" });
  submit.disabled = closing.pending;
  const cancel = el("button", { class: "action cancel notice-close-cancel", type: "button", text: "Cancel" });
  cancel.disabled = closing.pending;
  cancel.addEventListener("click", cancelClose);
  const form = el("form", { class: "notice-close-form" }, [
    reason,
    el("span", { class: "notice-close-actions" }, [submit, cancel]),
    closing.error ? el("p", { class: "notice-feedback", role: "alert", text: closing.error }) : null,
  ]);
  form.addEventListener("keydown", (event) => {
    if (event.key === "Escape") {
      event.stopPropagation();
      cancelClose();
    }
  });
  form.addEventListener("submit", (event) => {
    event.preventDefault();
    if (closing === session && !session.pending) closeChosenNotice(session);
  });
  return form;
}

function noticeDetail(notice, detailId, askingReason) {
  const ended = notice?.status === "open" ? "" : endedText(notice);
  return el("div", { id: detailId, class: "notice-detail" }, [
    ended ? el("p", { class: "notice-ended-text", text: ended }) : null,
    text(notice.body) ? el("p", { class: "notice-body", text: text(notice.body) }) : null,
    factList(notice),
    askingReason ? closeReasonForm(notice) : null,
  ]);
}

function noticeRow(notice, canWrite, now) {
  const id = text(notice.id);
  const kind = text(notice.kind);
  const isOpen = notice?.status === "open";
  const askingReason = canWrite && isOpen && closing?.id === id;
  const expanded = askingReason || openedNotices.has(id);
  const detailId = `notice-detail-${id}`;
  const when = rowTime(notice, now);
  const toggle = el("button", { class: "notice-row-toggle" }, [
    el("span", { class: "notice-title", text: text(notice.title) }),
  ]);
  const main = el("div", { class: "notice-row-main" }, [
    noticeKindPill(kind),
    toggle,
    el("span", { class: "notice-scope", text: text(notice.scope) || "workspace" }),
    el("span", { class: "notice-when", text: when }),
    linkedStatePill(notice),
  ]);
  makeRowDisclosure(main, toggle, {
    expanded,
    controls: expanded ? detailId : null,
    onToggle: () => toggleNotice(id),
  });
  if (canWrite && isOpen && !askingReason) {
    const close = el("button", { class: "notice-close-open", type: "button", text: "Close" });
    close.setAttribute("aria-label", `Close ${text(notice.title)}`);
    close.addEventListener("click", (event) => {
      event.stopPropagation();
      chooseClose(id, text(notice.scope) === "global");
    });
    main.append(close);
  }
  main.append(el("span", { class: "notice-chevron", "aria-hidden": "true" }));
  const row = el("article", { class: `notice-row notice-${kind}${isOpen ? "" : " notice-ended"}${expanded ? " is-open" : ""}` }, [
    main,
    expanded ? noticeDetail(notice, detailId, askingReason) : null,
  ]);
  row.dataset.key = `notice-${id}`;
  row.dataset.hash = JSON.stringify([
    notice.revision, notice.status, notice.title, notice.body, notice.scope, kind, when, endedText(notice),
    canWrite, expanded, askingReason, askingReason ? [closing.error, closing.pending] : null,
    linkedKey(notice),
  ]);
  return row;
}

function paintNoticeList(payload) {
  const body = $("notices-body");
  if (!body) return;
  const canWrite = canWriteNotices(payload);
  const now = Date.now();
  const open = bySeverity(noticesOf(payload, "open"));
  const recent = bySeverity(noticesOf(payload, "recent"));
  const reasons = degradedReasons(payload);
  const degraded = reasons.length > 0;
  const nodes = [];
  if (degraded) nodes.push(coverageNote(reasons, open.length + recent.length > 0));
  nodes.push(...open.map((notice) => noticeRow(notice, canWrite, now)));
  if (!open.length) {
    if (!recent.length && !degraded) {
      const note = el("div", { class: "panel-placeholder", text: "No notices." });
      note.dataset.key = "notices-empty";
      note.dataset.hash = "empty";
      nodes.push(note);
    } else if (recent.length) {
      const copy = degraded
        ? "No open notices in the workspaces that were read."
        : "No open notices.";
      const note = el("div", { class: "notice-open-empty", text: copy });
      note.dataset.key = "notices-empty-open";
      note.dataset.hash = degraded ? "empty-open-partial" : "empty-open";
      nodes.push(note);
    }
  }
  if (recent.length) {
    const heading = el("h3", {
      class: `notice-group-heading${open.length ? "" : " notice-group-first"}`,
      text: `Recently closed (${recent.length})`,
    });
    heading.dataset.key = "notices-recent-heading";
    heading.dataset.hash = `recent-${recent.length}`;
    nodes.push(heading, ...recent.map((notice) => noticeRow(notice, canWrite, now)));
  }
  syncNodes(body, nodes);
  enableRovingRows(body);
}

function postOptionsSummary() {
  const hours = $("notices-post-expires").value;
  const linked = $("notices-post-linked").value.trim();
  return [
    $("notices-post-scope").value === "global" ? "Global" : "This workspace",
    linked ? `task ${linked}` : "no task",
    hours ? `expires in ${hours}h` : "default expiry",
  ].join(" · ");
}

// Each time the dialog opens it starts a post session: { visit }. A reply
// touches the dialog only while that same session is still open in the visit
// that sent it. Dismissing, Cancel, reopening or a scope switch ends the session,
// so a late reply can never reset, close or relabel a newer draft. One post per
// visit is in flight at a time; its Submit stays disabled until the reply.
function wirePostDialog() {
  const dialog = $("notices-post-dialog");
  const form = $("notices-post-form");
  if (!dialog || !form) return;
  const feedback = $("notices-post-feedback");
  const syncSummary = () => { $("notices-post-summary").textContent = postOptionsSummary(); };
  let session = null;
  let inflight = null; // { visit } of the post awaiting its reply.
  const postBusy = () => !!inflight && inflight.visit.isCurrent();
  const syncSubmit = () => { $("notices-post-submit").disabled = postBusy(); };
  const readDraft = () => ({
    kind: form.querySelector('input[name="notices-post-kind"]:checked')?.value,
    title: $("notices-post-title").value,
    body: $("notices-post-body").value || undefined,
    scope: $("notices-post-scope").value,
    linked_task: $("notices-post-linked").value.trim() || undefined,
    expires_in_hours: $("notices-post-expires").value ? Number($("notices-post-expires").value) : undefined,
  });
  const resetDraft = () => {
    form.reset();
    $("notices-post-options").open = false;
  };
  onWorkspaceChange(() => {
    session = null;
    if (dialog.open) dialog.close();
    resetDraft();
    // Post authority belongs to the scope that was read; the new scope's read
    // re-enables it.
    const toggle = $("notices-post-toggle");
    if (toggle) toggle.disabled = true;
  });
  $("notices-post-toggle")?.addEventListener("click", () => {
    if (!dialog.open) {
      session = { visit: captureWorkspaceVisit() };
      feedback.textContent = "";
      syncSummary();
      syncSubmit();
      dialog.showModal();
    }
    $("notices-post-title").focus();
  });
  // Every way the dialog closes ends its session; a reopen has already replaced it.
  dialog.addEventListener("close", () => { if (!dialog.open) session = null; });
  form.addEventListener("input", syncSummary);
  // A rejected option folded away would otherwise stop the post with no message.
  form.addEventListener("invalid", () => { $("notices-post-options").open = true; }, true);
  // Cancel discards the draft; Escape only dismisses it.
  $("notices-post-cancel").addEventListener("click", () => {
    session = null;
    resetDraft();
    dialog.close();
  });
  // `#notices` is rewritten to `#tasks?dock=notices` without a second event,
  // and a dock switch uses replaceState. Close once the Tasks pane is no
  // longer showing the Notices tab.
  const noticesDockShown = () => Boolean(
    document.querySelector('.tab-pane[data-tab="tasks"].active') && $("side-dock")?.dataset.mode === "notices",
  );
  window.addEventListener("hashchange", () => {
    queueMicrotask(() => {
      if (dialog.open && !noticesDockShown()) dialog.close();
    });
  });
  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    if (!session || !session.visit.isCurrent() || postBusy()) return;
    const mine = session;
    const input = readDraft();
    const sent = JSON.stringify(input);
    const mineInflight = { visit: mine.visit };
    inflight = mineInflight;
    syncSubmit();
    feedback.textContent = "";
    const isCurrentSession = () => session === mine && mine.visit.isCurrent();
    let reply = null;
    let acceptedWithoutBody = false;
    try {
      reply = await requestJson("/api/notices", "POST", input, mine.visit);
    } catch (error) {
      // A 2xx with an unreadable body stream still committed the notice, so
      // the write stands: fall through to the conservative host-wide fence
      // (postedNoticeScope treats an unreadable reply as host-wide) and the
      // refresh below instead of reporting a failure. A refusal or a failure
      // before the success status keeps the draft and reports.
      if (error?.accepted !== true && error?.code !== "success_body_unreadable") {
        if (isCurrentSession()) feedback.textContent = String(error?.message || error);
        return;
      }
      acceptedWithoutBody = true;
      reply = null;
    } finally {
      if (inflight === mineInflight) inflight = null;
      if (session) syncSubmit();
    }
    // The post stands whichever session sent it, so the shared read is dropped.
    // An accepted-but-unreadable reply fences the host (postedNoticeScope
    // treats a null reply as host-wide).
    const written = postedNoticeScope(mine.visit, input, acceptedWithoutBody ? null : reply);
    retireNoticeReads(written);
    if (isCurrentSession()) {
      resetDraft();
      dialog.close();
      await refreshNoticesAfterWrite();
      return;
    }
    // A dismissed or replaced session leaves the page alone: the sent draft is
    // cleared only when no dialog is open and nothing was typed over it since.
    if (mine.visit.isCurrent() && !session && JSON.stringify(readDraft()) === sent) resetDraft();
    if (mine.visit.isCurrent() || showsWrittenScope(written)) await refreshNoticesAfterWrite();
  });
}

// The heading's info hint, the Post control and the dialog are static dock
// furniture: wired once, before the first read so they answer even when that
// read fails. Later renders only update the Post control's state.
let noticesPageWired = false;

function wireNoticesPage() {
  if (noticesPageWired) return;
  noticesPageWired = true;
  $("notices-hint-slot")?.append(pinnedInfoHint(PAGE_HINT));
  const button = el("button", { class: "action save notice-post-toggle", text: "Post", type: "button", id: "notices-post-toggle" });
  button.setAttribute("aria-label", "Post a notice");
  button.setAttribute("aria-haspopup", "dialog");
  button.disabled = true;
  $("notices-post-slot")?.append(button);
  wirePostDialog();
}

function syncPostControl(payload, canWrite) {
  const slot = $("notices-post-slot");
  const button = $("notices-post-toggle");
  if (!slot || !button) return;
  button.disabled = !canWrite;
  const refusal = payload?.can_write === true ? WORKSPACE_REQUIRED : OPERATOR_REQUIRED;
  const hint = slot.querySelector(".info-hint");
  if (canWrite) hint?.remove();
  else if (!hint) slot.append(pinnedInfoHint(refusal));
  else if (hint.textContent !== refusal) hint.replaceWith(pinnedInfoHint(refusal));
  const dialog = $("notices-post-dialog");
  if (!canWrite && dialog?.open) dialog.close();
}

export async function fetchAndRenderNotices({ shareRecent = false } = {}) {
  wireNoticesPage();
  const revision = getWorkspaceRevision();
  await requestPanel(
    "notices-body",
    `notices:${revision}:${isAggregateView() ? "all" : "one"}`,
    () => fetchNotices({ shareRecent }),
    (payload) => renderNotices(payload),
  );
}

function renderNotices(payload) {
  if (!$("notices-body")) return;
  if (!admitBannerPaint(payload)) return;
  lastPayload = payload;
  renderNoticeBanner(payload);
  const open = noticesOf(payload, "open");
  syncPostControl(payload, canWriteNotices(payload));
  // A row asking for its reason that has since ended has nothing left to close.
  if (closing && !closing.pending && !open.some((notice) => text(notice.id) === closing.id)) closing = null;
  paintNoticeList(payload);
}
