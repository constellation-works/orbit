import { READ_TIMEOUT_MS, boundedFetch } from "./fetch.js";
import { TRACE_ID_HEADER, newTraceId } from "./trace-id.js";

// Press binding: an operator dashboard takes a write only from a browser the
// operator enrolled. A ticket arrives once in the URL fragment and is traded
// for a token. The token lives in localStorage, which is separated by port
// (a loopback cookie is not), and goes out in a header with each write.
const PRESS_TOKEN_KEY = "orbit.dashboard.pressToken";
// The signature identifies a refused token without retaining the full credential.
const PRESS_REFUSED_PREFIX = "orbit.dashboard.pressRefused.";
const refusedPressTokens = new Set();
const PRESS_TICKET_PREFIX = "#press-ticket=";

// Runs before anything reads the hash, so the ticket is out of the address
// bar and the history entry before the router or a link can copy it.
function takePressTicket() {
  const hash = window.location.hash;
  if (!hash.startsWith(PRESS_TICKET_PREFIX)) return "";
  window.history.replaceState(window.history.state, "", window.location.pathname + window.location.search);
  return hash.slice(PRESS_TICKET_PREFIX.length);
}

async function enrolPress(ticket) {
  if (!ticket) return;
  try {
    const token = await boundedFetch(
      "/api/session",
      {
        method: "POST",
        headers: { accept: "application/json", "content-type": "application/json", [TRACE_ID_HEADER]: newTraceId() },
        body: JSON.stringify({ ticket }),
      },
      {
        timeoutMs: READ_TIMEOUT_MS,
        readBody: async (res) => {
          if (!res.ok) return null;
          const body = await res.json();
          return typeof body?.token === "string" && body.token ? body.token : null;
        },
      },
    );
    if (token) window.localStorage.setItem(PRESS_TOKEN_KEY, token);
  } catch {
    /* A refused or failed trade leaves this browser as it was. */
  }
}

const pressEnrolment = enrolPress(takePressTicket());

// A token is `<16 hex digits of issue time in seconds><32 hex digits>.<64 hex
// digits>` and the server admits it for eight hours from that issue time
// (`TOKEN_LIFETIME_SECS` in `press_binding.rs`). Reading the age here keeps an
// expired or pre-upgrade token from passing as an enrolment; the server still
// decides every write.
const PRESS_TOKEN_SHAPE = /^([0-9a-f]{16})[0-9a-f]{32}\.[0-9a-f]{64}$/;
const PRESS_TOKEN_LIFETIME_MS = 8 * 60 * 60 * 1000;

// The issue time is the serving host's clock, so the age is measured on that
// clock: this browser's own may be minutes off, and a remote browser's often
// is. `hostClockOffsetMs` is the host clock minus this one, read from the
// `Date` header of the host's `/healthz`; null until read.
let hostClockOffsetMs = null;
let hostClockRead = null;

function readHostClock() {
  hostClockRead ??= boundedFetch("/healthz", { cache: "no-store" }, { timeoutMs: READ_TIMEOUT_MS })
    .then((res) => {
      const host = Date.parse(res.headers.get("date") ?? "");
      if (Number.isFinite(host)) hostClockOffsetMs = host - Date.now();
    })
    .catch(() => {
      /* The clock stays unread; the server judges the token. */
    })
    .finally(() => {
      if (hostClockOffsetMs === null) hostClockRead = null;
    });
  return hostClockRead;
}

function pressTokenLive(token) {
  const issued = Number.parseInt(PRESS_TOKEN_SHAPE.exec(token || "")?.[1] ?? "", 16);
  if (!Number.isSafeInteger(issued)) return false;
  // Without the host's clock the age is unknown, and a wrong guess would
  // withhold a token the host still admits: let the server judge. A token
  // dated after the host's clock is the same case.
  if (hostClockOffsetMs === null) return true;
  return Date.now() + hostClockOffsetMs - issued * 1000 < PRESS_TOKEN_LIFETIME_MS;
}

function storedPressToken() {
  try {
    return window.localStorage.getItem(PRESS_TOKEN_KEY) || "";
  } catch {
    return "";
  }
}

function livePressToken() {
  const token = storedPressToken();
  if (!pressTokenLive(token) || refusedPressTokens.has(token)) return "";
  try {
    return window.localStorage.getItem(PRESS_REFUSED_PREFIX + token.slice(-64)) ? "" : token;
  } catch {
    return "";
  }
}

/// Whether this browser holds a press token the server can still admit. Wait
/// on `pressHeaders()` first to count a trade still in flight and to read the
/// host's clock.
export function pressEnrolled() {
  return Boolean(livePressToken());
}

/// The header carrying this browser's press token, for a write. Waits for a
/// trade in flight; empty when the browser is not enrolled or the token has
/// expired.
export async function pressHeaders() {
  await pressEnrolment;
  if (hostClockOffsetMs === null && storedPressToken()) await readHostClock();
  const token = livePressToken();
  return token ? { "x-orbit-press-token": token } : {};
}

/// Mark only the sent token as refused on a `press_token_required` response.
/// Leave the shared current token in place so a new enrolment in another tab
/// survives. A `press_verification_unavailable` response leaves enrolment intact.
export function pressRefused(sent) {
  const token = sent?.["x-orbit-press-token"];
  if (!token) return;
  refusedPressTokens.add(token);
  try {
    window.localStorage.setItem(PRESS_REFUSED_PREFIX + token.slice(-64), "1");
  } catch {
    /* Keep the refusal in this tab if storage cannot record it. */
  }
}
