//! Setting up a mandate in one action: the `resident`-tagged assignment and
//! its `resident/mandate.json` artifact.
//!
//! The terminal path is `orbit task add --tag resident` followed by
//! `orbit task artifact put … --path resident/mandate.json`. An in-process
//! surface (the dashboard) cannot hand a file to the artifact tool, so it
//! comes here instead: the draft is judged first by
//! [`super::read::check_resident_mandate`], the rule every mandate read
//! applies, and nothing is written when it fails. The authority starts
//! empty; widening stays on `orbit.resident.grant`. The assignment leaves
//! here `in-progress`, as an attached mandate leaves the terminal path.

use orbit_common::OrbitError;
use orbit_types::task::{TaskArtifact, TaskComplexity, TaskOrigin};
use orbit_types::workflow::{RESIDENT_MANDATE_ARTIFACT, RESIDENT_TAG};
use serde_json::{Value, json};

use crate::app::task;
use crate::app::task::{TaskAddParams, TaskRecordUpdateParams, TaskRecords};
use crate::runtime::Run;

/// One mandate to set up.
#[derive(Debug, Clone)]
pub struct ResidentMandateCreateParams {
    /// The assignment task's title.
    pub title: String,
    /// The assignment's narrative; the mandate's `goal` stays one line.
    pub description: String,
    /// The assignment's assessed complexity.
    pub complexity: TaskComplexity,
    /// The `resident.mandate/v1` document, as the artifact will hold it.
    pub mandate: Value,
}

/// Create a mandate's assignment and attach its artifact. A draft the
/// mandate rules refuse fails with their message and writes nothing.
/// Returns `{task_id, status, mandate, cycle_routine_disabled,
/// cycle_routine_name}`, plus a `warning` naming the disabled cycle
/// routine when this workspace's routine is disabled.
pub fn create_resident_mandate(
    rt: &Run,
    params: ResidentMandateCreateParams,
) -> Result<Value, OrbitError> {
    rt.stored().ensure_coordination_task_write_permitted()?;
    let bytes = serde_json::to_vec(&params.mandate)
        .map_err(|error| OrbitError::InvalidInput(format!("mandate: {error}")))?;
    let mandate = super::read::check_resident_mandate(rt.host(), &bytes)?
        .map_err(OrbitError::InvalidInput)?;
    params.complexity.require_assessed()?;
    let content = serde_json::to_vec_pretty(&mandate)
        .map_err(|error| OrbitError::Execution(format!("serialize mandate: {error}")))?;
    // A seat's one-live-mandate check and the publication it guards share
    // one admission boundary with the shift keeper, so neither can slip a
    // second live mandate in between.
    // Add the assignment, attach its mandate and activate it.
    let publish = || -> Result<_, OrbitError> {
        let task = task::add_task(
            rt,
            TaskAddParams {
                title: params.title,
                description: params.description,
                acceptance_criteria: mandate.exit_criteria.clone(),
                tags: vec![RESIDENT_TAG.to_string()],
                complexity: params.complexity,
                crew: Some(mandate.crew.clone()),
                origin: Some(TaskOrigin::OperatorRequest),
                ..TaskAddParams::default()
            },
        )?;
        let actor = rt.base().actor().resolve_write_label(None, None)?;
        rt.stored().stores()
            .task_records()
            .update(
                &task.id,
                TaskRecordUpdateParams {
                    actor,
                    upsert_artifacts: vec![TaskArtifact {
                        path: RESIDENT_MANDATE_ARTIFACT.to_string(),
                        content,
                        media_type: "application/json".to_string(),
                        created_by: None,
                    }],
                    ..Default::default()
                },
            )
            .map_err(|error| {
                OrbitError::Execution(format!(
                    "task {} was created but {RESIDENT_MANDATE_ARTIFACT} was not attached: {error}; attach it with `orbit task artifact put`",
                    task.id
                ))
            })?;
        let (activated, attachment) =
            super::assignment::finish_resident_mandate_attachment(rt, &task.id);
        Ok((task, activated, attachment))
    };
    let (task, activated, attachment) = if let Some(seat) = mandate.seat.as_deref() {
        super::seat::SeatStateStore(rt.base()).hold_seat_admission(|| {
            super::seat::ResidentSeats(rt).ensure_seat_available(seat, None)?;
            publish()
        })?
    } else {
        publish()?
    };
    let status = activated.map_or(task.status, |task| task.status);
    let mut result = json!({"task_id": task.id, "status": status, "mandate": mandate});
    attachment
        .insert_cycle_routine_fields(&mut result, format_args!("Created mandate {}", task.id));
    Ok(result)
}

/// The dashboard's create write for a test, titled and described fixedly.
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub fn create_resident_mandate_for_test(
    core: &crate::Core,
    mandate: Value,
) -> Result<Value, OrbitError> {
    create_resident_mandate(
        core.run()?,
        ResidentMandateCreateParams {
            title: "Dashboard resident".to_string(),
            description: String::new(),
            complexity: TaskComplexity::Medium,
            mandate,
        },
    )
}
