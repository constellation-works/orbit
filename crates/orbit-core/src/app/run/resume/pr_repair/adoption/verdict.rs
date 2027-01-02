use chrono::Utc;
use orbit_common::OrbitError;
use orbit_types::task::{
    NO_AUTO_APPROVE_TAG, TaskHistoryEntry, TaskStatus, names_task_delivery_pull_request,
};
use orbit_types::workflow::{
    COMPLETION_HOLD_KEY, DEFAULT_BRANCH_PREFIX, DeliveryRefusal, JobRun, JobRunState,
    PR_AUTO_FIX_PUSHED_EVENT, PipelineState, PrAutoFixBlocker, PrAutoFixLeadState,
    PrAutoFixSharedRepairHold, RunCompletion, current_completion_hold, is_claimed_run,
    pr_auto_fix_head_chain, run_completion,
};
use serde_json::{Value, json};

use super::RepairLeaf;
use super::inherited::{InheritedRoute, RouteCandidate, inherited_route};
use super::pass_types::{BlockerRead, CLEAN_RECHECK, Repair};
use super::{PassReads, RepairAuthority, RepairObservation, Verdict};
use crate::app::run::is_claimed_execution;
use crate::app::run::read_run_state;
use crate::app::run::resume::pr_repair::held::{
    HELD_HANDBACK_CEILING, auto_fix_stopped, handed_back_hold, held_backoff, held_backoff_until,
    held_handbacks, held_refusal, stale_check_answer_hold, unrepaired_check_repair,
};
use crate::app::run::resume::pr_repair::ledger::{budget_note, ledger_admits};
use crate::app::run::resume::pr_repair::shared::lead_state;
use crate::app::run::resume_lineage_run_ids;
use crate::app::run::shelving_run_id;
use crate::app::run::{RunOwnerLiveness, run_owner_liveness};
use crate::app::task;
use crate::app::task::audited_delivery_refreshes;
use crate::runtime::Host;
use crate::runtime::Stored;
use crate::runtime::task_pr_forge::PullRequestBlockers;

/// The held-leaf facts of a leaf, read once from its stored steps. The flags
/// record what the steps say, including for a leaf an operator stopped.
#[derive(Default)]
struct HeldLeaf {
    /// An operator stopped the leaf: it keeps no hold code and is not handed
    /// back.
    operator_stopped: bool,
    /// The leaf stopped on an auto-fix stop ([`auto_fix_stopped`]).
    auto_fix_hold: bool,
    /// The leaf holds an unrepaired check repair ([`unrepaired_check_repair`]).
    unrepaired_repair_hold: bool,
    /// The leaf holds a stale required-checks answer
    /// ([`stale_check_answer_hold`]).
    stale_check_hold: bool,
    /// The hold the leaf is handed back under; `None` when the leaf is not
    /// held or an operator stopped it.
    hold_code: Option<&'static str>,
}

/// A candidate's newest leaf after local admission. It carries the facts the
/// forge observation and the repair decision read, so neither re-reads the
/// run, the task or its history.
struct LocalLeaf {
    /// The pull request number the task records.
    pr_number: String,
    /// The task's status; only `review`, `blocked` or `backlog` is admitted,
    /// or `in-progress` behind a held successor.
    status: TaskStatus,
    history: Vec<TaskHistoryEntry>,
    held: HeldLeaf,
    /// The leaf succeeded at review without `completion: done`, so no step
    /// watches its pull request.
    ended_at_review: bool,
    /// The held successor this leaf stands in for ([`RepairLeaf`]).
    successor: Option<String>,
}

/// The forge's answer for a candidate's pull request, with the checkpoint
/// identity it was read for.
struct ObservedPull {
    /// The pull request number the run opened, equal to the task's record.
    number: String,
    pull_number: u64,
    head: String,
    base: Option<String>,
    /// The published head the run's pipeline recorded.
    published_sha: Option<String>,
    blockers: Box<PullRequestBlockers>,
}

/// `detail` of a refusal, followed by the attempts `observation`'s pull
/// request has spent and has left, or why ledger evidence is unavailable
/// when the task ledger cannot be read. A pull request with nothing to
/// repair (`no_blocker`, `checked_recently`) is reported as it is.
pub(in crate::app::run::resume::pr_repair) fn skip_detail_with_budget(
    rt: &Stored,
    task_id: &str,
    observation: &RepairObservation,
    reason: &str,
    detail: &str,
) -> String {
    if matches!(reason, "no_blocker" | "checked_recently") {
        return detail.to_string();
    }
    let Some(number) = observation.pr_number.as_deref() else {
        return detail.to_string();
    };
    let history = task::get_task_history(rt, task_id);
    let note = budget_note(history.as_deref(), number);
    format!("{detail}; {note}")
}

/// Whether the pull request of `task_id`'s repair `leaf` is repaired,
/// and if not, why. A repair still has to be planned
/// ([`super::plan_repair`]) before it starts.
pub(in crate::app::run::resume::pr_repair) fn repair_verdict(
    rt: &Host,
    leaf: &RepairLeaf,
    task_id: &str,
    authority: &RepairAuthority<'_>,
    reads: &mut PassReads,
    observation: &mut RepairObservation,
    hold: Option<(&'static str, &str)>,
) -> Verdict {
    let run = &leaf.run;
    let leaf = match admit_local_leaf(
        rt.stored(),
        leaf,
        task_id,
        authority,
        reads,
        observation,
        hold,
    ) {
        Ok(leaf) => leaf,
        Err(verdict) => return verdict,
    };
    let pull = match observe_pull_request(rt, run, task_id, &leaf, reads) {
        Ok(pull) => pull,
        Err(verdict) => return verdict,
    };
    if let Err(verdict) = guard_publication_identity(rt, run, task_id, authority, &leaf, &pull) {
        return verdict;
    }
    let inherited_repair = match route_inherited(rt, task_id, &leaf, &pull, observation, reads) {
        Ok(repair) => repair,
        Err(verdict) => return verdict,
    };
    let successor = leaf.successor.clone();
    let mut verdict = repair_or_hand_back(rt, run, task_id, authority, leaf, pull, observation);
    if inherited_repair && let Verdict::Repair(repair) = &mut verdict {
        repair.marker["reason"] = json!("inherited_base_cleared");
        repair.marker["held_successor"] = json!(successor);
    }
    verdict
}

/// Local admission of `run`'s newest leaf: the reads that need no forge
/// (the run, its held facts, the task, its lineage, its history and the
/// pass hold). Returns the verdict that ends the candidate, or the
/// validated leaf.
fn admit_local_leaf(
    rt: &Stored,
    leaf: &RepairLeaf,
    task_id: &str,
    authority: &RepairAuthority<'_>,
    reads: &PassReads,
    observation: &mut RepairObservation,
    hold: Option<(&'static str, &str)>,
) -> Result<LocalLeaf, Verdict> {
    let RepairLeaf { run, successor } = leaf;
    // A live leaf watches its own pull request; a finished or cancelled
    // one is not resumed.
    if !run.state.is_terminal() {
        return Err(Verdict::Ignore(
            "live_run",
            format!("its delivery run {} is still {}", run.run_id, run.state),
        ));
    }
    let input = run.input.clone().unwrap_or(Value::Null);
    // [ORB-23003] A leaf that succeeded without `completion: done` ended
    // at review with its pull request open and unwatched, so its pull
    // request can go red or conflicting with no run to repair it. An
    // operator's Fix PR and an `--auto-fix` drain pass both hand it back
    // like a stopped one. A succeeded `--complete` leaf merged.
    let ended_at_review =
        run.state == JobRunState::Success && run_completion(&input) != Some(RunCompletion::Done);
    let held = read_held_leaf(rt, run, task_id, observation)?;
    observation.hold_code = held.hold_code;
    if !ended_at_review
        && held.hold_code.is_none()
        && !held.operator_stopped
        && !matches!(
            run.state,
            JobRunState::Failed | JobRunState::Timeout | JobRunState::Interrupted
        )
    {
        return Err(Verdict::Ignore(
            "leaf_not_stopped",
            format!(
                "its newest delivery run {} ended {}; only a delivery that failed, timed \
                     out, was interrupted, was stopped by the host manager, held on a \
                     re-observable delivery hold or ended in review is handed back",
                run.run_id, run.state
            ),
        ));
    }
    if is_claimed_run(&input) {
        return Err(Verdict::Ignore(
            "claimed_execution",
            "its newest delivery ran as a claimed execution on another machine".to_string(),
        ));
    }
    let task = match task::get_task(rt, task_id) {
        Ok(task) => task,
        Err(OrbitError::NotFound { .. }) => {
            return Err(Verdict::Ignore(
                "not_found",
                "the task does not exist".to_string(),
            ));
        }
        Err(error) => return Err(skip("store_unreadable", format!("read the task: {error}"))),
    };
    // [ORB-36562] A held successor that never published leaves its task
    // `in-progress` with nothing running.
    let behind_successor = successor.is_some() && task.status == TaskStatus::InProgress;
    if !behind_successor
        && !matches!(
            task.status,
            TaskStatus::Review | TaskStatus::Blocked | TaskStatus::Backlog
        )
    {
        return Err(Verdict::Ignore(
            "task_status",
            format!(
                "the task is {}; only a delivered task is repaired",
                task.status
            ),
        ));
    }
    let Some(pr_number) = task.github_pr_number().map(str::to_string) else {
        return Err(Verdict::Ignore(
            "no_pull_request",
            "the task records no pull request".to_string(),
        ));
    };
    observation.pr_number = Some(pr_number.clone());
    // Report held candidates without spending forge reads or admitting
    // repairs; the newest-leaf scan remains bounded even at capacity.
    if let Some((reason, detail)) = hold {
        return Err(skip(reason, detail.to_string()));
    }
    // From here the task records a pull request and its leaf has
    // stopped: every refusal is reported.
    if !rt.task_run_is_local(&task) {
        return Err(skip(
            "claimed_execution",
            "the task is bound to another machine's run".to_string(),
        ));
    }
    if task.tags.iter().any(|tag| tag == NO_AUTO_APPROVE_TAG) {
        return Err(skip(
            "opted_out",
            format!("the task is tagged {NO_AUTO_APPROVE_TAG}; a person decides its delivery"),
        ));
    }
    let history = match task::get_task_history(rt, task_id) {
        Ok(history) => history,
        Err(error) => {
            return Err(skip(
                "store_unreadable",
                format!("read the history: {error}"),
            ));
        }
    };
    if let Some(refusal) = held.hold_code {
        if let Some(hold) = current_completion_hold(task.status, &history) {
            return Err(skip(
                "completion_held",
                format!(
                    "a `{COMPLETION_HOLD_KEY}` rule keeps the task in review for a person \
                         ({hold}); its held delivery is not handed back"
                ),
            ));
        }
        // An operator asking about one task is not held to the drain's
        // backoff; the ceiling still binds both. Auto-fix stops and
        // unrepaired check-repair holds do not use the held-leaf backoff:
        // stops only clear on green checks and check repairs are bounded
        // by the PR's repair budget.
        if !reads.fresh && !held.auto_fix_hold && !held.unrepaired_repair_hold {
            let backoff = held_backoff(&history, &pr_number, refusal)
                .map_err(|error| skip("store_unreadable", error.to_string()))?;
            if let Some(until) = held_backoff_until(run.finished_at, backoff, Utc::now()) {
                return Err(skip(
                    refusal,
                    format!(
                        "its delivery run {} held as {}; it is handed back no earlier than {}",
                        run.run_id,
                        refusal,
                        until.to_rfc3339()
                    ),
                ));
            }
        }
    }
    if task.status != TaskStatus::Review && !behind_successor {
        let lineage = match resume_lineage_run_ids(rt, run) {
            Ok((_, lineage)) => lineage,
            Err(error) => {
                return Err(skip(
                    "store_unreadable",
                    format!("read the run's lineage: {error}"),
                ));
            }
        };
        if !shelving_run_id(&history).is_some_and(|shelver| lineage.contains(shelver)) {
            return Err(skip(
                "operator_hold",
                format!(
                    "the task is {} by a decision its delivery did not make; an operator \
                         releases it",
                    task.status
                ),
            ));
        }
    }
    if let Some(live) = task::live_task_delivery(rt, &task) {
        return Err(skip("live_run", live));
    }
    if run_owner_liveness(run) == RunOwnerLiveness::Alive
        && (run.state == JobRunState::Interrupted || held.operator_stopped)
    {
        return Err(skip(
            "live_run",
            "the run's worker is still alive".to_string(),
        ));
    }
    match is_claimed_execution(rt, run) {
        Ok(false) => {}
        Ok(true) => {
            return Err(skip(
                "claimed_execution",
                "a claimed leaf's release keeps its pull request for the task's next claim"
                    .to_string(),
            ));
        }
        Err(error) => {
            return Err(skip(
                "store_unreadable",
                format!("read the run's claim: {error}"),
            ));
        }
    }
    if run_completion(&input) == Some(RunCompletion::Done) && !authority.completion_done {
        return Err(skip(
            "authority",
            "the run was started with --complete; this drain was not".to_string(),
        ));
    }
    Ok(LocalLeaf {
        pr_number,
        status: task.status,
        history,
        held,
        ended_at_review,
        successor: successor.clone(),
    })
}

/// The held-leaf facts of `run`, read from its stored steps. Only a held
/// leaf has any. A leaf `held` on a delivery refusal a fresh forge read
/// can clear is handed back like a stopped one [ORB-23809]. A host-manager
/// stop is an interruption recorded as a hold and is handed back the same
/// way. Every other hold keeps its own next step.
fn read_held_leaf(
    rt: &Stored,
    run: &JobRun,
    task_id: &str,
    observation: &mut RepairObservation,
) -> Result<HeldLeaf, Verdict> {
    if run.state != JobRunState::Held {
        return Ok(HeldLeaf::default());
    }
    let leaf_held = |refusal: Option<DeliveryRefusal>| {
        Verdict::Ignore(
            "leaf_held",
            format!(
                "its newest delivery run {} is held{}; only a hold a fresh forge read \
                     can clear is handed back, and this one keeps its own next step",
                run.run_id,
                refusal
                    .map(|refusal| format!(" as {}", refusal.error_code()))
                    .unwrap_or_default()
            ),
        )
    };
    let full = match rt.stores().jobs().get_job_run(&run.run_id) {
        Ok(Some(full)) => full,
        Ok(None) => return Err(leaf_held(None)),
        Err(error) => {
            if observation.pr_number.is_none()
                && let Ok(task) = task::get_task(rt, task_id)
            {
                observation.pr_number = task.github_pr_number().map(str::to_string);
            }
            return Err(skip(
                "store_unreadable",
                format!("read the run's steps: {error}"),
            ));
        }
    };
    let auto_fix_hold = auto_fix_stopped(&full);
    let unrepaired_repair_hold = unrepaired_check_repair(&full);
    let stale_check_hold = stale_check_answer_hold(&full);
    let operator_stopped = orbit_types::workflow::is_operator_stopped(
        full.state,
        full.steps
            .last()
            .and_then(|step| step.error_code.as_deref()),
    );
    let refusal = (!operator_stopped).then(|| held_refusal(&full)).flatten();
    let hold_code = match refusal {
        _ if operator_stopped => None,
        Some(DeliveryRefusal::BaseChaseExhausted) => {
            return Err(skip(
                "base_chase_exhausted",
                "the base advanced during delivery; resume the held run instead".to_string(),
            ));
        }
        Some(refusal) if handed_back_hold(refusal) => Some(refusal.error_code()),
        _ if auto_fix_hold => Some("auto_fix_stopped"),
        _ if unrepaired_repair_hold => Some(DeliveryRefusal::RepairDispatched.error_code()),
        refusal => return Err(leaf_held(refusal)),
    };
    Ok(HeldLeaf {
        operator_stopped,
        auto_fix_hold,
        unrepaired_repair_hold,
        stale_check_hold,
        hold_code,
    })
}

/// The forge's answer for `leaf`'s pull request, with the checkpoint
/// identity it was read for, or the verdict that ends the candidate. The
/// run's checkpoints, the recent-check cache, the forge and the delivery
/// identity are read in that order.
fn observe_pull_request(
    rt: &Host,
    run: &JobRun,
    task_id: &str,
    leaf: &LocalLeaf,
    reads: &mut PassReads,
) -> Result<ObservedPull, Verdict> {
    let pr_number = leaf.pr_number.as_str();
    let (number, head, base, published_sha) = match read_run_state(rt.stored(), &run.run_id) {
        Ok(Some(state)) => {
            let opened = state.pipeline.get("pr_open").unwrap_or(&Value::Null);
            match (
                opened.get("pr_number").and_then(Value::as_str),
                opened.get("head").and_then(Value::as_str),
            ) {
                (Some(number), Some(head)) => (
                    number.to_string(),
                    head.to_string(),
                    opened["base"].as_str().map(str::to_string),
                    pipeline_published_sha(&state),
                ),
                _ => {
                    if state.failure_handoff_published_pr(task_id, pr_number) {
                        return Err(skip(
                            "failure_handoff",
                            "the run published its pull request through its failure handoff \
                                 instead of pr_open, so the drain cannot resume it; when the \
                                 published candidate is sound, run `orbit task requeue <task-id> \
                                 --reason '<why this candidate can continue>'` (the requeue can \
                                 refuse when the task specification changed or no handoff receipt \
                                 binds the candidate)"
                                .to_string(),
                        ));
                    }
                    return Err(skip(
                        "no_pull_request",
                        "the run did not open a pull request".to_string(),
                    ));
                }
            }
        }
        Ok(None) => {
            return Err(skip(
                "no_pull_request",
                "the run kept no checkpoints".to_string(),
            ));
        }
        Err(error) => {
            return Err(skip(
                "store_unreadable",
                format!("read the run's checkpoints: {error}"),
            ));
        }
    };
    if number != pr_number {
        return Err(skip(
            "pull_request_not_recorded",
            format!("the run opened #{number}; the task records #{pr_number}"),
        ));
    }
    let Ok(pull_number) = number.parse::<u64>() else {
        return Err(skip(
            "no_pull_request",
            format!("the run recorded pull request '{number}'"),
        ));
    };
    let branch_template = &rt.base().settings().pr_settings().conventions.branch_name;
    if !branch_template.branch_names_task(&head, DEFAULT_BRANCH_PREFIX, task_id) {
        return Err(skip(
            "not_orbit_pull_request",
            format!("'{head}' is not one of the task's Orbit branches"),
        ));
    }
    if !reads.fresh
        && leaf.held.hold_code.is_none()
        && rt.pr_repair_checked_recently(pull_number, CLEAN_RECHECK)
    {
        return Err(skip(
            "checked_recently",
            format!(
                "#{number} had no blocker when last read; it is read again after {}s",
                CLEAN_RECHECK.as_secs()
            ),
        ));
    }
    let Some(blockers) = (match read_blockers(rt, pull_number, reads) {
        Ok(BlockerRead::Complete(blockers)) => blockers,
        Ok(BlockerRead::MergeabilityUnknown) => {
            return Err(skip(
                "mergeability_unknown",
                format!("GitHub is still calculating mergeability for #{number}"),
            ));
        }
        Err(error) => return Err(skip("forge_unreadable", error)),
    }) else {
        return Err(skip(
            "pull_request_not_open",
            format!("#{number} is not open, or the forge cannot report its blockers"),
        ));
    };
    if blockers.pull.head_branch != head {
        return Err(skip(
            "pull_request_not_open",
            format!("#{number} is no longer open on '{head}'"),
        ));
    }
    if !names_task_delivery_pull_request(branch_template, &head, &blockers.pull.body, task_id) {
        return Err(skip(
            "not_orbit_pull_request",
            format!("#{number} does not name the task"),
        ));
    }
    let authors = reads.authors.get_or_insert_with(|| {
        let repo_root = rt.base().paths().repo_root.clone();
        task::delivery_authors(rt.base(), rt.task_pr_forge(), &repo_root)
            .map_err(|error| error.to_string())
    });
    match authors {
        Ok(authors) if authors.contains(&blockers.pull.author.to_ascii_lowercase()) => {}
        Ok(_) => {
            return Err(skip(
                "not_orbit_pull_request",
                format!(
                    "#{number} was opened by '{}', not a delivery identity",
                    blockers.pull.author
                ),
            ));
        }
        Err(error) => {
            return Err(skip(
                "forge_unreadable",
                format!("read the delivery identity: {error}"),
            ));
        }
    }
    Ok(ObservedPull {
        number,
        pull_number,
        head,
        base,
        published_sha,
        blockers,
    })
}

/// Refuse `pull` when `leaf` may be reconsidered only on its own published
/// head and the pull request carries another one that no Orbit-audited
/// clean refresh produced.
fn guard_publication_identity(
    rt: &Host,
    run: &JobRun,
    task_id: &str,
    authority: &RepairAuthority<'_>,
    leaf: &LocalLeaf,
    pull: &ObservedPull,
) -> Result<(), Verdict> {
    let LocalLeaf {
        history,
        held,
        ended_at_review,
        ..
    } = leaf;
    let ObservedPull {
        number,
        head,
        base,
        published_sha,
        blockers,
        ..
    } = pull;
    // A blocker is repaired through the ledger, whether the leaf stopped
    // or held. A held leaf with none is handed back for completion to
    // read the forge again, within its own ceiling.
    // An auto-fix stop, unrepaired check-repair hold, absent-check hold
    // or stale required-checks answer hold is reconsidered only on the
    // held run's own published head: the newest publication its completion
    // rounds recorded, advanced through its lineage's auto-fix pushes. An
    // audited refresh can be handed back to completion, which verifies its
    // Git history before adopting it. The stale-answer guard does not
    // impose the auto-fix stop's green-check gate below: a matching-head
    // blocker still reaches the repair ledger.
    let check_runs_absent_hold =
        held.hold_code == Some(DeliveryRefusal::CheckRunsAbsent.error_code());
    // A drain pass adopts a leaf that ended at review only while the pull
    // request still carries the head that leaf published, or an
    // Orbit-audited clean refresh of it. Any other head is
    // `publication_identity_changed`. An operator's Fix PR names the task
    // and takes the head as it is.
    let unwatched_review = *ended_at_review && authority.drain_run_id.is_some();
    let identity_guarded = unwatched_review
        || held.auto_fix_hold
        || held.unrepaired_repair_hold
        || check_runs_absent_hold
        || held.stale_check_hold;
    let published_sha = if identity_guarded {
        match resolve_held_published_sha(rt.stored(), run, history, number, published_sha.clone()) {
            Ok(sha) => sha,
            Err(error) => {
                return Err(skip(
                    "store_unreadable",
                    format!("read the run's published head: {error}"),
                ));
            }
        }
    } else {
        published_sha.clone()
    };
    if identity_guarded && published_sha.as_deref() != Some(blockers.head_sha.as_str()) {
        let audit = match (base.as_deref(), published_sha.as_deref()) {
            (Some(base), Some(published)) => audited_delivery_refreshes(
                rt.stored(),
                task_id,
                number,
                head,
                base.strip_prefix("origin/").unwrap_or(base),
                published,
                &blockers.head_sha,
            ),
            _ => Ok(Vec::new()),
        };
        match audit {
            Ok(heads) if !heads.is_empty() => {}
            Ok(_) => {
                return Err(skip(
                    "publication_identity_changed",
                    format!("#{number} no longer matches the run's published head"),
                ));
            }
            Err(error) => {
                return Err(skip(
                    "store_unreadable",
                    format!("read the PR refresh audit: {error}"),
                ));
            }
        }
    }
    Ok(())
}

/// [ORB-36562] A head whose failures its delivery recorded as inherited from
/// the base waits while it is red. Once it clears, a clean head missing
/// the tip gets a refresh. A conflict behind a held successor or a head
/// already containing the tip goes to the repair ledger (`Ok(true)`).
/// `Ok(false)` leaves `pull` to the ordinary path.
///
/// A head held for another pull request's repair of the same failure waits
/// while that repair runs. Once it landed or ended the ordinary path hands the
/// head back, and completion refreshes or repairs it.
fn route_inherited(
    rt: &Host,
    task_id: &str,
    leaf: &LocalLeaf,
    pull: &ObservedPull,
    observation: &mut RepairObservation,
    reads: &mut PassReads,
) -> Result<bool, Verdict> {
    let blocker = if pull.blockers.conflicting {
        Some(PrAutoFixBlocker::Conflict)
    } else {
        (!pull.blockers.failed_required_checks.is_empty()).then_some(PrAutoFixBlocker::FailedChecks)
    };
    if blocker == Some(PrAutoFixBlocker::FailedChecks)
        && let Some(hold) = PrAutoFixSharedRepairHold::latest_standing(
            &leaf.history,
            &pull.number,
            &pull.blockers.head_sha,
        )
        && lead_state(rt.stored(), &hold.leader) == PrAutoFixLeadState::Repairing
    {
        observation.blocker = blocker;
        return Err(skip("shared_repair", hold.reason()));
    }
    let successor = leaf.successor.as_deref();
    let route = inherited_route(
        rt,
        &RouteCandidate {
            task_id,
            status: leaf.status,
            number: &pull.number,
            base: pull.base.as_deref(),
            successor,
        },
        &leaf.history,
        &pull.blockers,
        reads,
    );
    match route {
        InheritedRoute::Refresh(refresh) => {
            observation.blocker = blocker;
            Err(Verdict::Refresh(Box::new(refresh)))
        }
        InheritedRoute::Wait(reason, detail) => {
            observation.blocker = blocker;
            Err(skip(reason, detail))
        }
        InheritedRoute::Repair => Ok(true),
        InheritedRoute::Ordinary(why) => match successor {
            Some(successor) => {
                observation.blocker = blocker;
                Err(skip(
                    "held_successor",
                    format!(
                        "its newest delivery run {successor} held before it published; only a \
                         failure inherited from a base that has since turned green is routed \
                         past it, and {why}"
                    ),
                ))
            }
            None => Ok(false),
        },
    }
}

/// The repair or hand-back `pull` earns for `leaf`: a blocker repair
/// through the attempt ledger, a held hand-back for completion, or
/// `no_blocker`. Emits the repair marker for a repair.
fn repair_or_hand_back(
    rt: &Host,
    run: &JobRun,
    task_id: &str,
    authority: &RepairAuthority<'_>,
    leaf: LocalLeaf,
    pull: ObservedPull,
    observation: &mut RepairObservation,
) -> Verdict {
    let LocalLeaf {
        status,
        history,
        held,
        ..
    } = leaf;
    let ObservedPull {
        number,
        pull_number,
        blockers,
        ..
    } = pull;
    let blocker = if blockers.conflicting {
        Some(PrAutoFixBlocker::Conflict)
    } else if !blockers.failed_required_checks.is_empty() {
        Some(PrAutoFixBlocker::FailedChecks)
    } else {
        None
    };
    // An auto-fix stop is reconsidered only after positive, complete check
    // evidence. Red, pending, unreported or absent checks must not trigger
    // another repair: a configured required check that has not reported
    // on the head is not green, even when its siblings passed.
    if held.auto_fix_hold
        && (blockers.requires_status_checks.is_none()
            || blockers.conflicting
            || !blockers.failed_required_checks.is_empty()
            || !blockers.pending_required_checks.is_empty()
            || !blockers.unreported_required_checks.is_empty()
            || (blockers.passed_required_checks.is_empty()
                && blockers.requires_status_checks != Some(false)))
    {
        return skip(
            "auto_fix_stopped",
            format!("#{number} does not yet have all required checks green"),
        );
    }
    // An unrepaired check repair retries through the ledger while a blocker
    // and budget remain; if no blocker remains, it hands back only once
    // the published head reports every configured required check green.
    if held.unrepaired_repair_hold
        && blocker.is_none()
        && (blockers.requires_status_checks.is_none()
            || !blockers.pending_required_checks.is_empty()
            || !blockers.unreported_required_checks.is_empty()
            || (blockers.passed_required_checks.is_empty()
                && blockers.requires_status_checks != Some(false)))
    {
        return skip(
            DeliveryRefusal::RepairDispatched.error_code(),
            format!("#{number} does not yet have all required checks green"),
        );
    }
    let hold = match (blocker, held.hold_code) {
        (Some(blocker), _) => {
            observation.blocker = Some(blocker);
            if let Err(skipped) = ledger_admits(&history, &number, &blockers.head_sha, blocker) {
                return skipped;
            }
            None
        }
        (None, Some(refusal)) => {
            // [ORB-24457] A head that still reports no required check run
            // has nothing for completion to watch. Keep the hold visible
            // under its code and do not spend a hand-back on it.
            if refusal == DeliveryRefusal::CheckRunsAbsent.error_code()
                && blockers.pending_required_checks.is_empty()
                && blockers.passed_required_checks.is_empty()
                && blockers.requires_status_checks != Some(false)
            {
                return skip(
                    refusal,
                    format!(
                        "#{number} head {} still reports no required check run, so the {} \
                             hold stays until one does; this pass spends no hand-back",
                        blockers.head_sha, refusal
                    ),
                );
            }
            let handed_back = match held_handbacks(&history, &number, &blockers.head_sha, refusal) {
                Ok(handed_back) => handed_back,
                Err(error) => return skip("store_unreadable", error.to_string()),
            };
            if handed_back >= HELD_HANDBACK_CEILING {
                return skip(
                    refusal,
                    format!(
                        "#{number} was handed back {handed_back} times on {} and its delivery \
                             held again as {}, the ceiling of {HELD_HANDBACK_CEILING} per head \
                             and hold; a person decides it now",
                        blockers.head_sha, refusal
                    ),
                );
            }
            Some(refusal)
        }
        (None, None) => {
            rt.remember_clean_pr_repair_check(pull_number, CLEAN_RECHECK);
            return skip(
                "no_blocker",
                format!(
                    "#{number} does not conflict and no required check failed on {}",
                    blockers.head_sha
                ),
            );
        }
    };
    let mut marker = json!({
        "task_id": task_id,
        "pr_number": number,
        "head_sha": blockers.head_sha,
        "blocker": blocker.map(PrAutoFixBlocker::as_str),
        "failed_checks": blockers.failed_required_checks,
        "source_run_id": run.run_id,
        "drain_run_id": authority.drain_run_id,
    });
    if let Some(hold) = hold {
        marker["hold_code"] = json!(hold);
        if hold == "auto_fix_stopped" || held.unrepaired_repair_hold {
            marker["reason"] = json!("checks_green_after_hold");
        }
    }
    Verdict::Repair(Box::new(Repair {
        task_id: task_id.to_string(),
        status,
        pr_number: number,
        head_sha: blockers.head_sha,
        blocker,
        hold,
        marker,
    }))
}

/// The latest non-null publication SHA recorded in `state.pipeline`.
fn pipeline_published_sha(state: &PipelineState) -> Option<String> {
    ["re_push_2", "re_push", "landing_push", "push"]
        .into_iter()
        .find_map(|step| {
            state
                .pipeline
                .get(step)
                .filter(|push| !push.is_null())
                .and_then(|push| push.get("local_sha"))
                .and_then(Value::as_str)
        })
        .map(str::to_string)
}

/// Advance `published_sha` through contiguous `pr_auto_fix_pushed` records
/// written by `system` within `run`'s retry ancestry.
fn resolve_held_published_sha(
    rt: &Stored,
    run: &JobRun,
    history: &[TaskHistoryEntry],
    pr_number: &str,
    published_sha: Option<String>,
) -> Result<Option<String>, OrbitError> {
    let Some(sha) = published_sha else {
        return Ok(None);
    };
    if !history
        .iter()
        .any(|entry| entry.event == PR_AUTO_FIX_PUSHED_EVENT)
    {
        return Ok(Some(sha));
    }
    let (ancestors, _) = resume_lineage_run_ids(rt, run)?;
    let mut chain = pr_auto_fix_head_chain(history, pr_number, &sha, |run_id| {
        ancestors.contains(run_id)
    })?;
    Ok(Some(chain.pop().unwrap_or(sha)))
}

/// The forge's answer for `number`, or why it was not read. A genuine
/// forge failure is latched for the pass; unknown mergeability is local
/// to one pull request.
fn read_blockers(rt: &Host, number: u64, reads: &mut PassReads) -> Result<BlockerRead, String> {
    if let Some(error) = &reads.forge_error {
        return Err(format!(
            "not read after this pass's earlier forge failure: {error}"
        ));
    }
    let repo_root = rt.base().paths().repo_root.clone();
    let _span = tracing::debug_span!("pr_repair_forge").entered();
    match rt.task_pr_forge().pull_request_blockers(&repo_root, number) {
        Ok(blockers) => Ok(BlockerRead::Complete(blockers.map(Box::new))),
        Err(OrbitError::PullRequestMergeabilityUnknown { number: unknown })
            if unknown == number =>
        {
            Ok(BlockerRead::MergeabilityUnknown)
        }
        Err(error) => {
            let error = error.to_string();
            reads.forge_error = Some(error.clone());
            Err(error)
        }
    }
}

/// A refusal that ends a candidate's repair, reported under `reason`.
fn skip(reason: &'static str, detail: String) -> Verdict {
    Verdict::Skip(reason, detail)
}
