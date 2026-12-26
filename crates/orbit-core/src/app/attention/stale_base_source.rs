//! Read-only observation of owner-base setup refusals.

use orbit_common::OrbitError;
use orbit_common::governance::attention::cursor;
use orbit_store::contract::{JobRunStepTargetCursor, JobRunStepTargetQuery};
use orbit_types::tool::{AttentionItem, AttentionKind, AttentionNext, AttentionSeverity};
use orbit_types::workflow::{
    DELIVERY_LEAF_JOBS, JobRun, JobRunState, JobTargetType, Trailer, TrailerKey,
};
use serde_json::json;
use std::collections::BTreeSet;
use std::time::Instant;

use super::source::{
    AttentionCandidates, AttentionSourceContext, attention_reason_parts, workspace_degraded,
};
use crate::app::run::{
    STALE_BASE_REFUSAL, has_admitted_local_setup_after_hold, retain_local_host_runs,
    stale_base_hold,
};

const KIND: AttentionKind = AttentionKind::DeliveryStaleBase;

const OWNER_ONLY_COMMIT_LIMIT: usize = 20;

const STALE_BASE_HOLD_QUERY_LIMIT: usize = 128;

const STALE_BASE_HOLD_SCAN_BUDGET: usize = 1024;

struct ObservationFailure {
    branch: String,
    checkout: Option<String>,
    message: String,
}

struct ScanOutcome {
    item: Option<AttentionItem>,
    observation_failures: Vec<ObservationFailure>,
    incomplete_coverage: bool,
}

fn task_from_message(message: &str) -> Option<&str> {
    message
        .split('[')
        .skip(1)
        .filter_map(|part| part.split_once(']').map(|v| v.0))
        .find(|id| {
            id.rsplit_once('-').is_some_and(|(prefix, number)| {
                !prefix.is_empty()
                    && prefix
                        .bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
                    && !number.is_empty()
                    && number.bytes().all(|b| b.is_ascii_digit())
            })
        })
}

/// Whether the recorded checkout holds `branch` with tracked changes.
fn tracked_changes(checkout: Option<&str>, branch: &str) -> Result<bool, OrbitError> {
    let Some(path) = checkout else {
        return Ok(false);
    };
    let holder = git2::Repository::open(path).map_err(|error| {
        OrbitError::Execution(format!("Cannot open recorded checkout '{path}': {error}"))
    })?;
    let attached = holder
        .head()
        .map_err(|error| {
            OrbitError::Execution(format!(
                "Cannot read HEAD for recorded checkout '{path}': {error}"
            ))
        })?
        .shorthand()
        .ok()
        .map(str::to_owned);
    let mut options = git2::StatusOptions::new();
    // The recorded checkout can be mid-delivery, so do not take its index lock.
    options.include_untracked(false).update_index(false);
    Ok(attached.as_deref() == Some(branch)
        && !holder
            .statuses(Some(&mut options))
            .map_err(|error| {
                OrbitError::Execution(format!(
                    "Cannot read tracked status for recorded checkout '{path}': {error}"
                ))
            })?
            .is_empty())
}

fn observe(
    context: &AttentionSourceContext<'_>,
    run: &JobRun,
    branch: &str,
    checkout: Option<&str>,
) -> Result<Option<(AttentionItem, Option<String>)>, OrbitError> {
    let repo_path = &context.runtime.base().paths().repo_root;
    let repo = git2::Repository::open(repo_path).map_err(|error| {
        OrbitError::Execution(format!(
            "Cannot open workspace repository '{}': {error}",
            repo_path.display()
        ))
    })?;
    let resolve = |name: &str| {
        repo.find_reference(name)
            .and_then(|r| r.peel_to_commit())
            .map(|c| c.id())
            .map_err(|error| {
                OrbitError::Execution(format!("Cannot resolve Git ref {name}: {error}"))
            })
    };
    let owner_ref = format!("refs/heads/{branch}");
    let remote_ref = format!("refs/remotes/origin/{branch}");
    let owner = resolve(&owner_ref)?;
    let remote = resolve(&remote_ref)?;
    let (ahead, behind) = repo.graph_ahead_behind(owner, remote).map_err(|error| {
        OrbitError::Execution(format!(
            "Cannot compare local and origin history for {branch}: {error}"
        ))
    })?;
    // Tracked status only decides a behind-only hold. Refs alone prove a
    // diverged one, so an unreadable checkout keeps the alert and is reported
    // as unavailable instead.
    let mut tracked_status_error = None;
    let dirty = if behind > 0 {
        match tracked_changes(checkout, branch) {
            Ok(dirty) => Some(dirty),
            Err(error) if ahead > 0 => {
                tracked_status_error = Some(error.to_string());
                None
            }
            Err(error) => return Err(error),
        }
    } else {
        Some(false)
    };
    if behind == 0 || (ahead == 0 && dirty != Some(true)) {
        return Ok(None);
    }
    let mut walk = repo.revwalk().map_err(|error| {
        OrbitError::Execution(format!("Cannot read commits for {branch}: {error}"))
    })?;
    walk.push(owner)
        .and_then(|()| walk.hide(remote))
        .map_err(|error| {
            OrbitError::Execution(format!("Cannot compare commits for {branch}: {error}"))
        })?;
    let mut commits = Vec::new();
    for oid in walk.take(OWNER_ONLY_COMMIT_LIMIT) {
        let commit = repo
            .find_commit(oid.map_err(|error| {
                OrbitError::Execution(format!("Cannot read commit history for {branch}: {error}"))
            })?)
            .map_err(|error| {
                OrbitError::Execution(format!("Cannot read commit in {branch}: {error}"))
            })?;
        let message = commit.summary().ok().flatten().unwrap_or("");
        commits.push(json!({
            "sha": commit.id().to_string(),
            "summary": message,
            "task_id": task_from_message(message).map(str::to_owned).or_else(|| {
                commit.message().ok().and_then(|full| {
                    full.lines().skip(1).filter_map(Trailer::parse_line)
                        .find(|trailer| trailer.key == TrailerKey::OrbitTask)
                        .map(|trailer| trailer.value)
                })
            }),
        }));
    }
    let commit_hint = commits
        .first()
        .and_then(|c| c["sha"].as_str())
        .unwrap_or("none")
        .to_owned();
    let task_hint = commits
        .first()
        .and_then(|c| c["task_id"].as_str())
        .map(|id| format!(" ({id})"))
        .unwrap_or_default();
    let detail = json!({
        "base": branch,
        "ahead": ahead,
        "behind": behind,
        "owner_commit": owner.to_string(),
        "origin_commit": remote.to_string(),
        "owner_only_commits": commits,
        "tracked_changes": dirty,
        "tracked_status": if dirty.is_some() { "available" } else { "unavailable" },
    });
    let refs = json!({});
    let since = run.finished_at.unwrap_or(run.created_at);
    let unavailable = if dirty.is_none() {
        "; tracked status unavailable"
    } else {
        ""
    };
    let reason = if ahead == 0 {
        format!(
            "Deliveries held: {branch} is behind {behind} of origin/{branch}; checkout has tracked changes"
        )
    } else {
        format!(
            "Deliveries held: {branch} is ahead {ahead}, behind {behind} of origin/{branch}; owner-only commit {commit_hint}{task_hint}{unavailable}"
        )
    };
    let command = if ahead == 0 {
        let path = checkout.unwrap_or(".").replace('\'', "'\\''");
        format!("git -C '{path}' status --short --untracked-files=no")
    } else {
        format!(
            "git log --oneline '{}'",
            format!("origin/{branch}..{branch}").replace('\'', "'\\''")
        )
    };
    let (reason, reason_full) = attention_reason_parts(&reason);
    let mut item = AttentionItem {
        id: cursor::attention_item_id(KIND, &context.host.machine_id, &context.workspace.id, &refs),
        kind: KIND,
        awaits: Default::default(),
        severity: AttentionSeverity::Medium,
        workspace: context.workspace.clone(),
        host: context.host.clone(),
        refs,
        task: None,
        since: Some(since),
        age_seconds: Some((context.now - since).num_seconds().max(0) as u64),
        expires_at: None,
        reason,
        reason_full,
        detail: detail.clone(),
        next: AttentionNext {
            summary: concat!(
                "Preserve owner-only commits and tracked changes, ",
                "reconcile the base with origin, then retry delivery"
            )
            .into(),
            tool: None,
            input: None,
            command,
            needs: vec![],
            also: vec![],
        },
        cause: None,
        answers: Vec::new(),
        fingerprint: String::new(),
    };
    if item.age_seconds.is_some_and(|age| age >= 24 * 3600) {
        item.severity = AttentionSeverity::High;
    }
    item.fingerprint = cursor::attention_fingerprint(&item, detail);
    Ok(Some((item, tracked_status_error)))
}

pub(super) fn read(
    context: &AttentionSourceContext<'_>,
    operator: bool,
    candidates: &mut AttentionCandidates,
) {
    if !context.filter.selected(KIND) {
        return;
    }
    if !operator {
        candidates.degraded.push(workspace_degraded(
            context.workspace,
            KIND.as_str(),
            "capability",
            "This runtime source requires the Operator capability",
        ));
        return;
    }
    if !context.runtime.stored().task().reads_visible() {
        // A replica is not authoritative for the owner base. The aggregator's
        // candidate read asks the owner, so the replica stays silent; a direct
        // read says where to look.
        if !context.filter.candidate_read {
            candidates.degraded.push(workspace_degraded(
                context.workspace,
                KIND.as_str(),
                "source_unavailable",
                "Owner-base observation requires the workspace owner",
            ));
        }
        return;
    }
    let start = Instant::now();
    let result: Result<ScanOutcome, OrbitError> = (|| {
        let jobs = context.runtime.stored().stores().jobs();
        let delivery_jobs: Vec<String> = DELIVERY_LEAF_JOBS
            .iter()
            .map(|job| (*job).to_owned())
            .collect();
        let mut cursor: Option<JobRunStepTargetCursor> = None;
        let mut scanned = 0usize;
        let mut seen = BTreeSet::new();
        let mut observation_failures = Vec::new();
        loop {
            if start.elapsed().as_secs() >= super::ATTENTION_SOURCE_TIMEOUT_SECONDS {
                return Ok(ScanOutcome {
                    item: None,
                    observation_failures,
                    incomplete_coverage: false,
                });
            }
            let remaining = STALE_BASE_HOLD_SCAN_BUDGET.saturating_sub(scanned);
            if remaining == 0 {
                return Ok(ScanOutcome {
                    item: None,
                    observation_failures,
                    incomplete_coverage: true,
                });
            }
            let page = jobs.list_job_runs_with_step_target_page(&JobRunStepTargetQuery {
                job_ids: delivery_jobs.clone(),
                state: Some(JobRunState::Held),
                step_target_type: Some(JobTargetType::Job),
                step_exclude_state: Some(JobRunState::Success),
                step_error_message_contains: Some(STALE_BASE_REFUSAL),
                input_keys: Some(&[]),
                cursor: cursor.take(),
                limit: Some(STALE_BASE_HOLD_QUERY_LIMIT.min(remaining)),
                ..Default::default()
            })?;
            scanned += page.scanned_rows;
            let mut held_runs = page.runs;
            retain_local_host_runs(&mut held_runs, &context.host.machine_id);
            // Inspect the newest hold per base. A resolved newer base must not
            // hide an older, still-held base in the same workspace.
            held_runs.sort_by_key(|run| std::cmp::Reverse(run.recency_at()));
            for run in &held_runs {
                if start.elapsed().as_secs() >= super::ATTENTION_SOURCE_TIMEOUT_SECONDS {
                    return Ok(ScanOutcome {
                        item: None,
                        observation_failures,
                        incomplete_coverage: false,
                    });
                }
                let Some(hold) = stale_base_hold(run) else {
                    continue;
                };
                if !seen.insert(hold.branch.to_owned()) {
                    continue;
                }
                if !has_admitted_local_setup_after_hold(
                    context.runtime.stored(),
                    Some(&context.host.machine_id),
                    &hold,
                )? {
                    match observe(context, run, hold.branch, hold.checkout) {
                        Ok(Some((item, tracked_error))) => {
                            if let Some(message) = tracked_error {
                                observation_failures.push(ObservationFailure {
                                    branch: hold.branch.to_owned(),
                                    checkout: hold.checkout.map(str::to_owned),
                                    message,
                                });
                            }
                            return Ok(ScanOutcome {
                                item: Some(item),
                                observation_failures,
                                incomplete_coverage: false,
                            });
                        }
                        Ok(None) => {}
                        Err(error) => observation_failures.push(ObservationFailure {
                            branch: hold.branch.to_owned(),
                            checkout: hold.checkout.map(str::to_owned),
                            message: error.to_string(),
                        }),
                    }
                }
            }
            let Some(next_cursor) = page.next_cursor else {
                break;
            };
            cursor = Some(next_cursor);
        }
        Ok(ScanOutcome {
            item: None,
            observation_failures,
            incomplete_coverage: false,
        })
    })();
    candidates
        .timings
        .insert(KIND.as_str().into(), start.elapsed().as_micros());
    if start.elapsed().as_secs() >= super::ATTENTION_SOURCE_TIMEOUT_SECONDS {
        candidates.degraded.push(workspace_degraded(
            context.workspace,
            KIND.as_str(),
            "source_timeout",
            "Runtime source read budget exhausted",
        ));
        return;
    }
    match result {
        Ok(outcome) => {
            for failure in outcome.observation_failures {
                let checkout = failure
                    .checkout
                    .map(|path| format!(" at recorded checkout '{path}'"))
                    .unwrap_or_default();
                let mut degraded = workspace_degraded(
                    context.workspace,
                    KIND.as_str(),
                    "source_unavailable",
                    format!(
                        "Cannot inspect held delivery base '{}'{}: {}. Verify its refs and recorded checkout, then retry",
                        failure.branch, checkout, failure.message
                    ),
                );
                degraded.subject = Some(failure.branch);
                candidates.degraded.push(degraded);
            }
            if outcome.incomplete_coverage {
                candidates.degraded.push(workspace_degraded(
                    context.workspace,
                    KIND.as_str(),
                    "source_unavailable",
                    format!(
                        "Stale-base hold scan budget ({STALE_BASE_HOLD_SCAN_BUDGET} runs) exhausted; older held bases may be unobserved"
                    ),
                ));
            }
            if let Some(item) = outcome.item {
                candidates.items.push(item);
            }
        }
        Err(error) => candidates.degraded.push(workspace_degraded(
            context.workspace,
            KIND.as_str(),
            "source_unavailable",
            error.to_string(),
        )),
    }
}
