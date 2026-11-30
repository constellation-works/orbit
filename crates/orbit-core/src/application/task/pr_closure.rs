//! Close a task's Orbit-authored PRs once nothing will deliver them.
//!
//! Orbit opens delivery PRs and `[BLOCKED]` preservation PRs, and nothing
//! else closes them, so a task that landed through another PR or a commit, or
//! that was rejected or archived, left stale PRs open. Every status writer
//! calls [`OrbitRuntime::close_task_prs_after_transition`] after its write; a
//! transition *into* done, rejected or archived closes them. Leaving done
//! never closes anything: the done transition already settled which PRs
//! close, and archiving a done task must not close the landing it
//! deliberately kept open.
//!
//! An operator or agent moving a task from active work to `backlog` or
//! `someday` closes them too ([`OrbitRuntime::close_task_prs_after_requeue`]),
//! since the task's next attempt opens its own pull request. It keeps every
//! pull request a later run may still continue:
//! - everything while a run or claim of the task is live, or cannot be read
//!   (a leaf may still be landing one). A resumed or orphan-adopted retry
//!   does not rebind `job_run_id`. Resume restamps it only to the checkpoint
//!   batch id, which already matches, so a live `task_pr_pipeline` run that
//!   still carries the task counts even when the bound run is already
//!   terminal;
//! - everything when the task was last `blocked` before it was shelved (the
//!   failure handoff's candidate) or a final-recovery requeue shelved it
//!   (the published candidate), however often it moved between the shelves
//!   since, and while the current run's newest recorded decision is a
//!   requeue that preserved its publication (an operator or cleared-infra
//!   requeue);
//! - the pull request of a candidate the owner kept from the task's last
//!   claim (its next claim republishes through it), and everything when that
//!   candidate cannot be read.
//!
//! `--discard-candidate` drops those exceptions but the live one. Moving
//! from `someday` to `backlog`, or out of done, rejected or archived, closes
//! nothing. Automation's own holds and requeues close nothing: they keep the
//! candidate for the next run. A run that creates a pull request closes the
//! task's other open delivery PRs itself, so a re-admitted task ends with
//! one.
//!
//! A PR qualifies only when all of these hold:
//! - its head branch is `orbit/<TASK-ID>-…`;
//! - its body names the task;
//! - it was authored by a delivery identity (`pr.delivery_authors`, else the
//!   login this machine's forge credentials act as), or it is the delivery PR
//!   of a follower handoff this owner accepted for the task.
//!
//! On done, the landing is never closed: a PR the landing note names (`#N`),
//! or, when the note names no landing and the task leaves `review`, the PR it
//! was reviewed through. The whole pass
//! is best effort: the transition has already been written, so a forge error is
//! a logged warning, never a failure. Each successful close
//! is recorded in the task's history with its comment. Branches are kept.

use orbit_common::OrbitError;
use orbit_store::contract::{ClaimInspection, JobRunQuery};
use orbit_types::task::{
    CANDIDATE_DISCARDED_EVENT, GITHUB_PR_EXTERNAL_REF_SYSTEM, Task, TaskHistoryEntry, TaskStatus,
    names_task_delivery_pull_request,
};
use orbit_types::workflow::JobRunState;
use orbit_types::workflow::handoff::HandoffDelivery;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::OrbitRuntime;
use crate::application::task::helpers::SYSTEM_ACTOR_LABEL;
use crate::runtime::run::task_coupling::FINAL_RECOVERY_REQUEUED_EVENT;
use crate::runtime::task_pr_forge::TaskPrForge;

impl OrbitRuntime {
    /// Close `task`'s open Orbit-authored PRs when this write moved it from
    /// `previous` into done, rejected or archived. `note` is the transition's
    /// status note: the landing on done, the reason otherwise. Returns false
    /// when a forge error left the pass unfinished, so a caller that records
    /// the pass can retry it.
    pub(crate) fn close_task_prs_after_transition(
        &self,
        previous: TaskStatus,
        task: &Task,
        note: Option<&str>,
    ) -> bool {
        // A done task's landing PR was kept open on purpose, and the done
        // transition already closed the rest, so leaving done (an archive)
        // has nothing left to close.
        if previous == task.status || previous == TaskStatus::Done || !task.status.is_terminal() {
            return true;
        }
        if !orbit_types::workflow::PR_CLOSE_ON_TERMINAL {
            return true;
        }
        let landing_prs = if task.status == TaskStatus::Done {
            landing_pull_requests(previous, task, note)
        } else {
            BTreeSet::new()
        };
        self.close_open_task_prs(
            task,
            &landing_prs,
            &closure_comment(task, note),
            "closed an Orbit-authored pull request on the task's terminal decision",
            "could not close an Orbit-authored pull request after the task's terminal decision",
        )
    }

    /// Close `task`'s open Orbit-authored PRs when an operator or agent moved
    /// it from `previous` back to `backlog` or `someday`, keeping those a
    /// later run may still continue (see the module docs). `discarded` says
    /// the same write discarded the task's preserved candidate. The dashboard
    /// discard can also close PRs without a status change. Returns false when
    /// the pass could not finish.
    pub(crate) fn close_task_prs_after_requeue(
        &self,
        previous: TaskStatus,
        task: &Task,
        note: Option<&str>,
        discarded: bool,
        discard_from_any_open_status: bool,
    ) -> bool {
        // Moving between the shelves (`backlog` and `someday`) in either
        // direction un-shelves or re-shelves the same work; only `backlog` to
        // `someday` puts it away, and an earlier move already decided what
        // the shelf keeps. An explicit dashboard discard closes its PRs even
        // on the same shelf. Done and archived tasks never close PRs here.
        if (!(discarded && discard_from_any_open_status)
            && (previous == task.status
                || matches!(previous, TaskStatus::Proposed | TaskStatus::Rejected)
                || (previous == TaskStatus::Someday && task.status == TaskStatus::Backlog)))
            || matches!(previous, TaskStatus::Done | TaskStatus::Archived)
            || !matches!(task.status, TaskStatus::Backlog | TaskStatus::Someday)
            || !orbit_types::workflow::PR_CLOSE_ON_TERMINAL
        {
            return true;
        }
        if self.live_task_delivery(task).is_some() {
            // A new run may have been admitted after the requeue write. Do
            // not close its PR; report that the requested discard closure
            // remains incomplete.
            return !discarded;
        }
        let mut keep = BTreeSet::new();
        if !discarded {
            if self.shelved_candidate_resumes(task) {
                return true;
            }
            match self.kept_claim_pull_request(&task.id) {
                Ok(Some(kept)) => {
                    keep.insert(kept);
                }
                Ok(None) => {}
                // An unreadable kept candidate may be the one the next claim
                // republishes through, so nothing is closed on a guess.
                Err(()) => return true,
            }
        }
        self.close_open_task_prs(
            task,
            &keep,
            &requeue_comment(task, note),
            "closed an Orbit-authored pull request the task's requeue left undelivered",
            "could not close an Orbit-authored pull request after the task's requeue",
        )
    }

    pub(crate) fn live_task_delivery_with(
        &self,
        task: &Task,
        observational: bool,
    ) -> Option<String> {
        self.live_task_run(task).or_else(|| {
            match self.unsettled_task_claim_with(task, observational) {
                Ok(claim) => claim.as_ref().map(unsettled_claim_reason),
                Err(unreadable) => Some(unreadable),
            }
        })
    }

    /// The task's unsettled execution claim, if it has one, or why its claims
    /// cannot be read.
    pub(super) fn unsettled_task_claim_with(
        &self,
        task: &Task,
        observational: bool,
    ) -> Result<Option<ClaimInspection>, String> {
        let claims = if observational && !self.stored().task().held_by_owner() {
            self.stores()
                .tasks()
                .observe_task_execution_claims(&task.id)
        } else {
            self.stores()
                .tasks()
                .inspect_task_execution_claims(&task.id)
        };
        match claims {
            Ok(claims) => Self::unsettled_task_claim_with_claims(task, Some(&claims)),
            Err(_) => Self::unsettled_task_claim_with_claims(task, None),
        }
    }

    /// Close `task`'s open Orbit-authored PRs other than `keep`, commenting
    /// `comment` on each. Returns false when a forge error left the pass
    /// unfinished.
    fn close_open_task_prs(
        &self,
        task: &Task,
        keep: &BTreeSet<u64>,
        comment: &str,
        closed_message: &'static str,
        warning_message: &'static str,
    ) -> bool {
        // Orbit records every PR it opens on the task, and every follower PR it
        // accepts on the claim. A task with neither never had an Orbit PR, so it
        // costs no forge call (local delivery, proposals, manual tasks).
        let follower_prs = self.accepted_handoff_pull_requests(&task.id);
        let recorded = task
            .external_refs
            .iter()
            .any(|reference| reference.system == GITHUB_PR_EXTERNAL_REF_SYSTEM);
        if !recorded && follower_prs.is_empty() {
            return true;
        }

        let repo_root = self.paths().repo_root.clone();
        let forge = self.task_pr_forge();
        let open = match forge.open_pull_requests(&repo_root) {
            Ok(open) => open,
            Err(error) => {
                self.warn_pr_closure(&task.id, None, &error, warning_message);
                return false;
            }
        };
        // A rejected task can be reconsidered while the forge is listing.
        // Check its revision only after the list is captured: a replacement
        // published after this read cannot be among these candidates. Do not
        // hold the task write lock across forge calls.
        if task.status == TaskStatus::Rejected {
            match self.get_task(&task.id) {
                Ok(current)
                    if current.status == task.status && current.updated_at == task.updated_at => {}
                Ok(_) => return true,
                Err(error) => {
                    self.warn_pr_closure(&task.id, None, &error, warning_message);
                    return false;
                }
            }
        }
        let candidates = open
            .into_iter()
            .filter(|pr| {
                names_task_delivery_pull_request(
                    &self.settings().pr_settings().conventions.branch_name,
                    &pr.head_branch,
                    &pr.body,
                    &task.id,
                )
            })
            .collect::<Vec<_>>();
        if candidates.is_empty() {
            return true;
        }

        let mut settled = true;
        let authors = match self.delivery_authors(forge, &repo_root) {
            Ok(authors) => authors,
            // Without a delivery identity only accepted follower PRs can be
            // proven Orbit's; the rest stay open.
            Err(error) => {
                self.warn_pr_closure(&task.id, None, &error, warning_message);
                settled = false;
                Vec::new()
            }
        };

        for pr in candidates {
            let authored = authors.contains(&pr.author.to_ascii_lowercase())
                || follower_prs.contains_key(&pr.number);
            if !authored || keep.contains(&pr.number) {
                continue;
            }
            match forge.close_pull_request(&repo_root, pr.number, comment) {
                Ok(()) => {
                    tracing::info!(
                        target: "orbit.core.pr_closure",
                        task_id = %task.id,
                        pr = pr.number,
                        status = %task.status,
                        "{closed_message}"
                    );
                    if let Err(error) = self.append_system_history(
                        &task.id,
                        vec![TaskHistoryEntry {
                            at: chrono::Utc::now(),
                            by: SYSTEM_ACTOR_LABEL.to_string(),
                            event: "pull_request_closed".to_string(),
                            note: Some(format!("Closed pull request #{}: {comment}", pr.number)),
                            from_status: None,
                            to_status: None,
                            operation_id: None,
                            decision: None,
                            surface: None,
                            caller: None,
                        }],
                    ) {
                        self.warn_pr_closure(
                            &task.id,
                            Some(pr.number),
                            &OrbitError::Execution(format!(
                                "pull request was closed, but recording its task history failed: {error}"
                            )),
                            warning_message,
                        );
                        settled = false;
                    }
                }
                Err(error) => {
                    self.warn_pr_closure(&task.id, Some(pr.number), &error, warning_message);
                    settled = false;
                }
            }
        }
        settled
    }

    /// The logins Orbit opens delivery PRs under, lowercased:
    /// `pr.delivery_authors`, else the login this machine's forge credentials
    /// act as.
    pub(crate) fn delivery_authors(
        &self,
        forge: &dyn TaskPrForge,
        repo_root: &Path,
    ) -> Result<Vec<String>, OrbitError> {
        let configured = &self.settings().pr_settings().delivery_authors;
        if configured.is_empty() {
            Ok(vec![
                forge.authenticated_login(repo_root)?.to_ascii_lowercase(),
            ])
        } else {
            Ok(configured.clone())
        }
    }

    /// Why a run or an unsettled claim of `task` may still be delivering one
    /// of its pull requests, or `None` when nothing of the task is live. An
    /// unreadable answer counts as live, so nothing is decided on a guess.
    ///
    /// `job_run_id` is not the only live run. Resume and orphan adoption copy
    /// the source input onto a new `task_pr_pipeline` run and restamp
    /// `job_run_id` only onto the checkpoint batch id, which already matches
    /// the terminal source, so the retry stays invisible to that binding.
    pub(crate) fn live_task_delivery(&self, task: &Task) -> Option<String> {
        self.live_task_delivery_with(task, false)
    }

    /// Why a run of `task` may still be delivering one of its pull requests,
    /// or `None` when none is live. The task's claims are not consulted.
    pub(super) fn live_task_run(&self, task: &Task) -> Option<String> {
        if self.task_run_is_local(task)
            && let Some(run_id) = task.job_run_id.as_deref()
        {
            match self.stores().jobs().get_job_run(run_id) {
                Ok(Some(run)) if !run.state.is_terminal() => {
                    return Some(format!("its run {run_id} is still {}", run.state));
                }
                Ok(_) => {}
                Err(_) => return Some(format!("its run {run_id} cannot be read")),
            }
        }
        // Pending, running and retrying are the live delivery states. Skipped
        // is non-terminal but is not a delivery in progress.
        match self.stores().jobs().list_job_runs_filtered(&JobRunQuery {
            job_id: Some(orbit_types::workflow::TASK_PR_PIPELINE_JOB.to_string()),
            task_id: Some(task.id.clone()),
            states: vec![
                JobRunState::Pending,
                JobRunState::Running,
                JobRunState::Retrying,
            ],
            limit: Some(1),
            include_steps: false,
            ..JobRunQuery::default()
        }) {
            Ok(runs) => {
                if let Some(run) = runs.first() {
                    return Some(format!(
                        "its task_pr_pipeline run {} is still {}",
                        run.run_id, run.state
                    ));
                }
            }
            Err(_) => return Some("its task_pr_pipeline runs cannot be read".to_string()),
        }
        None
    }

    /// [`Self::unsettled_task_claim_with`] over an already-read claim ledger:
    /// `None` means the ledger could not be read.
    pub(super) fn unsettled_task_claim_with_claims(
        task: &Task,
        claims: Option<&[ClaimInspection]>,
    ) -> Result<Option<ClaimInspection>, String> {
        let Some(claims) = claims else {
            return Err("its execution claims cannot be read".to_string());
        };
        Ok(claims
            .iter()
            .find(|claim| claim.claim.task_id == task.id && claim.claim.phase.is_unsettled())
            .cloned())
    }

    /// Whether the task's next run resumes the candidate its shelving kept:
    /// the last status the task held before it was shelved was `blocked` (a
    /// failure handoff's candidate and `[BLOCKED]` PR), or a final-recovery
    /// requeue shelved it (the published candidate and its PR), and no
    /// discard came since. Later moves between the shelves keep that answer.
    /// So does a standing requeue decision for the current run that
    /// preserved its publication (an operator or cleared-infra requeue),
    /// whichever status event carried it. An unreadable history keeps
    /// everything.
    fn shelved_candidate_resumes(&self, task: &Task) -> bool {
        let Ok(history) = self.get_task_history(&task.id) else {
            return true;
        };
        if crate::app::task::current_run_requeue_stands(task, &history) {
            return true;
        }
        for entry in history.iter().rev() {
            if entry.event == CANDIDATE_DISCARDED_EVENT {
                return false;
            }
            if entry.event == FINAL_RECOVERY_REQUEUED_EVENT {
                return true;
            }
            match entry.to_status {
                Some(TaskStatus::Backlog | TaskStatus::Someday) | None => {}
                Some(status) => return status == TaskStatus::Blocked,
            }
        }
        false
    }

    /// The pull request of the candidate the owner kept from `task_id`'s last
    /// claim, when the next claim would continue it. `Err` when the kept
    /// candidate cannot be read.
    fn kept_claim_pull_request(&self, task_id: &str) -> Result<Option<u64>, ()> {
        let kept = self
            .stores()
            .tasks()
            .kept_claim_candidate(
                task_id,
                self.automation_machine_identity().unwrap_or_default(),
            )
            .map_err(|error| {
                tracing::warn!(
                    target: "orbit.core.pr_closure",
                    task_id,
                    error = %error,
                    "could not read the task's kept claim candidate; its requeue closes no PR",
                );
            })?;
        Ok(kept
            .filter(|kept| kept.fresh.is_none())
            .and_then(|kept| kept.candidate.pull_request.as_deref()?.parse().ok()))
    }

    /// Delivery PR numbers of the follower handoffs this owner accepted for
    /// the task, each with the branch its handoff lands on. A backend without
    /// claims, or a failed read, contributes none: those PRs then stay open
    /// rather than being guessed at.
    pub(super) fn accepted_handoff_pull_requests(&self, task_id: &str) -> BTreeMap<u64, String> {
        match self.stores().tasks().inspect_task_execution_claims(task_id) {
            Ok(claims) => self.accepted_handoff_pull_requests_with_claims(task_id, Some(&claims)),
            Err(_) => self.accepted_handoff_pull_requests_with_claims(task_id, None),
        }
    }

    /// [`Self::accepted_handoff_pull_requests`] over an already-read claim
    /// ledger: `None` (an unreadable ledger) contributes no PRs.
    pub(super) fn accepted_handoff_pull_requests_with_claims(
        &self,
        task_id: &str,
        claims: Option<&[ClaimInspection]>,
    ) -> BTreeMap<u64, String> {
        let Some(claims) = claims else {
            return BTreeMap::new();
        };
        let tasks = self.stores().tasks();
        claims
            .iter()
            .filter(|claim| claim.claim.task_id == task_id)
            .filter_map(|claim| {
                tasks
                    .find_accepted_handoff(&claim.claim.claim_id)
                    .ok()
                    .flatten()
            })
            .filter_map(|accepted| match accepted.handoff.candidate.delivery {
                HandoffDelivery::PullRequest { number } => {
                    Some((number, accepted.handoff.candidate.landing_branch))
                }
                _ => None,
            })
            .collect()
    }

    fn warn_pr_closure(
        &self,
        task_id: &str,
        pr_number: Option<u64>,
        error: &OrbitError,
        warning_message: &'static str,
    ) {
        tracing::warn!(
            target: "orbit.core.pr_closure",
            task_id,
            pr = pr_number,
            error = %error,
            "{warning_message}; the transition stands"
        );
    }
}

/// An unsettled claim as a reason the task's delivery is still live, naming
/// its bound run, else the run that admitted it.
pub(super) fn unsettled_claim_reason(claim: &ClaimInspection) -> String {
    let run_id = claim
        .bound_run
        .as_ref()
        .map_or(claim.claim.run_context.run_id.as_str(), |run| {
            run.run_id.as_str()
        });
    format!("its execution claim for run {run_id} is unsettled")
}

/// PRs a done transition must keep open: those its landing note names. When
/// the note names no landing (no `#N`, no full commit SHA) and the task leaves
/// `review`, the PR it was reviewed through (its newest recorded PR) is kept
/// too: an operator may approve that review before merging its PR, so it can
/// still be the landing vehicle.
fn landing_pull_requests(previous: TaskStatus, task: &Task, note: Option<&str>) -> BTreeSet<u64> {
    let note = note.unwrap_or_default();
    let mut landing = referenced_pr_numbers(note);
    if landing.is_empty()
        && !names_commit(note)
        && previous == TaskStatus::Review
        && let Some(reviewed) = task
            .external_refs
            .iter()
            .rev()
            .find(|reference| reference.system == GITHUB_PR_EXTERNAL_REF_SYSTEM)
            .and_then(|reference| reference.id.parse().ok())
    {
        landing.insert(reviewed);
    }
    landing
}

/// Whether a note names a full 40- or 64-character commit SHA.
fn names_commit(note: &str) -> bool {
    note.split(|c: char| !c.is_ascii_hexdigit())
        .any(|word| matches!(word.len(), 40 | 64))
}

/// PR numbers a landing note names as `#N`.
fn referenced_pr_numbers(note: &str) -> BTreeSet<u64> {
    note.split('#')
        .skip(1)
        .filter_map(|rest| {
            let digits = rest
                .chars()
                .take_while(char::is_ascii_digit)
                .collect::<String>();
            digits.parse().ok()
        })
        .collect()
}

fn closure_comment(task: &Task, note: Option<&str>) -> String {
    let note = note.map(str::trim).filter(|note| !note.is_empty());
    let decision = match (task.status, note) {
        (TaskStatus::Done, Some(landing)) => {
            let prs = referenced_pr_numbers(landing);
            let supersession = if prs.is_empty() {
                String::new()
            } else {
                let prs = prs
                    .iter()
                    .map(|number| format!("#{number}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("\n\nThis pull request is superseded by {prs}.")
            };
            format!("Task {} landed: {landing}{supersession}", task.id)
        }
        (TaskStatus::Done, None) => format!("Task {} is done.", task.id),
        (status, Some(reason)) => format!("Task {} was {status}: {reason}", task.id),
        (status, None) => format!("Task {} was {status}.", task.id),
    };
    format!(
        "{decision}\n\nOrbit closed this pull request because the task reached a terminal \
         decision. The branch is kept."
    )
}

fn requeue_comment(task: &Task, note: Option<&str>) -> String {
    let note = note.map(str::trim).filter(|note| !note.is_empty());
    let decision = match note {
        Some(reason) => format!("Task {} went back to {}: {reason}", task.id, task.status),
        None => format!("Task {} went back to {}.", task.id, task.status),
    };
    format!(
        "{decision}\n\nOrbit closed this pull request because no run is delivering it and the \
         task's next attempt opens its own. The branch is kept."
    )
}
