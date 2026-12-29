use orbit_common::OrbitError;
use orbit_common::security::release::sha256_hex;
use orbit_types::workflow::{
    FLAKY_VALIDATION_EVENT, FlakyValidation, KNOWN_RED_VALIDATION_EVENT, KnownRedValidation,
    MissingSectionPolicy, PrSectionGap, PrSectionGapPublication,
};
use serde_json::{Value, json};
use std::path::Path;

use super::{evidence, followup, lookup, superseded, template};
use crate::context::retry_wait;
use crate::context::{HostEnvironment, ReviewGate, RunLifecycle};
use crate::executor::automation::input::{input_string_field, required_input_string};
use crate::executor::automation::vcs::candidate::branch_freshness_against_ref;
use crate::executor::automation::vcs::candidate::{
    ReadHold, publication_admission, verify_publication,
};
use crate::executor::automation::vcs::commit::forge_text;
use crate::executor::automation::vcs::commit::handoff::{
    FailedHandoffPhase, HandoffContext, claimed_attempt_summary, ensure_executing_run_not_terminal,
    load_handoff_context, record_failed_handoff,
};
use crate::executor::automation::vcs::delivery::base::obsolescence::ensure_base_can_still_land;
use crate::executor::automation::vcs::delivery::body::{
    BodyInputs, GITHUB_PR_BODY_BYTE_LIMIT, bound_pr_body, bound_pr_body_preserving_tail,
    build_batch_pr_body, pr_title, render_flaky_section, render_known_red_section,
};
use crate::executor::automation::vcs::delivery::{draft_recovery, labels, screenshots};
use crate::executor::automation::vcs::operations;
use crate::executor::automation::vcs::pr::{Publication, ReadView, prepare_publication, read_view};
use crate::executor::automation::vcs::worktree::{head_branch, paths_changed_since_fork};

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
        && let Some(summary) = claimed_attempt_summary(host, input, task)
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
            let (phase, mut error) = *failure;
            enrich_pr_open_quota_reset(
                &host.run_settings().execution.delivery,
                &context.workspace_path,
                &mut error,
            );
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
    let current_branch = head_branch(
        &host.run_settings().execution.delivery,
        &context.workspace_path,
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
    let changed_paths = paths_changed_since_fork(
        &host.run_settings().execution.delivery,
        &context.workspace_path,
        base_sha,
        head,
    )
    .map_err(invalid_prepare)?;
    let changed_files = changed_paths.iter().map(String::as_str).collect::<Vec<_>>();

    let publication = publication_admission(host, input)
        .map_err(|e| Box::new((FailedHandoffPhase::PrLookup, e)))?;
    let mut reads = ReadHold::new(input);
    if let Some(binding) = &publication {
        verify_publication(host, context, binding, head, base, &mut reads)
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
    );
    let flaky = evidence::collect_validation_records(
        host,
        context,
        base_sha,
        input,
        (FLAKY_VALIDATION_EVENT, "flaky"),
        FlakyValidation::from_entry,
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
        let pr = loop {
            match read_view(host).numbered(&context.workspace_path, &binding.pull_request) {
                Ok((_, _, pr)) => break pr,
                Err(error) => reads
                    .wait_for(host, context, binding, error)
                    .map_err(|e| Box::new((FailedHandoffPhase::PrView, e)))?,
            }
            // The pull request may have changed during the wait.
            verify_publication(host, context, binding, head, base, &mut reads)
                .map_err(|e| Box::new((FailedHandoffPhase::PrLookup, e)))?;
        };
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
        match read_view(host).find_by_head(&context.workspace_path, head, base) {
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
                let create = prepare_publication(
                    host,
                    Publication::Create(json!({
                        "title": title,
                        "body": body,
                        "base": base,
                        "head": head,
                        "workspace_path": context.workspace_path,
                        "draft": draft,
                        "labels": pr_config.conventions.labels,
                        "reviewers": pr_config.conventions.reviewers,
                    })),
                )
                .map_err(|error| Box::new((FailedHandoffPhase::PrCreate, error)))?;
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
                let created = match create() {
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
                        retry_wait::fixed_wait(operations::GITHUB_TRANSIENT_RETRY_DELAY);
                        attempt += 1;
                        continue;
                    }
                    Err(error) => return Err(Box::new((FailedHandoffPhase::PrCreate, error))),
                };
                let (pr_number, pr_url) =
                    view_created_pr(&read_view(host), &context.workspace_path, &created)?;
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
fn view_created_pr(
    reader: &ReadView<'_>,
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
    let (pr_number, viewed_url, _) = reader
        .numbered(workspace_path, &created_url)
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
    if let Some((number, url, _)) = read_view(host).find_by_head(workspace_path, head, base)? {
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
    let create = prepare_publication(
        host,
        Publication::Create(json!({
            "title": title,
            "body": body,
            "base": base,
            "head": head,
            "workspace_path": workspace_path,
            "draft": draft,
        })),
    )?;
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
    let created = create()?;
    let (number, url) =
        view_created_pr(&read_view(host), workspace_path, &created).map_err(|error| error.1)?;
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

/// When `pr_open` hit a GitHub rate limit whose response omitted
/// `X-RateLimit-Reset`, fill in a known reset from provider-named `Retry-After`
/// or, for an authenticated primary rate limit, from GitHub's observed
/// exhausted quota. Never invents a reset when none is known.
fn enrich_pr_open_quota_reset(
    process_env: &dyn crate::context::VcsEnvironment,
    workspace_path: &Path,
    error: &mut OrbitError,
) {
    let OrbitError::PrivateVcs(failure) = error else {
        return;
    };
    let Some(throttle) = failure.read_throttle.as_mut() else {
        return;
    };
    if throttle.reset_epoch_seconds.is_some_and(|reset| reset > 0) {
        return;
    }
    if let Some(wait) = throttle.retry_after_seconds.filter(|wait| *wait > 0)
        && let Ok(now) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
    {
        throttle.reset_epoch_seconds = Some(now.as_secs().saturating_add(wait));
        return;
    }
    if throttle.principal.is_none() {
        return;
    }
    let candidates: Vec<&str> = match throttle.resource.as_deref() {
        Some(resource) => vec![resource],
        None if failure.message.to_ascii_lowercase().contains("graphql:") => {
            vec![orbit_tools::github_quota::RESOURCE_GRAPHQL]
        }
        None => vec![
            orbit_tools::github_quota::RESOURCE_GRAPHQL,
            orbit_tools::github_quota::RESOURCE_CORE,
        ],
    };
    if let Some((resource, reset)) = operations::process::observed_exhausted_quota_reset(
        process_env,
        workspace_path,
        &candidates,
    ) {
        throttle.reset_epoch_seconds = Some(reset);
        if throttle.resource.is_none() {
            throttle.resource = Some(resource);
        }
    }
}
