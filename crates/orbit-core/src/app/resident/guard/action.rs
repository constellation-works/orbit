//! The resident action ledger: started and result rows, and the digests that match a
//! recovery cycle's calls to them.

use orbit_common::OrbitError;
use orbit_common::governance::operation::OperationVerb;
use orbit_common::governance::task::TaskVerb;
use orbit_common::protocol::tool_input::optional_csv_or_string_list_alias;
use orbit_types::task::TaskHistoryEntry;
use orbit_types::workflow::{
    RESIDENT_ACTION_EVENT, ResidentActionConsensus, ResidentActionPhase, ResidentActionRow,
    ResidentCycleGrant,
};
use serde_json::{Value, json};
use std::collections::HashMap;

use super::RESIDENT_CHECKPOINT_TOOL;
use super::grant::{refused, subject_of};
use super::scope::{ResidentCall, ResidentCallAdmission};
use crate::app::task;
use crate::runtime::{Run, Stored};

std::thread_local! {
    /// The key of the most recent ledgered write on this thread that
    /// failed, was refused, or failed to close its ledger row. The broker
    /// dispatch on the same thread takes it to fill the envelope `action_key`
    /// (ORB-25284). The CLI also takes it for JSON errors; each dispatch clears
    /// stale keys first.
    static FAILED_RESIDENT_ACTION_KEY: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(feature = "test-support")]
thread_local! {
    static RESIDENT_ACTION_CLOSE_FAILURE: std::cell::RefCell<
        Option<Box<dyn FnOnce() -> OrbitError>>
    > =
        const { std::cell::RefCell::new(None) };
}

/// One admitted write's ledger entry.
pub(crate) struct ResidentActionTicket {
    pub(super) ledger_runtime: Option<Box<Run>>,
    pub(super) task_id: String,
    pub(super) row: ResidentActionRow,
    pub(super) update_grant: Option<Box<ResidentCycleGrant>>,
}

impl ResidentActionTicket {
    fn new(
        ledger_runtime: Option<Box<Run>>,
        task_id: String,
        row: ResidentActionRow,
        update_grant: Option<Box<ResidentCycleGrant>>,
    ) -> Self {
        Self {
            ledger_runtime,
            task_id,
            row,
            update_grant,
        }
    }

    /// The cycle grant a task update was admitted under, for the audit
    /// under the task's write lock.
    pub(in crate::app::resident) fn update_grant(&self) -> Option<&ResidentCycleGrant> {
        self.update_grant.as_deref()
    }

    pub(crate) fn resident_action_key(&self) -> &str {
        &self.row.key
    }

    /// The mandate task, when the call writes to the workspace its ledger
    /// is in; a cross-workspace call writes elsewhere.
    pub(crate) fn home_mandate(&self) -> Option<&str> {
        self.ledger_runtime
            .is_none()
            .then_some(self.task_id.as_str())
    }

    /// The mandate and cycle a call's key names, without that call's ordinal.
    /// Every same-cycle call shares it, so a retry sends the same mutation
    /// reason and replays its recorded receipt.
    pub(crate) fn cycle_scope(&self) -> String {
        format!("resident:{}:{}", self.task_id, self.row.cycle)
    }
}

impl std::fmt::Debug for ResidentActionTicket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResidentActionTicket")
            .field("cross_workspace", &self.ledger_runtime.is_some())
            .field("task_id", &self.task_id)
            .field("row", &self.row)
            .finish()
    }
}

/// Key and record a write before it runs, or answer it from the dead
/// cycle's ledger.
pub(super) fn open_resident_action(
    rt: &Run,
    task_id: &str,
    grant: &ResidentCycleGrant,
    call: ResidentCall<'_>,
    history: &[TaskHistoryEntry],
    cross_workspace: bool,
    consensus: Option<ResidentActionConsensus>,
) -> Result<ResidentCallAdmission, OrbitError> {
    let (tool, input) = (call.tool, call.input);
    let digest = input_digest(tool, input);
    if let Some(dead) = grant.recovery_of.as_deref() {
        let legacy_digest = legacy_input_digest(tool, input);
        let matches_row = |row: &ResidentActionRow| {
            row.input_digest == digest || row.input_digest == legacy_digest
        };
        let prior = action_rows(history, dead);
        if let Some(done) = prior.iter().find(|row| {
            matches_row(row)
                && matches!(
                    row.phase,
                    ResidentActionPhase::Ok | ResidentActionPhase::AlreadyDone
                )
        }) {
            return Ok(ResidentCallAdmission::AlreadyDone(already_done_reply(done)));
        }
        if let Some(doubt) = prior
            .iter()
            .find(|row| matches_row(row) && row.phase == ResidentActionPhase::Started)
        {
            return Err(refused(
                "resident_action_in_doubt",
                format!(
                    "the dead cycle started this call as `{}` and never reported it; check its effect instead of repeating it",
                    doubt.key
                ),
            ));
        }
        // A legacy row stores only the old order-sensitive digest, so a
        // non-matching call to the same tool cannot be told apart from a
        // reordered repeat of that row. Refuse rather than replay a
        // completed or in-doubt legacy mutation.
        if let Some(legacy) = prior.iter().find(|row| {
            is_legacy_digest(&row.input_digest)
                && row.tool == tool
                && matches!(
                    row.phase,
                    ResidentActionPhase::Ok
                        | ResidentActionPhase::AlreadyDone
                        | ResidentActionPhase::Started
                )
        }) {
            return Err(refused(
                "resident_action_in_doubt",
                format!(
                    "the dead cycle recorded this tool as `{}` under a legacy input digest; its effect cannot be matched to this call, so check its effect instead of repeating it",
                    legacy.key
                ),
            ));
        }
    }
    // The checkpoint is the cycle's record of its actions, not one of them.
    if tool == RESIDENT_CHECKPOINT_TOOL {
        return Ok(ResidentCallAdmission::Proceed);
    }
    // Number under the assignment lock so concurrent calls get distinct keys.
    let mut ticket = None;
    rt.stored()
        .stores()
        .tasks()
        .with_task_write_lock(task_id, &mut || {
            let history = task::get_task_history(rt.stored(), task_id)?;
            ticket = Some(ledger_resident_action(
                rt,
                task_id,
                grant,
                &call,
                &history,
                cross_workspace,
                consensus.clone(),
            )?);
            Ok(())
        })?;
    ticket.map(ResidentCallAdmission::Ledgered).ok_or_else(|| {
        OrbitError::Execution(format!(
            "resident call `{tool}` on {task_id} did not open a ledger row"
        ))
    })
}

/// The reply that answers a call from a row its dead cycle already finished.
pub(in crate::app::resident) fn already_done_reply(done: &ResidentActionRow) -> Value {
    json!({
        "resident_action": "already_done",
        "key": done.key,
        "ref": done.reference,
        "subject": done.subject,
    })
}

/// Number, record and ticket one admitted call. The caller holds the mandate
/// task's write lock and passes the history it read under it, so concurrent
/// calls get distinct keys.
pub(in crate::app::resident) fn ledger_resident_action(
    rt: &Run,
    task_id: &str,
    grant: &ResidentCycleGrant,
    call: &ResidentCall<'_>,
    history: &[TaskHistoryEntry],
    cross_workspace: bool,
    consensus: Option<ResidentActionConsensus>,
) -> Result<ResidentActionTicket, OrbitError> {
    let (tool, input) = (call.tool, call.input);
    refuse_scalar_field_projection(tool, input)?;
    let rows = action_rows(history, &grant.cycle);
    if tool == TaskVerb::ResumeDelivery.tool_name() && rows.iter().any(|row| row.tool == tool) {
        return Err(refused(
            "resident_recovery_limit",
            "this cycle already attempted delivery recovery",
        ));
    }
    let next = rows.len() + 1;
    let row = ResidentActionRow {
        key: format!("resident:{task_id}:{}:{next}", grant.cycle),
        cycle: grant.cycle.clone(),
        tool: tool.to_string(),
        input_digest: input_digest(tool, input),
        subject: subject_of(input),
        phase: ResidentActionPhase::Started,
        reference: None,
        consensus,
    };
    append_resident_action_row(rt.stored(), task_id, &row)?;
    Ok(ResidentActionTicket::new(
        cross_workspace.then(|| Box::new(rt.clone())),
        task_id.to_string(),
        row,
        (tool == TaskVerb::Update.tool_name()).then(|| Box::new(grant.clone())),
    ))
}

fn append_resident_action_row(
    rt: &Stored,
    task_id: &str,
    row: &ResidentActionRow,
) -> Result<(), OrbitError> {
    let note = serde_json::to_string(row)
        .map_err(|error| OrbitError::Execution(format!("serialize action row: {error}")))?;
    crate::app::resident::step::append_resident_history(rt, task_id, RESIDENT_ACTION_EVENT, note)
}

/// Record how a ledgered write ended. The key travels back in the
/// response (or RemoteTool error detail) so the cycle can cite it in its
/// checkpoint. Other error variants — and a failed terminal ledger write —
/// stash their key for the broker or CLI JSON error `action_key`.
pub(crate) fn close_resident_action(
    rt: &Run,
    ticket: ResidentActionTicket,
    result: &mut Result<Value, OrbitError>,
) -> Result<(), OrbitError> {
    let ResidentActionTicket {
        ledger_runtime,
        task_id,
        mut row,
        ..
    } = ticket;
    row.phase = match result {
        Ok(_) => ResidentActionPhase::Ok,
        Err(OrbitError::PolicyDenied(_)) => ResidentActionPhase::Refused,
        Err(_) => ResidentActionPhase::Failed,
    };
    if let Ok(value) = result {
        row.reference = ["run_id", "id", "task_id"]
            .into_iter()
            .find_map(|key| {
                value
                    .get(key)
                    .or_else(|| value.get("task").and_then(|task| task.get(key)))
                    .and_then(Value::as_str)
            })
            .map(str::to_string);
        if let Value::Object(map) = value {
            map.insert("resident_action_key".into(), json!(row.key));
        }
    }
    if let Err(OrbitError::RemoteTool { payload, .. }) = result {
        // Keep remote diagnostics, including non-object detail, while
        // reserving the action key for this local ledger's admission.
        if !payload.is_object() {
            *payload = json!({"detail": payload.take()});
        }
        let detail = &mut payload["detail"];
        if !detail.is_object() {
            *detail = match detail.take() {
                Value::Null => json!({}),
                remote_detail => json!({"remote_detail": remote_detail}),
            };
        }
        detail["resident_action_key"] = json!(row.key);
    }
    let ledger = ledger_runtime.as_deref().unwrap_or(rt);
    let outcome = {
        #[cfg(feature = "test-support")]
        {
            if let Some(error) = take_resident_action_close_failure() {
                Err(error)
            } else {
                append_resident_action_row(ledger.stored(), &task_id, &row)
            }
        }
        #[cfg(not(feature = "test-support"))]
        {
            append_resident_action_row(ledger.stored(), &task_id, &row)
        }
    };
    if result.is_err() || outcome.is_err() {
        record_failed_resident_action_key(&row.key);
    }
    outcome
}

/// Run `operation` with the next terminal resident-action ledger write on this
/// thread failing with `fail()`, after admission and the tool handler succeed.
#[cfg(feature = "test-support")]
pub fn with_resident_action_close_failure<T>(
    fail: impl FnOnce() -> OrbitError + 'static,
    operation: impl FnOnce() -> T,
) -> T {
    struct Restore(Option<Box<dyn FnOnce() -> OrbitError>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            RESIDENT_ACTION_CLOSE_FAILURE.with(|slot| *slot.borrow_mut() = self.0.take());
        }
    }
    let previous =
        RESIDENT_ACTION_CLOSE_FAILURE.with(|slot| slot.borrow_mut().replace(Box::new(fail)));
    let _restore = Restore(previous);
    operation()
}

#[cfg(feature = "test-support")]
fn take_resident_action_close_failure() -> Option<OrbitError> {
    RESIDENT_ACTION_CLOSE_FAILURE
        .with(|slot| slot.borrow_mut().take())
        .map(|fail| fail())
}

/// Drop any stale ledger key left on this thread.
pub(crate) fn clear_failed_resident_action_key() {
    FAILED_RESIDENT_ACTION_KEY.with(|slot| *slot.borrow_mut() = None);
}

/// Take the ledger key a ledgered write on this thread failed with.
pub fn take_failed_resident_action_key() -> Option<String> {
    FAILED_RESIDENT_ACTION_KEY.with(|slot| slot.borrow_mut().take())
}

fn record_failed_resident_action_key(key: &str) {
    FAILED_RESIDENT_ACTION_KEY.with(|slot| *slot.borrow_mut() = Some(key.to_string()));
}

/// Every action row recorded under `cycle`, latest state per key, in key order.
pub(crate) fn action_rows(history: &[TaskHistoryEntry], cycle: &str) -> Vec<ResidentActionRow> {
    let mut rows = latest_action_rows(history);
    rows.retain(|row| row.cycle == cycle);
    rows
}

/// Every action row in `history`, the latest row per key winning, in the order
/// each key first appeared.
pub(in crate::app::resident) fn latest_action_rows(
    history: &[TaskHistoryEntry],
) -> Vec<ResidentActionRow> {
    let mut rows: Vec<ResidentActionRow> = Vec::new();
    let mut slots: HashMap<String, usize> = HashMap::new();
    for row in history
        .iter()
        .filter(|entry| entry.event == RESIDENT_ACTION_EVENT)
        .filter_map(|entry| serde_json::from_str::<ResidentActionRow>(entry.note.as_deref()?).ok())
    {
        match slots.get(&row.key) {
            Some(&slot) => rows[slot] = row,
            None => {
                slots.insert(row.key.clone(), rows.len());
                rows.push(row);
            }
        }
    }
    rows
}

fn digest_of(bytes: &[u8]) -> String {
    orbit_types::identity::sha256_hex(bytes)
}

/// `sha256:v2:` over the call's canonical input (object keys sorted
/// recursively, array order preserved).
pub(in crate::app::resident) fn input_digest(tool: &str, input: &Value) -> String {
    orbit_common::protocol::canonical_call_digest(tool, input)
}

/// Pre-canonicalisation digest (`sha256:<hex>` over the input as
/// serialised). Only used to recognise byte-identical legacy rows.
// compat-until: 2026-12-08 (ceddcf70d0b1, ORB-23262)
fn legacy_input_digest(tool: &str, input: &Value) -> String {
    let bytes = serde_json::to_vec(&json!([tool, input])).unwrap_or_default();
    format!("sha256:{}", digest_of(&bytes))
}

fn is_legacy_digest(digest: &str) -> bool {
    digest.starts_with("sha256:") && !digest.starts_with("sha256:v2:")
}

/// A `field` projection of one field answers that field's bare value, which
/// has no object to carry the `resident_action_key` a cycle cites. Refuse it
/// before the ledger opens, so the write never runs unrecorded. A `fields`
/// list, or a `field` naming several fields, answers an object and keeps it.
fn refuse_scalar_field_projection(tool: &str, input: &Value) -> Result<(), OrbitError> {
    if input.get("fields").is_some() {
        return Ok(());
    }
    let projection = optional_csv_or_string_list_alias(input, &["fields", "field"])?;
    if projection.is_some_and(|fields| fields.len() == 1) {
        return Err(refused(
            "resident_projection_refused",
            format!(
                "`{tool}` with a `field` projection answers a bare value, which carries \
                 no `resident_action_key`; request the field in a `fields` list instead"
            ),
        ));
    }
    Ok(())
}
