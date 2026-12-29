//! Exact publication predicates and bounded evidence for refused provider reads.

use chrono::{DateTime, Utc};
use orbit_common::security::release::sha256_hex;
use orbit_common::{OrbitError, SourceRepairAuthorityRefusal};
use orbit_types::task::{
    PublicationProofValue, PublicationPushCheckpoint, PublicationPushDecision,
    PublicationPushProof, PublicationSettlingDecision, PublicationSettlingObservation,
    TaskDecision, TaskHistoryEntry,
};
use orbit_types::workflow::{JobRunState, SourceRepairBinding};
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;

use crate::context::retry_wait::fixed_wait;
use crate::context::{HostEnvironment, ReviewGate, RunLifecycle, TaskAutomationUpdate};
use crate::executor::automation::vcs::candidate::publication_hold::{Pause, ReadHold};
use crate::executor::automation::vcs::candidate::{publication_admission, published_head_in_run};
use crate::executor::automation::vcs::commit::handoff::HandoffContext;
use crate::executor::automation::vcs::git::{exact_remote_ref_sha, git_output, remote_ref_output};
use crate::executor::automation::vcs::operations;
use crate::executor::automation::vcs::pr::answer::read_pr_status;
use crate::executor::automation::vcs::pr::identity;
use crate::executor::automation::vcs::pr::identity::mismatches;

const OBSERVED: &str = "source_repair_publication_observed";

const REFUSED: &str = "source_repair_publication_refused";

const MAX_REREADS: u64 = 3;

const POLL_SECONDS: u64 = 5;

/// Append-only reservations survive action retries and interruption between
/// recording a wait and performing it. No successful pipeline receipt is edited.
#[derive(Default)]
struct Settling {
    rereads: u64,
    waited_seconds: u64,
    settled_heads: Vec<String>,
    pending_push: Option<(String, Option<PublicationPushProof>)>,
}

impl Settling {
    fn load<H: RunLifecycle + ?Sized>(host: &H, task: &str, run: &str) -> Result<Self, OrbitError> {
        let mut budget = Self::default();
        for entry in host.get_task_history(task)? {
            if entry.by != "system" || entry.event != OBSERVED {
                continue;
            }
            let Some(observation) = PublicationSettlingObservation::from_entry(&entry, run)
                .map_err(|error| OrbitError::Execution(error.to_string()))?
            else {
                continue;
            };
            let delay = observation.reserved_delay_seconds;
            if delay > 0 {
                budget.rereads = budget.rereads.saturating_add(1);
                budget.waited_seconds = budget.waited_seconds.saturating_add(delay);
                let head = observation.published_head.as_text().ok_or_else(|| {
                    OrbitError::Execution("publication settling head unreadable".into())
                })?;
                budget.pending_push = Some((head.into(), observation.successful_push));
            }
            if observation.decision == PublicationSettlingDecision::Settled
                && let Some(head) = observation.published_head.as_text()
            {
                budget.settled_heads.push(head.into());
                budget.pending_push = None;
            }
        }
        Ok(budget)
    }
}

// Deserialize the authenticated checkpoint once, before projecting its fields.
// Arbitrary diagnostic fields remain raw only at this observation boundary.
#[derive(serde::Deserialize)]
struct PushCheckpoint {
    phase: PublicationPushCheckpoint,
    branch: String,
    local_sha: String,
    #[serde(default)]
    remote_sha_before: Value,
    #[serde(default)]
    force_with_lease: Value,
    #[serde(default)]
    decision: Value,
}

/// Only authenticated replacement metadata can settle. Every observation,
/// including convergence, reapplies authority, identity and merge predicates.
/// A read GitHub quota refused shows no identity at all, so `reads` holds it
/// until the reset and the loop then repeats every check.
///
/// Checkout and pull request agreeing on a head does not show who published
/// it. A head other than the adopted one therefore needs this delivery's own
/// record on every look: its recorded push, or an auto-fix push reached from
/// it ([`published_head_in_run`]). A failure handoff's push is no such record.
/// The pipeline pushes before it opens the pull request, so a resume after a
/// handoff records that head itself.
pub(in crate::executor::automation::vcs) fn verify_publication<
    H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized,
>(
    host: &H,
    input: &Value,
    context: &HandoffContext,
    binding: &SourceRepairBinding,
    head: &str,
    base: &str,
    reads: &mut ReadHold,
) -> Result<(), OrbitError> {
    let authority_run_id = input
        .get("run_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(&context.batch_id);
    let mut budget = Settling::load(host, &binding.task_id, &context.batch_id)?;
    let admission = admission_evidence(binding)?;
    let binding_hash =
        sha256_hex(&serde_json::to_vec(binding).map_err(|e| OrbitError::Execution(e.to_string()))?);
    loop {
        let started_at = Utc::now();
        let read = read_pr_status(host, &context.workspace_path, &binding.pull_request);
        // Keep the existing ordering: compare with HEAD read after the provider.
        let published = git_output(
            &host.run_settings().execution.delivery,
            &context.workspace_path,
            &["rev-parse", "HEAD"],
        )?;
        let published_head = published.trim();
        let push = successful_push(host, authority_run_id, binding, published_head)?;
        let mut differences = match &read {
            Ok(pr) => mismatches(binding, pr, published_head),
            Err(_) => vec![json!({
                "field": "observation",
                "expected": "readable pull_request object",
                "observed": {"presence": "unreadable"}
            })],
        };
        for (field, expected, observed) in [
            ("prepared_head_branch", binding.branch.as_str(), head),
            ("prepared_base_branch", binding.base_branch.as_str(), base),
        ] {
            if expected != observed {
                differences.push(json!({
                    "field": field,
                    "expected": identity::redacted_bounded_text(expected),
                    "observed": {
                        "presence": "present",
                        "value": identity::redacted_bounded_text(observed)
                    }
                }));
            }
        }
        if published_head != binding.head_sha
            && !published_head_in_run(
                host,
                input,
                &binding.branch,
                &binding.pull_request,
                published_head,
            )?
        {
            differences.push(json!({
                "field": "recorded_head",
                "expected": "the adopted head or a head this delivery recorded publishing",
                "observed": {
                    "presence": "unrecorded",
                    "value": identity::redacted_bounded_text(published_head)
                }
            }));
        }
        // Read immutable admission again after each provider observation. The
        // explicit operator route also checks current task ownership/scope and
        // its reservation; the adopted-owner route checks those in its reader.
        let authority = (|| {
            if publication_admission(host, input)?.as_ref() != Some(binding) {
                return Err(OrbitError::SourceRepairAuthorityRefused(
                    SourceRepairAuthorityRefusal::PublicationAdmissionChanged,
                ));
            }
            if host.source_repair_admission(authority_run_id)?.is_some() {
                host.validate_source_repair(authority_run_id)?;
            }
            Ok::<_, OrbitError>(())
        })();
        let authority_refusal = authority.as_ref().err().map(authority_refusal_reason);
        if authority_refusal.is_some() {
            differences.push(json!({
                "field": "authority",
                "expected": "current owner task/scope/admission",
                "observed": {"presence": "unconfirmed"}
            }));
        }
        if budget
            .pending_push
            .as_ref()
            .is_some_and(|(head, proof)| head != published_head || proof != &push)
        {
            differences.push(json!({
                "field": "successful_push",
                "expected": "unchanged candidate and successful push proof",
                "observed": {"presence": "changed"}
            }));
        }
        let previous = push
            .as_ref()
            .and_then(|push| replacement_previous(push, published_head));
        let stale = read.as_ref().ok().is_some_and(|pr| {
            previous.is_some_and(|previous| pr.exact_head_sha.as_deref() == Some(previous))
        });
        let head_only = differences.len() == 1 && differences[0]["field"] == "headRefOid";
        let mut remote = Value::Null;
        // Once waiting started, convergence must still prove the branch ref.
        if (stale && head_only) || budget.rereads > 0 && differences.is_empty() {
            let reference = format!("refs/heads/{}", binding.branch);
            let probe = remote_ref_output(
                &host.run_settings().execution.delivery,
                Path::new(&context.workspace_path),
                &["ls-remote", "origin", &reference],
                "source repair publication",
            );
            remote = match probe {
                Ok(probe) => {
                    let sha = exact_remote_ref_sha(&probe.stdout, &reference);
                    json!({
                        "reference": identity::redacted_bounded_text(&reference),
                        "sha": sha.as_deref().map(identity::redacted_bounded_text),
                        "attempts": probe.attempts,
                        "waited_ms": probe.waited_ms,
                        "elapsed_ms": probe.elapsed_ms
                    })
                }
                Err(_) => {
                    json!({
                        "reference": identity::redacted_bounded_text(&reference),
                        "outcome": "unreadable"
                    })
                }
            };
            if remote["sha"].as_str() != Some(published_head) {
                differences.push(json!({
                    "field": "remote_branch",
                    "expected": identity::redacted_bounded_text(published_head),
                    "observed": remote
                }));
            }
            let branch = git_output(
                &host.run_settings().execution.delivery,
                &context.workspace_path,
                &["branch", "--show-current"],
            )?;
            let origin = git_output(
                &host.run_settings().execution.delivery,
                &context.workspace_path,
                &["config", "--get", "remote.origin.url"],
            )?;
            if branch.trim() != binding.branch || origin.trim() != binding.remote_url {
                differences.push(json!({
                    "field": "repository_branch",
                    "expected": "admitted origin and checked-out branch",
                    "observed": {"presence": "changed"}
                }));
            }
            if previous.is_none() {
                differences.push(json!({
                    "field": "successful_push",
                    "expected": "authenticated replacement push",
                    "observed": {"presence": "unconfirmed"}
                }));
            }
        }
        let can_wait = stale
            && differences.len() == 1
            && head_only
            && !budget
                .settled_heads
                .iter()
                .any(|head| head == published_head)
            && budget.rereads < MAX_REREADS
            && budget.waited_seconds < MAX_REREADS * POLL_SECONDS;
        let delay = if can_wait { POLL_SECONDS } else { 0 };
        let unreadable = differences.len() == 1 && differences[0]["field"] == "observation";
        let pause = match &read {
            Err(error) if unreadable => reads.plan(error)?,
            _ => None,
        };
        let holding = pause.as_ref().is_some_and(|pause| pause.fits);
        if can_wait {
            budget.rereads += 1;
            budget.waited_seconds += delay;
            budget.pending_push = Some((published_head.into(), push.clone()));
        }
        let settled = differences.is_empty();
        let observation = PublicationSettlingObservation {
            run_id: serde_json::from_value(identity::redacted_bounded_text(&context.batch_id))
                .map_err(|error| OrbitError::Execution(error.to_string()))?,
            published_head: serde_json::from_value(identity::redacted_bounded_text(published_head))
                .map_err(|error| OrbitError::Execution(error.to_string()))?,
            successful_push: push,
            reserved_delay_seconds: delay,
            decision: if can_wait || holding {
                PublicationSettlingDecision::Waiting
            } else if settled {
                PublicationSettlingDecision::Settled
            } else {
                PublicationSettlingDecision::Refused
            },
        };
        let finished_at = Utc::now();
        let refusal_reason = if settled || can_wait || holding {
            None
        } else if stale && head_only && differences.len() == 1 {
            Some(
                if budget
                    .settled_heads
                    .iter()
                    .any(|head| head == published_head)
                {
                    "head_regressed"
                } else {
                    "budget_exhausted"
                },
            )
        } else if pause.is_some() {
            Some("quota_hold_exhausted")
        } else if unreadable {
            Some("pull_request_unreadable")
        } else {
            Some("predicate_changed_or_unproven_head")
        };
        let failure_kind = read.as_ref().err().map(|error| {
            if error.is_timeout() {
                "timeout"
            } else {
                "provider_read_failed"
            }
        });
        let evidence = json!({
            "schema_version": 1,
            "run_id": observation.run_id,
            "admission": admission,
            "admission_binding_sha256": binding_hash,
            "published_head": observation.published_head,
            "successful_push": observation.successful_push,
            "remote_branch": remote,
            "read": {
                "operation": operations::PR_STATUS,
                "selector": identity::redacted_bounded_text(&binding.pull_request),
                "started_at": started_at,
                "finished_at": finished_at,
                "outcome": if read.is_ok() { "readable" } else { "unreadable" },
                "failure_kind": failure_kind
            },
            "mismatches": differences,
            "authority_refusal": authority_refusal,
            "quota_hold": pause.as_ref().map(Pause::evidence),
            "settling": {
                "max_rereads": MAX_REREADS,
                "max_wait_seconds": MAX_REREADS * POLL_SECONDS,
                "refusal_reason": refusal_reason,
                "rereads": budget.rereads,
                "waited_seconds": budget.waited_seconds,
                "reserved_delay_seconds": delay,
                "decision": observation.decision
            },
        });
        record_observation(host, binding, finished_at, &evidence, observation)?;
        if settled {
            return Ok(());
        }
        if can_wait {
            fixed_wait(Duration::from_secs(delay));
            continue;
        }
        if let Some(pause) = pause {
            reads.wait(host, context, binding, &pause)?;
            continue;
        }
        if let Err(error) = read
            && error.is_timeout()
        {
            return Err(error);
        }
        if unreadable {
            return Err(OrbitError::Execution(format!(
                "source repair pull request #{} could not be read (observation); GitHub reported no rate limit, so no resume time is known; creating or replacing a pull request is not authorized; read evidence retained in source_repair_publication_refused history",
                binding.pull_request
            )));
        }
        let fields = differences
            .iter()
            .filter_map(|m| m["field"].as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let cause = authority_refusal
            .map(|reason| format!("; authority refusal: {reason}"))
            .unwrap_or_default();
        return Err(OrbitError::Execution(format!(
            "source repair PR identity changed ({fields}){cause}; creating or replacing a pull request is not authorized; expected/observed evidence retained in source_repair_publication_refused history"
        )));
    }
}

// Only named static refusal reasons may cross this boundary. Other errors
// can contain task input, credentials or arbitrarily large provider data.
fn authority_refusal_reason(error: &OrbitError) -> &'static str {
    error
        .source_repair_authority_refusal()
        .map_or("authority validation failed (details withheld)", |code| {
            code.reason()
        })
}

fn replacement_previous<'a>(push: &'a PublicationPushProof, head: &str) -> Option<&'a str> {
    let previous = push.remote_sha_before.as_text()?;
    (push.force_with_lease == Some(true)
        && matches!(push.decision, PublicationPushDecision::Performed(_))
        && previous != head
        && matches!(previous.len(), 40 | 64)
        && previous.bytes().all(|byte| byte.is_ascii_hexdigit()))
    .then_some(previous)
}

fn record_observation<H: RunLifecycle + ?Sized>(
    host: &H,
    binding: &SourceRepairBinding,
    at: DateTime<Utc>,
    evidence: &Value,
    observation: PublicationSettlingObservation,
) -> Result<(), OrbitError> {
    host.apply_task_automation_update(
        &binding.task_id,
        TaskAutomationUpdate {
            append_history: vec![
                TaskHistoryEntry::new(
                    at,
                    "system",
                    if observation.decision == PublicationSettlingDecision::Refused {
                        REFUSED
                    } else {
                        OBSERVED
                    },
                )
                .with_note(Some(evidence.to_string()))
                .with_decision(Some(TaskDecision::SourceRepairPublication(observation))),
            ],
            ..Default::default()
        },
    )
}

fn admission_evidence(binding: &SourceRepairBinding) -> Result<Value, OrbitError> {
    let binding =
        serde_json::to_value(binding).map_err(|e| OrbitError::Execution(e.to_string()))?;
    let mut admission = serde_json::Map::new();
    for key in [
        "workspace_id",
        "task_id",
        "source_run_id",
        "machine_id",
        "source_digest",
        "task_digest",
        "repository",
        "branch",
        "pull_request",
        "pull_request_url",
        "head_sha",
        "base_sha",
        "base_branch",
    ] {
        admission.insert(
            key.into(),
            identity::bounded_publication_value(&binding[key]),
        );
    }
    Ok(Value::Object(admission))
}

/// A checkpoint is evidence only when this run's successful step output agrees
/// with its named pipeline checkpoint and the exact branch/published head.
/// Missing or unreadable provenance is recorded as unconfirmed, never invented
/// from the caller's input or the PR answer. This does not authorize a push.
fn successful_push<H: RunLifecycle + ?Sized>(
    host: &H,
    run_id: &str,
    binding: &SourceRepairBinding,
    head: &str,
) -> Result<Option<PublicationPushProof>, OrbitError> {
    let Ok(Some(state)) = host.read_run_state(run_id) else {
        return Ok(None);
    };
    if state.run_id != run_id || state.job_id != orbit_types::workflow::TASK_PR_PIPELINE_JOB {
        return Ok(None);
    }
    let Some(push) = state.pipeline.get("push") else {
        return Ok(None);
    };
    let Ok(checkpoint) = serde_json::from_value::<PushCheckpoint>(push.clone()) else {
        return Ok(None);
    };
    if checkpoint.branch != binding.branch || checkpoint.local_sha != head {
        return Ok(None);
    }
    let Some((index, _)) = state.step_outputs.iter().find(|(index, output)| {
        *output == push && state.step_states.get(index) == Some(&JobRunState::Success)
    }) else {
        return Ok(None);
    };
    Ok(Some(PublicationPushProof {
        step_index: *index,
        checkpoint: checkpoint.phase,
        checkpoint_sha256: sha256_hex(push.to_string().as_bytes()),
        branch: proof_value(&json!(checkpoint.branch))?,
        local_sha: proof_value(&json!(checkpoint.local_sha))?,
        remote_sha_before: proof_value(&checkpoint.remote_sha_before)?,
        force_with_lease: checkpoint.force_with_lease.as_bool(),
        decision: serde_json::from_value(identity::bounded_publication_value(&checkpoint.decision))
            .map_err(|error| OrbitError::Execution(error.to_string()))?,
    }))
}

/// Convert only the existing fixed-depth, redacted diagnostic projection.
fn proof_value(value: &Value) -> Result<PublicationProofValue, OrbitError> {
    serde_json::from_value(identity::bounded_publication_value(value))
        .map_err(|error| OrbitError::Execution(error.to_string()))
}
