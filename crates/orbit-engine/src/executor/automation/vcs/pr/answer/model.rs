//! The typed pull-request answers and the check-state classifiers.

use orbit_common::OrbitError;
use orbit_types::workflow::RequiredGate;
use serde_json::{Value, json};

use super::read::{
    base_failures, check_status_token, configured_required_checks, failed_check_history,
    number_selector, poll_token, reported, status_check_rollup,
};
use crate::executor::automation::vcs::operations;
use crate::executor::automation::vcs::pr::diagnostics;

/// One pull request as `pr.status` (or, with fewer fields, `pr.view`)
/// reports it.
///
/// Identity and evidence text is trimmed to preserve the existing readers.
/// State tokens and the few exact comparisons retain provider whitespace;
/// normalizing those would change merge authorization or output.
#[derive(Clone, Debug)]
pub struct PullRequestStatus {
    /// The pull request number.
    pub number: Option<u64>,
    /// The engine historically also accepts signed and string PR selectors.
    pub(in crate::executor::automation::vcs) number_selector: Option<String>,
    /// The pull request's web URL.
    pub url: Option<String>,
    /// Exact live body from the view operation, used to authorize draft recovery.
    pub(crate) body: Option<String>,
    /// The provider's state: `OPEN`, `CLOSED` or `MERGED`.
    pub state: Option<String>,
    /// Explicit automatic merge intent; absent metadata stays uncertain.
    pub auto_merge_enabled: Option<bool>,
    /// The head branch name.
    pub head_branch: Option<String>,
    /// The head commit.
    pub head_sha: Option<String>,
    /// The base branch name.
    pub base_branch: Option<String>,
    /// The live base branch tip reported by the provider (`baseRef.target.oid`),
    /// never the stale PR snapshot `baseRefOid`.
    pub base_sha: Option<String>,
    /// The commit a merged pull request landed as.
    pub merge_commit: Option<String>,
    /// Exact strings used by the original lease, supersede and merge readers.
    pub(in crate::executor::automation::vcs) exact_head_branch: Option<String>,
    pub(in crate::executor::automation::vcs) exact_head_sha: Option<String>,
    pub(in crate::executor::automation::vcs) exact_merge_commit: Option<String>,
    /// Whether the provider returned a PR object rather than missing/scalar metadata.
    pub(in crate::executor::automation::vcs) identity_metadata_readable: bool,
    /// Explicit GraphQL absence; missing or malformed merge metadata stays unknown.
    pub(in crate::executor::automation::vcs) merge_commit_absent: bool,
    /// Explicit GraphQL absence of a merge timestamp.
    pub(in crate::executor::automation::vcs) merged_at_absent: bool,
    /// The provider-reported merge timestamp, when one exists.
    pub merged_at: Option<String>,
    pub(crate) merge_state_status: Option<String>,
    /// Explicit provider `isDraft: true`. Absent, false, or any other value
    /// is not a draft, so an older answer that omits the field stays ready.
    pub(crate) is_draft: bool,
    pub(crate) review_decision: ReviewDecision,
    /// `None` when the rollup is absent or malformed. An empty or `null`
    /// rollup is `Some` with no checks: no check has been reported yet.
    pub(crate) status_checks: Option<Vec<StatusCheck>>,
    /// The provider's answer as received, for allowlisted diagnostic projection.
    /// No decision may read it, and it must not be persisted wholesale.
    raw: Value,
}

impl PullRequestStatus {
    /// Explicit provider evidence that neither merge commit nor merge time exists.
    /// Missing metadata cannot authenticate an unchanged open publication.
    pub fn merge_absence_confirmed(&self) -> bool {
        self.merge_commit_absent && self.merged_at_absent
    }

    /// Parse a `pr.status` response. A response without `pull_request`
    /// reads as a pull request that reported nothing.
    pub fn from_status_response(response: &Value) -> Self {
        Self::parse(response.get("pull_request").cloned().unwrap_or(Value::Null))
    }

    /// Parse a `pr.view` response, which must carry `pull_request`.
    pub(in crate::executor::automation::vcs) fn from_view_response(
        response: &Value,
    ) -> Result<Self, OrbitError> {
        let pull_request = response.get("pull_request").ok_or_else(|| {
            OrbitError::Execution(
                "private automation VCS PR view did not return pull_request metadata".to_string(),
            )
        })?;
        Ok(Self::parse(pull_request.clone()))
    }

    fn parse(pull_request: Value) -> Self {
        let text = |field: &str| reported(pull_request.get(field));
        let exact = |field: &str| {
            pull_request
                .get(field)
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        };
        Self {
            number: pull_request.get("number").and_then(Value::as_u64),
            number_selector: pull_request.get("number").and_then(number_selector),
            url: text("url"),
            body: exact("body"),
            state: exact("state"),
            auto_merge_enabled: pull_request
                .get("autoMergeRequest")
                .map(|value| !value.is_null()),
            head_branch: text("headRefName"),
            head_sha: text("headRefOid"),
            base_branch: text("baseRefName"),
            base_sha: reported(pull_request.pointer("/baseRef/target/oid")),
            merge_commit: reported(pull_request.pointer("/mergeCommit/oid")),
            exact_head_branch: exact("headRefName"),
            exact_head_sha: exact("headRefOid"),
            exact_merge_commit: pull_request
                .pointer("/mergeCommit/oid")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
            identity_metadata_readable: pull_request.is_object(),
            merge_commit_absent: pull_request.get("mergeCommit") == Some(&Value::Null),
            merged_at_absent: pull_request.get("mergedAt") == Some(&Value::Null),
            merged_at: text("mergedAt"),
            merge_state_status: exact("mergeStateStatus"),
            is_draft: pull_request.get("isDraft") == Some(&Value::Bool(true)),
            review_decision: ReviewDecision::parse(pull_request.get("reviewDecision")),
            status_checks: status_check_rollup(pull_request.get("statusCheckRollup")),
            raw: pull_request,
        }
    }

    /// The provider's answer exactly as received, for diagnostic projection only.
    pub(in crate::executor::automation::vcs::pr) fn provider_state(&self) -> &Value {
        &self.raw
    }
}

/// The review decision a pull request reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ReviewDecision {
    /// No review decision applies. The GraphQL API reports null, and
    /// `gh pr view --json` serializes that same null as an empty string
    /// [ORB-13759].
    NotApplicable,
    /// The provider reported `APPROVED`.
    Approved,
    /// The provider reported `REVIEW_REQUIRED`.
    ReviewRequired,
    /// The provider reported `CHANGES_REQUESTED`.
    ChangesRequested,
    /// A nonempty decision this reader does not recognize, retained with
    /// its exact provider spelling for diagnostics. It cannot authorize
    /// merge or base refresh.
    Other(String),
    /// The field is absent or not a string.
    Unavailable,
}

impl ReviewDecision {
    fn parse(value: Option<&Value>) -> Self {
        match value {
            Some(Value::Null) => Self::NotApplicable,
            Some(Value::String(decision)) if decision.is_empty() => Self::NotApplicable,
            Some(Value::String(decision)) => match decision.as_str() {
                "APPROVED" => Self::Approved,
                "REVIEW_REQUIRED" => Self::ReviewRequired,
                "CHANGES_REQUESTED" => Self::ChangesRequested,
                _ => Self::Other(decision.clone()),
            },
            _ => Self::Unavailable,
        }
    }

    /// The exact provider spelling, for diagnostics only.
    pub(crate) fn provider_spelling(&self) -> Option<&str> {
        match self {
            Self::NotApplicable | Self::Unavailable => None,
            Self::Approved => Some("APPROVED"),
            Self::ReviewRequired => Some("REVIEW_REQUIRED"),
            Self::ChangesRequested => Some("CHANGES_REQUESTED"),
            Self::Other(value) => Some(value),
        }
    }
}

/// One entry of a pull request's status check rollup: a CheckRun
/// (`status`/`conclusion`) or a StatusContext (`state`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StatusCheck {
    /// The CheckRun's name or the StatusContext's context, trimmed.
    pub(crate) name: Option<String>,
    /// The CheckRun's workflow, trimmed.
    pub(crate) workflow_name: Option<String>,
    /// The CheckRun's app identity (`checkSuite.app.databaseId`), when reported.
    pub(in crate::executor::automation::vcs) app_id: Option<u64>,
    /// True for a GitHub CheckRun; false for a legacy commit StatusContext.
    pub(crate) is_check_run: bool,
    check_identity: Option<CheckIdentity>,
    /// Branch-protection reading. A completed `SKIPPED` or `NEUTRAL`
    /// conclusion counts as passed. `None` for a value this reader does not
    /// recognize, which can never authorize waiting.
    pub(crate) state: Option<CheckState>,
    /// Owner-owed reading. Only an explicit success is passed: a CheckRun
    /// conclusion `SUCCESS`, or a StatusContext state `SUCCESS`. A completed
    /// `SKIPPED` or `NEUTRAL` conclusion is pending [ORB-15812].
    pub(crate) owed_state: Option<CheckState>,
    /// Lowercased provider `status`, or `state` when a StatusContext has no
    /// status. Empty when neither field was reported. Poll comparison only.
    status_token: String,
    /// Lowercased provider `conclusion`. Empty when the check has not
    /// concluded. Poll comparison only.
    conclusion_token: String,
}

impl StatusCheck {
    pub(in crate::executor::automation::vcs::pr) fn parse(check: &Value) -> Self {
        let state = Self::classify(check);
        Self {
            name: reported(check.get("name").or_else(|| check.get("context"))),
            // A check run no workflow produced reports an empty workflow name.
            workflow_name: reported(check.get("workflowName")),
            app_id: check
                .pointer("/checkSuite/app/databaseId")
                .and_then(Value::as_u64),
            is_check_run: check.get("__typename").and_then(Value::as_str) != Some("StatusContext")
                && check.get("state").is_none(),
            check_identity: check.get("checkSuite").and_then(CheckIdentity::parse),
            state,
            owed_state: Self::classify_owed(check, state),
            status_token: check_status_token(check),
            conclusion_token: poll_token(check.get("conclusion").and_then(Value::as_str)),
        }
    }

    /// Branch-protection classification. A completed `SKIPPED` or `NEUTRAL`
    /// conclusion counts as satisfied here. Owner-owed checks use
    /// [`Self::classify_owed`].
    fn classify(check: &Value) -> Option<CheckState> {
        let field = |name: &str| check.get(name).and_then(Value::as_str);
        classify_check_fields(field("state"), field("status"), field("conclusion"))
    }

    /// Owner-owed checks accept only an explicit success. A StatusContext
    /// carries `state` and no conclusion, so its `SUCCESS` stays a pass.
    /// A completed CheckRun `SKIPPED` or `NEUTRAL` is not the analysis the
    /// review did not run, so the owner keeps waiting [ORB-15812].
    fn classify_owed(check: &Value, state: Option<CheckState>) -> Option<CheckState> {
        if check.get("state").and_then(Value::as_str).is_some() {
            return state;
        }
        match state {
            Some(CheckState::Passed)
                if check.get("conclusion").and_then(Value::as_str) != Some("SUCCESS") =>
            {
                Some(CheckState::Pending)
            }
            other => other,
        }
    }

    /// Name plus normalized status and conclusion, for comparing one poll
    /// with the next. A blank name is not a check this comparison can track.
    pub(in crate::executor::automation::vcs) fn poll_identity(
        &self,
    ) -> Option<(String, String, String)> {
        let name = self
            .name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())?;
        Some((
            name.to_string(),
            self.status_token.clone(),
            self.conclusion_token.clone(),
        ))
    }

    /// Whether this check run ended `CANCELLED`. A status context has no
    /// conclusion, so it is never cancelled.
    pub(in crate::executor::automation::vcs) fn ended_cancelled(&self) -> bool {
        self.conclusion_token == "cancelled"
    }

    /// The lowercased provider conclusion when this check run completed
    /// without an explicit `SUCCESS` (for example `skipped` or `neutral`),
    /// for diagnostics only.
    pub(in crate::executor::automation::vcs) fn unpassed_conclusion(&self) -> Option<&str> {
        (self.state == Some(CheckState::Passed)
            && self.owed_state != Some(CheckState::Passed)
            && !self.conclusion_token.is_empty())
        .then_some(self.conclusion_token.as_str())
    }

    /// Whether `name` answers this entry: its own name, or
    /// `<workflow> / <name>` as the forge displays a workflow's job. An empty
    /// workflow qualifies nothing.
    /// Whether this check is a run of `gate` from the source the gate names.
    /// A gate pinned to an app is proved only by a check run of that exact
    /// name from that app: never by a legacy status, a run whose app is
    /// unknown, or the `<workflow> / <name>` display alias. An unpinned gate
    /// is proved by its name or that alias.
    pub(crate) fn proves(&self, gate: &RequiredGate) -> bool {
        match gate.app_id {
            None => self.matches_name(&gate.context),
            Some(app) => {
                self.is_check_run
                    && self.app_id == Some(app)
                    && self.name.as_deref() == Some(gate.context.as_str())
            }
        }
    }

    /// Whether `other` reports the same check: the same name, app and
    /// workflow. A check whose app or workflow is unknown matches nothing.
    pub(in crate::executor::automation::vcs) fn is_same_check(&self, other: &Self) -> bool {
        self.check_identity.is_some()
            && self.check_identity == other.check_identity
            && self.name == other.name
    }

    pub(crate) fn matches_name(&self, name: &str) -> bool {
        let own = self.name.as_deref().unwrap_or_default();
        own == name
            || self
                .workflow()
                .is_some_and(|workflow| name == format!("{workflow} / {own}"))
    }

    /// The name the forge displays: `<workflow> / <name>`, or the bare name
    /// when no workflow produced the entry.
    pub(crate) fn display_name(&self) -> String {
        let own = self.name.as_deref().unwrap_or_default();
        match self.workflow() {
            Some(workflow) => format!("{workflow} / {own}"),
            None => own.to_string(),
        }
    }

    fn workflow(&self) -> Option<&str> {
        self.workflow_name
            .as_deref()
            .filter(|workflow| !workflow.is_empty())
    }
}

/// Branch-protection classification of one status-check rollup context.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckState {
    /// The check has not finished.
    Pending,
    /// The check passed, was skipped, or ended neutral.
    Passed,
    /// The check failed.
    Failed,
}

/// One pull request as `pr.list` reports it.
#[derive(Clone, Debug)]
pub(in crate::executor::automation::vcs) struct PullRequestSummary {
    pub(in crate::executor::automation::vcs) number: Option<String>,
    /// The head branch exactly as reported: an empty name is a branch that
    /// does not match, while an absent one is unreadable.
    pub(in crate::executor::automation::vcs) head_branch: Option<String>,
    /// The base branch exactly as reported, when the listing reports one.
    pub(in crate::executor::automation::vcs) base_branch: Option<String>,
    /// The author's login, when the listing reports one.
    pub(in crate::executor::automation::vcs) author: Option<String>,
    /// The description; only an unfiltered listing reads it.
    pub(in crate::executor::automation::vcs) body: Option<String>,
}

impl PullRequestSummary {
    /// Parse a `pr.list` response, which must carry a `pull_requests` array.
    pub(in crate::executor::automation::vcs) fn list_from_response(
        response: &Value,
    ) -> Result<Vec<Self>, OrbitError> {
        let pull_requests = response
            .get("pull_requests")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                OrbitError::Execution(
                    "private automation VCS PR list did not return pull_requests metadata"
                        .to_string(),
                )
            })?;
        Ok(pull_requests
            .iter()
            .map(|pull_request| Self {
                number: pull_request.get("number").and_then(number_selector),
                head_branch: pull_request
                    .get("headRefName")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned),
                base_branch: pull_request
                    .get("baseRefName")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned),
                author: pull_request
                    .pointer("/author/login")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned),
                body: pull_request
                    .get("body")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned),
            })
            .collect())
    }
}

/// The repository merge settings and base-branch rule `pr.merge_capabilities`
/// reports for one pull request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::executor::automation::vcs) struct MergeCapabilities {
    /// `owner/name` as the provider reports it, trimmed.
    pub(in crate::executor::automation::vcs) repository: Option<String>,
    pub(in crate::executor::automation::vcs) base_branch: Option<String>,
    pub(in crate::executor::automation::vcs) allow_squash_merge: bool,
    pub(in crate::executor::automation::vcs) allow_rebase_merge: bool,
    pub(in crate::executor::automation::vcs) allow_merge_commit: bool,
    pub(in crate::executor::automation::vcs) requires_linear_history: bool,
}

impl MergeCapabilities {
    /// Parse a `pr.merge_capabilities` response. Every boolean is required.
    pub(in crate::executor::automation::vcs) fn from_response(
        response: &Value,
    ) -> Result<Self, OrbitError> {
        let repository = response.get("repository").ok_or_else(|| {
            OrbitError::Execution(
                "merge strategy resolution: private VCS response omitted repository capabilities"
                    .to_string(),
            )
        })?;
        let capability = |key: &str| {
            repository.get(key).and_then(Value::as_bool).ok_or_else(|| {
                OrbitError::Execution(format!(
                    "merge strategy resolution: repository capabilities omitted boolean {key}"
                ))
            })
        };
        let _ = capability("allow_auto_merge")?;
        Ok(Self {
            repository: reported(repository.get("name_with_owner")),
            base_branch: repository
                .get("base_branch")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
            allow_squash_merge: capability("allow_squash_merge")?,
            allow_rebase_merge: capability("allow_rebase_merge")?,
            allow_merge_commit: capability("allow_merge_commit")?,
            requires_linear_history: capability("requires_linear_history")?,
        })
    }
}

/// What a `pr.merge` request the provider answered without failing means.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::executor::automation::vcs) enum ReviewedMergeOutcome {
    /// Accepted. A synchronous reviewed merge names the commit it landed.
    Accepted { landed_commit: Option<String> },
    /// The SHA-conditioned merge was refused because another merge moved the
    /// base first; carries the provider's diagnostic.
    BaseModified { diagnostic: String },
    /// GitHub refused the request due to the repository merge throttle.
    Throttled { diagnostic: String },
    /// GitHub reports a merge already in flight. Only status reads are allowed.
    InProgress { diagnostic: String },
    /// The SHA-conditioned head conflicts with the base. Never authorizes
    /// another mutation: an opted-in completion caller may read the pull
    /// request once to confirm the conflict before conflict recovery.
    Conflict { diagnostic: String },
    /// A narrowly classified synchronous server failure: never authorizes
    /// another mutation, only a fresh read by an opted-in completion caller.
    Ambiguous { diagnostic: String },
}

impl ReviewedMergeOutcome {
    /// Parse a `pr.merge` response.
    pub(in crate::executor::automation::vcs) fn from_response(response: &Value) -> Self {
        if let Some(diagnostic) = response.get("ambiguous_merge").and_then(Value::as_str) {
            return Self::Ambiguous {
                diagnostic: diagnostic.to_string(),
            };
        }
        let diagnostic = || {
            response
                .get("stderr")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_string()
        };
        match response.get("refusal").and_then(Value::as_str) {
            Some(operations::BASE_MODIFIED_REFUSAL) => {
                return Self::BaseModified {
                    diagnostic: diagnostic(),
                };
            }
            Some(operations::MERGE_THROTTLED_REFUSAL) => {
                return Self::Throttled {
                    diagnostic: diagnostic(),
                };
            }
            Some(operations::MERGE_IN_PROGRESS_REFUSAL) => {
                return Self::InProgress {
                    diagnostic: diagnostic(),
                };
            }
            Some(operations::MERGE_CONFLICT_REFUSAL) => {
                return Self::Conflict {
                    diagnostic: diagnostic(),
                };
            }
            _ => {}
        }
        Self::Accepted {
            landed_commit: response
                .get("landed_commit")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
        }
    }
}

/// The checks branch protection requires on one head commit, as
/// `pr.required_checks` reports them: `(workflow, name)` pairs, matched the
/// way [`StatusCheck`] names a rollup entry.
#[derive(Clone, Debug)]
pub(in crate::executor::automation::vcs) struct RequiredChecks {
    pub(in crate::executor::automation::vcs) head_sha: String,
    pub(in crate::executor::automation::vcs) required: Vec<(Option<String>, String)>,
    /// The independently reported PR head, checked against its commit before waiting.
    pub(in crate::executor::automation::vcs) reported_head_sha: Option<String>,
    pub(in crate::executor::automation::vcs) reported_base: Option<String>,
    /// Required contexts and their provider states from this same observation.
    /// `pub(in vcs)` rather than `pub(super)`: completion and auto-fix in `pr`
    /// still read the field, and `pr` is no longer this module's parent.
    pub(in crate::executor::automation::vcs) checks: Vec<StatusCheck>,
    /// Every context on the head in this same observation, required or not,
    /// with its source app. Landing judges branch policy against these.
    pub(in crate::executor::automation::vcs) contexts: Vec<StatusCheck>,
    /// The workflow runs behind `checks` and `contexts`, each in the same order.
    /// They stay beside the checks, not in them, because recovery compares the
    /// checks between two reads.
    check_workflow_runs: Vec<Option<u64>>,
    context_workflow_runs: Vec<Option<u64>>,
    /// [ORB-16185] Required check runs no workflow produced, with the check
    /// run and app identities this same head-bound observation reported.
    pub(in crate::executor::automation::vcs) check_runs: Vec<RequiredCheckRun>,
    /// Current base-tip failures, when the caller requested that rollup.
    pub(in crate::executor::automation::vcs) base_failures: Option<Vec<StatusCheck>>,
    pub(in crate::executor::automation::vcs) base_sha: Option<String>,
    /// Failed checks and their suite identities on this head, including
    /// superseded runs. `None` when the answer carried no complete history,
    /// which can never show that a check did not fail.
    failed_history: Option<Vec<(String, Option<CheckIdentity>)>>,
    /// Effective required checks configured on the PR's base branch (classic
    /// branch protection plus active rulesets), when both policy sources were
    /// read completely. `None` when policy was absent or could not be established.
    pub(in crate::executor::automation::vcs) configured: Option<Vec<RequiredGate>>,
}

impl RequiredChecks {
    /// Parse a `pr.required_checks` response. A truncated listing, or an
    /// entry without a name or a boolean `isRequired`, is a failed read: it
    /// cannot prove a failed check optional.
    pub(in crate::executor::automation::vcs) fn from_response(
        response: &Value,
    ) -> Result<Self, OrbitError> {
        let unreadable =
            |what: &str| OrbitError::Execution(format!("the required-checks answer {what}"));
        let pull_request = response
            .get("pull_request")
            .filter(|value| value.is_object())
            .ok_or_else(|| unreadable("carried no pull request"))?;
        let commit = pull_request
            .pointer("/commits/nodes/0/commit")
            .ok_or_else(|| unreadable("carried no head commit"))?;
        let head_sha =
            reported(commit.get("oid")).ok_or_else(|| unreadable("carried no head commit id"))?;
        let configured = configured_required_checks(response, pull_request);
        let Some(contexts) = commit
            .get("statusCheckRollup")
            .filter(|rollup| !rollup.is_null())
            .map(|rollup| &rollup["contexts"])
        else {
            return Ok(Self {
                head_sha,
                required: Vec::new(),
                reported_head_sha: reported(pull_request.get("headRefOid")),
                reported_base: reported(pull_request.get("baseRefName")),
                checks: Vec::new(),
                contexts: Vec::new(),
                check_workflow_runs: Vec::new(),
                context_workflow_runs: Vec::new(),
                check_runs: Vec::new(),
                // A head with no checks at all reports a null rollup; its
                // base is still the one the merge must confirm.
                base_failures: base_failures(pull_request),
                base_sha: reported(pull_request.pointer("/baseRef/target/oid")),
                failed_history: None,
                configured,
            });
        };
        if contexts.pointer("/pageInfo/hasNextPage") != Some(&Value::Bool(false)) {
            return Err(unreadable("was truncated or carried no page information"));
        }
        let mut required = Vec::new();
        let mut checks = Vec::new();
        let mut every = Vec::new();
        let mut check_workflow_runs = Vec::new();
        let mut context_workflow_runs = Vec::new();
        let mut check_runs = Vec::new();
        for node in contexts["nodes"]
            .as_array()
            .ok_or_else(|| unreadable("carried no check list"))?
        {
            let name = reported(node.get("name").or_else(|| node.get("context")))
                .ok_or_else(|| unreadable("named no check"))?;
            let workflow = node
                .pointer("/checkSuite/workflowRun/workflow/name")
                .and_then(Value::as_str)
                .map(|workflow| workflow.trim().to_string());
            let mut check = StatusCheck::parse(node);
            check.workflow_name = workflow.clone();
            every.push(check.clone());
            let workflow_run = node
                .pointer("/checkSuite/workflowRun/databaseId")
                .and_then(Value::as_u64);
            context_workflow_runs.push(workflow_run);
            match node.get("isRequired").and_then(Value::as_bool) {
                Some(true) => {
                    checks.push(check);
                    check_workflow_runs.push(workflow_run);
                    if workflow.is_none() && node.get("__typename") == Some(&json!("CheckRun")) {
                        check_runs.push(RequiredCheckRun {
                            name: name.clone(),
                            check_run_id: node.get("databaseId").and_then(Value::as_u64),
                            app_id: node
                                .pointer("/checkSuite/app/databaseId")
                                .and_then(Value::as_u64),
                        });
                    }
                    required.push((workflow, name));
                }
                Some(false) => {}
                None => {
                    return Err(unreadable(&format!(
                        "did not say whether '{name}' is required"
                    )));
                }
            }
        }
        Ok(Self {
            head_sha,
            required,
            reported_head_sha: reported(pull_request.get("headRefOid")),
            reported_base: reported(pull_request.get("baseRefName")),
            checks,
            contexts: every,
            check_workflow_runs,
            context_workflow_runs,
            check_runs,
            base_failures: base_failures(pull_request),
            base_sha: reported(pull_request.pointer("/baseRef/target/oid")),
            failed_history: failed_check_history(commit),
            configured,
        })
    }

    /// Every reported and configured check has passed on the same candidate.
    /// An empty policy is evidence only when the policy was read completely.
    /// When it is empty and the forge flags no check required, every check
    /// the head reports is required, as landing judges it.
    pub(in crate::executor::automation::vcs) fn complete_pass(
        &self,
        head: &str,
        explicitly_passed: bool,
    ) -> bool {
        let passed = |check: &StatusCheck| {
            check.state == Some(CheckState::Passed)
                && (check.owed_state == Some(CheckState::Passed)
                    || (!explicitly_passed && self.never_failed(check)))
        };
        let every_reported = self.checks.is_empty()
            && self
                .configured
                .as_ref()
                .is_some_and(|configured| configured.is_empty());
        self.head_sha == head
            && self.reported_head_sha.as_deref() == Some(head)
            && self.checks.iter().all(passed)
            && (!every_reported || self.contexts.iter().all(passed))
            && self.configured.as_ref().is_some_and(|configured| {
                // A configured gate is judged on every check the head reports:
                // under an admin token GitHub flags a classic check required
                // only when admins are enforced. Each check that proves the
                // gate must have passed, and at least one must.
                configured.iter().all(|gate| {
                    let mut proving = self
                        .contexts
                        .iter()
                        .filter(|check| check.proves(gate))
                        .peekable();
                    proving.peek().is_some() && proving.all(passed)
                })
            })
    }

    /// The failed ones of `checks`, each with its own run.
    pub(in crate::executor::automation::vcs) fn failed_checks(
        &self,
    ) -> impl Iterator<Item = ReportedCheck<'_>> {
        reported_checks(&self.checks, &self.check_workflow_runs).filter(ReportedCheck::failed)
    }

    /// The failed ones of `contexts`, each with its own run.
    pub(in crate::executor::automation::vcs) fn failed_contexts(
        &self,
    ) -> impl Iterator<Item = ReportedCheck<'_>> {
        reported_checks(&self.contexts, &self.context_workflow_runs).filter(ReportedCheck::failed)
    }

    /// The first of `failures` that also has a separate pass of its own.
    pub(in crate::executor::automation::vcs) fn separate_pass<'a>(
        &self,
        mut failures: impl Iterator<Item = ReportedCheck<'a>>,
    ) -> Option<SeparatePass> {
        failures.find_map(|failure| self.pass_beside(failure))
    }

    /// Whether this head's complete check history shows no failed run of
    /// `check`. Branch protection accepts a skipped or neutral required
    /// result; that acceptance stands only when no run of the check failed
    /// on this head, since such a rerun is not a pass of the failure.
    pub(in crate::executor::automation::vcs) fn never_failed(&self, check: &StatusCheck) -> bool {
        self.failed_history
            .as_ref()
            .zip(check.name.as_ref())
            .zip(check.check_identity.as_ref())
            .is_some_and(|((failed, name), identity)| {
                failed.iter().all(|(failed_name, failed_identity)| {
                    failed_name != name
                        || failed_identity
                            .as_ref()
                            .is_some_and(|other| other != identity)
                })
            })
    }

    /// Retain an allowlisted observation alongside the existing parser result.
    /// This diagnostic is never consulted by a decision or authorization.
    pub(in crate::executor::automation::vcs) fn observe_response(
        response: Result<Value, OrbitError>,
        observation: &mut Value,
    ) -> Result<Self, OrbitError> {
        let answer = match response {
            Ok(answer) => answer,
            Err(error) => {
                *observation = json!({"state":"read_failed", "outcome":"read_error",
                    "error":diagnostics::text(&error.to_string())});
                return Err(error);
            }
        };
        *observation = diagnostics::required_response(&answer);
        let parsed = Self::from_response(&answer);
        observation["outcome"] = json!(if parsed.is_ok() {
            "parsed"
        } else {
            "parse_error"
        });
        if let Err(error) = &parsed {
            observation["error"] = diagnostics::text(&error.to_string());
        }
        parsed
    }

    /// Whether the rollup entry `(workflow, name)` is required. A rollup
    /// entry without a workflow matches by name alone.
    pub(in crate::executor::automation::vcs) fn requires(
        &self,
        workflow: Option<&str>,
        name: &str,
    ) -> bool {
        self.required
            .iter()
            .any(|(required_workflow, required_name)| {
                required_name == name
                    && (workflow.is_none() || required_workflow.as_deref() == workflow)
            })
    }

    /// The run of `failure` and the newest separate passed run of that check.
    fn pass_beside(&self, failure: ReportedCheck<'_>) -> Option<SeparatePass> {
        let failed = failure.run?;
        reported_checks(&self.contexts, &self.context_workflow_runs)
            .filter(|other| {
                other.check.owed_state == Some(CheckState::Passed)
                    && other.check.is_same_check(failure.check)
            })
            .filter_map(|other| other.run)
            .filter(|run| *run != failed)
            .max()
            .map(|passed| SeparatePass { failed, passed })
    }
}

/// A check and the workflow run that reported it, when known. The run names a
/// failure in a refusal and never decides one.
#[derive(Clone, Copy, Debug)]
pub(in crate::executor::automation::vcs) struct ReportedCheck<'a> {
    pub(in crate::executor::automation::vcs) check: &'a StatusCheck,
    run: Option<u64>,
}

impl ReportedCheck<'_> {
    fn failed(&self) -> bool {
        self.check.state == Some(CheckState::Failed)
    }
}

/// The workflow runs of a failed check and of a separate pass of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::executor::automation::vcs) struct SeparatePass {
    pub(in crate::executor::automation::vcs) failed: u64,
    pub(in crate::executor::automation::vcs) passed: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CheckIdentity {
    workflow: Option<u64>,
    app_id: u64,
}

impl CheckIdentity {
    pub(super) fn parse(suite: &Value) -> Option<Self> {
        let workflow = match suite.get("workflowRun")? {
            Value::Null => None,
            run => Some(run.pointer("/workflow/databaseId")?.as_u64()?),
        };
        Some(Self {
            workflow,
            app_id: suite.pointer("/app/databaseId")?.as_u64()?,
        })
    }
}

/// A required check run outside any workflow (a provider app's aggregate
/// result), as the policy read identified it. Absent identities stay absent:
/// they cannot authorize a provider read of the run's annotations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::executor::automation::vcs) struct RequiredCheckRun {
    pub(in crate::executor::automation::vcs) name: String,
    pub(in crate::executor::automation::vcs) check_run_id: Option<u64>,
    pub(in crate::executor::automation::vcs) app_id: Option<u64>,
}

/// The caller class for required-check and hosted Bubblewrap evidence reads.
/// GraphQL reads have no delivery reserve, but policy and hosted-evidence reads
/// can also use Core REST. `Ordinary` stops at the Core delivery reserve;
/// `FinalPass` may spend it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::executor::automation::vcs) enum RequiredChecksQuota {
    /// Ordinary evidence reads stop at the Core delivery reserve on Core REST.
    Ordinary,
    /// Completion's final-pass evidence reads may spend the Core delivery
    /// reserve on Core REST.
    FinalPass,
}

/// Classify one status-check rollup context for branch protection.
///
/// This is the single spelling of the state/status/conclusion → pass/fail/
/// pending mapping. `None` means the value is not recognized; callers that
/// must bucket every context treat `None` as pending.
pub fn classify_rollup_context(check: &Value) -> Option<CheckState> {
    StatusCheck::classify(check)
}

/// Classify one status-check rollup context for an owner-owed check: only an
/// explicit success is passed, and a completed `SKIPPED` or `NEUTRAL`
/// conclusion is pending [ORB-15812].
pub fn classify_owed_rollup_context(check: &Value) -> Option<CheckState> {
    StatusCheck::parse(check).owed_state
}

/// The one spelling of the state/status/conclusion → pass/fail/pending
/// mapping, shared by GraphQL rollup entries (uppercase) and REST check runs
/// and statuses (lowercase). A StatusContext carries `state`; a CheckRun
/// carries `status` and, once completed, `conclusion`. A value outside the
/// allowlists is `None`: unknown is never read as pending or running
/// (`STD-02 §R29`).
pub(in crate::executor::automation::vcs::pr) fn classify_check_fields(
    state: Option<&str>,
    status: Option<&str>,
    conclusion: Option<&str>,
) -> Option<CheckState> {
    let word = |value: &str| value.to_ascii_uppercase();
    if let Some(state) = state {
        return match word(state).as_str() {
            "PENDING" | "EXPECTED" => Some(CheckState::Pending),
            "SUCCESS" => Some(CheckState::Passed),
            "FAILURE" | "ERROR" => Some(CheckState::Failed),
            _ => None,
        };
    }
    match word(status?).as_str() {
        "QUEUED" | "IN_PROGRESS" | "PENDING" | "REQUESTED" | "WAITING" => Some(CheckState::Pending),
        "COMPLETED" => match word(conclusion?).as_str() {
            "SUCCESS" | "NEUTRAL" | "SKIPPED" => Some(CheckState::Passed),
            "FAILURE" | "CANCELLED" | "TIMED_OUT" | "ACTION_REQUIRED" | "STARTUP_FAILURE"
            | "STALE" => Some(CheckState::Failed),
            _ => None,
        },
        _ => None,
    }
}

/// Each of `checks` with its own run from `runs`, which has the same order.
fn reported_checks<'a>(
    checks: &'a [StatusCheck],
    runs: &'a [Option<u64>],
) -> impl Iterator<Item = ReportedCheck<'a>> {
    checks
        .iter()
        .zip(runs)
        .map(|(check, run)| ReportedCheck { check, run: *run })
}
