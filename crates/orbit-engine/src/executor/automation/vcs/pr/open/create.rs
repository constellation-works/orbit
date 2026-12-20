use orbit_common::OrbitError;
use orbit_common::security::release::sha256_hex;
use orbit_types::workflow::{
    FLAKY_VALIDATION_EVENT, FlakyValidation, KNOWN_RED_VALIDATION_EVENT, KnownRedValidation,
    MissingSectionPolicy, PrSectionGap, PrSectionGapPublication,
};
use serde_json::{Value, json};
use std::path::Path;

use super::{evidence, followup, lookup, superseded, template};
use crate::context::{HostEnvironment, ReviewGate, RunLifecycle};
use crate::executor::automation::input::{input_string_field, required_input_string};
use crate::executor::automation::vcs::base::obsolescence::ensure_base_can_still_land;
use crate::executor::automation::vcs::candidate_resume::source_repair;
use crate::executor::automation::vcs::forge_text;
use crate::executor::automation::vcs::freshness::branch_freshness_against_ref;
use crate::executor::automation::vcs::git::git_output;
use crate::executor::automation::vcs::handoff::{
    FailedHandoffPhase, HandoffContext, ensure_executing_run_not_terminal, load_handoff_context,
    record_failed_handoff,
};
use crate::executor::automation::vcs::operations;
use crate::executor::automation::vcs::pr::body::{
    BodyInputs, GITHUB_PR_BODY_BYTE_LIMIT, bound_pr_body, bound_pr_body_preserving_tail,
    build_batch_pr_body, pr_title, render_flaky_section, render_known_red_section,
};
use crate::executor::automation::vcs::pr::{draft_recovery, labels, screenshots, source_identity};
use crate::executor::automation::vcs::remote_probe;

/// Inputs for [`open_or_reuse_unchecked`].
pub(in crate::executor::automation::vcs) struct UncheckedPrRequest<'a> {
    pub(in crate::executor::automation::vcs) task: &'a orbit_types::task::Task,
    pub(in crate::executor::automation::vcs) run_id: &'a str,
    pub(in crate::executor::automation::vcs) workspace_path: &'a Path,
    pub(in crate::executor::automation::vcs) head: &'a str,
    pub(in crate::executor::automation::vcs) base: &'a str,
    pub(in crate::executor::automation::vcs) title: &'a str,
    pub(in crate::executor::automation::vcs) body: &'a str,
}

/// Outcome of [`open_or_reuse_unchecked`].
pub(in crate::executor::automation::vcs) enum UncheckedPrOutcome {
    /// An existing open pull request matching head and base was reused untouched.
    Reused {
        pr_number: String,
        pr_url: Option<String>,
    },
    /// A new pull request was created for the candidate.
    Created {
        pr_number: String,
        pr_url: Option<String>,
        draft: bool,
        missing_fields: Vec<String>,
    },
    /// No matching pull request existed and `pr.missing_required_section = "refuse"`
    /// withheld creation because configured required fields were missing or
    /// placeholder-only after final body projection.
    Refused { missing_fields: Vec<String> },
}

pub(in crate::executor::automation) fn pr_open<
    H: RunLifecycle + ReviewGate + HostEnvironment + Sync + ?Sized,
>(
    host: &H,
    input: &Value,
    ask: Option<&dyn Fn(Value) -> Option<Value>>,
) -> Result<Value, OrbitError> {
    let mut context = load_handoff_context(host, input, "pr_open")?;
    // A claimed attempt's summary reaches the owner only at handoff.
    // Never use a previous attempt's fields to satisfy this run's PR.
    if let [task] = context.tasks.as_mut_slice()
        && let Some(summary) =
            crate::executor::automation::vcs::handoff::claimed_attempt_summary(host, input, task)
    {
        task.execution_summary = summary.unwrap_or_default();
    }
    match open_or_reuse_pr(host, input, &context, ask) {
        Ok(mut output) => {
            labels::apply_task_labels(host, &context, &mut output);
            output["superseded_pull_request"] = superseded::supersede_prior_pull_request(
                host,
                &context.workspace_path,
                input,
                &output,
            );
            // A reused pull request was opened by this lineage, whose create
            // already closed the tasks' other ones.
            output["closed_stale_pull_requests"] = if output["pr_created"] == true {
                superseded::close_earlier_task_pull_requests(
                    host,
                    &context.workspace_path,
                    &context.tasks,
                    output["pr_number"].as_str().unwrap_or_default(),
                    output["pr_url"].as_str(),
                    output["head"].as_str().unwrap_or_default(),
                )
            } else {
                json!([])
            };
            Ok(output)
        }
        Err(failure) => {
            let (phase, error) = *failure;
            record_failed_handoff(host, &context, input, phase, &error)?;
            Err(error)
        }
    }
}

fn open_or_reuse_pr<H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized>(
    host: &H,
    input: &Value,
    context: &HandoffContext,
    ask: Option<&dyn Fn(Value) -> Option<Value>>,
) -> Result<Value, Box<(FailedHandoffPhase, OrbitError)>> {
    let head = required_input_string(input, "head").map_err(invalid_prepare)?;
    let base = required_input_string(input, "base").map_err(invalid_prepare)?;
    let base_ref = required_input_string(input, "base_ref").map_err(invalid_prepare)?;
    let base_sha = required_input_string(input, "base_sha").map_err(invalid_prepare)?;
    let current_branch = git_output(
        &host.run_settings().execution.delivery,
        &context.workspace_path,
        &["rev-parse", "--abbrev-ref", "HEAD"],
    )
    .map_err(invalid_prepare)?;
    if current_branch.trim() != head {
        return Err(Box::new((
            FailedHandoffPhase::PrLookup,
            OrbitError::Execution(format!(
                "pr_open: prepared branch '{head}' is not checked out (found '{}')",
                current_branch.trim()
            )),
        )));
    }
    // ORB-10644: divergence against the pinned base says nothing about whether
    // that base is still a branch work can land through. A base that merged and
    // was deleted (or restored to its pre-merge tip) still resolves, so every
    // later step would report success against a PR nobody merges again.
    ensure_base_can_still_land(
        &host.run_settings().execution.delivery,
        &context.workspace_path,
        "pr_open",
        base,
        base_sha,
        input,
    )
    .map_err(|error| Box::new((FailedHandoffPhase::ObsoleteBase, error)))?;
    // [ORB-11333] A before-PR gate binds to exact head and base commits. The
    // PR is only opened for the candidate the reviewer actually settled.
    evidence::ensure_reviewed_candidate(
        &host.run_settings().execution.delivery,
        &context.workspace_path,
        input,
        base_sha,
    )
    .map_err(|error| Box::new((FailedHandoffPhase::StaleReviewGate, error)))?;
    let freshness = branch_freshness_against_ref(
        &host.run_settings().execution.delivery,
        &context.workspace_path,
        head,
        base_ref,
        base_sha,
    )
    .map_err(invalid_prepare)?;
    if freshness.commits_behind != 0 || freshness.commits_ahead == 0 {
        return Err(Box::new((
            FailedHandoffPhase::EmptyBranch,
            OrbitError::Execution(format!(
                "pr_open: prepared head '{head}' must be ahead of and not behind base checkpoint '{base_sha}'"
            )),
        )));
    }
    let diff_output = git_output(
        &host.run_settings().execution.delivery,
        &context.workspace_path,
        &["diff", "--name-only", &format!("{base_sha}...{head}")],
    )
    .map_err(invalid_prepare)?;
    let changed_files = diff_output
        .lines()
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>();

    let publication = source_repair::publication_admission(host, input)
        .map_err(|e| Box::new((FailedHandoffPhase::PrLookup, e)))?;
    if let Some(binding) = &publication {
        source_identity::verify_publication(host, context, binding, head, base)
            .map_err(|e| Box::new((FailedHandoffPhase::PrLookup, e)))?;
    }

    let run_settings = host.run_settings();
    let mut pr_config = run_settings.pr_config.clone();
    // A continuation has already authenticated this exact target. A new PR
    // has no number yet, and historical references cannot supply its URL.
    if pr_config.task_url_template.is_none()
        && let Some(binding) = &publication
    {
        pr_config.task_url_template = Some(binding.pull_request_url.clone());
    }
    let title = input_string_field(input, "title")
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| pr_title(&context.tasks, &pr_config));
    let title = forge_text::neutralize_mentions(&title);
    let pr_opener_model = run_settings.actor_model_identity.clone();
    let supplied = input_string_field(input, "body").filter(|value| !value.trim().is_empty());
    let body_error = |error| Box::new((FailedHandoffPhase::PrBody, error));
    let template;
    let mut inputs = if supplied.is_some() {
        BodyInputs::default()
    } else {
        template = template::body_template_text(
            &run_settings.execution.delivery,
            &context.workspace_path,
            &context.tasks,
            &pr_config,
            base_sha,
        )
        .map_err(body_error)?;
        // Publish screenshots only once, even if the evidence turn fills a gap.
        BodyInputs {
            template: template.as_deref(),
            filled: template::filled_sections(host, &context.tasks, &pr_config),
            screenshots: screenshots::publish_screenshots(
                host,
                &context.workspace_path,
                &context.tasks,
                &pr_config,
            )
            .map_err(body_error)?,
        }
    };
    let known_red = evidence::collect_validation_records(
        host,
        context,
        base_sha,
        input,
        (KNOWN_RED_VALIDATION_EVENT, "known_red"),
        KnownRedValidation::from_entry,
        |record| evidence::ValidationRecord {
            command: &record.command,
            run_id: &record.run_id,
            base_sha: &record.base_sha,
            tested_head: &record.tested_head,
            valid: true,
        },
    );
    let flaky = evidence::collect_validation_records(
        host,
        context,
        base_sha,
        input,
        (FLAKY_VALIDATION_EVENT, "flaky"),
        FlakyValidation::from_entry,
        |record| evidence::ValidationRecord {
            command: &record.command,
            run_id: &record.run_id,
            base_sha: &record.base_sha,
            tested_head: &record.tested_head,
            valid: record.valid(),
        },
    );
    let render = |inputs: &BodyInputs<'_>, fields: &str| {
        let (body, missing_sections) = if let Some(body) = &supplied {
            (body.clone(), Vec::new())
        } else {
            let rendered = build_batch_pr_body(
                &context.tasks,
                &freshness,
                &changed_files,
                &pr_config,
                pr_opener_model.as_deref(),
                inputs,
            )?;
            (rendered.body, rendered.missing_required)
        };
        let body = evidence::append_section(body, render_known_red_section(&known_red));
        let body = evidence::append_section(body, render_flaky_section(&flaky));
        let body = evidence::with_review_fixes(body, input);
        // Reserve the follow-up field lines inside the bound instead of
        // appending them past the limit for truncation to cut away.
        let body = bound_pr_body_preserving_tail(body, &context.tasks, fields);
        let missing_fields = pr_config.conventions.missing_required_fields(&body);
        Ok(followup::CheckedBody {
            body,
            missing_sections,
            missing_fields,
        })
    };
    let followup::CheckedBody {
        body,
        missing_sections: missing_required,
        missing_fields,
    } = followup::check_evidence(host, context, &mut inputs, render, ask).map_err(body_error)?;
    let has_gap = !missing_required.is_empty() || !missing_fields.is_empty();
    let draft = pr_config.conventions.draft
        || (has_gap && pr_config.conventions.missing_section == MissingSectionPolicy::Draft);
    // The typed gap decision; only a create publishes the gap body, so only
    // that record carries the publication draft recovery may later act on.
    let section_gap = has_gap.then(|| PrSectionGap {
        missing_sections: missing_required.clone(),
        missing_fields: missing_fields.clone(),
        action: pr_config.conventions.missing_section,
        run_id: context.batch_id.clone(),
        head_branch: head.to_string(),
        publication: None,
    });
    let record_gap = |publication: Option<PrSectionGapPublication>| match &section_gap {
        Some(gap) => template::record_section_gap(
            host,
            context,
            &PrSectionGap {
                publication,
                ..gap.clone()
            },
        )
        .map_err(|error| Box::new((FailedHandoffPhase::PrBody, error))),
        None => Ok(()),
    };
    if has_gap && pr_config.conventions.missing_section == MissingSectionPolicy::Refuse {
        record_gap(None)?;
        return Err(Box::new((
            FailedHandoffPhase::PrBody,
            OrbitError::Execution(format!(
                "pr_required_section_missing: {}; pr.missing_required_section = \"refuse\" \
                 holds the pull request",
                template::section_gaps(&missing_required, &missing_fields)
            )),
        )));
    }
    if let Some(binding) = &publication {
        // Reusing a published PR never publishes this gap body.
        record_gap(None)?;
        let (_, _, pr) = lookup::view_pr(host, &context.workspace_path, &binding.pull_request)
            .map_err(|e| Box::new((FailedHandoffPhase::PrView, e)))?;
        draft_recovery::recover_section_gap_draft(
            host,
            context,
            &pr,
            &body,
            &missing_required,
            &missing_fields,
            &pr_config,
        )
        .map_err(|e| Box::new((FailedHandoffPhase::PrBody, e)))?;
        return Ok(lookup::pr_output(lookup::PrOutput {
            decision: "reused",
            pr_created: false,
            pr_reused: true,
            pr_number: binding.pull_request.clone(),
            pr_url: Some(binding.pull_request_url.clone()),
            base,
            head,
            base_ref,
            base_sha,
            freshness: &freshness,
        }));
    }

    // A failed create may already have taken effect. Reconcile by head before
    // every retry; the private create operation must remain single-shot.
    let mut attempt = 1;
    let mut gap_recorded = false;
    loop {
        match lookup::find_pr_by_head(host, &context.workspace_path, head, base) {
            Ok(Some((pr_number, pr_url, pr))) => {
                if !gap_recorded {
                    record_gap(None)?;
                }
                draft_recovery::recover_section_gap_draft(
                    host,
                    context,
                    &pr,
                    &body,
                    &missing_required,
                    &missing_fields,
                    &pr_config,
                )
                .map_err(|e| Box::new((FailedHandoffPhase::PrBody, e)))?;
                return Ok(lookup::pr_output(lookup::PrOutput {
                    decision: "reused",
                    pr_created: false,
                    pr_reused: true,
                    pr_number,
                    pr_url,
                    base,
                    head,
                    base_ref,
                    base_sha,
                    freshness: &freshness,
                }));
            }
            Ok(None) => {
                // Recorded once, before the single-shot create, so a create
                // that took effect despite an error is still bound to it.
                if !gap_recorded {
                    record_gap(Some(PrSectionGapPublication {
                        head_branch: head.to_string(),
                        body_sha256: sha256_hex(body.as_bytes()),
                    }))?;
                    gap_recorded = true;
                }
                tracing::info!(
                    constructed_body_bytes = body.len(),
                    allowed_body_bytes = GITHUB_PR_BODY_BYTE_LIMIT,
                    "creating pull request with bounded body projection"
                );
                if let Some(executing_run_id) = input_string_field(input, "run_id") {
                    ensure_executing_run_not_terminal(host, &executing_run_id, "pr_open")
                        .map_err(|error| Box::new((FailedHandoffPhase::PrCreate, error)))?;
                }
                let created = match host.run_private_vcs_operation(
                    operations::PR_CREATE,
                    json!({
                        "title": title,
                        "body": body,
                        "base": base,
                        "head": head,
                        "workspace_path": context.workspace_path,
                        "draft": draft,
                        "labels": pr_config.conventions.labels,
                        "reviewers": pr_config.conventions.reviewers,
                    }),
                ) {
                    Ok(created) => created,
                    Err(error)
                        if attempt < operations::GITHUB_TRANSIENT_ATTEMPTS
                            && operations::is_transient(&error) =>
                    {
                        tracing::warn!(
                            attempt,
                            head,
                            "reconciling pull request creation after a transient GitHub failure"
                        );
                        remote_probe::fixed_wait(operations::GITHUB_TRANSIENT_RETRY_DELAY);
                        attempt += 1;
                        continue;
                    }
                    Err(error) => return Err(Box::new((FailedHandoffPhase::PrCreate, error))),
                };
                let (pr_number, pr_url) = view_created_pr(host, &context.workspace_path, &created)?;
                let mut output = lookup::pr_output(lookup::PrOutput {
                    decision: "performed",
                    pr_created: true,
                    pr_reused: false,
                    pr_number,
                    pr_url,
                    base,
                    head,
                    base_ref,
                    base_sha,
                    freshness: &freshness,
                });
                output["draft"] = json!(draft);
                output["missing_required_sections"] = json!(missing_required);
                if !pr_config.conventions.required_fields.is_empty() {
                    output["missing_required_fields"] = json!(missing_fields);
                }
                return Ok(output);
            }
            Err(error) => return Err(Box::new((FailedHandoffPhase::PrLookup, error))),
        }
    }
}

#[expect(
    clippy::type_complexity,
    reason = "the decided Result over a boxed (phase, error) tuple scores above clippy's threshold"
)]
fn view_created_pr<H: HostEnvironment + ?Sized>(
    host: &H,
    workspace_path: &Path,
    created: &Value,
) -> Result<(String, Option<String>), Box<(FailedHandoffPhase, OrbitError)>> {
    let created_url = created
        .get("url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
        .ok_or_else(|| {
            Box::new((
                FailedHandoffPhase::PrCreate,
                OrbitError::Execution(
                    "private automation VCS PR create did not return a PR url".to_string(),
                ),
            ))
        })?;
    let (pr_number, viewed_url, _) = lookup::view_pr(host, workspace_path, &created_url)
        .map_err(|error| Box::new((FailedHandoffPhase::PrView, error)))?;
    Ok((pr_number, viewed_url.or(Some(created_url))))
}

/// Create or reuse a PR for an already-pushed recovery branch without the
/// normal freshness/success gate. Honors configured `draft`, `required_fields`
/// and `missing_required_section` when creating a new PR, while reusing any
/// matching open PR untouched. The caller owns candidate validation and must
/// block, never promote, the associated task.
pub(in crate::executor::automation::vcs) fn open_or_reuse_unchecked<
    H: RunLifecycle + HostEnvironment + ?Sized,
>(
    host: &H,
    request: UncheckedPrRequest<'_>,
) -> Result<UncheckedPrOutcome, OrbitError> {
    let UncheckedPrRequest {
        task,
        run_id,
        workspace_path,
        head,
        base,
        title,
        body,
    } = request;
    let title = forge_text::neutralize_mentions(title);
    let body = bound_pr_body(body.to_string(), &[]);
    if let Some((number, url, _)) = lookup::find_pr_by_head(host, workspace_path, head, base)? {
        return Ok(UncheckedPrOutcome::Reused {
            pr_number: number,
            pr_url: url,
        });
    }
    let conventions = &host.run_settings().pr_config.conventions;
    let missing_fields = conventions.missing_required_fields(&body);
    let has_gap = !missing_fields.is_empty();
    let section_gap = has_gap.then(|| PrSectionGap {
        missing_sections: Vec::new(),
        missing_fields: missing_fields.clone(),
        action: conventions.missing_section,
        run_id: run_id.to_string(),
        head_branch: head.to_string(),
        publication: None,
    });
    if has_gap && conventions.missing_section == MissingSectionPolicy::Refuse {
        if let Some(gap) = &section_gap {
            template::record_section_gap_for_tasks(
                host,
                std::slice::from_ref(task),
                "pr_failure_handoff",
                gap,
            )?;
        }
        return Ok(UncheckedPrOutcome::Refused { missing_fields });
    }
    let draft = conventions.draft
        || (has_gap && conventions.missing_section == MissingSectionPolicy::Draft);
    // Recorded before the single-shot create so a create that took effect
    // despite an error is still bound to its exact gap publication.
    if let Some(gap) = &section_gap {
        template::record_section_gap_for_tasks(
            host,
            std::slice::from_ref(task),
            "pr_failure_handoff",
            &PrSectionGap {
                publication: Some(PrSectionGapPublication {
                    head_branch: head.to_string(),
                    body_sha256: sha256_hex(body.as_bytes()),
                }),
                ..gap.clone()
            },
        )?;
    }
    tracing::info!(
        constructed_body_bytes = body.len(),
        allowed_body_bytes = GITHUB_PR_BODY_BYTE_LIMIT,
        draft,
        "creating unchecked pull request with bounded body projection"
    );
    let created = host.run_private_vcs_operation(
        operations::PR_CREATE,
        json!({
            "title": title,
            "body": body,
            "base": base,
            "head": head,
            "workspace_path": workspace_path,
            "draft": draft,
        }),
    )?;
    let (number, url) = view_created_pr(host, workspace_path, &created).map_err(|error| error.1)?;
    Ok(UncheckedPrOutcome::Created {
        pr_number: number,
        pr_url: url,
        draft,
        missing_fields,
    })
}

fn invalid_prepare(error: OrbitError) -> Box<(FailedHandoffPhase, OrbitError)> {
    Box::new((FailedHandoffPhase::PrLookup, error))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::{PrConfig, RunSettings, TaskAutomationUpdate};
    use orbit_types::task::{Task, TaskHistoryEntry, TaskStatus, TaskType};
    use orbit_types::workflow::{DeliveryConventions, PR_SECTION_GAP_EVENT};
    use std::sync::{Arc, Mutex};

    struct UncheckedHost {
        settings: Arc<RunSettings>,
        existing_pr: Option<(String, String, String, bool)>,
        create_payloads: Mutex<Vec<Value>>,
        history: Mutex<Vec<TaskHistoryEntry>>,
    }

    impl UncheckedHost {
        fn new(conventions: DeliveryConventions) -> Self {
            let settings = RunSettings {
                pr_config: PrConfig {
                    conventions,
                    ..PrConfig::default()
                },
                ..RunSettings::default()
            };
            Self {
                settings: Arc::new(settings),
                existing_pr: None,
                create_payloads: Mutex::new(Vec::new()),
                history: Mutex::new(Vec::new()),
            }
        }
    }

    impl crate::context::RuntimeHostRunSettings for UncheckedHost {
        fn run_settings(&self) -> Arc<RunSettings> {
            Arc::clone(&self.settings)
        }
    }

    crate::impl_test_host! {
        impl HostEnvironment for UncheckedHost {
            fn run_private_vcs_operation(
                &self,
                operation: &str,
                input: Value,
            ) -> Result<Value, OrbitError> {
                match operation {
                    operations::PR_LIST => {
                        let prs = match &self.existing_pr {
                            Some((number, head, base, _)) if input["head"] == head.as_str() => {
                                vec![json!({
                                    "number": number.parse::<u64>().unwrap_or(1),
                                    "headRefName": head,
                                    "baseRefName": base,
                                    "state": "OPEN",
                                })]
                            }
                            _ => Vec::new(),
                        };
                        Ok(json!({ "pull_requests": prs }))
                    }
                    operations::PR_CREATE => {
                        self.create_payloads.lock().unwrap().push(input.clone());
                        Ok(json!({ "url": "https://example.invalid/org/repo/pull/42" }))
                    }
                    operations::PR_VIEW => {
                        if let Some((number, head, base, is_draft)) = &self.existing_pr {
                            Ok(json!({
                                "pull_request": {
                                    "number": number.parse::<u64>().unwrap_or(42),
                                    "url": format!("https://example.invalid/org/repo/pull/{number}"),
                                    "headRefName": head,
                                    "baseRefName": base,
                                    "state": "OPEN",
                                    "isDraft": is_draft,
                                    "body": "Human-edited body",
                                }
                            }))
                        } else {
                            Ok(json!({
                                "pull_request": {
                                    "number": 42,
                                    "url": "https://example.invalid/org/repo/pull/42",
                                    "headRefName": "orbit/T-1-head",
                                    "baseRefName": "agent-main",
                                    "state": "OPEN",
                                }
                            }))
                        }
                    }
                    other => Err(OrbitError::Execution(format!("unexpected vcs op: {other}"))),
                }
            }
        }
    }

    crate::impl_test_host! {
        impl RunLifecycle for UncheckedHost {
            fn apply_task_automation_update(
                &self,
                _id: &str,
                update: TaskAutomationUpdate,
            ) -> Result<(), OrbitError> {
                self.history.lock().unwrap().extend(update.append_history);
                Ok(())
            }
        }
    }

    fn sample_task() -> Task {
        let now = chrono::Utc::now();
        Task {
            granted_tools: Vec::new(),
            requires_labels: Vec::new(),
            job_run_machine: None,
            id: "T-1".into(),
            title: "Blocked recovery test".into(),
            description: String::new(),
            acceptance_criteria: Vec::new(),
            tags: Vec::new(),
            required_tools: Vec::new(),
            plan: String::new(),
            execution_summary: String::new(),
            context_files: Vec::new(),
            created_by: None,
            planned_by: None,
            implemented_by: None,
            status: TaskStatus::InProgress,
            priority: orbit_types::task::TaskPriority::Medium,
            complexity: None,
            task_type: TaskType::Bug,
            pr_status: None,
            external_refs: Vec::new(),
            relations: Vec::new(),
            job_run_id: Some("jrun-1".into()),
            crew: None,
            crew_source: None,
            orchestrator: None,
            orchestrator_model: None,
            orchestrator_model_source: None,
            created_by_model: None,
            origin: None,
            rule_fingerprint: None,
            created_at: now,
            updated_at: now,
            context_creation_sealed_at: None,
            hold: None,
            not_before: None,
        }
    }

    fn evidence_fields() -> Vec<String> {
        vec![
            "Cases".into(),
            "Coverage".into(),
            "Cost".into(),
            "Validation".into(),
        ]
    }

    fn complete_body() -> &'static str {
        "## Delivery failure handoff\n\n\
         Cases: 2 unit fixtures\n\
         Coverage: unchecked PR creation\n\
         Cost: <1s offline\n\
         Validation: cargo test passed\n"
    }

    fn call_unchecked(host: &UncheckedHost, task: &Task, body: &str) -> UncheckedPrOutcome {
        open_or_reuse_unchecked(
            host,
            UncheckedPrRequest {
                task,
                run_id: "jrun-1",
                workspace_path: Path::new("workspace"),
                head: "orbit/T-1-head",
                base: "agent-main",
                title: "[BLOCKED] Blocked recovery test",
                body,
            },
        )
        .unwrap()
    }

    #[test]
    fn open_or_reuse_unchecked_checks_placeholders_and_truncated_projection() {
        let task = sample_task();
        let placeholder_body = "Cases: TBD\nCoverage: TODO\nCost: N/A\nValidation: -\n";
        let truncated_body = format!(
            "## Summary\n\n{}\n\n{}",
            "x".repeat(GITHUB_PR_BODY_BYTE_LIMIT + 1024),
            complete_body()
        );

        for (label, body) in [
            ("placeholders", placeholder_body),
            ("truncated", truncated_body.as_str()),
        ] {
            // Draft policy sends draft=true and records the gap publication digest.
            let host = UncheckedHost::new(DeliveryConventions {
                required_fields: evidence_fields(),
                missing_section: MissingSectionPolicy::Draft,
                ..DeliveryConventions::default()
            });
            let UncheckedPrOutcome::Created {
                draft,
                missing_fields,
                ..
            } = call_unchecked(&host, &task, body)
            else {
                panic!("{label}: expected Created");
            };
            assert!(draft, "{label}");
            assert_eq!(missing_fields, evidence_fields(), "{label}");
            let payloads = host.create_payloads.lock().unwrap();
            assert_eq!(payloads.len(), 1, "{label}");
            assert_eq!(payloads[0]["draft"], true, "{label}");
            let created_body = payloads[0]["body"].as_str().unwrap();
            let history = host.history.lock().unwrap();
            assert_eq!(history.len(), 1, "{label}");
            assert_eq!(history[0].event, PR_SECTION_GAP_EVENT, "{label}");
            let Some(orbit_types::task::TaskDecision::PrSectionGap(gap)) = &history[0].decision
            else {
                panic!("{label}: expected PrSectionGap decision");
            };
            assert_eq!(gap.action, MissingSectionPolicy::Draft, "{label}");
            assert_eq!(gap.missing_fields, evidence_fields(), "{label}");
            assert_eq!(
                gap.publication.as_ref().unwrap().body_sha256,
                sha256_hex(created_body.as_bytes()),
                "{label}"
            );

            // Refuse policy creates no PR and records the gap without publication.
            let host = UncheckedHost::new(DeliveryConventions {
                required_fields: evidence_fields(),
                missing_section: MissingSectionPolicy::Refuse,
                draft: true,
                ..DeliveryConventions::default()
            });
            let UncheckedPrOutcome::Refused { missing_fields } = call_unchecked(&host, &task, body)
            else {
                panic!("{label}: expected Refused");
            };
            assert_eq!(missing_fields, evidence_fields(), "{label}");
            assert!(host.create_payloads.lock().unwrap().is_empty(), "{label}");
            let history = host.history.lock().unwrap();
            assert_eq!(history.len(), 1, "{label}");
            let Some(orbit_types::task::TaskDecision::PrSectionGap(gap)) = &history[0].decision
            else {
                panic!("{label}: expected PrSectionGap decision");
            };
            assert_eq!(gap.action, MissingSectionPolicy::Refuse, "{label}");
            assert_eq!(gap.publication, None, "{label}");
        }
    }

    #[test]
    fn open_or_reuse_unchecked_honors_explicit_draft_and_reuses_existing_pr() {
        let task = sample_task();
        for explicit_draft in [false, true] {
            let host = UncheckedHost::new(DeliveryConventions {
                required_fields: evidence_fields(),
                missing_section: MissingSectionPolicy::Refuse,
                draft: explicit_draft,
                ..DeliveryConventions::default()
            });
            let UncheckedPrOutcome::Created {
                draft,
                missing_fields,
                ..
            } = call_unchecked(&host, &task, complete_body())
            else {
                panic!("expected Created for complete evidence");
            };
            assert_eq!(draft, explicit_draft);
            assert!(missing_fields.is_empty());
            let payloads = host.create_payloads.lock().unwrap();
            assert_eq!(payloads.len(), 1);
            assert_eq!(payloads[0]["draft"], explicit_draft);
            assert!(host.history.lock().unwrap().is_empty());
        }

        // An existing matching PR is reused untouched even under Refuse with gaps.
        let mut host = UncheckedHost::new(DeliveryConventions {
            required_fields: evidence_fields(),
            missing_section: MissingSectionPolicy::Refuse,
            draft: true,
            ..DeliveryConventions::default()
        });
        host.existing_pr = Some((
            "7".into(),
            "orbit/T-1-head".into(),
            "agent-main".into(),
            true,
        ));
        let UncheckedPrOutcome::Reused { pr_number, .. } =
            call_unchecked(&host, &task, "missing fields")
        else {
            panic!("expected Reused");
        };
        assert_eq!(pr_number, "7");
        assert!(host.create_payloads.lock().unwrap().is_empty());
        assert!(host.history.lock().unwrap().is_empty());
    }
}
