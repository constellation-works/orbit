// Shared bounded request primitive for dashboard transport (STD-03 §R22).
// Every read, write, enrolment exchange and probe in `shared/` reaches the
// network through `boundedFetch` so no accepted-but-silent connection can hang
// indefinitely.

// Reads keep the existing 30-second deadline.
export const READ_TIMEOUT_MS = 30_000;

// Forwarded writes through `/api/on/<host>/` and `/api/on-id/<host>/` are
// bounded at 60 s server-side (`UPSTREAM_TIMEOUT` in `api/forward.rs`); leave
// room for the first-hop SSH tunnel to open, matching `DOCTOR_TIMEOUT_MS` and
// `ATTENTION_TIMEOUT_MS`.
export const WRITE_TIMEOUT_MS = 75_000;

/// True when `error` came from a `boundedFetch` deadline abort.
export function isRequestTimeout(error) {
  return Boolean(error?.timedOut);
}

/// Run a network request under one AbortController deadline covering response
/// headers and, when `readBody` is supplied, reading the body. The timer is
/// always cleared in `finally`.
///
/// Marks the thrown error with `timedOut = true` and `timeoutMs` when the
/// deadline aborted the request.
export async function boundedFetch(
  url,
  init = {},
  { timeoutMs = READ_TIMEOUT_MS, readBody = null } = {},
) {
  const controller = new AbortController();
  const timeout = setTimeout(() => controller.abort(), timeoutMs);
  try {
    const res = await fetch(url, { ...init, signal: controller.signal });
    if (readBody) return await readBody(res);
    return res;
  } catch (error) {
    if (controller.signal.aborted) {
      if (error && typeof error === "object") {
        try {
          error.timedOut = true;
          error.timeoutMs = timeoutMs;
          throw error;
        } catch {
          // Fall through when the thrown value cannot be annotated.
        }
      }
      const timeoutError = new Error(`Request timed out after ${timeoutMs / 1000} seconds`);
      timeoutError.name = "AbortError";
      timeoutError.timedOut = true;
      timeoutError.timeoutMs = timeoutMs;
      throw timeoutError;
    }
    throw error;
  } finally {
    clearTimeout(timeout);
  }
}
