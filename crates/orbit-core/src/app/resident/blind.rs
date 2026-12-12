//! Seat names on consensus records and assignment identity on resident reads.

use orbit_common::{DecisionRefusalCode, NotFoundKind, OrbitError};
use orbit_types::task::{
    CREW_ASSIGNED_EVENT, CREW_REDRAWN_EVENT, ConsensusResolutionSource, DECISION_ANSWERED_EVENT,
    DECISION_REQUESTED_EVENT, DecisionGate, DecisionResolution,
};
use orbit_types::workflow::{Provider, RESIDENT_MANDATE_ARTIFACT, RESIDENT_TAG, ResidentMandate};
use serde_json::{Map, Value, json};

use super::guard::resident_cycle_home_target;
use crate::app::{notice, task};
use crate::runtime::Host;

const HIDDEN: &str = "hidden";

/// Identity policy for the resident consensus surfaces of this workspace.
#[derive(Clone, Copy)]
pub(crate) struct BlindSeats<'a>(pub(crate) &'a Host);

impl<'a> BlindSeats<'a> {
    /// Use the host's run binding, including for stale cycles that can still read.
    pub(crate) fn reader(&self, run_id: &str, brokered: bool) -> Option<ResidentRead<'a>> {
        match notice::resident_cycle_mandate_of_run(self.0.stored(), run_id) {
            Ok(mandate) => Some(ResidentRead {
                seats: *self,
                own_mandate: Some(mandate),
            }),
            Err(error)
                if brokered
                    || (matches!(
                        error,
                        OrbitError::NotFound {
                            kind: NotFoundKind::JobRun,
                            ..
                        }
                    ) && resident_cycle_home_target(self.0.stored(), run_id).is_some()) =>
            {
                Some(ResidentRead {
                    seats: *self,
                    own_mandate: None,
                })
            }
            Err(_) => None,
        }
    }

    /// Consensus requests can appear as a full record, a compact row, or a task
    /// history entry. The seat name comes from the requesting mandate, never
    /// from the writer label or the operation's caller-supplied input.
    pub(crate) fn project_consensus(&self, shown: &mut Value) {
        match shown {
            Value::Array(items) => {
                // Raw history has independent ballot entries. Resident reads
                // see ballots through the folded request only, after closure.
                items.retain(|item| item["event"] != orbit_types::workflow::CONSENSUS_BALLOT_EVENT);
                // The history array carries the raise and the answer separately.
                // Match by request id before modifying either serialized note.
                let requests: std::collections::BTreeSet<_> = items
                    .iter()
                    .filter(|item| item["event"] == DECISION_REQUESTED_EVENT)
                    .filter_map(|item| parse_json_text(&item["note"]))
                    .filter(|request| consensus_gate(request["gate"].as_str()))
                    .filter_map(|request| request["id"].as_str().map(str::to_owned))
                    .collect();
                for item in items {
                    if item["event"] == DECISION_ANSWERED_EVENT
                        && let Some(mut answer) = parse_json_text(&item["note"])
                        && let Some(id) = answer["request_id"].as_str()
                        && requests.contains(id)
                        && let Some(fields) = answer.as_object_mut()
                    {
                        project_operator_answer(fields);
                        omit_identity(&mut answer);
                        item["note"] = json!(answer.to_string());
                        item["by"] = answer["answered_by"].clone();
                    }
                    if item["event"] == orbit_types::workflow::CONSENSUS_VERDICT_EVENT
                        && let Some(mut verdict) = parse_json_text(&item["note"])
                    {
                        omit_identity(&mut verdict);
                        item["note"] = json!(verdict.to_string());
                        item["by"] = verdict["reader"].clone();
                    }
                    omit_recorded_identity(item);
                    self.project_consensus(item);
                }
            }
            Value::Object(fields) => {
                if consensus_gate(fields.get("gate").and_then(Value::as_str)) {
                    self.consensus_request(fields);
                }
                if fields.get("event").and_then(Value::as_str) == Some(DECISION_REQUESTED_EVENT)
                    && let Some(note) = fields.get_mut("note")
                    && let Some(mut record) = parse_json_text(note)
                    && consensus_gate(record["gate"].as_str())
                {
                    self.project_consensus(&mut record);
                    *note = json!(record.to_string());
                    fields.insert("by".into(), record["filer"].clone());
                }
                omit_recorded_identity_fields(fields);
                fields
                    .values_mut()
                    .for_each(|value| self.project_consensus(value));
            }
            _ => {}
        }
    }

    /// Refuse identity names in resident-authored consensus text, before any
    /// decision request or answer is recorded. The diagnostic names the field.
    pub(super) fn check_text<'text>(
        &self,
        fields: impl IntoIterator<Item = (&'text str, &'text str)>,
    ) -> Result<(), OrbitError> {
        let config = self.0.admission_crew_settings();
        let normalize = |name: &str| name.trim().to_lowercase();
        let configured = config
            .crews
            .iter()
            .flat_map(|(name, crew)| {
                [
                    name.as_str(),
                    &crew.assignment.model,
                    &crew.assignment.provider,
                ]
            })
            .chain(config.human_crews.keys().map(String::as_str));
        let providers = Provider::ALL
            .into_iter()
            .map(Provider::as_str)
            .chain(Provider::ALIASES.iter().map(|alias| alias.alias));
        let names = configured
            .map(normalize)
            .chain(providers.map(normalize))
            .filter(|name| !name.is_empty())
            .collect::<std::collections::BTreeSet<_>>();
        for (field, text) in fields {
            let text = text.to_lowercase();
            if names.iter().any(|name| contains_word(&text, name)) {
                return Err(OrbitError::decision_refused(
                    DecisionRefusalCode::SeatIdentityInText,
                    format!(
                        "`{field}` names a crew, model or provider; use a seat name or reword it"
                    ),
                ));
            }
        }
        Ok(())
    }

    fn consensus_request(&self, fields: &mut Map<String, Value>) {
        let requester = ["consensus_call", "consensus_decision"]
            .into_iter()
            .find_map(|field| {
                fields.get(field)?["route"]["reader"]["requester"]
                    .as_str()
                    .map(str::to_owned)
            })
            .or_else(|| {
                fields
                    .get("task_id")
                    .and_then(Value::as_str)
                    .or_else(|| fields.get("consensus_call")?.get("mandate_id")?.as_str())
                    .and_then(|id| {
                        let artifact =
                            task::get_task_artifact(self.0.stored(), id, RESIDENT_MANDATE_ARTIFACT)
                                .ok()??;
                        ResidentMandate::parse(&artifact.content).ok()?.seat
                    })
            });
        if fields.contains_key("filer") || requester.is_some() {
            fields.insert("filer".into(), json!(requester));
        }
        if !matches!(
            fields.get("state").and_then(Value::as_str),
            Some("answered" | "expired" | "superseded")
        ) {
            for field in ["consensus_call", "consensus_decision"] {
                if let Some(panel) = fields
                    .get_mut(field)
                    .and_then(|record| record.get_mut("route")?.get_mut("panel")?.as_object_mut())
                {
                    panel.remove("ballots");
                    panel.remove("tally");
                }
            }
        }
        if let Some(answer) = fields.get_mut("resolution").and_then(Value::as_object_mut) {
            project_operator_answer(answer);
        }
        project_operator_answer(fields);
        fields.retain(|field, _| !identity_field(field) && field != "same_family");
        for value in fields.values_mut() {
            omit_identity(value);
        }
    }
}

/// A cycle's own assignment in the workspace serving the read, when local.
pub(crate) struct ResidentRead<'a> {
    seats: BlindSeats<'a>,
    own_mandate: Option<String>,
}

impl ResidentRead<'_> {
    /// Redact the assignment, latest checkpoint and configured seat status on resident show.
    pub(crate) fn show(&self, shown: &mut Value) {
        if !self.owns_mandate(shown["task_id"].as_str()) {
            hide_identity(shown);
        }
    }

    /// Redact seat assignments on the resident list and the manager digest.
    pub(crate) fn resident_list(&self, shown: &mut Value) {
        for field in ["mandates", "residents", "seats"] {
            for row in shown
                .get_mut(field)
                .and_then(Value::as_array_mut)
                .into_iter()
                .flatten()
            {
                self.show(row);
            }
        }
    }

    /// Pipeline wait shows the run's checkpoint output under a smaller envelope.
    pub(crate) fn waited_run(&self, shown: &mut Value) {
        if let Some(run_id) = shown["run_id"].as_str()
            && let Ok(mandate) =
                notice::resident_cycle_mandate_of_run(self.seats.0.stored(), run_id)
            && !self.owns_mandate(Some(&mandate))
        {
            hide_identity(shown);
        }
    }

    /// Redact a peer assignment's identity fields and recorded crew changes.
    pub(crate) fn assignment(&self, id: &str, scalar: Option<&str>, shown: &mut Value) {
        let scalar_identity = scalar.is_some_and(identity_field);
        let scalar_history = scalar == Some("history");
        if !scalar_identity
            && !scalar_history
            && shown.as_object().is_none_or(|fields| {
                !fields
                    .keys()
                    .any(|key| identity_field(key) || key == "history")
            })
        {
            return;
        }
        let peer_assignment = match (shown["id"].as_str(), shown["tags"].as_array()) {
            (Some(id), Some(tags)) => {
                !self.owns_mandate(Some(id)) && tags.iter().any(|tag| tag == RESIDENT_TAG)
            }
            _ => task::get_task(self.seats.0.stored(), id).is_ok_and(|task| {
                !self.owns_mandate(Some(&task.id))
                    && task.tags.iter().any(|tag| tag == RESIDENT_TAG)
            }),
        };
        if peer_assignment {
            if scalar_identity {
                *shown = json!(HIDDEN);
            } else if scalar_history {
                hide_assignment_history(shown);
            } else if let Some(fields) = shown.as_object_mut() {
                for (field, value) in fields {
                    if identity_field(field) {
                        *value = json!(HIDDEN);
                    } else if field == "history" {
                        hide_assignment_history(value);
                    }
                }
            }
        }
    }

    /// Checkpoint comments keep both their JSON text and a separate writer label.
    pub(crate) fn checkpoints(&self, shown: &mut Value) {
        match shown {
            Value::Array(items) => items.iter_mut().for_each(|item| self.checkpoints(item)),
            Value::Object(fields) => {
                if let Some(message) = fields.get_mut("message")
                    && let Some(mut record) = parse_json_text(message)
                    && record["kind"] == "resident.checkpoint"
                    && !self.owns_mandate(record["mandate"].as_str())
                {
                    hide_identity(&mut record);
                    *message = json!(record.to_string());
                    if let Some(by) = fields.get_mut("by") {
                        *by = json!(HIDDEN);
                    }
                    fields.remove("actor");
                }
                fields
                    .values_mut()
                    .for_each(|value| self.checkpoints(value));
            }
            _ => {}
        }
    }

    /// Mask the resident mandate returned by the task artifact surface.
    pub(crate) fn mandate_artifact(&self, shown: &mut Value) -> Result<(), OrbitError> {
        use base64::Engine as _;
        use base64::engine::general_purpose::STANDARD;

        if shown["path"] != RESIDENT_MANDATE_ARTIFACT || self.owns_mandate(shown["id"].as_str()) {
            return Ok(());
        }
        let invalid =
            || OrbitError::Execution("could not project the resident mandate artifact".into());
        let bytes = if let Some(content) = shown["content"].as_str() {
            content.as_bytes().to_vec()
        } else {
            STANDARD
                .decode(shown["content_base64"].as_str().ok_or_else(invalid)?)
                .map_err(|_| invalid())?
        };
        let mut mandate: Value = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
        hide_identity(&mut mandate);
        let content = mandate.to_string();
        shown["size"] = json!(content.len());
        if shown.get("content").is_some() {
            shown["content"] = json!(content);
        } else {
            shown["content_base64"] = json!(STANDARD.encode(content));
        }
        if let Some(fields) = shown.as_object_mut() {
            fields.remove("actor");
        }
        if let Some(created_by) = shown.get_mut("created_by") {
            *created_by = json!(HIDDEN);
        }
        Ok(())
    }

    /// Project a decision response or embedded consensus record for the cycle.
    pub(crate) fn consensus(&self, shown: &mut Value) {
        self.seats.project_consensus(shown);
    }

    fn owns_mandate(&self, mandate: Option<&str>) -> bool {
        mandate.is_some() && mandate == self.own_mandate.as_deref()
    }
}

fn hide_assignment_history(history: &mut Value) {
    for entry in history.as_array_mut().into_iter().flatten() {
        if matches!(
            entry["event"].as_str(),
            Some(CREW_ASSIGNED_EVENT | CREW_REDRAWN_EVENT)
        ) {
            hide_identity(entry);
            if let Some(note) = entry.get_mut("note") {
                *note = json!(HIDDEN);
            }
        }
    }
}

fn consensus_gate(gate: Option<&str>) -> bool {
    gate.and_then(DecisionGate::from_name).is_some_and(|gate| {
        matches!(
            gate,
            DecisionGate::ConsensusCall | DecisionGate::ConsensusDecision
        )
    })
}

fn project_operator_answer(fields: &mut Map<String, Value>) {
    let consensus_source = fields
        .remove("consensus_source")
        .and_then(|value| serde_json::from_value::<ConsensusResolutionSource>(value).ok());
    let provenance = fields
        .remove("provenance")
        .and_then(|value| value.as_str().map(str::to_owned));
    if let Some(answered_by) = fields.get_mut("answered_by") {
        let reader = if *answered_by == orbit_types::workflow::CONSENSUS_PEER_ACTOR {
            let source = DecisionResolution {
                actor: None,
                request_id: String::new(),
                answer_id: String::new(),
                answered_by: orbit_types::workflow::CONSENSUS_PEER_ACTOR.to_string(),
                provenance,
                consensus_source,
                note: None,
                answered_at: chrono::DateTime::UNIX_EPOCH,
                precedent: None,
                model: None,
                confirmation: None,
                apply: None,
                act_apply: None,
                allowed: None,
            }
            .consensus_resolution_source();
            match source {
                Some(ConsensusResolutionSource::Seat { seat }) => seat,
                Some(ConsensusResolutionSource::QuorumPanel) => "quorum panel".to_string(),
                Some(ConsensusResolutionSource::ElectionIncumbentKept) | None => "peer".to_string(),
            }
        } else {
            "operator".to_string()
        };
        *answered_by = json!(reader);
    }
}

/// History notes that embed a reader route as JSON text: a tag addition and a
/// dispute both carry the requester's and reader's model family.
fn omit_recorded_identity(entry: &mut Value) {
    if let Some(fields) = entry.as_object_mut() {
        omit_recorded_identity_fields(fields);
    }
}

fn omit_recorded_identity_fields(fields: &mut Map<String, Value>) {
    if matches!(
        fields.get("event").and_then(Value::as_str),
        Some(
            orbit_types::workflow::CONSENSUS_TAG_ADDED_EVENT
                | orbit_types::workflow::CONSENSUS_DISPUTE_EVENT
        )
    ) && let Some(note) = fields.get_mut("note")
        && let Some(mut recorded) = parse_json_text(note)
    {
        omit_identity(&mut recorded);
        *note = json!(recorded.to_string());
    }
}

fn parse_json_text(value: &Value) -> Option<Value> {
    serde_json::from_str(value.as_str()?).ok()
}

fn identity_field(field: &str) -> bool {
    matches!(
        field,
        "actor"
            | "crew"
            | "model"
            | "provider"
            | "effort"
            | "reasoning_effort"
            | "agent_family"
            | "requester_family"
            | "reader_family"
            | "requested_crew"
            | "resolved_crew"
            | "crew_model"
            | "crew_provider"
            | "orchestrator"
            | "orchestrator_model"
            | "created_by_model"
    )
}

fn hide_identity(value: &mut Value) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(hide_identity),
        Value::Object(fields) => {
            for (field, value) in fields {
                if identity_field(field) {
                    *value = json!(HIDDEN);
                } else {
                    hide_identity(value);
                }
            }
        }
        _ => {}
    }
}

fn omit_identity(value: &mut Value) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(omit_identity),
        Value::Object(fields) => {
            fields.retain(|field, _| !identity_field(field) && field != "same_family");
            fields.values_mut().for_each(omit_identity);
        }
        _ => {}
    }
}

fn contains_word(text: &str, name: &str) -> bool {
    let is_word = |ch: char| ch.is_alphanumeric() || ch == '_';
    text.char_indices().any(|(start, _)| {
        !text[..start].chars().next_back().is_some_and(is_word)
            && text[start..]
                .strip_prefix(name)
                .is_some_and(|rest| !rest.chars().next().is_some_and(is_word))
    })
}
