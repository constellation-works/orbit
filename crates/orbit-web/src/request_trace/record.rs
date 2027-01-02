//! The one log line of a request.
//!
//! The type is the limit on what the line can say: every text in it is fixed
//! in this program, a route pattern, a code of a fixed form or the registered
//! name of a host. No address, header, body or word of the operator fits in.

use axum::http::{Method, StatusCode};
use std::time::Duration;

use super::action::Action;

/// The target operators filter these lines by.
const TARGET: &str = "orbit.http";

/// A read that takes longer leaves a line.
pub(super) const SLOW_READ: Duration = Duration::from_secs(5);

/// The route of a request no route matched.
const UNMATCHED: &str = "<unmatched>";

const MAX_CODE_BYTES: usize = 64;

/// A refusal's stable code.
#[derive(Debug)]
pub(super) struct Code(String);

impl Code {
    /// The code an answer carries, or a general one for its status when the
    /// answer has none or has something else in its place.
    pub(super) fn of(status: StatusCode, carried: Option<&str>) -> Self {
        let carried = carried.filter(|code| {
            (1..=MAX_CODE_BYTES).contains(&code.len())
                && code
                    .bytes()
                    .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
        });
        Self(carried.unwrap_or_else(|| general_code(status)).to_string())
    }
}

/// What one request did.
#[derive(Debug)]
pub(super) struct RequestRecord {
    pub(super) method: &'static str,
    /// The route pattern; `None` when no route matched.
    pub(super) route: Option<String>,
    /// The button pressed; `None` for a read.
    pub(super) action: Option<Action>,
    /// `None` when the client left before the answer.
    pub(super) status: Option<StatusCode>,
    pub(super) code: Option<Code>,
    pub(super) duration: Duration,
    /// The registered name of the host the request was sent on to.
    pub(super) forward_host: Option<String>,
}

impl RequestRecord {
    /// The action in words with the task or run it was about.
    fn subject(&self, task_id: Option<&str>, run_id: Option<&str>) -> String {
        let Some(action) = self.action else {
            let route = self.route.as_deref().unwrap_or(UNMATCHED);
            return format!("{} {route}", self.method);
        };
        let words = action.words;
        let named = task_id
            .and_then(|id| name_after(words, "task", id))
            .or_else(|| run_id.and_then(|id| name_after(words, "run", id)));
        match (named, task_id) {
            (Some(named), _) => named,
            (None, Some(id)) => format!("{words} for task {id}"),
            (None, None) => words.to_string(),
        }
    }

    /// Write the line when this request leaves one: every write, and a read
    /// that failed or was slow.
    pub(super) fn write(self, task_id: Option<&str>, run_id: Option<&str>) {
        let failed = self.status.is_some_and(|status| status.is_server_error());
        let slow = self.duration > SLOW_READ;
        if self.action.is_none() && !failed && !slow {
            return;
        }
        let refused = self
            .status
            .is_none_or(|status| status.is_client_error() || status.is_server_error());
        let message = format!(
            "{}: {}",
            self.subject(task_id, run_id),
            match self.status {
                None => "the client left before the answer",
                Some(_) if failed => "failed",
                Some(status) if status.is_client_error() => "refused",
                Some(_) if self.action.is_none() => "slow",
                Some(_) => "done",
            }
        );
        let route = self.route.as_deref().unwrap_or(UNMATCHED);
        let action = self.action.map(|action| action.name);
        let status = self.status.map(|status| status.as_u16());
        let code = self.code.as_ref().map(|code| code.0.as_str());
        let duration_ms = u64::try_from(self.duration.as_millis()).unwrap_or(u64::MAX);
        let aborted = self.status.is_none();
        macro_rules! line {
            ($level:ident) => {
                tracing::$level!(
                    target: TARGET,
                    action,
                    method = self.method,
                    route,
                    status,
                    code,
                    duration_ms,
                    forward_host = self.forward_host.as_deref(),
                    aborted,
                    "{message}"
                )
            };
        }
        if refused || self.action.is_none() {
            line!(warn);
        } else {
            line!(info);
        }
    }
}

fn general_code(status: StatusCode) -> &'static str {
    match status.as_u16() {
        400 => "bad_request",
        401 => "unauthorized",
        403 => "forbidden",
        404 => "not_found",
        405 => "method_not_allowed",
        409 => "conflict",
        413 => "body_too_large",
        415 => "unsupported_media_type",
        422 => "unprocessable",
        429 => "too_many_requests",
        502 => "bad_gateway",
        503 => "unavailable",
        504 => "gateway_timeout",
        500..=599 => "internal_error",
        _ => "refused",
    }
}

/// `words` with `id` after the word `noun`: "Move task ORB-1 to backlog".
/// `None` when the words do not have it.
fn name_after(words: &str, noun: &str, id: &str) -> Option<String> {
    let mut found = false;
    let named: Vec<String> = words
        .split(' ')
        .map(|word| {
            if word == noun && !found {
                found = true;
                format!("{word} {id}")
            } else {
                word.to_string()
            }
        })
        .collect();
    found.then(|| named.join(" "))
}

/// The method as fixed text. The dashboard serves no other.
pub(super) fn method_name(method: &Method) -> &'static str {
    match *method {
        Method::GET => "GET",
        Method::HEAD => "HEAD",
        Method::POST => "POST",
        Method::PUT => "PUT",
        Method::PATCH => "PATCH",
        Method::DELETE => "DELETE",
        Method::OPTIONS => "OPTIONS",
        _ => "OTHER",
    }
}
