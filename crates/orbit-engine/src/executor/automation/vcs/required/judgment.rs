//! How one required command is judged, whichever lane ran it.
//!
//! The owner's delivery path ([`super::super::candidate_validate`]) and a claimed
//! leaf ([`super::super::claim`]) judge a command the same way: compare a failure
//! with the base, check host coverage, recognize known-red failures, replay the
//! failing tests once when that is meaningful, assemble the failure log and
//! classify what is left as a typed failure. This module owns that sequence so
//! a new rule lands once. A lane supplies only what genuinely differs: where
//! its logs live ([`Lane`]), the identity and extra fields of its failure log,
//! whether an attachment failure is fatal, and how it verifies its checkout.

use orbit_common::OrbitError;
use orbit_types::workflow::{BaselineRedHold, FlakyValidation, TRANSIENT_FAILURE_MARKER};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::Path;
use std::time::Instant;

use super::command::RequiredCommandRun;
use crate::context::{HostEnvironment, RuntimeHostProcessEnvironment};
use crate::executor::automation::vcs::baseline::{
    BaselineCheck, baseline_red_failure, candidate_failure, compare_candidate_with_base,
};
use crate::executor::automation::vcs::flaky::{CandidateRerun, rerun_failed_tests};
use crate::executor::automation::vcs::validation_log::{FailureLog, rerun_log};

/// What a lane fixes about one command's judgement: the checkout, the
/// commit and base under test, and the artifact paths its logs are named by.
pub(in crate::executor::automation::vcs) struct Lane<'a> {
    pub(in crate::executor::automation::vcs) workspace_path: &'a Path,
    pub(in crate::executor::automation::vcs) tested_head: &'a str,
    /// The synchronized base a failure is compared with; `None` compares nothing.
    pub(in crate::executor::automation::vcs) base_sha: Option<&'a str>,
    pub(in crate::executor::automation::vcs) run_id: &'a str,
    /// The command replays a deferred sandbox gate, whose executed tests are counted.
    pub(in crate::executor::automation::vcs) replay: bool,
    pub(in crate::executor::automation::vcs) candidate_log: &'a str,
    pub(in crate::executor::automation::vcs) baseline_log: &'a str,
    pub(in crate::executor::automation::vcs) rerun_log: &'a str,
}

/// Every failing test of the candidate also fails on `base_sha`.
pub(in crate::executor::automation::vcs) struct KnownRed {
    pub(in crate::executor::automation::vcs) base_sha: String,
    pub(in crate::executor::automation::vcs) failures: BTreeSet<String>,
}

/// One command's judgement: its base comparison, coverage verdict, known-red
/// and replay evidence. Build it with [`Evaluation::judge`], persist the logs
/// it renders, then ask [`Evaluation::failed`] and, when true,
/// [`Evaluation::into_failure`].
pub(in crate::executor::automation::vcs) struct Evaluation {
    pub(in crate::executor::automation::vcs) baseline: Option<BaselineCheck>,
    pub(in crate::executor::automation::vcs) baseline_comparison_ms: Option<u128>,
    pub(in crate::executor::automation::vcs) known_red: Option<KnownRed>,
    pub(in crate::executor::automation::vcs) rerun: Option<CandidateRerun>,
    pub(in crate::executor::automation::vcs) candidate_rerun_ms: Option<u128>,
    coverage_failure: Option<OrbitError>,
    evidence: String,
}

impl Evaluation {
    /// Judge `run`, which `lane` ran on its candidate.
    ///
    /// A conclusive failure that is not a missing tool or infrastructure
    /// failure is rerun on the base [ORB-14258]. Host coverage is checked
    /// before known red and the replay: shared failing tests cannot waive an
    /// unexecuted path [ORB-15548]. A failure already known red on the base
    /// skips the bounded failing-test replay, which could prove nothing new.
    pub(in crate::executor::automation::vcs) fn judge<
        H: HostEnvironment + RuntimeHostProcessEnvironment + ?Sized,
    >(
        host: &H,
        lane: &Lane<'_>,
        run: &RequiredCommandRun,
    ) -> Result<Self, OrbitError> {
        let baseline_started = Instant::now();
        let baseline = lane
            .base_sha
            .filter(|_| {
                !run.passed && run.missing_tool.is_none() && run.infrastructure_failure.is_none()
            })
            .map(|base| compare_candidate_with_base(host, lane.workspace_path, base, run));
        let baseline_comparison_ms = baseline
            .as_ref()
            .map(|_| baseline_started.elapsed().as_millis());
        let evidence = format!(
            "Candidate log: `{}`; base log: {}.",
            lane.candidate_log,
            baseline.as_ref().map_or_else(
                || "not run".to_string(),
                |_| format!("`{}`", lane.baseline_log)
            )
        );
        let coverage_failure = run.coverage_failure_with_evidence(
            lane.tested_head,
            lane.replay,
            baseline_verdict(baseline.as_ref()),
            &evidence,
        );
        let known_red = baseline
            .as_ref()
            .filter(|_| coverage_failure.is_none())
            .and_then(|check| {
                check.known_red(run).map(|failures| KnownRed {
                    base_sha: check.base_sha.clone(),
                    failures: failures.clone(),
                })
            });
        let rerun_started = Instant::now();
        let rerun = if coverage_failure.is_none() && known_red.is_none() {
            rerun_failed_tests(
                host,
                lane.workspace_path,
                lane.tested_head,
                lane.run_id,
                run,
                baseline.as_ref(),
            )?
        } else {
            None
        };
        let candidate_rerun_ms = rerun.as_ref().map(|_| rerun_started.elapsed().as_millis());
        let evidence = if rerun.is_some() {
            format!("{evidence} Candidate rerun log: `{}`.", lane.rerun_log)
        } else {
            evidence
        };
        Ok(Self {
            baseline,
            baseline_comparison_ms,
            known_red,
            rerun,
            candidate_rerun_ms,
            coverage_failure,
            evidence,
        })
    }

    /// The failing tests the bounded replay recovered.
    pub(in crate::executor::automation::vcs) fn flaky(&self) -> Option<&FlakyValidation> {
        self.rerun.as_ref().and_then(|rerun| rerun.flaky.as_ref())
    }

    /// Whether the command is refused: a coverage failure, or a failure that
    /// neither passed an isolated replay nor is known red on the base.
    pub(in crate::executor::automation::vcs) fn failed(&self, run: &RequiredCommandRun) -> bool {
        self.coverage_failure.is_some()
            || !(run.passed || self.flaky().is_some() || self.known_red.is_some())
    }

    /// The command's failure log: the shared fields, then `fields`, the
    /// lane's identity and own-only fields.
    pub(in crate::executor::automation::vcs) fn failure_log(
        &self,
        lane: &Lane<'_>,
        run: &RequiredCommandRun,
        fields: Value,
    ) -> Value {
        FailureLog {
            run,
            run_id: lane.run_id,
            tested_head: lane.tested_head,
            base_sha: lane.base_sha,
            baseline: self.baseline.as_ref(),
            baseline_path: self.baseline.as_ref().map(|_| lane.baseline_log),
            flaky: self.flaky(),
            known_red: self.known_red.is_some(),
            network_transient: run.network_evidence.is_some(),
        }
        .record(fields)
    }

    /// The log of the failing-test replay, when one ran.
    pub(in crate::executor::automation::vcs) fn rerun_record(
        &self,
        lane: &Lane<'_>,
    ) -> Option<Value> {
        self.rerun
            .as_ref()
            .map(|rerun| rerun_log(rerun, lane.run_id, lane.tested_head))
    }

    /// The base's own log, when the base ran.
    pub(in crate::executor::automation::vcs) fn baseline_record(
        &self,
        lane: &Lane<'_>,
    ) -> Option<Value> {
        self.baseline.as_ref().map(|check| check.log(lane.run_id))
    }

    /// The typed failure of a command that [`Self::failed`]: coverage first,
    /// then a missing tool or infrastructure failure, a failure the base
    /// shares (`baseline_red`), a base stopped by the supervisor
    /// (`environment`), one that could not reach the network after its
    /// retries (`transient`, [ORB-14257]) and last the candidate's own.
    /// `base_ref` names the base for a `baseline_red` hold; its error, which
    /// only a claimed leaf can raise, replaces the failure.
    pub(in crate::executor::automation::vcs) fn into_failure(
        self,
        lane: &Lane<'_>,
        run: &RequiredCommandRun,
        base_ref: impl FnOnce() -> Result<String, OrbitError>,
    ) -> OrbitError {
        if let Some(failure) = self.coverage_failure {
            return failure;
        }
        let commit = lane.tested_head;
        let verdict = baseline_verdict(self.baseline.as_ref());
        if run.missing_tool.is_some() || run.infrastructure_failure.is_some() {
            return run.failure(commit, verdict, &self.evidence);
        }
        if let Some(check) = self.baseline.as_ref().filter(|check| check.reproduces(run)) {
            let base_ref = match base_ref() {
                Ok(base_ref) => base_ref,
                Err(error) => return error,
            };
            let hold = BaselineRedHold {
                base_ref,
                base_sha: check.base_sha.clone(),
                command: run.command.clone(),
                run_id: lane.run_id.to_string(),
                selection: run.selection().cloned(),
                failures: check.failures(),
            };
            return baseline_red_failure(&hold, run, commit, &self.evidence);
        }
        if self
            .baseline
            .as_ref()
            .is_some_and(|check| check.infrastructure_failure().is_some())
        {
            return candidate_failure(run, commit, self.baseline.as_ref(), &self.evidence);
        }
        // Still unable to reach the network after its retries, the command said
        // nothing about the candidate [ORB-14257].
        if let Some(clause) = run.network_inconclusive_clause() {
            return OrbitError::Execution(format!(
                "{TRANSIENT_FAILURE_MARKER} {} {clause}",
                run.failure_summary(commit, verdict, &self.evidence),
            ));
        }
        candidate_failure(run, commit, self.baseline.as_ref(), &self.evidence)
    }
}

/// A pass, with known-red or flaky-test evidence when applicable.
pub(in crate::executor::automation::vcs) fn validation_decision(
    has_known_red: bool,
    has_flaky: bool,
) -> &'static str {
    if has_known_red {
        "passed_with_known_red"
    } else if has_flaky {
        "passed_with_flaky_tests"
    } else {
        "passed"
    }
}

fn baseline_verdict(baseline: Option<&BaselineCheck>) -> &'static str {
    baseline.map_or("not checked", BaselineCheck::decision)
}
