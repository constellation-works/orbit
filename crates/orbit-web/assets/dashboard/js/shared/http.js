import {
  READ_TIMEOUT_MS,
  WRITE_TIMEOUT_MS,
  boundedFetch,
  isRequestTimeout,
} from "./fetch.js";
import { withWorkspace } from "./links.js";
import { noteLostWrite, revealFailure } from "./panel-state.js";
import { pressHeaders, pressRefused } from "./press.js";
import {
  captureWorkspaceVisit,
  hostWriteRefusal,
  isHostAddressedPath,
} from "./scope.js";
import { TRACE_ID_HEADER, newTraceId, noteTraceId } from "./trace-id.js";

export async function fetchJson(path, opts) {
  return (await fetchJsonPage(path, opts)).body;
}

function staleWorkspaceVisitError() {
  const error = new Error("The host or workspace changed before the request began");
  error.code = "stale_workspace_visit";
  return error;
}

function requestNotSentTimeoutError(timeoutMs) {
  const error = new Error(`Request timed out after ${timeoutMs / 1000} seconds before it was sent`);
  error.code = "request_not_sent";
  error.timedOut = true;
  return error;
}

function isNotSentError(error) {
  return error?.code === "stale_workspace_visit" || error?.code === "request_not_sent";
}

function awaitPressHeaders(timeoutMs) {
  let timeout;
  return new Promise((resolve, reject) => {
    let settled = false;
    timeout = setTimeout(() => {
      if (settled) return;
      settled = true;
      reject(requestNotSentTimeoutError(timeoutMs));
    }, timeoutMs);
    pressHeaders().then(
      (sentPress) => {
        if (settled) return;
        settled = true;
        resolve(sentPress);
      },
      (error) => {
        if (settled) return;
        settled = true;
        reject(error);
      },
    );
  }).finally(() => clearTimeout(timeout));
}

// Like fetchJson, for an endpoint that also answers in response headers (a
// paging cursor). `header(name)` reads one; most callers never need it.
// An optional `{ visit }` pins the host and workspace to that captured visit
// and refuses to start a request once the visit is no longer current.
export async function fetchJsonPage(path, { visit } = {}) {
  if (visit && !visit.isCurrent()) {
    throw staleWorkspaceVisitError();
  }
  try {
    const target = visit ? visit.path(path) : withWorkspace(path);
    return await boundedFetch(
      target,
      { headers: { accept: "application/json" } },
      {
        timeoutMs: READ_TIMEOUT_MS,
        readBody: (res) => dashboardJsonResponse(res, path),
      },
    );
  } catch (error) {
    if (isRequestTimeout(error)) {
      throw new Error(`Request timed out after ${READ_TIMEOUT_MS / 1000} seconds`);
    }
    // Fetch and response-body transport failures are TypeErrors; HTTP and JSON
    // errors describe an available server and must stay local to the panel.
    error.networkFailure = error instanceof TypeError;
    throw error;
  }
}

// ORB-10400: task-list endpoints answer a paginated envelope
// `{ items, total, limit, truncated }` so a client can tell an empty result from
// a truncated window. Accept either shape for compatibility with non-task list
// call sites that use this helper.
export function listItems(payload) {
  if (Array.isArray(payload)) return payload;
  if (payload && Array.isArray(payload.items)) return payload.items;
  return [];
}

// A supplied visit pins both host and workspace, including the serving host
// whose unprefixed path must not be rewritten for a later host selection.
// Expired visits cannot begin another request, including after waiting for
// browser press headers. An independent card may also provide writeRefusal for
// its captured host instead of the rail's host.
export function requestJson(path, method, body, visit, { ignoreSuccessBody = false } = {}) {
  if (visit && !visit.isCurrent()) {
    return Promise.reject(staleWorkspaceVisitError());
  }
  const headers = { accept: "application/json" };
  const opts = {
    method,
    headers,
  };
  if (body !== undefined) {
    headers["content-type"] = "application/json";
    opts.body = JSON.stringify(body);
  }
  const target = visit ? visit.path(path) : withWorkspace(path);
  const refusal = isHostAddressedPath(target) && method !== "GET"
    ? (visit?.writeRefusal ? visit.writeRefusal() : hostWriteRefusal()) : "";
  if (refusal) {
    const error = new Error(refusal);
    error.code = "authorization_denied";
    return Promise.reject(error);
  }
  const readRequestBody = async (res) => {
    // Some writes need only the status: once accepted, a broken response body
    // must not turn a committed mutation into an apparent failure.
    if (res.ok && ignoreSuccessBody) return { res, text: null };
    try {
      return { res, text: await res.text() };
    } catch (bodyError) {
      // The status arrived but the body stream failed or timed out. A 2xx means
      // the server already committed the mutation (a notice post commits before
      // it constructs HTTP 200), so return the failure for the handler below to
      // mark accepted without `boundedFetch` tagging it as a lost write.
      if (!res.ok) throw bodyError;
      return { res, bodyError };
    }
  };
  let press = {};
  let fetchStarted = false;
  const traceId = method === "GET" ? "" : newTraceId();
  const sent = method === "GET"
    ? ((fetchStarted = true), boundedFetch(target, opts, {
      timeoutMs: READ_TIMEOUT_MS,
      readBody: readRequestBody,
    }))
    : awaitPressHeaders(WRITE_TIMEOUT_MS).then((sentPress) => {
      if (visit && !visit.isCurrent()) throw staleWorkspaceVisitError();
      press = sentPress;
      fetchStarted = true;
      return boundedFetch(
        target,
        { ...opts, headers: { ...headers, ...press, [TRACE_ID_HEADER]: traceId } },
        {
          timeoutMs: WRITE_TIMEOUT_MS,
          readBody: readRequestBody,
        },
      );
    });
  return sent.then(({ res, text, bodyError }) => {
    if (res.ok && ignoreSuccessBody) return {};
    if (bodyError) {
      const error = new Error(`${path}: HTTP ${res.status} (response body unreadable; the write was accepted)`);
      error.status = res.status;
      error.code = "success_body_unreadable";
      error.accepted = true;
      error.cause = bodyError;
      throw error;
    }
    let body = {};
    if (text) {
      try {
        body = JSON.parse(text);
      } catch {
        body = { error: text };
      }
    }
    if (!res.ok) {
      const error = new Error(body.error || `${path}: HTTP ${res.status}`);
      // The typed code is the actionable half of a refusal: a stale conflict is
      // resolved by refreshing, an uncertain one is not. Dropping it left every
      // caller guessing from prose.
      error.status = res.status;
      if (body.code) error.code = body.code;
      if (res.status === 403 && body.code === "press_token_required") pressRefused(press);
      if (body.remedy) error.remedy = body.remedy;
      // A typed refusal can name the resource it conflicts with (a 409's
      // `run_id`); callers read those fields instead of parsing the prose.
      error.body = body;
      throw error;
    }
    return body;
  }, (error) => {
    if (method === "GET" && isRequestTimeout(error)) {
      throw new Error(`Request timed out after ${READ_TIMEOUT_MS / 1000} seconds`);
    }
    if (method !== "GET" && fetchStarted && !isNotSentError(error)) noteLostWrite(error);
    throw error;
  }).catch((error) => {
    if (method !== "GET" && !isNotSentError(error)) {
      if (fetchStarted) noteTraceId(error, traceId);
      revealFailure(error);
    }
    throw error;
  });
}

export function postJson(path, body, options) {
  return requestJson(path, "POST", body, undefined, options);
}

// A run's captured review layer before landing and what decided it: `run-option`
// is the run's own `--review`, `claim` a claimed leaf's owner, and any other
// source names the policy layer that applied (`workspace policy`, `global policy`).
export function reviewLayerText(layer) {
  if (!layer?.timing) return "";
  const source = layer.source || "unknown";
  const origin = source === "run-option" ? "run option --review"
    : source === "claim" ? "the owner's claim"
    : `${source} policy`;
  if (layer.scope === "supervisor_local") {
    return `${layer.timing} (${origin}; owner decides per claim)`;
  }
  return `${layer.timing} (${origin})`;
}

// A drain or ship receipt's notices, one line each, as `orbit run auto` and
// `orbit run ship` print them: `warning` (host throttle, validation
// environment, backlog for another OS, unset execution.env.pass variables)
// and `note` (no required validation) carry one notice per line.
export function submissionNoticeLines(result) {
  const lines = (value, label) => String(value || "").split("\n").filter(Boolean).map((line) => `${label}: ${line}`);
  return [...lines(result?.warning, "Warning"), ...lines(result?.note, "Note")];
}

export function patchJson(path, body) {
  return requestJson(path, "PATCH", body);
}

// Plain words for a `force_overridable` refusal, from its structured
// `guard` and facts — never from the refusal's message text.
export function forceOverrideGuardText(body) {
  if (!body || typeof body !== "object") return "A guard refused this change.";
  if (body.guard === "run_still_owns_task") {
    const run = body.run_id ? `Run ${body.run_id}` : "A run";
    return body.run_state
      ? `${run} is still ${body.run_state} and owns this task.`
      : `${run} is still running and owns this task.`;
  }
  if (body.guard === "delete_outside_proposed_or_rejected") {
    return body.task_status
      ? `This task is in ${body.task_status}; only proposed or rejected tasks can be deleted without forcing.`
      : "Only proposed or rejected tasks can be deleted without forcing.";
  }
  return "A guard refused this change and forcing would override it.";
}

// Apply the same HTTP/error contract to direct and combined reads.
async function dashboardJsonResponse(res, path) {
  if (!res.ok) {
    const text = await res.text();
    let message = `${path}: HTTP ${res.status}`;
    let code = null;
    let remedy = null;
    // Orbit's own 404s name what is missing. A route this host's Orbit does not
    // serve answers with no error text (an empty body, or `{"error":""}` from
    // json_client_error), so it is read as a host without the view.
    let routeMissing = res.status === 404;
    try {
      const body = JSON.parse(text);
      if (body && body.error) {
        message = body.error;
        routeMissing = false;
      }
      if (body && typeof body.code === "string") code = body.code;
      // A read the server could not serve can name what to do next (wait out
      // a server that ran out of open files); the panel note shows it in
      // place of its default retry advice.
      if (body && typeof body.remedy === "string" && body.remedy) remedy = body.remedy;
    } catch (_) {}
    const error = new Error(message);
    error.status = res.status;
    if (code) error.code = code;
    if (remedy) error.remedy = remedy;
    if (routeMissing) error.routeMissing = true;
    throw error;
  }
  return { body: await res.json(), header: (name) => res.headers.get(name) };
}

// Combine only the due chrome reads. No completed-read cache, timers or retry
// policy lives here: each consumer keeps its existing visit and failure guards.
export function fetchDashboardChrome({ routines, failures, since }) {
  const query = new URLSearchParams({ routines: String(routines), failures: String(failures), since });
  const visit = captureWorkspaceVisit();
  const envelope = fetchJson(`/api/dashboard/chrome?${query}`).catch(error => {
    // Older forwarded hosts keep their original direct-read behavior.
    if (error.routeMissing) return null;
    throw error;
  });
  const component = (name, path) => {
    const request = envelope.then(payload => {
      if (payload === null) {
        if (!visit.isCurrent()) throw new Error("The host or workspace changed before the read began");
        return fetchJson(path);
      }
      const reply = payload[name];
      return dashboardJsonResponse(new Response(reply.body, { status: reply.status }), path).then(page => page.body);
    });
    // A panel already in flight may keep its earlier read. Its unused
    // component must not become an unhandled rejection; consumers still see
    // and handle the original promise and error.
    void request.catch(() => {});
    return request;
  };
  return {
    notices: component("notices", "/api/notices"),
    summary: component("summary", `/api/audit/summary?since=${encodeURIComponent(since)}`),
    routines: routines ? component("routines", "/api/routines") : null,
    failures: failures ? component("failures", "/api/jobs/failure-streaks") : null,
  };
}
