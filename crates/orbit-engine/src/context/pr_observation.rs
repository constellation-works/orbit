//! Capabilities selected by the run host for one PR operation.

use orbit_common::OrbitError;
use serde_json::Value;
use std::path::Path;

/// One full status lookup. A missing deadline means the run does not wait.
#[derive(Clone, Copy, Debug)]
pub struct StatusQuery<'a> {
    pub workspace: &'a Path,
    pub number: &'a str,
    pub deadline_ms: Option<u64>,
    /// Hosted checks the review explicitly owes on the candidate.
    pub owed_hosted_checks: &'a [String],
    /// Only Core-resource reads can use the delivery reserve. GraphQL cannot.
    pub final_pass: bool,
}

/// No mutation can be expressed through a read query.
#[derive(Clone, Debug)]
pub enum Query<'a> {
    View {
        workspace: &'a Path,
        selector: &'a str,
    },
    List {
        workspace: &'a Path,
        head: &'a str,
    },
    ListOpen {
        workspace: &'a Path,
    },
    Capabilities {
        workspace: &'a str,
        number: &'a str,
    },
    WaitIdentity {
        workspace: &'a Path,
        number: &'a str,
        deadline_ms: u64,
    },
    /// PR status fields plus GraphQL rollup only, deferring any REST fallback.
    HoldStatus {
        workspace: &'a Path,
        number: &'a str,
        deadline_ms: Option<u64>,
    },
    /// Includes the caller's policy, base, deadline and final-pass options.
    RequiredChecks(Value),
    /// The check runs reported on one commit.
    CommitCheckRuns(Value),
    /// The gates the base branch's policy sets for one head.
    CurrentGates(Value),
}

/// Existing status-only readers implement only [`Self::observe`]. The
/// default [`Self::read`] returns [`OrbitError::PrReaderStatusOnly`] so
/// host-bound read views can keep routing non-status reads through the
/// host's private read transport without granting mutation authority, while
/// direct [`ReadView::new`](crate::pr::ReadView::new) callers still fail closed.
pub trait Reader: Send + Sync {
    fn observe(&self, query: StatusQuery<'_>) -> Result<StatusAnswer, OrbitError>;

    fn read(&self, _query: Query<'_>) -> Result<Value, OrbitError> {
        Err(OrbitError::PrReaderStatusOnly)
    }
}

/// The response to one private PR status operation.
pub struct StatusAnswer(pub(crate) Value);

impl StatusAnswer {
    pub fn from_response(response: Value) -> Self {
        Self(response)
    }
}

/// A publication cannot request a merge, rerun checks or update a branch.
pub enum Publication {
    Create(Value),
    AddLabels(Value),
    EditBody(Value),
    Ready(Value),
    Close(Value),
}

pub trait Publisher: Send + Sync {
    /// Check the grant before recording durable intent. Recheck at send.
    fn authorize(&self, _publication: &Publication) -> Result<(), OrbitError> {
        Ok(())
    }

    fn publish(&self, publication: Publication) -> Result<Value, OrbitError>;
}

/// Only the engine can construct the request after checking the delivery pin.
pub struct MergeRequest(pub(crate) Value);

impl MergeRequest {
    pub fn input(&self) -> &Value {
        &self.0
    }
}

pub trait Merger: Send + Sync {
    /// Check the grant before recording durable intent. Recheck at send.
    fn authorize(&self) -> Result<(), OrbitError> {
        Ok(())
    }

    fn merge(&self, request: MergeRequest) -> Result<Value, OrbitError>;
}

/// A missing grant must never fall back to a different transport. Hosts
/// predating the split can explicitly use their private operation adapter.
pub enum Binding<'a, T: ?Sized> {
    Bound(&'a T),
    Unavailable,
    Private,
}

/// A single caller budget covers quota admission, authentication and retries.
pub struct Budget<'a> {
    pub started: std::time::Instant,
    pub timeout_ms: u64,
    pub remaining: Box<dyn FnOnce(u64) -> Result<u64, OrbitError> + 'a>,
}

/// Provider boundary used by the shared wire protocol for one bound operation.
pub trait Transport: Send + Sync {
    fn send(
        &self,
        request: &orbit_exec::ExecRequest,
        budget: Option<Budget<'_>>,
    ) -> Result<orbit_exec::ExecutionResult, OrbitError>;

    fn decode(&self, stdout: &str) -> serde_json::Result<Value>;
}
