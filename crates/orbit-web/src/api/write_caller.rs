//! Resolve write attribution from the receiving dashboard or its private SSH ingress.

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use std::convert::Infallible;

use crate::state::DashboardState;

/// Only used on the private SSH stream-local path. Older dashboards used
/// `x-orbit-web-caller` on TCP, which this server ignores on every listener.
pub(super) const FORWARDED_SESSION_HEADER: &str = "x-orbit-forwarded-session";

/// Set by the router serving the owner-only Unix listener. An HTTP request
/// cannot set this extension, and local path rewrites discard it.
#[derive(Clone, Copy)]
pub(crate) struct AuthenticatedForward;

/// Attribution for a dashboard write. This carries no operator capability.
pub(in crate::api) struct WebWriteCaller(pub(in crate::api) Option<String>);

impl WebWriteCaller {
    fn resolve(state: &DashboardState, parts: &Parts) -> Self {
        let Some(local) = state.operator_session_id() else {
            return Self(None);
        };
        let forwarded = parts
            .extensions
            .get::<AuthenticatedForward>()
            .and_then(|_| {
                let all = parts.headers.get_all(FORWARDED_SESSION_HEADER);
                let mut values = all.iter();
                let caller = values.next()?.to_str().ok()?;
                (values.next().is_none() && valid_session_id(caller)).then_some(caller)
            });
        Self(Some(forwarded.unwrap_or(local).to_owned()))
    }
}

impl FromRequestParts<DashboardState> for WebWriteCaller {
    type Rejection = Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &DashboardState,
    ) -> Result<Self, Infallible> {
        Ok(Self::resolve(state, parts))
    }
}

/// The three decimal fields emitted by `audit_execution_id` are the
/// timestamp, process ID and sequence.
fn valid_session_id(caller: &str) -> bool {
    let Some(fields) = caller
        .strip_prefix("web-operator-")
        .filter(|_| caller.len() <= 128)
    else {
        return false;
    };
    let mut fields = fields.split('-');
    (0..3).all(|_| {
        fields.next().is_some_and(|field| {
            !field.is_empty() && field.bytes().all(|byte| byte.is_ascii_digit())
        })
    }) && fields.next().is_none()
}
