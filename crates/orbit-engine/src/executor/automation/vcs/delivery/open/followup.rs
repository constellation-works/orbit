//! Check exactly the body about to be published. Only the job executor can
//! supply a provider turn. A retry reuses the delivery's recorded additions.

use orbit_common::OrbitError;
use orbit_types::task::{Task, TaskDecision, TaskHistoryEntry};
use orbit_types::workflow::{
    PR_EVIDENCE_FOLLOWUP_EVENT, PrEvidenceFollowup, PrEvidenceOutcome, same_section_name,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

use super::template;
use crate::context::{RunLifecycle, TaskAutomationUpdate};
use crate::executor::automation::vcs::commit::handoff::HandoffContext;
use crate::executor::automation::vcs::delivery::body::{BodyInputs, MISSING_SECTION_NOTE};

const MAX_ADDITIONS_BYTES: usize = 16 * 1024;

pub(super) struct CheckedBody {
    pub(super) body: String,
    pub(super) missing_sections: Vec<String>,
    pub(super) missing_fields: Vec<String>,
}

impl CheckedBody {
    fn complete(&self) -> bool {
        self.missing_sections.is_empty() && self.missing_fields.is_empty()
    }

    fn gaps(&self) -> String {
        template::section_gaps(&self.missing_sections, &self.missing_fields)
    }

    fn accept(&self, reply: &Value, record: &mut PrEvidenceFollowup) {
        let fields = reply["fields"].as_str().unwrap_or_default();
        // Only accept a block of literal requested lines. Stripping Markdown
        // wrappers here would turn a fenced example into evidence.
        if fields.lines().all(|line| {
            line.trim().is_empty()
                || line.split_once(':').is_some_and(|(key, _)| {
                    self.missing_fields
                        .iter()
                        .any(|field| field.trim().eq_ignore_ascii_case(key.trim()))
                })
        }) {
            record.fields = fields.trim().to_string();
        }
        for name in &self.missing_sections {
            if let Some(content) = reply["sections"][name]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.contains(MISSING_SECTION_NOTE))
            {
                record.sections.insert(name.clone(), content.to_string());
            }
        }
        // Keep the durable history payload small even on a malformed response.
        if record.fields.len() + record.sections.values().map(String::len).sum::<usize>()
            > MAX_ADDITIONS_BYTES
        {
            record.fields.clear();
            record.sections.clear();
        }
    }
}

fn record_turn(
    host: &(impl RunLifecycle + ?Sized),
    task: &Task,
    record: &PrEvidenceFollowup,
    note: String,
) -> Result<(), OrbitError> {
    let entry = TaskHistoryEntry::new(chrono::Utc::now(), "system", PR_EVIDENCE_FOLLOWUP_EVENT)
        .with_note(Some(note))
        .with_decision(Some(TaskDecision::PrEvidenceFollowup(record.clone())));
    host.apply_task_automation_update(
        &task.id,
        TaskAutomationUpdate {
            expected_status: Some(task.status),
            append_history: vec![entry],
            ..Default::default()
        },
    )
}

pub(super) fn check_evidence(
    host: &(impl RunLifecycle + ?Sized),
    context: &HandoffContext,
    inputs: &mut BodyInputs<'_>,
    render: impl Fn(&BodyInputs<'_>, &str) -> Result<CheckedBody, OrbitError>,
    ask: Option<&dyn Fn(Value) -> Option<Value>>,
) -> Result<CheckedBody, OrbitError> {
    let initial = render(inputs, "")?;
    let ([task], Some(ask)) = (context.tasks.as_slice(), ask) else {
        return Ok(initial);
    };
    if initial.complete() || task.status.is_terminal() {
        return Ok(initial);
    }
    let previous = host
        .get_task_history(&task.id)?
        .into_iter()
        .rev()
        .find_map(|entry| {
            if entry.event == PR_EVIDENCE_FOLLOWUP_EVENT
                && entry.by == "system"
                && let Some(TaskDecision::PrEvidenceFollowup(record)) = entry.decision
                && record.run_id == context.batch_id
            {
                Some(record)
            } else {
                None
            }
        });
    // A crash after reservation consumes the turn as well. Close the pending
    // record on replay without starting another provider.
    let settled = previous
        .as_ref()
        .is_some_and(|turn| turn.outcome != PrEvidenceOutcome::Requested);
    let mut record = if let Some(previous) = previous {
        previous
    } else {
        let mut record = PrEvidenceFollowup {
            run_id: context.batch_id.clone(),
            outcome: PrEvidenceOutcome::Requested,
            fields: String::new(),
            sections: BTreeMap::new(),
        };
        record_turn(
            host,
            task,
            &record,
            format!(
                "Requested PR evidence from the implementer. {}",
                initial.gaps()
            ),
        )?;
        let format: Vec<_> = initial
            .missing_fields
            .iter()
            .map(|field| format!("{field}: <value>"))
            .collect();
        let reply = ask(json!({
            "task_id": task.id,
            "workspace_path": context.workspace_path,
            "execution_summary": task.execution_summary,
            "body": initial.body,
            "missing_fields": initial.missing_fields,
            "missing_sections": initial.missing_sections,
            "field_format": format,
        }));
        if let Some(reply) = reply {
            initial.accept(&reply, &mut record);
            record.outcome = PrEvidenceOutcome::StillMissing;
        } else {
            record.outcome = PrEvidenceOutcome::Unavailable;
        }
        record
    };
    for (name, content) in &record.sections {
        if initial.missing_sections.contains(name) {
            inputs.filled.retain(|key, _| !same_section_name(key, name));
            inputs.filled.insert(name.clone(), content.clone());
        }
    }
    let checked = render(inputs, &record.fields)?;
    if !settled {
        if record.outcome == PrEvidenceOutcome::Requested {
            record.outcome = PrEvidenceOutcome::Unavailable;
        }
        let note = if checked.complete() {
            record.outcome = PrEvidenceOutcome::Filled;
            "The implementer's follow-up filled all required PR evidence.".into()
        } else if record.outcome == PrEvidenceOutcome::Unavailable {
            format!("No successful PR evidence reply. {}", checked.gaps())
        } else {
            format!(
                "PR evidence still missing after the follow-up. {}",
                checked.gaps()
            )
        };
        record_turn(host, task, &record, note)?;
    }
    Ok(checked)
}
