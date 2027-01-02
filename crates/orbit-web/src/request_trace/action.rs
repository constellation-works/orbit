//! The fixed name of every button that changes something.
//!
//! A name comes from the route and the method, and where one route serves
//! several buttons, from a fixed word in the body. The body is only ever
//! compared with the words below, so nothing the page sends becomes a name.

use axum::http::Method;
use orbit_types::task::is_valid_orb_task_id;
use serde_json::Value;

use super::write_route::WRITE_ROUTES;

/// A button: its stable name and the words its log line starts with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Action {
    pub(super) name: &'static str,
    pub(super) words: &'static str,
}

/// What tells one button from another on a shared route.
#[derive(Clone, Copy, Debug)]
pub(super) enum Sign {
    /// The body's key holds exactly this text.
    Says(&'static str, &'static str),
    /// The body's key holds this flag.
    Flag(&'static str, bool),
    /// The body has the key, whatever it holds.
    Has(&'static str),
    /// The body lacks the key.
    Lacks(&'static str),
}

impl Sign {
    fn is_in(self, body: &Value) -> bool {
        match self {
            Self::Says(key, word) => body.get(key).and_then(Value::as_str) == Some(word),
            Self::Flag(key, set) => body.get(key).and_then(Value::as_bool) == Some(set),
            Self::Has(key) => body.get(key).is_some_and(|value| !value.is_null()),
            Self::Lacks(key) => body.is_object() && body.get(key).is_none_or(Value::is_null),
        }
    }
}

/// One write route: the button it serves, and the others that share it. The
/// first sign found in the body decides.
#[derive(Debug)]
pub(super) struct WriteRoute {
    method: Method,
    /// As registered on the API router, without the `/api` prefix.
    pattern: &'static str,
    action: Action,
    shared: &'static [(Sign, Action)],
    /// A `POST` that only reads: logged like a read.
    pub(super) reads: bool,
}

impl WriteRoute {
    /// Whether the body decides which button was pressed.
    pub(super) fn reads_body(&self) -> bool {
        !self.shared.is_empty()
    }

    /// The button, given the request's body when it was read.
    pub(super) fn action(&self, body: Option<&Value>) -> Action {
        body.and_then(|body| self.shared.iter().find(|(sign, _)| sign.is_in(body)))
            .map_or(self.action, |(_, action)| *action)
    }
}

/// Where a request went: its route as registered, and what the path names.
#[derive(Debug, Default)]
pub(super) struct Target {
    /// The route pattern, `/api` included. `None` when no route matched.
    pub(super) route: Option<String>,
    pub(super) write: Option<&'static WriteRoute>,
    pub(super) task_id: Option<String>,
    pub(super) run_id: Option<String>,
}

pub(super) const fn action(name: &'static str, words: &'static str) -> Action {
    Action { name, words }
}

pub(super) const fn write(
    method: Method,
    pattern: &'static str,
    name: &'static str,
    words: &'static str,
) -> WriteRoute {
    shared(method, pattern, name, words, &[])
}

pub(super) const fn shared(
    method: Method,
    pattern: &'static str,
    name: &'static str,
    words: &'static str,
    shared: &'static [(Sign, Action)],
) -> WriteRoute {
    WriteRoute {
        method,
        pattern,
        action: action(name, words),
        shared,
        reads: false,
    }
}

pub(super) const fn reading(
    pattern: &'static str,
    name: &'static str,
    words: &'static str,
) -> WriteRoute {
    WriteRoute {
        method: Method::POST,
        pattern,
        action: action(name, words),
        shared: &[],
        reads: true,
    }
}

/// Read a request's target. `matched` is the router's pattern for `path`. A
/// forwarded write is looked up by the path it has on the other host, so both
/// hosts name the same button.
pub(super) fn target(method: &Method, matched: Option<&str>, path: &str) -> Target {
    let Some(matched) = matched else {
        return Target::default();
    };
    let forwarded = ["/api/on/{host}", "/api/on-id/{host}"]
        .into_iter()
        .find(|prefix| {
            matched
                .strip_prefix(prefix)
                .is_some_and(|rest| rest == "/{*rest}")
        });
    let (prefix, path) = match forwarded {
        // `/api`, `on` and the host stand before the forwarded path.
        Some(prefix) => (prefix, path.splitn(5, '/').nth(4).unwrap_or_default()),
        None => ("/api", path.strip_prefix("/api/").unwrap_or_default()),
    };
    let segments: Vec<&str> = path.split('/').collect();
    let write = WRITE_ROUTES
        .iter()
        .filter(|route| route.method == *method && matches(route.pattern, &segments))
        .max_by_key(|route| {
            route
                .pattern
                .split('/')
                .filter(|part| !is_capture(part))
                .count()
        });
    let (task_id, run_id) = match segments.as_slice() {
        ["tasks" | "residents", id, ..] | ["metrics", "task", id] => (Some(*id), None),
        ["runs" | "job-runs", id, ..] => (None, Some(*id)),
        _ => (None, None),
    };
    Target {
        route: Some(match write {
            Some(write) => format!("{prefix}{}", write.pattern),
            None => matched.to_string(),
        }),
        write,
        task_id: task_id
            .filter(|id| is_valid_orb_task_id(id))
            .map(str::to_string),
        run_id: run_id.filter(|id| is_run_id(id)).map(str::to_string),
    }
}

fn matches(pattern: &str, segments: &[&str]) -> bool {
    let mut pattern = pattern.trim_start_matches('/').split('/');
    segments.iter().all(|segment| {
        pattern
            .next()
            .is_some_and(|part| part == *segment || (is_capture(part) && !segment.is_empty()))
    }) && pattern.next().is_none()
}

fn is_capture(part: &str) -> bool {
    part.starts_with('{')
}

/// `jrun-<date>-<time>` and an optional short suffix.
fn is_run_id(id: &str) -> bool {
    let mut parts = id.split('-');
    let digits = |part: Option<&str>, len: usize| {
        part.is_some_and(|part| part.len() == len && part.bytes().all(|byte| byte.is_ascii_digit()))
    };
    parts.next() == Some("jrun")
        && digits(parts.next(), 8)
        && digits(parts.next(), 4)
        && id.len() <= 40
        && parts.all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
}
