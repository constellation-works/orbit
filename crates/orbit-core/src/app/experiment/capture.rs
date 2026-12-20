//! Fail-closed experiment captures: the arms a run applies, carried in its
//! input on the owner and in the admission receipt for a claimed leaf.

use orbit_common::OrbitError;
use orbit_types::task::{CrewSource, Task};
use orbit_types::workflow::{CapturedExperiment, CapturedExperiments};
use serde_json::Value;

use super::definition::{ExperimentOverlay, overlay_digest};
use crate::app::run::current_claimed_leaf;
use crate::app::task;
use crate::runtime::Host;
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::run_input::singular_task_id_from_input;
use crate::unit::crew_pool;

const CAPTURE_LIMIT: usize = 256 * 1024;

pub(crate) const EXPERIMENT_CAPTURE_KEY: &str = "experiment_capture";

pub(crate) fn capture_task_experiments(
    rt: &Host,
    task: &Task,
) -> Result<CapturedExperiments, OrbitError> {
    let rows = super::assignment::admit_task_experiments(rt, task)?;
    capture_experiment_assignments(rt.stored(), &task.id, rows)
}

/// Read existing assignments without enrolling during eligibility checks.
pub(crate) fn existing_task_experiment_capture(
    rt: &Run,
    task_id: &str,
) -> Result<CapturedExperiments, OrbitError> {
    if rt.base().role().is_worker() {
        let capture = current_claimed_leaf(rt)?
            .admission
            .receipt
            .and_then(|receipt| receipt.experiments);
        validate_experiment_capture(capture.as_ref(), task_id)?;
        return capture
            .ok_or_else(|| OrbitError::PolicyDenied("missing experiment capture".into()));
    }
    capture_experiment_assignments(
        rt.stored(),
        task_id,
        super::assignment::task_experiments(rt.stored(), task_id)?,
    )
}

fn capture_experiment_assignments(
    rt: &Stored,
    task_id: &str,
    rows: Vec<orbit_store::contract::ExperimentAssignment>,
) -> Result<CapturedExperiments, OrbitError> {
    let task = task::get_task(rt, task_id)?;
    let explicit = crew_pool::task_crew_source(rt, &task)? == Some(CrewSource::Explicit);
    let explicit_at = if explicit {
        task::get_task_history(rt, task_id)?
            .into_iter()
            .filter(|entry| entry.event == "crew_assigned")
            .map(|entry| entry.at)
            .max()
    } else {
        None
    };
    let mut assignments = Vec::new();
    for row in rows {
        let Some(arm_name) = row.arm else {
            continue;
        };
        let record = rt
            .sqlite_store()?
            .read()?
            .experiment()
            .get(&rt.base().workspace_id()?, &row.experiment)?
            .ok_or_else(|| OrbitError::Store("assigned experiment is missing".into()))?;
        let arm = record
            .arms
            .iter()
            .find(|arm| arm.name == arm_name)
            .ok_or_else(|| OrbitError::Store("assigned experiment arm is missing".into()))?;
        // Enrollment is historical evidence, not perpetual execution
        // authority. Preserve paused/retired behavior, but terminal
        // experiments cannot authorize another delivery. A later audited
        // task pin also supersedes a forced assignment (ties keep force).
        let overlay = ExperimentOverlay::parse(
            &arm_name,
            serde_json::from_str(&arm.overlay_json).map_err(|error| {
                OrbitError::Store(format!("invalid experiment overlay: {error}"))
            })?,
        )?;
        let task_override = explicit
            && overlay.crew.is_some()
            && (!row.forced || explicit_at.is_some_and(|at| at > row.assigned_at));
        assignments.push(CapturedExperiment {
            experiment: row.experiment,
            arm: arm_name,
            segment: row
                .segment
                .ok_or_else(|| OrbitError::Store("assigned segment is missing".into()))?,
            forced: row.forced,
            digest: row
                .digest
                .ok_or_else(|| OrbitError::Store("assigned digest is missing".into()))?,
            overlay_json: arm.overlay_json.clone(),
            live: record.experiment.mode == super::overlay::LIVE
                && !matches!(record.experiment.status.as_str(), "concluded" | "abandoned")
                && !task_override,
            instructions: Vec::new(),
            skills: Vec::new(),
            memory: None,
        });
    }
    let capture = CapturedExperiments {
        task_id: task_id.to_string(),
        assignments,
    };
    validate_experiment_capture(Some(&capture), task_id)?;
    Ok(capture)
}

pub(crate) fn install_experiment_capture(rt: &Run, input: &mut Value) -> Result<(), OrbitError> {
    let Some(task_id) = singular_task_id_from_input(input).map(str::to_owned) else {
        return Ok(());
    };
    // Claimed leaves never consult replica experiments, including on resume.
    let mut capture = if rt.base().role().claimed_task() == Some(task_id.as_str()) {
        let leaf = current_claimed_leaf(rt)?;
        leaf.admission
            .receipt
            .and_then(|receipt| receipt.experiments)
            .ok_or_else(|| {
                OrbitError::PolicyDenied("claimed leaf experiment capture is missing".into())
            })?
    } else {
        capture_task_experiments(rt.host(), &task::get_task(rt.stored(), &task_id)?)?
    };
    // An explicit run crew supersedes a crew-bearing treatment as a
    // whole: never deliver only part of an arm and count it as treated.
    if input
        .get("crew")
        .and_then(Value::as_str)
        .is_some_and(|crew| !crew.trim().is_empty())
    {
        for entry in &mut capture.assignments {
            let overlay: ExperimentOverlay =
                serde_json::from_str(&entry.overlay_json).map_err(|error| {
                    OrbitError::Store(format!("invalid experiment overlay: {error}"))
                })?;
            if overlay.crew.is_some() {
                entry.live = false;
            }
        }
    }
    input[EXPERIMENT_CAPTURE_KEY] = serde_json::to_value(capture)
        .map_err(|error| OrbitError::Execution(format!("serialize experiment capture: {error}")))?;
    Ok(())
}

/// A missing capture is different from an explicitly empty owner capture.
/// Validate at claimed-leaf authorization, before any dispatch can read config.
pub(crate) fn validate_experiment_capture(
    capture: Option<&CapturedExperiments>,
    task: &str,
) -> Result<(), OrbitError> {
    let refused = |detail: &str| {
        OrbitError::PolicyDenied(format!("claimed leaf experiment capture refused: {detail}"))
    };
    let capture =
        capture.ok_or_else(|| refused("missing owner capture; no replica fallback is allowed"))?;
    if capture.task_id != task {
        return Err(refused("task identity mismatch"));
    }
    let bytes = serde_json::to_vec(capture).map_err(|_| refused("unreadable capture"))?;
    if bytes.len() > CAPTURE_LIMIT {
        return Err(refused("capture exceeds 256 KiB limit"));
    }
    let mut seen = std::collections::BTreeSet::new();
    for entry in &capture.assignments {
        if entry.experiment.is_empty()
            || entry.arm.is_empty()
            || entry.segment == 0
            || !seen.insert(&entry.experiment)
        {
            return Err(refused("invalid or duplicate assignment"));
        }
        let overlay = ExperimentOverlay::parse(
            &entry.arm,
            serde_json::from_str(&entry.overlay_json).map_err(|_| refused("unreadable overlay"))?,
        )
        .map_err(|_| refused("invalid overlay"))?;
        // Older shadow experiments could observe keys that were not live
        // surfaces. They still apply nothing; enforce typed values only when
        // the captured arm can actually change a run.
        if entry.live
            && let Some(config) = &overlay.config
        {
            for (key, value) in &config.values {
                orbit_config::ExperimentConfigKey::from_config_key(key)?
                    .validate_experiment_value(value)?;
            }
        }
        if overlay.canonical_json()? != entry.overlay_json
            || overlay_digest(&entry.overlay_json) != entry.digest
        {
            return Err(refused("overlay digest mismatch"));
        }
        let mut names = std::collections::BTreeSet::new();
        for bundle in &entry.skills {
            bundle.verify().map_err(|reason| refused(&reason))?;
            super::skill::validate_skill_manifest(bundle).map_err(|reason| refused(&reason))?;
            if !names.insert(&bundle.name)
                || !entry.live
                || overlay
                    .skills
                    .as_ref()
                    .and_then(|skills| skills.replace.get(&bundle.name))
                    != Some(&bundle.path)
            {
                return Err(refused("unexpected or duplicate skill bundle"));
            }
        }
    }
    Ok(())
}
