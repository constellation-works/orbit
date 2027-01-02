//! Qualifying attention for resident wakes: the right-to-kind filter, the
//! condition hold and 50-item brief projection, sweep comparison, and the
//! `resident.wake.would` audit log.

use chrono::{DateTime, Duration, SecondsFormat, Utc};
use orbit_common::OrbitError;
use orbit_store::contract::AuditEventFilter;
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::tool::{AttentionItem, AttentionKind};
use orbit_types::workflow::ResidentRight;
use serde_json::{Value, json};
use std::collections::BTreeSet;

use super::ResidentEffectiveAuthority;
use super::attention_port::ResidentAttentionPort;
use super::wake::{ResidentWakeItemKey, ResidentWakeObservation};
use crate::app::port::ResidentAttention;
use crate::runtime::Run;
use crate::runtime::audit::system::{
    AuditRunAttribution, SystemAuditEvent, record_system_audit_event,
};

/// Audit event `tool_name` for each would-wake transition on an active mandate.
pub(crate) const RESIDENT_WOULD_WAKE_AUDIT: &str = "resident.wake.would";

/// How long a qualifying attention condition must stand (`since + hold <= now`)
/// before it becomes a condition wake item (standing-residents design §6).
pub(super) const CONDITION_WAKE_HOLD_MINUTES: i64 = 10;

/// Maximum qualifying condition items carried in one grant, brief or audit
/// event (STD-08 R1).
pub(super) const MAX_CONDITION_WAKE_ITEMS: usize = 50;

/// Most recent would-wake events returned by `orbit resident show --json`.
const RECENT_WOULD_WAKE_LIMIT: usize = 10;

/// One cache-only read of qualifying attention items for a mandate.
#[derive(Debug, Clone)]
pub(super) struct QualifyingAttention {
    pub(super) complete: bool,
    degraded: usize,
    pub(super) items: Vec<AttentionItem>,
    truncated: bool,
    unresolved_workspace: bool,
}

/// Changed qualifying condition items carried into a cycle brief, capped at
/// [`MAX_CONDITION_WAKE_ITEMS`] most severe with the count of the rest.
#[derive(Debug, Clone, Default)]
pub(super) struct ConditionWakeBrief {
    pub(super) items: Vec<Value>,
    pub(super) total: usize,
    pub(super) omitted: usize,
}

/// Evaluates and summarizes `resident.wake.would` events for a mandate runtime.
pub(crate) struct ResidentWouldWake<'a>(pub(crate) &'a Run);

impl ResidentWouldWake<'_> {
    /// Record `resident.wake.would` from an already-completed qualifying
    /// attention read when the set of item fingerprints differs from the last
    /// recorded one. Best-effort: never fails or changes the due decision.
    pub(super) fn record_if_changed_from_read(
        &self,
        task_id: &str,
        read: Option<&QualifyingAttention>,
        now: DateTime<Utc>,
    ) {
        if self.0.stored().is_write_free() {
            return;
        }
        let Some(read) = read else {
            return;
        };
        if let Err(error) = self.try_record_items_if_changed(task_id, &read.items, now) {
            tracing::warn!(task_id, %error, "failed to record resident would-wake check");
        }
    }

    /// Count and most recent `resident.wake.would` events for `task_id`, for
    /// `orbit resident show --json`.
    pub(crate) fn summary(&self, task_id: &str) -> Result<Value, OrbitError> {
        let workspace_id = self.0.base().workspace_id().ok();
        let base_filter = AuditEventFilter {
            tool_name: Some(RESIDENT_WOULD_WAKE_AUDIT.to_string()),
            target_id: Some(task_id.to_string()),
            workspace_id,
            ..Default::default()
        };
        let snapshot = self.0.stored().stores().host_store().read()?;
        let audit = snapshot.audit_event();
        let count = audit.count_filtered(&base_filter)?;
        let rows = audit.list(&AuditEventFilter {
            limit: RECENT_WOULD_WAKE_LIMIT,
            ..base_filter
        })?;
        let recent: Vec<Value> = rows
            .into_iter()
            .map(|row| {
                let args = row
                    .arguments_json
                    .as_deref()
                    .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                    .unwrap_or(Value::Null);
                let mut entry = json!({
                    "at": row.timestamp,
                    "checked_at": args.get("checked_at").cloned().unwrap_or(Value::Null),
                    "would_wake": args.get("would_wake").and_then(Value::as_bool).unwrap_or(false),
                    "item_count": args.get("item_count").and_then(Value::as_u64).unwrap_or(0),
                    "items": args.get("items").cloned().unwrap_or_else(|| json!([])),
                });
                if let Some(truncated) = args.get("truncated").and_then(Value::as_u64) {
                    entry["truncated"] = json!(truncated);
                }
                entry
            })
            .collect();
        Ok(json!({
            "count": count,
            "recent": recent,
        }))
    }

    /// A sweep's attention baseline check over an already-completed read:
    /// records the digest of all qualifying items in `observation` as the
    /// baseline the next sweep compares, and reports whether it differs from
    /// the previous read (an observation without one stands for no items). A
    /// failed or incomplete read (degraded, truncated, or missing a covered
    /// workspace) leaves the recorded baseline untouched and reports a change,
    /// so the caller never skips on attention it could not establish was
    /// unchanged.
    pub(super) fn sweep_moved_from_read(
        &self,
        read: Option<&QualifyingAttention>,
        observation: &mut ResidentWakeObservation,
    ) -> bool {
        let previous = observation
            .attention()
            .map_or_else(|| attention_digest(&BTreeSet::new()), str::to_string);
        match read {
            Some(attention) if attention.complete => {
                let fingerprints: BTreeSet<String> = attention
                    .items
                    .iter()
                    .map(|item| item.fingerprint.clone())
                    .collect();
                let current = attention_digest(&fingerprints);
                let moved = current != previous;
                observation.set_attention(current);
                moved
            }
            Some(attention) => {
                tracing::warn!(
                    degraded = attention.degraded,
                    truncated = attention.truncated,
                    unresolved_workspace = attention.unresolved_workspace,
                    "resident sweep received incomplete attention"
                );
                true
            }
            None => true,
        }
    }

    /// Qualifying attention items in the covered workspaces at `now` and
    /// whether the read was complete (neither degraded, truncated, nor missing
    /// a covered workspace). Empty and complete when no right can act on an
    /// attention kind.
    pub(super) fn qualifying_attention_at(
        &self,
        effective: &ResidentEffectiveAuthority,
        now: DateTime<Utc>,
    ) -> Result<QualifyingAttention, OrbitError> {
        let kinds = qualifying_attention_kinds(&effective.rights);
        if kinds.is_empty() {
            return Ok(QualifyingAttention {
                complete: true,
                degraded: 0,
                items: Vec::new(),
                truncated: false,
                unresolved_workspace: false,
            });
        }
        let (covered, selectors, unresolved_workspace) =
            self.covered_workspaces_for_effective(effective);
        let kind_names: Vec<&str> = kinds.iter().map(|kind| kind.as_str()).collect();
        let mut input = json!({
            "kind": kind_names,
            "candidate_read": true,
        });
        if self.0.stored().workspace_catalog().is_some() && !selectors.is_empty() {
            input["workspace"] = json!(selectors);
        }
        let envelope = ResidentAttention(self.0).resident_due_attention(input, &covered, now)?;
        let degraded = envelope.degraded.len();
        let truncated = envelope.counts.truncated || envelope.cursor.truncated == Some(true);
        let complete = degraded == 0 && !truncated && !unresolved_workspace;
        let items = envelope
            .items
            .into_iter()
            .filter(|item| {
                covered.contains(&item.workspace.id)
                    && item_qualifies_for_rights(item, &effective.rights)
            })
            .collect();
        Ok(QualifyingAttention {
            complete,
            degraded,
            items,
            truncated,
            unresolved_workspace,
        })
    }

    fn covered_workspaces_for_effective(
        &self,
        effective: &ResidentEffectiveAuthority,
    ) -> (BTreeSet<String>, Vec<String>, bool) {
        let mut unresolved = false;
        let mut covered = match super::guard::canonical_workspace_ids(self.0.base()) {
            Ok(ids) => ids,
            Err(error) => {
                tracing::warn!(%error, "could not read a resident's own workspace ids");
                unresolved = true;
                BTreeSet::new()
            }
        };
        let mut selectors = Vec::new();
        let home = self
            .0
            .base()
            .workspace_runtime_binding()
            .map(|binding| binding.logical_workspace_id.clone())
            .or_else(|| self.0.base().workspace_id().ok());
        if let Some(home) = home {
            selectors.push(home);
        }
        for selector in &effective.workspaces {
            // An error here is the id read already reported above.
            match super::guard::resident_workspace_ids(self.0.stored(), selector) {
                Ok(resolved) if !resolved.is_empty() => covered.extend(resolved),
                Ok(_) | Err(_) => {
                    unresolved = true;
                    continue;
                }
            }
            if !selectors.iter().any(|existing| existing == selector) {
                selectors.push(selector.clone());
            }
        }
        (covered, selectors, unresolved)
    }

    fn try_record_items_if_changed(
        &self,
        task_id: &str,
        qualifying: &[AttentionItem],
        now: DateTime<Utc>,
    ) -> Result<(), OrbitError> {
        let total_items = qualifying.len();
        let kept: Vec<&AttentionItem> = qualifying.iter().take(MAX_CONDITION_WAKE_ITEMS).collect();
        let current_fingerprints: BTreeSet<String> =
            kept.iter().map(|item| item.fingerprint.clone()).collect();

        let workspace_id = self.0.base().workspace_id().ok();
        let last_fingerprints =
            self.last_recorded_fingerprints(task_id, workspace_id.as_deref())?;
        if current_fingerprints == last_fingerprints {
            return Ok(());
        }

        let compact_items: Vec<Value> = kept
            .into_iter()
            .map(|item| {
                json!({
                    "id": item.id,
                    "kind": item.kind,
                    "severity": item.severity,
                    "workspace": item.workspace.id,
                    "fingerprint": item.fingerprint,
                    "refs": item.refs,
                    "since": item.since,
                })
            })
            .collect();
        let mut arguments = json!({
            "mandate": task_id,
            "checked_at": now.to_rfc3339_opts(SecondsFormat::Secs, true),
            "would_wake": !compact_items.is_empty(),
            "item_count": total_items,
            "items": compact_items,
        });
        if total_items > MAX_CONDITION_WAKE_ITEMS {
            arguments["truncated"] = json!(total_items - MAX_CONDITION_WAKE_ITEMS);
        }

        record_system_audit_event(
            self.0.stored(),
            SystemAuditEvent {
                execution_id_prefix: "audit-resident-wake",
                command: "resident",
                subcommand: Some("wake"),
                tool_name: Some(RESIDENT_WOULD_WAKE_AUDIT),
                target_type: "task",
                target_id: Some(task_id),
                role: "system",
                status: AuditEventStatus::Success,
                arguments_json: arguments.to_string(),
                error_message: None,
                workspace_id: workspace_id.as_deref(),
                task_id: Some(task_id),
                attribution: AuditRunAttribution::Run(None),
            },
        )
    }

    fn last_recorded_fingerprints(
        &self,
        task_id: &str,
        workspace_id: Option<&str>,
    ) -> Result<BTreeSet<String>, OrbitError> {
        let snapshot = self.0.stored().stores().host_store().read()?;
        let rows = snapshot.audit_event().list(&AuditEventFilter {
            tool_name: Some(RESIDENT_WOULD_WAKE_AUDIT.to_string()),
            target_id: Some(task_id.to_string()),
            workspace_id: workspace_id.map(str::to_string),
            limit: 1,
            ..Default::default()
        })?;
        let Some(latest) = rows.into_iter().next() else {
            return Ok(BTreeSet::new());
        };
        let Some(args) = latest
            .arguments_json
            .as_deref()
            .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        else {
            return Ok(BTreeSet::new());
        };
        Ok(args
            .get("items")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|item| item.get("fingerprint").and_then(Value::as_str))
            .map(str::to_string)
            .collect())
    }
}

/// Whether `item` has stood for the condition hold at `now`
/// (`since + CONDITION_WAKE_HOLD_MINUTES <= now`). Items without an onset
/// timestamp (`since: null`) never pass the hold.
pub(super) fn item_stood_for_hold(item: &AttentionItem, now: DateTime<Utc>) -> bool {
    item.since
        .is_some_and(|since| now - since >= Duration::minutes(CONDITION_WAKE_HOLD_MINUTES))
}

/// Stable wake item key `attention:<kind>:<subject>` for one qualifying
/// attention item. Prefixes the subject with `workspace.id` when present so
/// identical local ids across covered workspaces never collide.
pub(super) fn condition_wake_key(item: &AttentionItem) -> ResidentWakeItemKey {
    let primary = match item.kind {
        AttentionKind::DecisionOpen => item.refs.get("decision_id").and_then(Value::as_str),
        AttentionKind::ClaimStale => item.refs.get("claim_id").and_then(Value::as_str),
        _ => item.refs.get("task_id").and_then(Value::as_str),
    };
    let subject = match primary {
        Some(id) if !id.is_empty() => {
            if item.workspace.id.is_empty() {
                id.to_owned()
            } else {
                format!("{}:{id}", item.workspace.id)
            }
        }
        _ => item.id.clone(),
    };
    ResidentWakeItemKey::AttentionCondition {
        kind: item.kind.as_str().to_owned(),
        subject,
    }
}

fn condition_brief_entry(key: &ResidentWakeItemKey, item: &AttentionItem) -> Value {
    json!({
        "wake_item": key.to_legacy(),
        "id": item.id,
        "kind": item.kind,
        "severity": item.severity,
        "workspace": item.workspace.id,
        "refs": item.refs,
        "since": item.since,
        "reason": item.reason,
        "fingerprint": item.fingerprint,
    })
}

/// Insert up to [`MAX_CONDITION_WAKE_ITEMS`] held qualifying items (most severe
/// first) into `observation` and return the changed condition items for the
/// cycle brief (also capped at [`MAX_CONDITION_WAKE_ITEMS`] most severe, with
/// total and omitted counts). An incomplete read (`complete` false: degraded,
/// truncated, failed or missing a covered workspace) cannot show a condition
/// cleared, so every condition the baseline recorded that the read did not
/// return is carried forward unchanged; the next complete read then compares
/// against the conditions the resident already saw.
pub(super) fn apply_condition_wakes(
    items: &[AttentionItem],
    complete: bool,
    baseline: Option<&ResidentWakeObservation>,
    now: DateTime<Utc>,
    observation: &mut ResidentWakeObservation,
) -> ConditionWakeBrief {
    let mut held: Vec<AttentionItem> = items
        .iter()
        .filter(|item| item_stood_for_hold(item, now))
        .cloned()
        .collect();
    orbit_common::governance::attention::page::attention_order(&mut held);

    let mut changed = Vec::new();
    let mut condition_baseline = std::collections::BTreeMap::new();
    for (index, item) in held.iter().enumerate() {
        let key = condition_wake_key(item);
        condition_baseline.insert(key.to_legacy(), item.fingerprint.clone());
        if index < MAX_CONDITION_WAKE_ITEMS {
            observation.insert(key.clone(), item.fingerprint.clone());
        }
        let is_changed = match baseline {
            Some(baseline) => {
                baseline.condition_fingerprint(&key) != Some(item.fingerprint.as_str())
            }
            None => true,
        };
        if is_changed {
            changed.push((key, item));
        }
    }
    if let (false, Some(baseline)) = (complete, baseline) {
        let mut carried = held.len();
        for (legacy, fingerprint) in baseline.condition_entries() {
            if condition_baseline.contains_key(&legacy) {
                continue;
            }
            if carried < MAX_CONDITION_WAKE_ITEMS {
                observation.insert(
                    ResidentWakeItemKey::from_legacy(legacy.clone()),
                    fingerprint.clone(),
                );
            }
            carried += 1;
            condition_baseline.insert(legacy, fingerprint);
        }
    }
    observation.set_condition_baseline(condition_baseline);

    let total = changed.len();
    let brief_items: Vec<Value> = changed
        .into_iter()
        .take(MAX_CONDITION_WAKE_ITEMS)
        .map(|(key, item)| condition_brief_entry(&key, item))
        .collect();
    let omitted = total.saturating_sub(brief_items.len());
    ConditionWakeBrief {
        items: brief_items,
        total,
        omitted,
    }
}

/// The digest a sweep records for a set of qualifying item fingerprints; the
/// empty set is what a baseline without a recorded read stands for.
pub(crate) fn attention_digest(fingerprints: &BTreeSet<String>) -> String {
    format!(
        "sha256:{}",
        orbit_types::identity::sha256_hex(serde_json::to_vec(fingerprints).unwrap_or_default())
    )
}

/// Attention kinds whose source needs to be queried for a mandate holding
/// `rights`. Confirmed against `resident_guard` and each right's tools:
/// - `dispatch`: `orbit.task.recover` `requeue` (`blocked`), `repilot`
///   (`pilot_warning`, stale `pilot_hold`).
/// - `recover`: `orbit.task.recover` `resume_delivery` (`blocked`, conflicting
///   `review_delivery_stalled`, quota-held `review_waiting`), `recover_claim`
///   (`claim_stale`).
/// - `refresh`: `orbit.workflow` `refresh` (non-conflict `review_delivery_stalled`).
/// - `merge`: `orbit.workflow` `land` (`approval` `review_waiting`, green-base
///   `landing_stopped` `review_delivery_stalled`).
/// - `answer_triage`: `orbit.decision.answer` (open `block_triage` decisions,
///   which `orbit.attention` folds into `blocked` with `refs.decision_id` and no
///   `detail.plugin`, or surfaces as `decision_open` with `detail.gate == "block_triage"`).
/// - `accept_shortfall`: `orbit.task.update` to `done` with `accept_shortfall`
///   (`review_waiting` with `waiting_on: "unmet_criteria_held"` when
///   `partial_only`, `landed` and not `excluded`).
/// - `promote`, `promote_held`, `plugin_upgrade`, `jobs`, `config`,
///   `archive_superseded`: no attention kind today.
pub(crate) fn qualifying_attention_kinds(rights: &[ResidentRight]) -> BTreeSet<AttentionKind> {
    let mut kinds = BTreeSet::new();
    for right in rights {
        match right {
            ResidentRight::Dispatch => {
                kinds.insert(AttentionKind::Blocked);
                kinds.insert(AttentionKind::PilotWarning);
                kinds.insert(AttentionKind::PilotHold);
            }
            ResidentRight::Recover => {
                kinds.insert(AttentionKind::Blocked);
                kinds.insert(AttentionKind::ClaimStale);
                kinds.insert(AttentionKind::ReviewDeliveryStalled);
                kinds.insert(AttentionKind::ReviewWaiting);
            }
            ResidentRight::Refresh => {
                kinds.insert(AttentionKind::ReviewDeliveryStalled);
            }
            ResidentRight::Merge => {
                kinds.insert(AttentionKind::ReviewWaiting);
                kinds.insert(AttentionKind::ReviewDeliveryStalled);
            }
            ResidentRight::AcceptShortfall => {
                kinds.insert(AttentionKind::ReviewWaiting);
            }
            ResidentRight::AnswerTriage => {
                kinds.insert(AttentionKind::Blocked);
                kinds.insert(AttentionKind::DecisionOpen);
            }
            ResidentRight::Promote
            | ResidentRight::PromoteHeld
            | ResidentRight::PluginUpgrade
            | ResidentRight::Jobs
            | ResidentRight::Config
            | ResidentRight::AutoTask
            | ResidentRight::ArchiveSuperseded => {}
        }
    }
    kinds
}

/// Whether `item` is one that at least one right in `rights` has a tool to act on.
pub(crate) fn item_qualifies_for_rights(item: &AttentionItem, rights: &[ResidentRight]) -> bool {
    let has = |right: ResidentRight| rights.contains(&right);
    match item.kind {
        AttentionKind::Blocked => {
            has(ResidentRight::Dispatch)
                || has(ResidentRight::Recover)
                || (has(ResidentRight::AnswerTriage)
                    && item
                        .refs
                        .get("decision_id")
                        .and_then(Value::as_str)
                        .is_some()
                    && item.detail.get("plugin").is_none())
        }
        AttentionKind::PilotWarning => has(ResidentRight::Dispatch),
        AttentionKind::PilotHold => {
            has(ResidentRight::Dispatch)
                && item.detail.get("hold").and_then(Value::as_str) == Some("pilot_assessment_stale")
        }
        // A claim wakes only for the phases a resident may recover, and not
        // while its run is alive (which offers inspection, not recovery).
        AttentionKind::ClaimStale => {
            has(ResidentRight::Recover)
                && item.detail.get("run_alive").and_then(Value::as_bool) != Some(true)
                && matches!(
                    item.detail.get("phase").and_then(Value::as_str),
                    Some("claimed" | "running")
                )
        }
        AttentionKind::DecisionOpen => {
            has(ResidentRight::AnswerTriage)
                && item.detail.get("gate").and_then(Value::as_str) == Some("block_triage")
        }
        AttentionKind::ReviewWaiting => match item.detail.get("waiting_on").and_then(Value::as_str)
        {
            Some("approval") => has(ResidentRight::Merge),
            Some("unmet_criteria_held") => {
                has(ResidentRight::AcceptShortfall)
                    && item.detail.get("partial_only").and_then(Value::as_bool) == Some(true)
                    && item.detail.get("landed").and_then(Value::as_bool) == Some(true)
                    && item.detail.get("excluded").and_then(Value::as_bool) == Some(false)
            }
            Some("delivery_hold") => {
                has(ResidentRight::Recover)
                    && matches!(
                        item.detail.get("code").and_then(Value::as_str),
                        Some(
                            "delivery_forge_observation_unavailable"
                                | "delivery_merge_quota_unsent"
                        )
                    )
            }
            _ => false,
        },
        AttentionKind::ReviewDeliveryStalled => {
            match item.detail.get("blocker").and_then(Value::as_str) {
                Some("conflict") => has(ResidentRight::Recover),
                Some("failed_checks") => has(ResidentRight::Refresh),
                Some("landing_stopped") => {
                    has(ResidentRight::Refresh)
                        || (has(ResidentRight::Merge)
                            && item.detail.get("base_green").and_then(Value::as_bool) == Some(true))
                }
                _ => false,
            }
        }
        _ => false,
    }
}
