//! The `ci.commit_check_runs` answer, parsed once.
//!
//! `operations/ci/check_run.rs` reads `commits/{sha}/check-runs?filter=latest`
//! and returns its JSON payload. This module is the single reader of that JSON:
//! every pending-wait decision takes [`CommitCheckRuns`] and never indexes the
//! provider payload by field name. Unknown fields are ignored.

use orbit_common::OrbitError;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;

use super::ReadView;
use super::answer::{CheckState, classify_check_fields, poll_token};

/// One latest check run reported for a commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::executor::automation::vcs) struct CommitCheckRun {
    /// The provider's id for this run. A rerun gets a new one.
    pub(in crate::executor::automation::vcs) id: Option<u64>,
    /// The check run's name, trimmed.
    pub(in crate::executor::automation::vcs) name: String,
    /// The commit SHA the provider reported for this check run, trimmed.
    pub(in crate::executor::automation::vcs) head_sha: Option<String>,
    /// Branch-protection classification (`SKIPPED`/`NEUTRAL` count as passed).
    pub(in crate::executor::automation::vcs) state: Option<CheckState>,
    /// Owner-owed classification (only explicit `SUCCESS` counts as passed).
    pub(in crate::executor::automation::vcs) owed_state: Option<CheckState>,
    /// Lowercased provider status. Poll comparison only.
    status: String,
    /// Lowercased provider conclusion; empty while the run has not concluded.
    conclusion: String,
}

impl CommitCheckRun {
    /// Name plus normalized status and conclusion, for poll comparison.
    pub(in crate::executor::automation::vcs) fn poll_identity(&self) -> (String, String, String) {
        (
            self.name.clone(),
            self.status.clone(),
            self.conclusion.clone(),
        )
    }
}

/// What one cheap check-runs read tells a pending-wait caller.
///
/// The cheap read never authorizes a merge or clears a wait gate by itself:
/// [`Self::AllConcluded`] tells the caller to fall through to the full final
/// verification read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::executor::automation::vcs) enum PendingChecksVerdict {
    /// At least one reported required or owed check is still queued or in
    /// progress, none has failed, and every check run matches the expected
    /// head SHA. Keep waiting.
    Pending,
    /// Every required and owed check has concluded successfully on the
    /// expected head SHA. Re-verify through the full gate read.
    AllConcluded,
    /// At least one required or owed check concluded unsuccessfully. Fall back
    /// to the full jobs read and failure classification.
    Unsuccessful,
    /// The check-runs answer omitted or disagreed on the expected head SHA.
    /// Never accept it; fall back to a full read or keep the gate closed.
    StaleHead,
    /// The required list is empty or a required check reported an unrecognized
    /// state. Fall back to the full read.
    NeedsFullRead,
}

/// What one same-head check-runs read reports for one owner-owed check name.
///
/// Used only to keep timeout explanations current during pending-wait polling;
/// merge authorization and final owed-check verification always run through
/// the full pull-request status read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::executor::automation::vcs) enum OwedCheckRunState {
    /// Unambiguously observed with an explicit `SUCCESS` conclusion.
    Passed,
    /// Unambiguously observed queued, in progress, or concluded without
    /// explicit `SUCCESS` (`SKIPPED` or `NEUTRAL`).
    Waiting,
    /// Unambiguously observed failed or with an unreadable state.
    Failed,
    /// Stale head, absent from `check_runs`, or ambiguously matched (for
    /// example a `<workflow> / <job>` name with multiple bare-job matches
    /// and no exact match). Keep the prior full-rollup state.
    Unknown,
}

/// The head commit and required/owed check-run names a pending-wait loop polls
/// with one `ci.commit_check_runs` read before falling back to full PR reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::executor::automation::vcs) struct PendingCheckTarget {
    pub(in crate::executor::automation::vcs) head_sha: String,
    pub(in crate::executor::automation::vcs) required_names: Vec<String>,
    pub(in crate::executor::automation::vcs) owed_names: Vec<String>,
    /// Bare check-run names observed on the preceding full status read for
    /// workflow-qualified owed checks (`<workflow> / <job>` -> `<job>`),
    /// recorded only when that bare name is unique among check runs in the
    /// rollup. Avoids guessing `" / "` boundaries for job names containing
    /// `" / "`.
    pub(in crate::executor::automation::vcs) owed_bare_names: BTreeMap<String, String>,
    /// True when `required_names` is a snapshot of the check runs pending when
    /// the poll began, not the full required list. A failed check run outside
    /// the snapshot then still ends the poll.
    pub(in crate::executor::automation::vcs) names_are_pending_snapshot: bool,
}

impl PendingCheckTarget {
    /// Assess one cheap check-runs answer against this target.
    pub(in crate::executor::automation::vcs) fn assess(
        &self,
        runs: &CommitCheckRuns,
    ) -> PendingChecksVerdict {
        let verdict = runs.assess_required(
            &self.required_names,
            &self.owed_names,
            &self.owed_bare_names,
        );
        if self.names_are_pending_snapshot
            && verdict == PendingChecksVerdict::Pending
            && runs
                .check_runs
                .iter()
                .any(|run| run.state == Some(CheckState::Failed))
        {
            return PendingChecksVerdict::Unsuccessful;
        }
        verdict
    }

    /// Bare check-run name observed on the preceding full read for a
    /// workflow-qualified owed check, if it uniquely resolved.
    pub(in crate::executor::automation::vcs) fn owed_bare_name(&self, owed: &str) -> Option<&str> {
        self.owed_bare_names.get(owed.trim()).map(String::as_str)
    }
}

/// The latest check runs for one commit, with explicit head-SHA freshness.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::executor::automation::vcs) struct CommitCheckRuns {
    pub(in crate::executor::automation::vcs) commit: String,
    pub(in crate::executor::automation::vcs) check_runs: Vec<CommitCheckRun>,
    /// True when the response's commit or any check run's `head_sha` is
    /// missing or disagrees with the requested commit. A stale-head answer
    /// is never accepted as pending or passed.
    pub(in crate::executor::automation::vcs) stale_head: bool,
}

impl CommitCheckRuns {
    /// Parse a `ci.commit_check_runs` response against `expected_commit`.
    pub(in crate::executor::automation::vcs) fn from_response(
        expected_commit: &str,
        response: &Value,
    ) -> Result<Self, OrbitError> {
        let unreadable =
            |what: &str| OrbitError::Execution(format!("the commit check-runs answer {what}"));
        let list = response
            .get("check_runs")
            .and_then(Value::as_array)
            .ok_or_else(|| unreadable("carried no check_runs list"))?;
        if let Some(total) = response.get("total_count") {
            let Some(total) = total.as_u64() else {
                return Err(unreadable("carried an unreadable total_count"));
            };
            if u64::try_from(list.len()).ok() != Some(total) {
                return Err(unreadable("was truncated or inconsistent with total_count"));
            }
        }
        let mut stale_head = false;
        if let Some(reported_commit) = response.get("commit")
            && reported_commit
                .as_str()
                .map(str::trim)
                .filter(|sha| !sha.is_empty())
                != Some(expected_commit)
        {
            stale_head = true;
        }
        let mut check_runs = Vec::with_capacity(list.len());
        for entry in list {
            let name = entry
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .ok_or_else(|| unreadable("named a check run without a name"))?
                .to_string();
            let head_sha = entry
                .get("head_sha")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|sha| !sha.is_empty())
                .map(ToOwned::to_owned);
            if head_sha.as_deref() != Some(expected_commit) {
                stale_head = true;
            }
            let status = entry.get("status").and_then(Value::as_str);
            let conclusion = entry.get("conclusion").and_then(Value::as_str);
            let state = classify_check_fields(None, status, conclusion);
            let owed_state = match state {
                Some(CheckState::Passed)
                    if !conclusion.is_some_and(|c| c.eq_ignore_ascii_case("success")) =>
                {
                    Some(CheckState::Pending)
                }
                other => other,
            };
            check_runs.push(CommitCheckRun {
                id: entry.get("id").and_then(Value::as_u64),
                name,
                head_sha,
                state,
                owed_state,
                status: poll_token(status),
                conclusion: poll_token(conclusion),
            });
        }
        Ok(Self {
            commit: expected_commit.to_string(),
            check_runs,
            stale_head,
        })
    }

    /// One `(name, status, conclusion)` per check run, for poll comparison.
    pub(in crate::executor::automation::vcs) fn poll_identities(
        &self,
    ) -> Vec<(String, String, String)> {
        self.check_runs
            .iter()
            .map(CommitCheckRun::poll_identity)
            .collect()
    }

    /// Decide whether `required_names` and `owed_names` are still pending on
    /// this commit, or whether the caller must fall back to the full read.
    pub(in crate::executor::automation::vcs) fn assess_required(
        &self,
        required_names: &[String],
        owed_names: &[String],
        owed_bare_names: &BTreeMap<String, String>,
    ) -> PendingChecksVerdict {
        if self.stale_head {
            return PendingChecksVerdict::StaleHead;
        }
        if required_names.is_empty() && owed_names.is_empty() {
            return PendingChecksVerdict::NeedsFullRead;
        }
        let mut any_pending = false;
        let mut any_missing = false;
        let mut any_unreadable = false;
        for required in required_names {
            let required = required.trim();
            let mut matched = false;
            for run in &self.check_runs {
                if run.name != required {
                    continue;
                }
                matched = true;
                match run.state {
                    Some(CheckState::Failed) => return PendingChecksVerdict::Unsuccessful,
                    Some(CheckState::Pending) => any_pending = true,
                    Some(CheckState::Passed) => {}
                    None => any_unreadable = true,
                }
            }
            if !matched {
                any_missing = true;
            }
        }
        for owed in owed_names {
            let owed = owed.trim();
            let bare_alias = owed_bare_names.get(owed).map(String::as_str);
            let mut matched = false;
            for run in &self.check_runs {
                if !matches_owed_name(&run.name, owed, bare_alias) {
                    continue;
                }
                matched = true;
                match run.owed_state {
                    Some(CheckState::Failed) => return PendingChecksVerdict::Unsuccessful,
                    Some(CheckState::Pending) => any_pending = true,
                    Some(CheckState::Passed) => {}
                    None => any_unreadable = true,
                }
            }
            if !matched {
                any_missing = true;
            }
        }
        if any_unreadable {
            PendingChecksVerdict::NeedsFullRead
        } else if any_pending {
            PendingChecksVerdict::Pending
        } else if any_missing {
            PendingChecksVerdict::NeedsFullRead
        } else {
            PendingChecksVerdict::AllConcluded
        }
    }

    /// Classify one owner-owed check name from this same-head check-runs answer.
    ///
    /// Prefers exact name matches. Falls back to `bare_alias` (the bare `<job>`
    /// name observed on the preceding full status read for a `<workflow> / <job>`
    /// name) only when exactly one check run matches that bare name, so
    /// colliding jobs across workflows return [`OwedCheckRunState::Unknown`].
    /// Never splits `owed` on `" / "`, so job names containing `" / "` stay
    /// intact and unrelated trailing-segment checks cannot clear an absent check.
    pub(in crate::executor::automation::vcs) fn owed_check_state(
        &self,
        owed: &str,
        bare_alias: Option<&str>,
    ) -> OwedCheckRunState {
        if self.stale_head {
            return OwedCheckRunState::Unknown;
        }
        let owed = owed.trim();
        let exact = fold_owed_states(
            self.check_runs
                .iter()
                .filter(|run| run.name == owed)
                .map(|run| run.owed_state),
        );
        if exact != OwedCheckRunState::Unknown {
            return exact;
        }
        let Some(job) = bare_alias.map(str::trim).filter(|job| !job.is_empty()) else {
            return OwedCheckRunState::Unknown;
        };
        let mut matched = self.check_runs.iter().filter(|run| run.name == job);
        let Some(first) = matched.next() else {
            return OwedCheckRunState::Unknown;
        };
        if matched.next().is_some() {
            return OwedCheckRunState::Unknown;
        }
        fold_owed_states([first.owed_state])
    }
}

fn fold_owed_states(states: impl IntoIterator<Item = Option<CheckState>>) -> OwedCheckRunState {
    let mut seen = false;
    let mut pending = false;
    for state in states {
        seen = true;
        match state {
            Some(CheckState::Failed) | None => return OwedCheckRunState::Failed,
            Some(CheckState::Pending) => pending = true,
            Some(CheckState::Passed) => {}
        }
    }
    if !seen {
        OwedCheckRunState::Unknown
    } else if pending {
        OwedCheckRunState::Waiting
    } else {
        OwedCheckRunState::Passed
    }
}

/// Match an owner-owed check name against a check run's bare name, using exact
/// matches or the workflow-stripped bare name recorded from the full status
/// read. Used only for pending-wait polling; final verification checks the full
/// workflow-qualified name from `PullRequestStatus`.
fn matches_owed_name(check_run_name: &str, owed: &str, bare_alias: Option<&str>) -> bool {
    check_run_name == owed || bare_alias.is_some_and(|alias| check_run_name == alias)
}

/// Read the latest check runs for `commit` through `ci.commit_check_runs` and
/// parse the answer against `commit`.
pub(in crate::executor::automation::vcs) fn read_commit_check_runs(
    view: &ReadView<'_>,
    workspace_path: &Path,
    commit: &str,
    deadline_ms: Option<u64>,
) -> Result<CommitCheckRuns, OrbitError> {
    read_commit_check_runs_with(view, workspace_path, commit, None, false, deadline_ms)
}

/// Read at most one page of the latest check runs for `commit`, optionally
/// filtered to one `check_name`. Returns an error if `total_count` exceeds the
/// single returned page instead of paginating.
pub(in crate::executor::automation::vcs) fn read_commit_check_runs_single_page(
    view: &ReadView<'_>,
    workspace_path: &Path,
    commit: &str,
    check_name: Option<&str>,
    deadline_ms: Option<u64>,
) -> Result<CommitCheckRuns, OrbitError> {
    read_commit_check_runs_with(view, workspace_path, commit, check_name, true, deadline_ms)
}

fn read_commit_check_runs_with(
    view: &ReadView<'_>,
    workspace_path: &Path,
    commit: &str,
    check_name: Option<&str>,
    single_page: bool,
    deadline_ms: Option<u64>,
) -> Result<CommitCheckRuns, OrbitError> {
    let mut input = json!({
        "commit": commit,
        "workspace_path": workspace_path.to_string_lossy(),
    });
    if single_page {
        input["single_page"] = json!(true);
    }
    if let Some(name) = check_name {
        input["check_name"] = json!(name);
    }
    if let Some(deadline_ms) = deadline_ms {
        input["deadline_ms"] = json!(deadline_ms);
    }
    let response = view.commit_check_runs(input)?;
    CommitCheckRuns::from_response(commit, &response)
}
