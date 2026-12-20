//! Live overlays: what a live arm applies to one activity dispatch, and what
//! an owner resolves into a claim so a follower applies the same arm.
//!
//! This module resolves instructions, tools and skill bundles at dispatch; `run_policy`
//! handles crew admission and task-local config. An arm's instruction file joins the
//! tag-instruction section, read at the run's base revision on the owner and at the claim
//! base for a claimed leaf; `false` leaves Orbit's shipped default
//! instructions out. An arm's tool delta is applied after the activity's
//! tool grant. Skill files are read at the same base and carried to the
//! provider's invocation-local discovery root.
//! A shadow experiment applies nothing.

use orbit_common::OrbitError;
use orbit_store::contract::AdmissionShipContract;
use orbit_types::task::Task;
use orbit_types::tool::{AGENT_CONTRACT_TOOLS, is_exact_canonical_tool_name};
use orbit_types::workflow::{
    CapturedExperimentInstruction, CapturedExperiments, ExperimentActivityOverlay, TagInstruction,
    TagInstructionError, TagInstructionRole, TagInstructionSource,
};
use serde_json::Value;

use super::capture::validate_experiment_capture;
use super::definition::{ExperimentOverlay, InstructionOverlay, OverlayRole};
use crate::app::run::current_claimed_leaf;
use crate::app::run::get_job_run_backend;
use crate::app::run::granted_tool_refusal;
use crate::app::task;
use crate::runtime::Base;
use crate::runtime::Host;
use crate::runtime::Run;
use crate::runtime::run_input::singular_task_id_from_input;
use crate::unit::tag_instruction::claim_base_revision;
use crate::unit::tag_instruction::{LazyRevision, TagInstructionFailure, read_blob_at};

/// The experiment mode whose overlays apply.
pub(crate) const LIVE: &str = "live";

/// One role's instruction an arm gives a dispatch.
enum ArmInstruction {
    /// The arm sets nothing for this role.
    None,
    /// `false`: Orbit's shipped default instructions are left out.
    Suppress,
    Text(TagInstruction),
}

struct ArmTreatment {
    instruction: ArmInstruction,
    skills: Vec<orbit_types::workflow::ExperimentSkillBundle>,
}

/// The live arms `activity_name` of `run_id` applies for the task `input`
/// names, in assignment order. A claimed leaf answers only from its
/// receipt's capture and refuses without one; every other run reads the
/// admitted capture and reads arm files at the run's base.
pub(crate) fn experiment_overlays_for_activity(
    rt: &Run,
    run_id: &str,
    activity_name: &str,
    input: &Value,
) -> Result<Vec<ExperimentActivityOverlay>, TagInstructionFailure> {
    let Some(role) = TagInstructionRole::for_activity(activity_name) else {
        return Ok(Vec::new());
    };
    let Some(task_id) = singular_task_id_from_input(input) else {
        return Ok(Vec::new());
    };
    if rt.base().role().is_worker() {
        return claimed_experiment_overlays(rt, task_id, role);
    }
    // A run's admitted capture remains authoritative after lifecycle or
    // operator changes. Legacy invocations without a run capture use the
    // current effective policy, never terminal treatment.
    let run = get_job_run_backend(rt.stored(), run_id).map_err(TagInstructionFailure::Store)?;
    let capture = run
        .as_ref()
        .and_then(|run| run.input.as_ref())
        .and_then(|input| input.get(super::capture::EXPERIMENT_CAPTURE_KEY))
        .cloned()
        .map(serde_json::from_value::<CapturedExperiments>)
        .transpose()
        .map_err(|error| {
            TagInstructionFailure::Store(OrbitError::Store(format!(
                "invalid experiment capture: {error}"
            )))
        })?
        .map(Ok)
        .unwrap_or_else(|| super::capture::existing_task_experiment_capture(rt, task_id))
        .map_err(TagInstructionFailure::Store)?;
    validate_experiment_capture(Some(&capture), task_id).map_err(TagInstructionFailure::Store)?;
    let mut revision = LazyRevision::new(|| task::run_base_revision(rt, run_id));
    let mut overlays = Vec::new();
    for assignment in capture.assignments.into_iter().filter(|entry| entry.live) {
        let arm = assignment.arm.clone();
        let segment = assignment.segment;
        let overlay = parse_overlay(&arm, &assignment.overlay_json)?;
        let instruction = match overlay.instructions.get(&overlay_role(role)) {
            None => ArmInstruction::None,
            Some(InstructionOverlay::Suppress(_)) => ArmInstruction::Suppress,
            Some(InstructionOverlay::File(path)) => ArmInstruction::Text(
                experiment_instruction(
                    rt.base(),
                    &assignment.experiment,
                    &arm,
                    path,
                    role,
                    &mut revision,
                )
                .map_err(TagInstructionFailure::Refused)?,
            ),
        };
        let skills = overlay
            .skills
            .as_ref()
            .filter(|skills| skills.roles.contains(&overlay_role(role)))
            .map(|skills| super::skill::resolve_experiment_skills(rt.base(), skills, &mut revision))
            .transpose()
            .map_err(TagInstructionFailure::Store)?
            .unwrap_or_default();
        overlays.extend(activity_overlay(
            &assignment.experiment,
            &arm,
            segment,
            &overlay,
            role,
            ArmTreatment {
                instruction,
                skills,
            },
        ));
    }
    Ok(overlays)
}

/// The live arms a claimed leaf applies, from the owner's capture alone.
fn claimed_experiment_overlays(
    rt: &Run,
    task_id: &str,
    role: TagInstructionRole,
) -> Result<Vec<ExperimentActivityOverlay>, TagInstructionFailure> {
    let refused = |detail: String| {
        TagInstructionFailure::Refused(TagInstructionError::Capture(format!(
            "claimed leaf experiment capture refused: {detail}"
        )))
    };
    let capture = current_claimed_leaf(rt)
        .map_err(TagInstructionFailure::Store)?
        .admission
        .receipt
        .and_then(|receipt| receipt.experiments);
    validate_experiment_capture(capture.as_ref(), task_id)
        .map_err(|error| refused(error.to_string()))?;
    let mut overlays = Vec::new();
    for entry in capture
        .iter()
        .flat_map(|capture| &capture.assignments)
        .filter(|entry| entry.live)
    {
        let overlay = parse_overlay(&entry.arm, &entry.overlay_json)?;
        let instruction = match overlay.instructions.get(&overlay_role(role)) {
            None => ArmInstruction::None,
            Some(InstructionOverlay::Suppress(_)) => ArmInstruction::Suppress,
            Some(InstructionOverlay::File(_)) => {
                let captured = entry
                    .instructions
                    .iter()
                    .find(|captured| captured.role == role)
                    .ok_or_else(|| {
                        refused(format!(
                            "experiment `{}` arm `{}` has no {} instruction",
                            entry.experiment,
                            entry.arm,
                            role.as_str()
                        ))
                    })?;
                if let Some(refusal) = &captured.refusal {
                    return Err(TagInstructionFailure::Refused(
                        TagInstructionError::Capture(refusal.clone()),
                    ));
                }
                ArmInstruction::Text(captured.instruction.clone().ok_or_else(|| {
                    refused(format!(
                        "experiment `{}` arm `{}` captured no {} text",
                        entry.experiment,
                        entry.arm,
                        role.as_str()
                    ))
                })?)
            }
        };
        let mut skills = Vec::new();
        if let Some(selected) = overlay
            .skills
            .as_ref()
            .filter(|skills| skills.roles.contains(&overlay_role(role)))
        {
            for (name, path) in &selected.replace {
                let bundle = entry
                    .skills
                    .iter()
                    .find(|bundle| &bundle.name == name && &bundle.path == path)
                    .ok_or_else(|| {
                        refused(format!(
                            "skill `{name}` bundle `{path}` is missing from the owner capture"
                        ))
                    })?;
                skills.push(bundle.clone());
            }
        }
        overlays.extend(activity_overlay(
            &entry.experiment,
            &entry.arm,
            entry.segment,
            &overlay,
            role,
            ArmTreatment {
                instruction,
                skills,
            },
        ));
    }
    Ok(overlays)
}

/// The owner's capture for a claim of `task`: its assignments, with each
/// live arm's instruction files read at the claim's base. A file that
/// cannot be admitted is captured as a refusal, so the leaf refuses the
/// role it applies to rather than running without it.
pub(super) fn capture_claimed_task_experiments(
    rt: &Host,
    task: &Task,
    ship: &AdmissionShipContract,
) -> Result<CapturedExperiments, OrbitError> {
    let mut capture = super::capture::capture_task_experiments(rt, task)?;
    let mut revision = LazyRevision::new(|| claim_base_revision(rt.base(), ship));
    for entry in &mut capture.assignments {
        let overlay = ExperimentOverlay::parse(
            &entry.arm,
            serde_json::from_str(&entry.overlay_json).map_err(|error| {
                OrbitError::Store(format!("invalid experiment overlay: {error}"))
            })?,
        )?;
        if !entry.live {
            continue;
        }
        for (role, instruction) in &overlay.instructions {
            let InstructionOverlay::File(path) = instruction else {
                continue;
            };
            let role = instruction_role(*role);
            let resolved = experiment_instruction(
                rt.base(),
                &entry.experiment,
                &entry.arm,
                path,
                role,
                &mut revision,
            );
            entry.instructions.push(CapturedExperimentInstruction {
                role,
                refusal: resolved.as_ref().err().map(ToString::to_string),
                instruction: resolved.ok(),
            });
        }
        if let Some(skills) = &overlay.skills {
            entry.skills =
                super::skill::resolve_experiment_skills(rt.base(), skills, &mut revision)?;
        }
    }
    validate_experiment_capture(Some(&capture), &task.id)?;
    Ok(capture)
}

/// Refuse an experiment whose live surfaces cannot apply: an instruction
/// file missing or inadmissible at the workspace's current base, an added
/// tool a task requirement could not name, or a removed tool that is
/// unknown or that the agent activity contract requires.
pub(crate) fn validate_experiment_overlays(
    rt: &Host,
    name: &str,
    arms: &[(String, ExperimentOverlay)],
) -> Result<(), OrbitError> {
    let refuse = |detail: String| {
        OrbitError::InvalidInput(format!("experiment `{name}` cannot start: {detail}"))
    };
    let mut revision = LazyRevision::new(|| current_base_revision(rt.base()));
    for (arm, overlay) in arms {
        if let Some(skills) = &overlay.skills {
            super::skill::resolve_experiment_skills(rt.base(), skills, &mut revision)
                .map_err(|error| refuse(format!("arm `{arm}`: {error}")))?;
            super::skill::validate_experiment_skill_providers(rt, overlay)
                .map_err(|error| refuse(format!("arm `{arm}`: {error}")))?;
        }
        for (role, instruction) in &overlay.instructions {
            if let InstructionOverlay::File(path) = instruction {
                experiment_instruction(
                    rt.base(),
                    name,
                    arm,
                    path,
                    instruction_role(*role),
                    &mut revision,
                )
                .map_err(|error| refuse(format!("arm `{arm}`: {error}")))?;
            }
        }
        let Some(tools) = &overlay.tools else {
            continue;
        };
        for tool in &tools.add {
            // A run-bound tool is registered and active, so
            // `granted_tool_refusal` admits it; only the managed runs
            // Orbit starts for it may be served it, never an arm's tasks.
            let reason = if rt.tool_registry().is_run_bound(tool) {
                Some("it is served only to the runs Orbit starts for it".to_string())
            } else {
                granted_tool_refusal(rt, tool)?
            };
            if let Some(reason) = reason {
                return Err(refuse(format!("arm `{arm}` adds tool `{tool}`: {reason}")));
            }
        }
        for tool in &tools.remove {
            let reason = if AGENT_CONTRACT_TOOLS.contains(&tool.as_str()) {
                Some("the agent activity contract requires it")
            } else if !is_exact_canonical_tool_name(tool) {
                Some("malformed canonical tool name")
            } else if !rt.tool_registry().has(tool) {
                Some("unknown registered tool")
            } else if !rt.tool_registry().is_active(tool) {
                Some("tool is not agent-facing")
            } else {
                None
            };
            if let Some(reason) = reason {
                return Err(refuse(format!(
                    "arm `{arm}` removes tool `{tool}`: {reason}"
                )));
            }
        }
    }
    Ok(())
}

/// An arm's instruction file for `role`, read at `revision` and admitted
/// under the tag-instruction rules.
fn experiment_instruction(
    rt: &Base,
    experiment: &str,
    arm: &str,
    path: &str,
    role: TagInstructionRole,
    revision: &mut LazyRevision<'_>,
) -> Result<TagInstruction, TagInstructionError> {
    let unreadable = |reason: String| TagInstructionError::Unreadable {
        tag: experiment.to_string(),
        role: role.as_str(),
        origin: path.to_string(),
        reason,
    };
    let revision = revision.get().map_err(unreadable)?;
    let bytes = read_blob_at(&rt.paths().repo_root, &revision, path)
        .map_err(|reason| unreadable(format!("at {revision}: {reason}")))?;
    TagInstruction::admit(
        experiment,
        role,
        TagInstructionSource::Experiment {
            experiment: experiment.to_string(),
            arm: arm.to_string(),
            path: path.to_string(),
            revision,
        },
        path,
        &bytes,
    )
}

/// The workspace's current base: its base branch as last fetched from
/// `origin`, else the local branch, else this checkout's `HEAD`.
fn current_base_revision(rt: &Base) -> Result<String, String> {
    task::workspace_base_revision(rt)
}

/// What `overlay` gives a dispatch in `role`, or `None` when it changes
/// nothing there. Tools apply only to the roles their entry names.
fn activity_overlay(
    experiment: &str,
    arm: &str,
    segment: u32,
    overlay: &ExperimentOverlay,
    role: TagInstructionRole,
    treatment: ArmTreatment,
) -> Option<ExperimentActivityOverlay> {
    let ArmTreatment {
        instruction,
        skills,
    } = treatment;
    let tools = overlay
        .tools
        .as_ref()
        .filter(|tools| tools.roles.contains(&overlay_role(role)));
    let (instruction, suppress_default_instructions) = match instruction {
        ArmInstruction::None => (None, false),
        ArmInstruction::Suppress => (None, true),
        ArmInstruction::Text(text) => (Some(text), false),
    };
    if instruction.is_none()
        && !suppress_default_instructions
        && tools.is_none()
        && skills.is_empty()
    {
        return None;
    }
    Some(ExperimentActivityOverlay {
        experiment: experiment.to_string(),
        arm: arm.to_string(),
        segment,
        role,
        instruction,
        suppress_default_instructions,
        tools_add: tools.map(|tools| tools.add.clone()).unwrap_or_default(),
        tools_remove: tools.map(|tools| tools.remove.clone()).unwrap_or_default(),
        skills,
    })
}

fn parse_overlay(arm: &str, json: &str) -> Result<ExperimentOverlay, TagInstructionFailure> {
    serde_json::from_str(json)
        .map_err(|error| OrbitError::Store(format!("invalid experiment overlay: {error}")))
        .and_then(|value| ExperimentOverlay::parse(arm, value))
        .map_err(TagInstructionFailure::Store)
}

fn overlay_role(role: TagInstructionRole) -> OverlayRole {
    match role {
        TagInstructionRole::Implement => OverlayRole::Implement,
        TagInstructionRole::Review => OverlayRole::Review,
        TagInstructionRole::Recovery => OverlayRole::Recovery,
    }
}

pub(super) fn instruction_role(role: OverlayRole) -> TagInstructionRole {
    match role {
        OverlayRole::Implement => TagInstructionRole::Implement,
        OverlayRole::Review => TagInstructionRole::Review,
        OverlayRole::Recovery => TagInstructionRole::Recovery,
    }
}
