//! Observation has no path to a publisher, a merger or a branch update.

use orbit_common::OrbitError;
use serde_json::{Value, json};
use std::path::Path;

use super::answer::{MergeCapabilities, PullRequestStatus, PullRequestSummary};
use super::{Query, Reader, StatusAnswer, StatusQuery};
use crate::context::HostEnvironment;
use crate::executor::automation::vcs::operations;

enum Source<'a> {
    Bound {
        reader: &'a dyn Reader,
        fallback: Option<Box<dyn Reader + 'a>>,
    },
    Private(Box<dyn Reader + 'a>),
}

/// A borrowed view with no publication or merge capability.
pub struct ReadView<'a> {
    source: Source<'a>,
}

impl<'a> ReadView<'a> {
    pub fn new(reader: &'a dyn Reader) -> Self {
        Self {
            source: Source::Bound {
                reader,
                fallback: None,
            },
        }
    }

    pub fn status(&self, query: StatusQuery<'_>) -> Result<PullRequestStatus, OrbitError> {
        let answer = self.reader().observe(query)?;
        Ok(PullRequestStatus::from_status_response(&answer.0))
    }

    pub(in crate::executor::automation::vcs) fn view(
        &self,
        workspace: &Path,
        selector: &str,
    ) -> Result<PullRequestStatus, OrbitError> {
        let response = self.read(Query::View {
            workspace,
            selector,
        })?;
        PullRequestStatus::from_view_response(&response)
    }

    pub(super) fn list(
        &self,
        workspace: &Path,
        head: &str,
    ) -> Result<Vec<PullRequestSummary>, OrbitError> {
        let response = self.read(Query::List { workspace, head })?;
        PullRequestSummary::list_from_response(&response)
    }

    pub(super) fn list_open(
        &self,
        workspace: &Path,
    ) -> Result<(Vec<PullRequestSummary>, usize, bool), OrbitError> {
        let response = self.read(Query::ListOpen { workspace })?;
        let listed = PullRequestSummary::list_from_response(&response)?;
        let limit = response
            .get("limit")
            .and_then(Value::as_u64)
            .and_then(|value| usize::try_from(value).ok())
            .unwrap_or(operations::PR_LIST_OPEN_LIMIT);
        let reached = response
            .get("limit_reached")
            .and_then(Value::as_bool)
            .unwrap_or(listed.len() >= limit);
        Ok((listed, limit, reached))
    }

    pub(super) fn capabilities(
        &self,
        workspace: &str,
        number: &str,
    ) -> Result<MergeCapabilities, OrbitError> {
        let response = self.read(Query::Capabilities { workspace, number })?;
        MergeCapabilities::from_response(&response)
    }

    /// The check-wait fast path needs current PR identity and state even
    /// while commit check runs stay pending. It already has check-run
    /// evidence, so this read skips the separate full rollup request.
    pub(in crate::executor::automation::vcs) fn wait_identity(
        &self,
        workspace: &Path,
        number: &str,
        deadline_ms: u64,
    ) -> Result<PullRequestStatus, OrbitError> {
        let answer = self.read(Query::WaitIdentity {
            workspace,
            number,
            deadline_ms,
        })?;
        Ok(PullRequestStatus::from_status_response(&answer))
    }

    pub(in crate::executor::automation::vcs) fn required_checks(
        &self,
        input: Value,
    ) -> Result<Value, OrbitError> {
        self.read(Query::RequiredChecks(input))
    }

    pub(super) fn commit_check_runs(&self, input: Value) -> Result<Value, OrbitError> {
        self.read(Query::CommitCheckRuns(input))
    }

    pub(super) fn current_gates(&self, input: Value) -> Result<Value, OrbitError> {
        self.read(Query::CurrentGates(input))
    }

    fn read(&self, query: Query<'_>) -> Result<Value, OrbitError> {
        match &self.source {
            Source::Bound {
                reader,
                fallback: Some(private),
            } => {
                let retry = query.clone();
                match reader.read(query) {
                    Err(OrbitError::PrReaderStatusOnly) => private.read(retry),
                    result => result,
                }
            }
            Source::Bound { reader, .. } => reader.read(query),
            Source::Private(port) => port.read(query),
        }
    }

    fn reader(&self) -> &dyn Reader {
        match &self.source {
            Source::Bound { reader, .. } => *reader,
            Source::Private(port) => port.as_ref(),
        }
    }
}

/// Adapt the private status operation for older custom hosts.
pub struct HostReader<'a, H: ?Sized> {
    host: &'a H,
}

impl<'a, H: HostEnvironment + ?Sized> HostReader<'a, H> {
    pub fn new(host: &'a H) -> Self {
        Self { host }
    }
}

impl<H: HostEnvironment + ?Sized> Reader for HostReader<'_, H> {
    fn observe(&self, query: StatusQuery<'_>) -> Result<StatusAnswer, OrbitError> {
        let (operation, input) = query.into_operation();
        self.host
            .run_private_vcs_operation(operation, input)
            .map(StatusAnswer::from_response)
    }

    fn read(&self, query: Query<'_>) -> Result<Value, OrbitError> {
        let (operation, input) = query.into_operation();
        self.host.run_private_vcs_operation(operation, input)
    }
}

impl StatusQuery<'_> {
    /// One wire representation for both transports, including omitted keys.
    pub fn into_operation(self) -> (&'static str, Value) {
        let mut input =
            json!({"pr": self.number, "workspace_path":self.workspace.to_string_lossy()});
        if let Some(deadline) = self.deadline_ms {
            input["deadline_ms"] = json!(deadline);
        }
        if self.final_pass {
            input[operations::FINAL_PASS_FIELD] = json!(true);
        }
        (operations::PR_STATUS, input)
    }
}

impl Query<'_> {
    pub fn into_operation(self) -> (&'static str, Value) {
        match self {
            Self::View {
                workspace,
                selector,
            } => (
                operations::PR_VIEW,
                json!({"pr":selector, "workspace_path":workspace}),
            ),
            Self::List { workspace, head } => (
                operations::PR_LIST,
                json!({"head": head, "state":"open","workspace_path":workspace}),
            ),
            Self::ListOpen { workspace } => (
                operations::PR_LIST_OPEN,
                json!({"workspace_path":workspace}),
            ),
            Self::Capabilities { workspace, number } => (
                operations::PR_MERGE_CAPABILITIES,
                json!({"pr": number, "workspace_path":workspace}),
            ),
            Self::WaitIdentity {
                workspace,
                number,
                deadline_ms,
            } => (
                operations::PR_STATUS,
                json!({
                    "pr": number, "workspace_path": workspace.to_string_lossy(),
                    "deadline_ms":deadline_ms, "identity_only":true
                }),
            ),
            Self::RequiredChecks(input) => (operations::PR_REQUIRED_CHECKS, input),
            Self::CommitCheckRuns(input) => (operations::CI_COMMIT_CHECK_RUNS, input),
            Self::CurrentGates(input) => (operations::CI_CURRENT_GATES, input),
        }
    }
}

pub(in crate::executor::automation::vcs) fn read_view<H: HostEnvironment + ?Sized>(
    host: &H,
) -> ReadView<'_> {
    match host.pr_reader() {
        Some(port) => ReadView {
            source: Source::Bound {
                reader: port,
                fallback: Some(Box::new(HostReader::new(host))),
            },
        },
        None => ReadView {
            source: Source::Private(Box::new(HostReader::new(host))),
        },
    }
}
