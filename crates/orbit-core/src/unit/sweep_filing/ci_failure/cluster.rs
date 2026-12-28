//! One root cause and the task description rendered from its runs.

use orbit_common::OrbitError;
use orbit_types::task::{CiFailureSource, HostOs};
use orbit_types::workflow::{CiEvidenceSnapshot, CiFailureRow, CiPendingRun, CiRunSummary};
use serde_json::{Value, json};
use std::collections::BTreeSet;

use super::evidence::CapturedFailure;
use super::fields::{scalar_text, text, truncate_bytes};
use super::filing::{
    CI_FAILURE_KEY_TAG_PREFIX, CI_FAILURE_SWEEP_TITLE_PREFIX, DESCRIPTION_LOG_BYTES,
    MAX_LISTED_RUNS,
};
use super::grouping::{failure_test_names, tested_commit};
use super::identity::{CauseCheckedLookup, CiTaskIdentities};
use super::log_signature::{
    FailedStepExcerpt, compiler_diagnostic_set, relevant_log_query_errors,
    render_failed_step_excerpt, specific_command_from_log, specific_error_anchors,
};
use super::runner_os::{RunnerOsEvidence, RunnerOsSource};
use crate::app::task::{CiSweepFilingEvidence, CiSweepFilingSource};
use crate::unit::crew_pool::CI_FAILURE_TAG;
use crate::unit::sweep_filing::duplicate_task::{
    CoverageAnchor, CoverageFingerprint, DuplicateCandidate, DuplicateMatchKind,
    DuplicateTaskLookup, DuplicateTaskMatch, find_covering_task_at,
};
use crate::unit::sweep_filing::{digest, display, is_open_ci_owner_status, truncate_chars};

/// Legacy description labels shared only by rendering and the legacy reader.
pub(super) const COMPILER_CAUSE_LINE: &str = "- Compiler cause identity: `";

/// Complete location-free set, retained independently of the bounded excerpt.
pub(super) const OPEN_COMPILER_SET_LINE: &str = "- Open compiler diagnostic set identity: `";

/// Description line naming a concrete normalized error signature (never the
/// step-name fallback, which is no diagnostic).
pub(super) const SIGNATURE_LINE: &str =
    "- Normalized error signature (the dedupe identity, not a quote): `";

/// One root cause, with every current run that exhibited it.
pub(super) struct FailureCluster {
    /// Dedupe identity across sweeps. Compiler proof replaces the ordinary
    /// workflow/job/step/signature key only at the same observed checkout.
    pub(super) failure_key: String,
    /// Grouping identity within one snapshot: `failure_key` plus the commit the
    /// runner actually tested.
    pub(super) cluster_key: String,
    pub(super) workflow: String,
    pub(super) job: String,
    pub(super) jobs: BTreeSet<String>,
    pub(super) step: String,
    pub(super) tested_commit: String,
    pub(super) signature: String,
    /// The same diagnostics as normalized before temp-directory names were
    /// collapsed, where that differs: what an older task recorded.
    pub(super) prior_signatures: BTreeSet<String>,
    pub(super) compiler_cause: Option<String>,
    pub(super) legacy_keys: BTreeSet<String>,
    /// True when `signature` is the failing step name because no error line
    /// survived in the excerpt. The description must label that as a fallback
    /// rather than a captured diagnostic; collapsing every distinct failure of
    /// the step into one `failure_key` is the weaker identity, not a quote.
    pub(super) signature_is_step_fallback: bool,
    pub(super) log_excerpt: String,
    pub(super) failure_region_note: Option<String>,
    pub(super) log_truncated: bool,
    /// The job whose own log supplied the excerpt, when the run-scoped read
    /// returned nothing and collection recovered it per job. Such an excerpt is
    /// the whole job's log, not just its failed steps, and the description says
    /// so rather than presenting it as a failed-step quote.
    pub(super) log_source_job: Option<String>,
    pub(super) runs: Vec<CapturedFailure>,
    pub(super) sources: Vec<CiFailureSource>,
}

impl FailureCluster {
    /// Whether a signature stored on a task names this cluster's diagnostic.
    pub(super) fn matches_recorded_signature(&self, recorded: &str) -> bool {
        self.signatures()
            .any(|signature| signature == recorded || display(signature) == recorded)
    }

    pub(super) fn find_covering_task<L: DuplicateTaskLookup + ?Sized>(
        &self,
        lookup: &L,
        identities: &CiTaskIdentities<'_>,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<Option<DuplicateTaskMatch>, OrbitError> {
        let lookup = &CauseCheckedLookup {
            inner: lookup,
            cluster: self,
            identities,
        };
        if let Some(found) = find_covering_task_at(lookup, &self.duplicate_candidate(), now)? {
            return Ok(Some(found));
        }
        if let Some(identity) = self.open_compiler_identity() {
            let tasks = lookup.list_task_metadata()?;
            let mut owners = Vec::new();
            for task in tasks.iter().filter(|task| {
                is_open_ci_owner_status(task.status)
                    && task.tags.iter().any(|tag| tag == CI_FAILURE_TAG)
            }) {
                let task = lookup.get_task(&task.id)?;
                if identities.for_task(&task)?.is_some_and(|record| {
                    record.identity.open_compiler_set.as_ref() == Some(&identity)
                }) {
                    owners.push(task);
                }
            }
            if let Some(owner) = owners
                .into_iter()
                .min_by(|left, right| left.id.cmp(&right.id))
            {
                return Ok(Some(DuplicateTaskMatch::owned(
                    owner.id,
                    DuplicateMatchKind::OpenCompilerDiagnostics,
                    json!({
                        "fingerprint": "ci_open_compiler_diagnostics",
                        "matched_fields": [{"field": "compiler_diagnostic_set", "value": identity}],
                    }),
                )));
            }
        }
        // Shipped per-job keys (including the old first-marker signature) are
        // durable references. Keep their exact/rejected-owner continuity, but
        // never use their weak command or source-only fingerprints as proof.
        for key in &self.legacy_keys {
            let tag = format!("{CI_FAILURE_KEY_TAG_PREFIX}{key}");
            let candidate = DuplicateCandidate::new(
                tag.clone(),
                vec![CoverageFingerprint::new(
                    "legacy_compiler_key",
                    vec![CoverageAnchor::new("exact_failure_key", tag)],
                )],
            );
            if let Some(found) = find_covering_task_at(lookup, &candidate, now)? {
                if self.compiler_cause.is_none() {
                    return Ok(Some(found));
                }
                let source_id = found.source_task_id();
                let source = lookup.get_task(source_id)?;
                let owner = lookup.get_task(&found.task_id)?;
                let source_identity = identities.for_task(&source)?;
                let owner_identity = identities.for_task(&owner)?;
                let prior_cause = source_identity
                    .as_ref()
                    .and_then(|record| record.prior_compiler_cause_digest.as_ref())
                    .or_else(|| {
                        owner_identity
                            .as_ref()
                            .and_then(|record| record.prior_compiler_cause_digest.as_ref())
                    });
                let current_cause = self.compiler_cause.as_ref().map(|cause| digest(&[cause]));
                if prior_cause.is_some() && prior_cause != current_cause.as_ref() {
                    continue;
                }
                // An old chatter-based key can recur for a different compiler
                // cause. Only immutable supplying evidence justifies migration.
                if source_identity.as_ref().is_some_and(|record| {
                    self.sources
                        .iter()
                        .any(|source| record.matches_source(source))
                }) {
                    return Ok(Some(found));
                }
            }
        }
        Ok(None)
    }

    /// The current signature, then each older spelling of it.
    fn signatures(&self) -> impl Iterator<Item = &String> {
        std::iter::once(&self.signature).chain(&self.prior_signatures)
    }

    fn duplicate_candidate(&self) -> DuplicateCandidate {
        let exact_tag = format!("{CI_FAILURE_KEY_TAG_PREFIX}{}", self.failure_key);
        if let Some(cause) = &self.compiler_cause {
            let mut fingerprints = vec![CoverageFingerprint::new(
                "ci_compiler_cause",
                vec![
                    CoverageAnchor::new("compiler_cause", digest(&[cause])),
                    CoverageAnchor::new("tested_commit", &self.tested_commit),
                ],
            )];
            fingerprints.extend(self.provenance_fingerprints());
            return DuplicateCandidate::new(exact_tag, fingerprints)
                .with_completed_fingerprints(self.completed_provenance_fingerprints());
        }
        if !self.signature.chars().any(char::is_alphanumeric) {
            // Symbols cannot form a coverage anchor. Keep exact-key continuity
            // without adding provenance fingerprints that repeat the invalid
            // signature and would abort the entire filing pass.
            return DuplicateCandidate::new(
                exact_tag.clone(),
                vec![CoverageFingerprint::new(
                    "ci_failure_unmatchable_fallback",
                    vec![CoverageAnchor::new("exact_failure_key", exact_tag)],
                )],
            );
        }
        let mut fingerprints = if self.signature_is_step_fallback {
            // A step-name fallback contains no diagnostic. It is sufficient
            // for exact-key idempotency but too weak for broader free-text
            // coverage, where it could suppress an unrelated failure of the
            // same generic CI step.
            vec![CoverageFingerprint::new(
                "ci_failure_unmatchable_fallback",
                vec![CoverageAnchor::new("exact_failure_key", &exact_tag)],
            )]
        } else {
            self.signatures()
                .map(|signature| {
                    CoverageFingerprint::new(
                        "ci_failure_root_cause",
                        vec![
                            CoverageAnchor::new("workflow", format!("workflow {}", self.workflow)),
                            CoverageAnchor::new("job", format!("failing job {}", self.job)),
                            CoverageAnchor::new("step", format!("failing step {}", self.step)),
                            CoverageAnchor::new("normalized_error_signature", signature),
                        ],
                    )
                })
                .collect()
        };
        if !self.signature_is_step_fallback
            && let Some(command) = specific_command_from_log(&self.log_excerpt)
        {
            for diagnostic in specific_error_anchors(&self.log_excerpt, &self.signature)
                .into_iter()
                .take(3)
            {
                fingerprints.push(CoverageFingerprint::new(
                    "ci_failure_error_and_command",
                    vec![
                        CoverageAnchor::new("specific_error", diagnostic),
                        CoverageAnchor::new("command", command.clone()),
                    ],
                ));
            }
        }
        fingerprints.extend(self.provenance_fingerprints());
        DuplicateCandidate::new(exact_tag, fingerprints)
            .with_completed_fingerprints(self.completed_provenance_fingerprints())
    }

    pub(super) fn open_compiler_identity(&self) -> Option<String> {
        self.compiler_cause.as_ref()?;
        compiler_diagnostic_set(&self.log_excerpt).map(|set| digest(&[&set]))
    }

    fn provenance_fingerprints(&self) -> Vec<CoverageFingerprint> {
        self.provenance_fingerprints_with_test_names(true)
    }

    fn completed_provenance_fingerprints(&self) -> Vec<CoverageFingerprint> {
        self.provenance_fingerprints_with_test_names(false)
    }

    fn provenance_fingerprints_with_test_names(
        &self,
        include_test_names: bool,
    ) -> Vec<CoverageFingerprint> {
        let mut fingerprints = Vec::new();
        let mut seen = BTreeSet::new();
        let causes: Vec<(&str, String)> = if let Some(cause) = &self.compiler_cause {
            vec![("compiler_cause", digest(&[cause]))]
        } else {
            self.signatures()
                .map(|signature| ("normalized_error_signature", signature.clone()))
                .collect()
        };
        for run in &self.runs {
            let row = &run.row;
            let run_id = row.run.run_id.display();
            let job_id = row.job_id.display();
            // A run can contain several independent failing jobs (and one job
            // can have several causes). Its ID alone never proves coverage.
            if !run_id.is_empty()
                && !job_id.is_empty()
                && seen.insert(("run_id", format!("{run_id}:{job_id}")))
            {
                fingerprints.extend(causes.iter().map(|(field, cause)| {
                    CoverageFingerprint::new(
                        "ci_failure_run_id",
                        vec![
                            CoverageAnchor::new("run_id", &run_id),
                            CoverageAnchor::new("job_id", &job_id),
                            CoverageAnchor::new(field, cause),
                        ],
                    )
                }));
            }
            // A bare SHA identifies a commit, not a failure: any open task
            // that quotes the current branch head (a code-scanning sweep, a
            // dependabot sweep, a review brief) would otherwise suppress every
            // CI failure on that head until it closes. Pairing the SHA with
            // the generated workflow / failing-job labels keeps the match to
            // tasks that actually describe this failure on this commit.
            for sha in [
                text(row.run.event_reported_head_sha.as_deref()),
                text(row.run.current_ref_head_sha.as_deref()),
                &tested_commit(row),
            ] {
                if !sha.is_empty() && seen.insert(("head_sha", sha.to_owned())) {
                    fingerprints.extend(causes.iter().map(|(field, cause)| {
                        CoverageFingerprint::new(
                            "ci_failure_head_sha",
                            vec![
                                CoverageAnchor::new("head_sha", sha),
                                CoverageAnchor::new(
                                    "workflow",
                                    format!("workflow {}", self.workflow),
                                ),
                                CoverageAnchor::new("job", format!("failing job {}", self.job)),
                                CoverageAnchor::new(field, cause),
                            ],
                        )
                    }));
                }
            }
            if include_test_names {
                for name in failure_test_names(run) {
                    if seen.insert(("test_name", name.clone())) {
                        fingerprints.push(CoverageFingerprint::new(
                            "ci_failure_test_name",
                            vec![CoverageAnchor::new("test_name", name)],
                        ));
                    }
                }
            }
        }
        fingerprints
    }

    pub(super) fn run_urls(&self) -> Vec<String> {
        self.runs
            .iter()
            .filter_map(|run| run.row.run.url.as_deref())
            .map(ToOwned::to_owned)
            .collect()
    }

    pub(super) fn run_ids(&self) -> Vec<Value> {
        self.runs
            .iter()
            .filter_map(|run| run.row.run.run_id.present().map(|id| id.to_json()))
            .collect()
    }

    pub(super) fn filing_entry(&self, task_id: &str) -> CiSweepFilingEvidence {
        CiSweepFilingEvidence {
            task_id: task_id.to_string(),
            failure_key: self.failure_key.clone(),
            cluster_key: self.cluster_key.clone(),
            workflow: self.workflow.clone(),
            job: self.job.clone(),
            step: self.step.clone(),
            jobs: self.jobs.iter().cloned().collect(),
            tested_commit: self.tested_commit.clone(),
            sources: self
                .runs
                .iter()
                .map(|run| CiSweepFilingSource::from_failure(&run.row))
                .collect(),
            run_ids: self.run_ids(),
            run_urls: self.run_urls(),
            head_branches: json!(self.distinct_run_strings(|run| run.head_branch.as_deref())),
            ..CiSweepFilingEvidence::with_ref_kinds(
                self.distinct_run_strings(|run| run.ref_kind.as_deref()),
            )
        }
    }

    fn distinct_run_strings(&self, field: impl Fn(&CiRunSummary) -> Option<&str>) -> Vec<String> {
        self.runs
            .iter()
            .filter_map(|run| field(&run.row.run))
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    pub(super) fn title(&self) -> String {
        let where_ = match (self.job.as_str(), self.step.as_str()) {
            ("", "") => self.workflow.clone(),
            (job, "") => format!("{} / {job}", self.workflow),
            ("", step) => format!("{} / {step}", self.workflow),
            (job, step) => format!("{} / {job} / {step}", self.workflow),
        };
        // Cap the body, not the whole string, so a long workflow/job/step
        // never eats into the prefix and the final title still respects the
        // existing 120-character bound.
        let body_budget = 120usize.saturating_sub(CI_FAILURE_SWEEP_TITLE_PREFIX.chars().count());
        let body = truncate_chars(&format!("Fix red CI: {where_}"), body_budget);
        format!("{CI_FAILURE_SWEEP_TITLE_PREFIX}{body}")
    }

    pub(super) fn acceptance_criteria(&self) -> Vec<String> {
        vec![
            format!(
                "The root cause of the `{}` failure recorded below is fixed in this repository; \
                 the workflow, assertion, or lint level is not disabled, weakened, or made \
                 non-blocking to obtain green.",
                self.workflow
            ),
            "The exact command or narrowest faithful local equivalent that failed on the runner \
             is reproduced and then passes locally."
                .to_string(),
            "The repository's documented pre-handoff gate passes.".to_string(),
            "The task whose landed commit introduced the failure is recorded as this task's \
             `regression_from` relation, or, in claimed execution, returned in the \
             implementer output's `regression_from` field for the owner to record when it \
             accepts the handoff, with the culprit commit named in the execution summary. \
             Otherwise the execution summary states why no task can be held responsible (no \
             task ID on the culprit commit, or the failure is infrastructure rather than \
             repository-owned)."
                .to_string(),
            "If the failure turns out to be infrastructure rather than repository-owned, the \
             execution summary cites concrete evidence for that (a same-commit retry that \
             succeeded, or runner/service fault output) rather than a single non-reproduction."
                .to_string(),
        ]
    }

    /// Extract `file:` context selectors for compiler or test-panic locations
    /// named in the log excerpt.
    pub(super) fn context_files(&self) -> Vec<String> {
        super::log_signature::extract_context_files_from_log(&self.log_excerpt)
    }

    /// Each run's runner OS evidence, in run order (see
    /// [`super::runner_os::failure_runner_os`]).
    pub(super) fn runner_os(&self, repo_root: &std::path::Path) -> Vec<RunnerOsEvidence> {
        self.runs
            .iter()
            .map(|run| super::runner_os::failure_runner_os(&run.row, repo_root))
            .collect()
    }
}

impl FailureCluster {
    /// Render the evidence a remediation agent needs, returning the retained excerpt too.
    ///
    /// This is the whole point of the sweep: every CI query ran on the host
    /// before this task existed, so the inline evidence below is the
    /// authoritative record for the named run and job. Where the granted
    /// read-only `github.run.logs` / `github.run.view` tools are available,
    /// the implementer may use them to read more of that run or job.
    /// `runners` is [`Self::runner_os`], the evidence behind the task's `os:`
    /// tags.
    pub(super) fn description(
        &self,
        evidence: &CiEvidenceSnapshot,
        runners: &[RunnerOsEvidence],
    ) -> (String, Option<FailedStepExcerpt>) {
        let mut out = String::new();
        out.push_str(
            "This task was filed automatically from a host-side sweep of this repository's \
             GitHub Actions runs. Every CI query ran on the host before this task existed, so \
             the evidence below is the authoritative record for the named run and job. Where the \
             granted read-only `github.run.logs` / `github.run.view` tools are available, they may \
             be used to read more of that run or job.\n\n",
        );

        out.push_str("## Failure\n\n");
        out.push_str(&format!("- Workflow: `{}`\n", display(&self.workflow)));
        out.push_str(&format!("- Failing job: `{}`\n", display(&self.job)));
        if self.jobs.len() > 1 {
            let additional = self
                .jobs
                .iter()
                .filter(|job| *job != &self.job)
                .map(|job| format!("`{}`", display(job)))
                .collect::<Vec<_>>()
                .join(", ");
            out.push_str(&format!(
                "- Other failing jobs in this test cluster: {additional}\n"
            ));
        }
        out.push_str(&format!("- Failing step: `{}`\n", display(&self.step)));
        out.push_str(&format!(
            "- Commit the runner actually checked out: `{}`\n",
            display(&self.tested_commit)
        ));
        out.push_str(&runner_os_line(runners));
        if let Some(cause) = &self.compiler_cause {
            out.push_str(&format!("{COMPILER_CAUSE_LINE}{}`\n", digest(&[cause])));
            if let Some(identity) = self.open_compiler_identity() {
                out.push_str(&format!("{OPEN_COMPILER_SET_LINE}{identity}`\n"));
            }
        }
        if self.signature_is_step_fallback {
            out.push_str(&format!(
                "- Normalized error signature (step-name fallback — no error line was captured; \
                 the dedupe identity, not a quote): `{}`\n",
                display(&self.signature)
            ));
        } else if self.compiler_cause.is_some() {
            out.push_str(&format!(
                "- Normalized error signature (display only; the compiler cause identity controls dedupe): `{}`\n",
                display(&self.signature)
            ));
        } else {
            out.push_str(&format!("{SIGNATURE_LINE}{}`\n", display(&self.signature)));
        }
        if let Some(repository) = evidence.repository.as_ref() {
            if let Some(full_name) = repository.full_name.as_deref() {
                out.push_str(&format!("- Repository: `{full_name}`\n"));
            }
            if let Some(default_branch) = repository.default_branch.as_deref() {
                out.push_str(&format!(
                    "- Release branch as GitHub reports it: `{default_branch}`\n"
                ));
            }
        }
        if let Some(collected_at) = evidence.collected_at.as_deref() {
            out.push_str(&format!("- Evidence collected at: {collected_at}\n"));
        }

        out.push_str("\n## Runs exhibiting this failure\n\n");
        out.push_str(
            "Three commits are routinely conflated and are kept apart here: the SHA the \
             workflow event reported, the SHA the ref points at now, and the commit the runner \
             actually checked out. A pull-request merge SHA is not a pull-request head SHA.\n\n",
        );
        for run in self.runs.iter().take(MAX_LISTED_RUNS) {
            out.push_str(&render_run(&run.row));
        }
        if self.runs.len() > MAX_LISTED_RUNS {
            out.push_str(&format!(
                "\n_{} further run(s) in this cluster are not listed._\n",
                self.runs.len() - MAX_LISTED_RUNS
            ));
        }

        out.push_str("\n## Failed-step log excerpt\n\n");
        let excerpt = if self.log_excerpt.trim().is_empty() {
            out.push_str(
                "_No log excerpt was captured for this cluster. Reproduce the failing job's \
                 command locally instead of guessing from the step name._\n",
            );
            let relevant = relevant_log_query_errors(evidence, &self.runs);
            if !relevant.is_empty() {
                out.push('\n');
                for error in relevant {
                    out.push_str(&format!(
                        "- `{}` for run `{}`: {}\n",
                        display(&scalar_text(error.query.as_ref())),
                        display(&scalar_text(error.run_id.as_ref())),
                        truncate_chars(&scalar_text(error.error.as_ref()), 300),
                    ));
                }
            }
            None
        } else {
            let mut excerpt = if let Some(note) = &self.failure_region_note {
                out.push_str(note);
                // Already capped at 64 KiB by collection and checked again at
                // filing. Keep every selected failure for the offline worker.
                FailedStepExcerpt {
                    body: self.log_excerpt.clone(),
                    has_anchor: true,
                    complete: false,
                }
            } else {
                render_failed_step_excerpt(&self.log_excerpt, DESCRIPTION_LOG_BYTES)
            };
            if !excerpt.body.trim().is_empty() {
                out.push_str("```\n");
                out.push_str(&excerpt.body);
                out.push_str("\n```\n");
            }
            if !excerpt.has_anchor {
                out.push_str(
                    "\n_No error anchor was present in the retained excerpt; the env/with dump \
                     is omitted rather than shown as evidence._\n",
                );
            }
            if self.log_truncated {
                excerpt.complete = false;
                out.push_str(
                    "\n_The collection display was truncated. Selected evidence is used for diagnosis; \
                     its retention limits are independent of that display._\n",
                );
            }
            if let Some(job) = &self.log_source_job {
                out.push_str(&format!(
                    "\n_The run-scoped failed-step log came back empty, so this excerpt is the \
                     evidence from job {job}, read from the job log API._\n"
                ));
            }
            Some(excerpt)
        };

        let stale = self.stale_evidence(evidence);
        if !stale.is_empty() {
            out.push_str("\n## Stale or superseded runs of this workflow\n\n");
            out.push_str(
                "These are already excluded from the failure above. They are listed so the \
                 repair is not attributed to a run that no longer reflects the current head.\n\n",
            );
            for entry in &stale {
                out.push_str(&format!(
                    "- `{}` run {} — {}: {}\n",
                    display(text(entry.run.workflow.as_deref())),
                    display(text(entry.run.url.as_deref())),
                    display(text(entry.reason.as_deref())),
                    display(text(entry.evidence.as_deref())),
                ));
            }
        }

        if let Some(truncation) = evidence.truncation.as_ref() {
            out.push_str("\n## Collection bounds\n\n");
            out.push_str(
                "Reported so \"no more failures\" is never mistaken for \"we stopped \
                 looking\".\n\n",
            );
            out.push_str("```json\n");
            out.push_str(&truncate_bytes(
                &serde_json::to_string_pretty(truncation).unwrap_or_default(),
                2_000,
            ));
            out.push_str("\n```\n");
        }

        let query_errors = evidence.query_errors.as_deref().unwrap_or_default();
        if !query_errors.is_empty() {
            out.push_str("\n## Queries that failed during collection\n\n");
            for error in query_errors {
                out.push_str(&format!(
                    "- {}\n",
                    truncate_chars(&json!(error).to_string(), 300)
                ));
            }
        }

        out.push_str(
            "\n## How to finish\n\n\
             Reproduce the failure at the current repository head using the exact command or \
             the narrowest faithful local equivalent, fix the repository-owned cause, and rerun \
             that command. Do not disable a workflow, weaken an assertion or lint level, add a \
             broad allow rule, or mark a failing gate non-blocking. Then run the repository's \
             documented pre-handoff gate. Verification happens on this task's own pull request: \
             CI runs there normally, and if the failure is still current the next sweep will see \
             it again.\n\
             \n\
             ## Attribute the regression\n\
             \n\
             Identify the task whose landed change introduced this failure and record it on \
             this task. Start from the commit the runner checked out and walk back to the \
             newest commit at which the failing command last passed; the commit that broke it \
             is the culprit. The commit the runner checked out is often a later bystander, \
             not the culprit. Read the task ID from the culprit commit — squash-merge \
             subjects carry it as `[<task-id>]` — and confirm from that commit's diff that \
             its change is the one at fault, not a later commit that merely touched the same \
             file. Then set the relation with `orbit tool run orbit.task.update --input \
             '{\"id\":\"<this task ID>\",\"relations\":[<existing relations from \
             orbit.task.show>,{\"type\":\"regression_from\",\"target\":\"<culprit task \
             ID>\",\"regression\":{\"nature\":\"<nature>\",\"escape\":\"<escape>\",\"severity\":\"<severity>\"}}]}'` — \
             `relations` replaces the whole list, so carry the existing entries forward. In \
             claimed execution, where `orbit.task.update` is unavailable, return \
             `\"regression_from\":[\"<culprit task ID>\"]` in your output instead and name \
             the culprit commit, nature, escape and severity in the execution summary; the owner checks \
             the target and records the relation when it accepts the handoff. When the culprit \
             commit carries no task ID, or the failure is infrastructure rather than \
             repository-owned, record that conclusion and its evidence in the execution \
             summary instead of blaming a bystander task.\n\
             \n\
             Choose `unclassified` rather than guess. `nature` is what kind of regression the \
             link records:\n\
             - `broke_existing`: the culprit broke behavior that worked before it landed.\n\
             - `defect_in_new`: the defect is in code the culprit itself introduced.\n\
             - `incomplete`: the culprit shipped without part of what its task required.\n\
             - `merge_reintroduced`: a merge restored code or assets an earlier change had \
             removed.\n\
             - `contract_drift`: docs, schemas or a contract drifted from the behavior the \
             culprit shipped.\n\
             - `unclassified`: the evidence does not settle the nature.\n\
             \n\
             `escape` is why the delivery gates missed it:\n\
             - `no_test`: no test covered the broken behavior.\n\
             - `test_not_selected`: a covering test existed but the delivery's gates did not \
             run it.\n\
             - `platform_only`: it shows only on a platform or host the gates did not \
             exercise.\n\
             - `review_missed`: it was visible in the diff and review did not flag it.\n\
             - `spec_ambiguous`: the task or spec left the expected behavior open to the \
             shipped reading.\n\
             - `nondeterministic`: it depends on timing, ordering or environment and passed \
             when gated.\n\
             - `unclassified`: the evidence does not settle the escape.\n\
             \n\
             `severity` is how much the defect matters, on the one scale findings and \
             regression links share; a new link without it is refused. Rate the worst real \
             impact the evidence shows, not the size of the fix, and take the lower level when \
             torn:\n\
             - `critical`: data loss or corruption, a security hole, every drain halted, or \
             silently wrong results (a migration drops task history).\n\
             - `high`: a core workflow broken with no workaround (every `ui` delivery fails at \
             handoff).\n\
             - `medium`: a feature broken or wrong in a real path, with a workaround (`--json` \
             drops a field the plain output shows).\n\
             - `low`: an edge case, a misleading message or a minor UX defect (an error names \
             the wrong flag).\n\
             - `nit`: wording or doc drift, cosmetic, no behavior impact (a stale sentence in a \
             reference doc).\n",
        );
        (out, excerpt)
    }

    /// Stale/superseded runs of the same workflow, so the description can say
    /// why they were excluded rather than leaving them unexplained.
    fn stale_evidence<'a>(&self, evidence: &'a CiEvidenceSnapshot) -> Vec<&'a CiFailureRow> {
        evidence
            .stale_or_superseded
            .iter()
            .flatten()
            .filter(|row| text(row.run.workflow.as_deref()) == self.workflow)
            .take(MAX_LISTED_RUNS)
            .collect()
    }
}

/// The `Runner OS` line: what each distinct runner was, where that came
/// from, and the `os:` tags it gives the task.
fn runner_os_line(runners: &[RunnerOsEvidence]) -> String {
    let observed = runners
        .iter()
        .map(|runner| {
            let os = runner.os.map(HostOs::as_str).unwrap_or("unknown");
            let labels = runner
                .labels
                .iter()
                .map(|label| format!("`{}`", display(label)))
                .collect::<Vec<_>>();
            match runner.source {
                RunnerOsSource::JobLabels => {
                    format!("`{os}` (runner labels {})", labels.join(", "))
                }
                RunnerOsSource::WorkflowRunsOn => {
                    format!("`{os}` (workflow `runs-on` {})", labels.join(", "))
                }
                RunnerOsSource::Unknown => {
                    "unknown (no runner labels and no literal workflow `runs-on`)".to_string()
                }
            }
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>()
        .join("; ");
    let tags = super::runner_os::os_tags(runners);
    let routing = if tags.is_empty() {
        "not routed to an OS: any host may take it".to_string()
    } else {
        format!(
            "tagged {} so only a host of that OS admits it",
            tags.iter()
                .map(|tag| format!("`{tag}`"))
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    format!("- Runner OS: {observed}; {routing}\n")
}

/// The job whose own log supplied this failure's excerpt, if the run-scoped
/// read produced nothing and collection fell back per job.
pub(super) fn job_log_source(failure: &CiFailureRow) -> Option<String> {
    if text(failure.log_source.as_deref()) != "job_api_log" {
        return None;
    }
    let job = failure.log_source_jobs.as_ref()?.first()?;
    Some(format!(
        "`{}` (id `{}`)",
        display(text(job.name.as_deref())),
        display(&job.job_id.display()),
    ))
}

/// The newer in-flight run a held failure waited on.
fn pending_run(pending_on: Option<&CiPendingRun>) -> String {
    format!(
        "newer run `{}` ({}) at `{}`, still `{}`",
        display(
            &pending_on
                .map(|run| run.run_id.display())
                .unwrap_or_default()
        ),
        display(text(pending_on.and_then(|run| run.url.as_deref()))),
        display(text(
            pending_on.and_then(|run| run.reported_head_sha.as_deref())
        )),
        display(text(pending_on.and_then(|run| run.status.as_deref()))),
    )
}

fn render_run(row: &CiFailureRow) -> String {
    let run = &row.run;
    let mut out = format!(
        "- {} run `{}` ({} on `{}`) — status `{}`, conclusion `{}`\n",
        display(text(run.url.as_deref())),
        display(&run.run_id.display()),
        display(text(run.event.as_deref())),
        display(text(run.head_branch.as_deref())),
        display(text(run.status.as_deref())),
        display(text(run.conclusion.as_deref())),
    );
    out.push_str(&format!(
        "  - event-reported head SHA: `{}`\n",
        display(text(run.event_reported_head_sha.as_deref()))
    ));
    out.push_str(&format!(
        "  - current head of that ref: `{}`\n",
        display(text(run.current_ref_head_sha.as_deref()))
    ));
    let checkout = run
        .actual_checkout_shas
        .as_deref()
        .unwrap_or_default()
        .join(", ");
    out.push_str(&format!(
        "  - commit actually checked out: `{}`\n",
        display(&checkout)
    ));
    if let Some(pr) = run.pr_number.as_ref() {
        out.push_str(&format!("  - pull request: #{pr}\n"));
    }
    // The failure was filed without waiting for the descendant, either
    // because it reproduced or because its hold expired.
    if let Some(previous) = &row.reproduced_on {
        let cause = previous.shared_cause.as_ref();
        out.push_str(&format!(
            "  - reproduced on the previous completed run `{}` ({}) at `{}`, which failed job \
             `{}` with the same normalized error signature `{}`; filed without waiting for {}\n",
            display(&previous.run_id.display()),
            display(text(previous.url.as_deref())),
            display(text(previous.event_reported_head_sha.as_deref())),
            display(text(cause.and_then(|cause| cause.job.as_deref()))),
            display(text(
                cause.and_then(|cause| cause.normalized_error_signature.as_deref())
            )),
            pending_run(previous.pending_on.as_ref()),
        ));
    }
    if let Some(held) = &row.held_past_window {
        out.push_str(&format!(
            "  - held in `pending_supersession` since {} waiting on {}; filed after the \
             {}-minute window\n",
            display(text(held.pending_since.as_deref())),
            pending_run(held.pending_on.as_ref()),
            display(
                &held
                    .window_minutes
                    .map(|minutes| minutes.to_string())
                    .unwrap_or_default()
            ),
        ));
    }
    for line in row.checkout_evidence.iter().flatten().take(3) {
        out.push_str(&format!(
            "  - checkout evidence: `{}`\n",
            truncate_chars(line, 200)
        ));
    }
    for job in row.failed_jobs.iter().flatten().take(3) {
        out.push_str(&format!(
            "  - failed job `{}` (id `{}`): {}\n",
            display(text(job.name.as_deref())),
            display(&job.job_id.display()),
            display(text(job.url.as_deref())),
        ));
        let steps = job
            .failed_steps
            .iter()
            .flatten()
            .map(|step| display(text(step.name.as_deref())))
            .collect::<Vec<_>>()
            .join(", ");
        if !steps.is_empty() {
            out.push_str(&format!("  - failing step(s): `{steps}`\n"));
        }
    }
    out
}
