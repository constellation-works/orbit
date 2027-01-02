//! Dashboard approval for one held native publication. The task journal is
//! also the owner sweep's durable queue; only the sweep can reserve the send.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_types::task::{Task, TaskHistoryEntry};
use orbit_types::workflow::{
    COMPLETION_HELD_EVENT, CompletionHold, PR_COMPLETION_MUTATION_STARTED_EVENT,
    current_completion_hold,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::candidate::{SettlementStage, settlement_candidate};
use super::land::{OpenDelivery, open_delivery_pull_request};
use super::waiting::{
    OPERATOR_MERGE_REFUSED_EVENT, has_unresolved_native_merge_for_pr, manual_merge_pending,
    native_completion, record_operator_merge,
};
use crate::app::port::{TaskJob, TaskWorkspaceAuto};
use crate::app::task::{
    self, DeliveryCompletion, TaskPublicationPort, TaskRunReadPort, TaskWorkspaceAutoPort,
};
use crate::runtime::Run;
use crate::runtime::task_pr_forge::MergedPullRequest;

const EVENT: &str = "owner_delivery_approval";

const CARD_CACHE_TTL: Duration = Duration::from_secs(120);

const CARD_CACHE_LIMIT: usize = 128;

#[derive(Clone, Hash, PartialEq, Eq)]
struct CardCacheKey {
    repo_root: PathBuf,
    task_id: String,
    updated_at: DateTime<Utc>,
    history_len: usize,
    last_history_at: Option<DateTime<Utc>>,
    rules_digest: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Version {
    pub(super) workspace: String,
    pub(super) task: String,
    pub(super) machine: String,
    pub(super) number: u64,
    pub(super) url: String,
    pub(super) branch: String,
    pub(super) head: String,
    pub(super) base_branch: String,
    pub(super) base: String,
    pub(super) held_at: DateTime<Utc>,
    pub(super) hold: CompletionHold,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Approval {
    pub(super) version: Version,
    operator: String,
    at: DateTime<Utc>,
    request_id: String,
    withdrawn: bool,
    reason: Option<String>,
    refused: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    not_sent: Option<String>,
}

impl Approval {
    pub(super) fn reserve(
        &self,
        rt: &Run,
        task: &Task,
        num: u64,
        base: &str,
        head: &str,
    ) -> Result<Value, OrbitError> {
        let v = &self.version;
        if (num, base, head) != (v.number, v.base_branch.as_str(), v.head.as_str()) {
            return Err(err("The approved version changed."));
        }
        task::with_task_write_locked(rt.stored(), &task.id, || {
            let (fresh, hist) = load(rt, &task.id)?;
            eligible(rt, &fresh, &hist, &v.hold)?;
            let key = &self.request_id;
            let same = latest(&hist)?.is_some_and(|a| {
                !a.withdrawn && a.refused.is_none() && a.version == *v && a.request_id == *key
            });
            if fresh.updated_at != task.updated_at || !same {
                return Err(err("The approval changed before the merge."));
            }
            let pr = v.number.to_string();
            let live = TaskWorkspaceAuto(rt.stored()).live_leaf_task_ids()?;
            if fresh.github_pr_number() != Some(pr.as_str()) || live.contains(&task.id) {
                return Err(err("The task delivery changed."));
            }
            self.remaining(rt, &fresh)?;
            let id = orbit_common::security::token::random_hex(16)?;
            let intent = json!({
                "source": "operator", "operation": "merge", "attempt_id": id,
                "run_id": v.hold.run_id, "pr_number": pr, "url": v.url,
                "head_sha": v.head, "approval_request": key,
            });
            rec(rt, &task.id, PR_COMPLETION_MUTATION_STARTED_EVENT, &intent)?;
            evict_card(rt, &task.id);
            Ok(intent)
        })
    }

    /// Whether the newest record of this approval already gives `msg` as why
    /// its merge was not sent.
    pub(super) fn says_not_sent(&self, msg: &str) -> bool {
        self.not_sent.as_deref() == Some(msg)
    }

    pub(super) fn not_sent(
        &self,
        rt: &Run,
        mut intent: Value,
        msg: &str,
    ) -> Result<(), OrbitError> {
        let mut kept = self.clone();
        kept.not_sent = Some(msg.into());
        intent["owner_approval"] = json!(kept);
        rec(
            rt,
            &self.version.task,
            OPERATOR_MERGE_REFUSED_EVENT,
            &intent,
        )?;
        evict_card(rt, &self.version.task);
        Ok(())
    }

    pub(super) fn refused(&self, rt: &Run, mut intent: Value, msg: &str) -> Result<(), OrbitError> {
        let mut ended = self.clone();
        ended.refused = Some(msg.into());
        ended.not_sent = None;
        intent["owner_approval"] = json!(ended);
        let id = &self.version.task;
        rec(rt, id, OPERATOR_MERGE_REFUSED_EVENT, &intent)?;
        evict_card(rt, id);
        Ok(())
    }

    fn remaining(&self, rt: &Run, task: &Task) -> Result<(), OrbitError> {
        let (v, b) = (&self.version, rt.base());
        let (rules, root) = (b.completion_hold_rules(), &b.paths().repo_root);
        let other = orbit_engine::approved_candidate_hold(
            b.env(),
            rules,
            task,
            root,
            &v.base,
            &v.head,
            &v.hold,
        )?;
        other.map_or(Ok(()), |hold| Err(err(&hold.summary())))
    }
}

pub(super) fn pending(
    rt: &Run,
    task: &Task,
    hist: &[TaskHistoryEntry],
) -> Result<Option<Approval>, OrbitError> {
    let Some(a) = latest(hist)?.filter(|a| !a.withdrawn && a.refused.is_none()) else {
        return Ok(None);
    };
    if observe(rt, task, hist)? != a.version {
        return Err(err("The approved version changed."));
    }
    a.remaining(rt, task)?;
    Ok(Some(a))
}

pub(crate) fn card(rt: &Run, id: &str) -> Option<Value> {
    let (task, hist) = load(rt, id).ok()?;
    let hold = current_completion_hold(task.status, &hist)?;
    let key = cache_key(rt, &task, &hist);
    let now = Instant::now();
    if let Ok(guard) = card_cache().lock()
        && let Some((at, value)) = guard.get(&key)
        && now.saturating_duration_since(*at) < CARD_CACHE_TTL
    {
        return Some(value.clone());
    }
    let read = || -> Result<Value, OrbitError> {
        let Some(a) = latest(&hist)? else {
            return Ok(json!({"version": observe(rt, &task, &hist)?}));
        };
        if let Some(r) = a.refused {
            return Ok(json!({
                "version": a.version,
                "refused": true,
                "reason": format!(
                    "GitHub refused to merge this pull request ({r}). Merge it on GitHub."
                ),
                "hold": hold,
            }));
        }
        if a.withdrawn {
            return Ok(json!({
                "version": a.version,
                "withdrawn": true,
                "reason": "Approval withdrawn. Orbit will not land this version.",
                "hold": hold,
            }));
        }
        if merge_pending(rt, &task, &hist)? {
            return Ok(json!({
                "version": a.version,
                "uncertain": true,
                "reason": "Waiting for confirmation of the merge request.",
                "hold": hold,
            }));
        }
        let reason = pending(rt, &task, &hist)
            .err()
            .map(card_reason)
            .or(a.not_sent);
        Ok(json!({"version": a.version, "approved": true, "reason": reason}))
    };
    let value = read().unwrap_or_else(|e| json!({"reason": card_reason(e), "hold": hold}));
    if let Ok(mut guard) = card_cache().lock() {
        if guard.len() >= CARD_CACHE_LIMIT {
            guard.retain(|_, (at, _)| now.saturating_duration_since(*at) < CARD_CACHE_TTL);
            if guard.len() >= CARD_CACHE_LIMIT {
                guard.clear();
            }
        }
        guard.insert(key, (now, value.clone()));
    }
    Some(value)
}

pub(crate) fn decide(
    rt: &Run,
    id: &str,
    shown: Value,
    key: &str,
    reason: Option<String>,
) -> Result<Value, OrbitError> {
    let withdraw = reason.is_some();
    rt.stored().ensure_coordination_task_write_permitted()?;
    let Some(shown_obj) = shown.as_object() else {
        return Err(err("Missing delivery version."));
    };
    let (Some(shown_task), Some(shown_ws)) = (
        shown_obj.get("task").and_then(Value::as_str),
        shown_obj.get("workspace").and_then(Value::as_str),
    ) else {
        return Err(err("Missing delivery version."));
    };
    let stale = || err("The delivery or approval changed. Refresh the task.");
    let ws = rt.base().workspace_id()?.to_string();
    if shown_task != id || shown_ws != ws {
        return Err(stale());
    }
    let matches_shown = |v: &Version| -> Result<bool, OrbitError> {
        Ok(v.task == id
            && v.workspace == ws
            && serde_json::to_value(v).map_err(|_| stale())? == shown)
    };
    let (task, hist) = load(rt, id)?;
    let observed = if !withdraw && latest(&hist)?.is_none() {
        let cur = observe(rt, &task, &hist)?;
        if !matches_shown(&cur)? {
            return Err(stale());
        }
        Some(cur)
    } else {
        None
    };
    task::with_task_write_locked(rt.stored(), id, || {
        let (fresh, hist) = load(rt, id)?;
        let v = if let Some(a) = latest(&hist)? {
            if !matches_shown(&a.version)? || a.refused.is_some() || (a.withdrawn && !withdraw) {
                return Err(stale());
            }
            if a.withdrawn == withdraw {
                return Ok(json!(a));
            }
            a.version
        } else {
            let Some(cur) = observed.clone() else {
                return Err(stale());
            };
            cur
        };
        let pr = v.number.to_string();
        if fresh.updated_at != task.updated_at
            || fresh.github_pr_number() != Some(pr.as_str())
            || merge_pending(rt, &fresh, &hist)?
        {
            return Err(stale());
        }
        if !withdraw {
            eligible(rt, &fresh, &hist, &v.hold)?;
        }
        let body = json!(Approval {
            version: v,
            operator: "human".into(),
            at: Utc::now(),
            request_id: key.into(),
            withdrawn: withdraw,
            reason,
            refused: None,
            not_sent: None,
        });
        rec(rt, id, EVENT, &body)?;
        evict_card(rt, id);
        Ok(body)
    })
}

fn card_cache() -> &'static Mutex<HashMap<CardCacheKey, (Instant, Value)>> {
    static CACHE: OnceLock<Mutex<HashMap<CardCacheKey, (Instant, Value)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cache_key(rt: &Run, task: &Task, hist: &[TaskHistoryEntry]) -> CardCacheKey {
    let rules_json = serde_json::to_vec(rt.base().completion_hold_rules()).unwrap_or_default();
    CardCacheKey {
        repo_root: rt.base().paths().repo_root.clone(),
        task_id: task.id.clone(),
        updated_at: task.updated_at,
        history_len: hist.len(),
        last_history_at: hist.last().map(|e| e.at),
        rules_digest: blake3::hash(&rules_json).to_hex().to_string(),
    }
}

fn evict_card(rt: &Run, task_id: &str) {
    let root = &rt.base().paths().repo_root;
    if let Ok(mut guard) = card_cache().lock() {
        guard.retain(|k, _| !(k.task_id == task_id && k.repo_root == *root));
    }
}

fn load(rt: &Run, id: &str) -> Result<(Task, Vec<TaskHistoryEntry>), OrbitError> {
    let s = rt.stored();
    Ok((task::get_task(s, id)?, task::get_task_history(s, id)?))
}

fn rec(rt: &Run, id: &str, ev: &str, body: &Value) -> Result<(), OrbitError> {
    record_operator_merge(rt.stored(), id, ev, body)
}

fn merge_pending(rt: &Run, task: &Task, hist: &[TaskHistoryEntry]) -> Result<bool, OrbitError> {
    let pr = task.github_pr_number().unwrap_or_default();
    Ok(manual_merge_pending(rt, task)? || has_unresolved_native_merge_for_pr(hist, pr))
}

/// The head and base branch name pinned by the latest approval for `hold` on
/// `pull_request` if it still stands (neither withdrawn nor refused). The
/// approval answers only for both together. Reads no forge.
pub(crate) fn approved_hold_head(
    hist: &[TaskHistoryEntry],
    hold: &CompletionHold,
    pull_request: u64,
) -> Option<(String, String)> {
    let Ok(Some(approval)) = latest(hist) else {
        return None;
    };
    (!approval.withdrawn
        && approval.refused.is_none()
        && &approval.version.hold == hold
        && approval.version.number == pull_request)
        .then_some((approval.version.head, approval.version.base_branch))
}

/// Whether `landing` matches a standing dashboard approval of the task's
/// current completion hold with no other rule still matching.
pub(super) fn approved_landing(
    rt: &Run,
    task: &Task,
    hist: &[TaskHistoryEntry],
    landing: &MergedPullRequest,
) -> bool {
    let Some(hold) = current_completion_hold(task.status, hist) else {
        return false;
    };
    let Ok(Some(approval)) = latest(hist) else {
        return false;
    };
    let v = &approval.version;
    let same_workspace = rt.base().workspace_id().is_ok_and(|ws| ws == v.workspace);
    let same_machine = task
        .job_run_machine
        .as_ref()
        .is_some_and(|machine| machine.machine_id == v.machine);
    !approval.withdrawn
        && approval.refused.is_none()
        && &v.hold == hold
        && same_workspace
        && same_machine
        && v.number == landing.pull.number
        && v.url == landing.url
        && v.branch == landing.pull.head_branch
        && v.head == landing.head_sha
        && v.base_branch == landing.base_branch
        && approval.remaining(rt, task).is_ok()
}

fn card_reason(error: OrbitError) -> String {
    match error {
        OrbitError::InvalidInput(message) => message,
        other => other.to_string(),
    }
}

fn err(msg: &str) -> OrbitError {
    OrbitError::InvalidInput(msg.into())
}

fn latest(hist: &[TaskHistoryEntry]) -> Result<Option<Approval>, OrbitError> {
    let bad = || err("The approval record cannot be read.");
    hist.iter()
        .rev()
        .take_while(|e| e.event != COMPLETION_HELD_EVENT)
        .filter(|e| e.by == task::SYSTEM_ACTOR_LABEL)
        .find_map(|e| {
            let note = e.note.as_deref().unwrap_or_default();
            match e.event.as_str() {
                EVENT => Some(serde_json::from_str(note).map_err(|_| bad())),
                OPERATOR_MERGE_REFUSED_EVENT => {
                    let v: Value = serde_json::from_str(note).ok()?;
                    Some(
                        serde_json::from_value(v.get("owner_approval")?.clone()).map_err(|_| bad()),
                    )
                }
                _ => None,
            }
        })
        .transpose()
}

fn eligible(
    rt: &Run,
    task: &Task,
    hist: &[TaskHistoryEntry],
    hold: &CompletionHold,
) -> Result<(), OrbitError> {
    let stale = || err("The owner delivery is no longer current or authorized to finish.");
    let ok = matches!(
        TaskJob(rt).delivery_completion(&task.id)?,
        DeliveryCompletion::Authorized { claimed: false, run_id, .. }
            | DeliveryCompletion::RuleHeld(run_id) if run_id == hold.run_id
    );
    if task.hold.is_some() {
        return Err(err(
            "The task is held; release the hold so Orbit can continue.",
        ));
    }
    let role = rt.base().role();
    if current_completion_hold(task.status, hist) != Some(hold)
        || role.is_replica()
        || role.claimed_run().is_some()
        || !ok
    {
        return Err(stale());
    }
    let Some(bound) = native_completion(rt, task)? else {
        return Err(stale());
    };
    if bound.run_id != hold.run_id
        && !TaskJob(rt)
            .stopped_publication_for_settlement(task)?
            .is_some_and(|proof| proof.publisher == hold.run_id)
    {
        return Err(stale());
    }
    let blocked = task::live_task_delivery(rt.stored(), task)
        .or_else(|| super::interrupted::open_decision(task, hist));
    if let Some(reason) = blocked {
        return Err(err(&reason));
    }
    if merge_pending(rt, task, hist)? {
        return Err(err("A merge was sent. Its result is not confirmed."));
    }
    Ok(())
}

fn observe(rt: &Run, task: &Task, hist: &[TaskHistoryEntry]) -> Result<Version, OrbitError> {
    let hold =
        current_completion_hold(task.status, hist).ok_or_else(|| err("The hold changed."))?;
    eligible(rt, task, hist, hold)?;
    let live = TaskWorkspaceAuto(rt.stored()).live_leaf_task_ids()?;
    let ant = super::land::anticipated_landing_evidence(hist);
    let stage = SettlementStage::PreMerge;
    let cand = settlement_candidate(rt, task.clone(), &live, &ant, stage).map_err(|s| err(&s))?;
    if cand.revoked.is_some() {
        return Err(err("This delivery has a revoked handoff."));
    }
    let OpenDelivery::One {
        number,
        target_branch,
    } = open_delivery_pull_request(rt.host(), &cand)?
    else {
        return Err(err(
            "Approval needs exactly one open delivery pull request.",
        ));
    };
    let job = TaskJob(rt);
    let proof = match job.stopped_publication_for_settlement(task)? {
        Some(p) => p,
        None => job.native_publication_identity(task)?,
    };
    let (forge, root) = (rt.host().task_pr_forge(), &rt.base().paths().repo_root);
    let stale = || err("The pull request or its base changed. Review the current version.");
    let p = forge
        .pull_request_identity(root, number)?
        .ok_or_else(stale)?;
    let pr = forge
        .handoff_landing_pull_request(root, number)?
        .ok_or_else(stale)?;
    let b = &pr.blockers;
    let base = b.merge_base.as_ref().ok_or_else(stale)?;
    let num = number.to_string();
    let bases = [
        &pr.base_branch,
        &p.base_branch,
        &proof.base_branch,
        &base.base_branch,
    ];
    let ok = !pr.draft
        && !p.merged
        && !base.base_sha.is_empty()
        && !proof.base_sha.is_empty()
        && task.github_pr_number() == Some(num.as_str())
        && proof.url.as_ref() == Some(&p.url)
        && (p.number, b.pull.number) == (number, number)
        && (proof.number.as_str(), proof.publisher.as_str())
            == (num.as_str(), hold.run_id.as_str())
        && (proof.head.as_str(), b.head_sha.as_str()) == (p.head_sha.as_str(), p.head_sha.as_str())
        && (proof.branch.as_str(), b.pull.head_branch.as_str())
            == (p.head_branch.as_str(), p.head_branch.as_str())
        && bases.iter().all(|br| *br == &target_branch);
    if !ok {
        return Err(stale());
    }
    let ev = hist.iter().rev().find(|e| e.event == COMPLETION_HELD_EVENT);
    let held_at = ev.ok_or_else(stale)?.at;
    let machine = task.job_run_machine.as_ref().ok_or_else(stale)?;
    Ok(Version {
        workspace: rt.base().workspace_id()?.to_string(),
        task: task.id.clone(),
        machine: machine.machine_id.clone(),
        number,
        url: p.url,
        branch: p.head_branch,
        head: p.head_sha,
        base_branch: target_branch,
        base: proof.base_sha,
        held_at,
        hold: hold.clone(),
    })
}
