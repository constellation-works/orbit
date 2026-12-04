//! Per-tag instructions: resolving what an activity receives for its task's
//! tags, and what an owner captures for a claimed leaf.
//!
//! The text has exactly two sources: Orbit's shipped defaults and repository
//! files read from a commit, as `[workflow.tag_instructions]` maps them. The
//! commit is the delivery's base, never its worktree, so a delivery cannot
//! change the instructions it runs under, and nothing on the task (its
//! description, comments or tags) supplies text. A tag only selects.

use orbit_common::OrbitError;
use orbit_config::TagInstructionSetting;
use orbit_store::contract::AdmissionShipContract;
use orbit_types::workflow::{
    CapturedTagInstructions, ExperimentActivityOverlay, MAX_TAG_INSTRUCTION_PROMPT_BYTES,
    PilotNoteAuditRecord, PilotNotesResolution, TAG_INSTRUCTIONS_SCHEMA_VERSION,
    TASK_PILOT_ACTIVITY, TagInstruction, TagInstructionError, TagInstructionRefusal,
    TagInstructionRole, TagInstructionSource, select_tag_instructions,
};
use serde_json::Value;

use crate::OrbitRuntime;
use crate::app::task;
use crate::runtime::run_input::singular_task_id_from_input;

// Compatibility shim: the commit-pinned readers moved to
// `task::base_revision` so task code no longer routes through this module.
// Retire it by re-pointing the remaining importers (experiment overlays)
// at the new home in a follow-up.
pub(crate) use crate::app::task::{commit_at, read_blob_at};

/// Orbit's shipped tag instructions: the tag (normalized), the role it
/// addresses and its text. A `[workflow.tag_instructions]` file for the same
/// tag and role replaces one, and `false` there disables it. Embedded, not
/// seeded, so every host of one Orbit version ships the same text. Private to
/// this module, beside the only resolver and capture that read it.
const DEFAULT_TAG_INSTRUCTIONS: &[(&str, TagInstructionRole, &str)] = &[
    (
        "no-diff-expected",
        TagInstructionRole::Implement,
        include_str!("../../assets/tag_instructions/no-diff-expected/implement.md"),
    ),
    (
        "skip-validation",
        TagInstructionRole::Implement,
        include_str!("../../assets/tag_instructions/skip-validation/implement.md"),
    ),
    (
        "ui",
        TagInstructionRole::Implement,
        include_str!("../../assets/tag_instructions/ui/implement.md"),
    ),
    (
        "ui",
        TagInstructionRole::Review,
        include_str!("../../assets/tag_instructions/ui/review.md"),
    ),
];

/// Most instruction text one claim receipt captures. An entry past it is
/// captured as a refusal, so the leaf refuses a task it applies to rather
/// than running without it.
const MAX_CAPTURED_TAG_INSTRUCTION_BYTES: usize = 64 * 1024;

/// Why an activity's tag instructions could not be resolved.
#[derive(Debug)]
pub(crate) enum TagInstructionFailure {
    /// The task or run record could not be read.
    Store(OrbitError),
    /// A mapped instruction was refused.
    Refused(TagInstructionError),
}

/// What tag-instruction selection needs from experiment overlays [ORB-23019].
///
/// Experiment owns arm capture and overlay policy, and it reads this module's
/// revision helpers back, so a direct call from here would close a cycle.
/// This port is the way in: experiment implements it on
/// [`OrbitRuntime`](crate::OrbitRuntime), so composing the runtime binds it.
/// Selection, default suppression, role filtering and the combined prompt
/// budget stay here. The adapter is bound in `app::port`.
pub(crate) trait TagInstructionExperimentPort {
    /// Live overlays for `activity_name` of `run_id` and the task `input`
    /// names, in assignment order. Implemented by experiment.
    fn tag_instruction_experiment_overlays(
        &self,
        run_id: &str,
        activity_name: &str,
        input: &Value,
    ) -> Result<Vec<ExperimentActivityOverlay>, TagInstructionFailure>;
}

impl OrbitRuntime {
    /// Resolve all mapped `[workflow.pilot_notes.<label>]` files for
    /// `activity_name` at the source revision `input` names.
    ///
    /// Returns `None` for any activity other than `task_pilot` or when no
    /// pilot notes are configured, keeping prompts byte-identical and emitting
    /// no audit event. Never fails the pilot.
    pub(crate) fn pilot_notes_for_activity(
        &self,
        activity_name: &str,
        input: &Value,
    ) -> Option<PilotNotesResolution> {
        if activity_name != TASK_PILOT_ACTIVITY {
            return None;
        }
        let settings = self.pilot_note_settings();
        if settings.is_empty() {
            return None;
        }
        let requested_revision = input
            .get("source_revision")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .or_else(|| {
                input
                    .get("inspection_revision")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
            });
        let revision = match requested_revision {
            Some(rev) => match commit_at(&self.paths().repo_root, rev) {
                Ok(commit) => commit,
                Err(reason) => {
                    let records = settings
                        .entries()
                        .map(|(label, path)| {
                            PilotNoteAuditRecord::disabled(
                                label,
                                path,
                                Some(rev.to_string()),
                                reason.clone(),
                            )
                        })
                        .collect();
                    return Some(PilotNotesResolution {
                        applied: Vec::new(),
                        records,
                    });
                }
            },
            None => {
                let records = settings
                    .entries()
                    .map(|(label, path)| {
                        PilotNoteAuditRecord::disabled(
                            label,
                            path,
                            None,
                            "no source revision is available for this pilot run".to_string(),
                        )
                    })
                    .collect();
                return Some(PilotNotesResolution {
                    applied: Vec::new(),
                    records,
                });
            }
        };

        let mut applied = Vec::new();
        let mut records = Vec::new();
        for (label, path) in settings.entries() {
            match crate::application::pilot_note::resolve_pilot_note_at(
                &self.paths().repo_root,
                &revision,
                label,
                path,
            ) {
                Ok(note) => {
                    records.push(note.audit_record());
                    applied.push(note);
                }
                Err(reason) => {
                    records.push(PilotNoteAuditRecord::disabled(
                        label,
                        path,
                        Some(revision.clone()),
                        reason,
                    ));
                }
            }
        }
        Some(PilotNotesResolution { applied, records })
    }

    /// The tag instructions `activity_name` of `run_id` receives for the task
    /// `input` names, in application order. A claimed leaf answers from its
    /// receipt's capture; every other run resolves this host's mapping, with
    /// workspace files read at the run's base revision.
    pub(crate) fn tag_instructions_for_activity(
        &self,
        run_id: &str,
        activity_name: &str,
        input: &Value,
    ) -> Result<Vec<TagInstruction>, TagInstructionFailure> {
        let Some(role) = TagInstructionRole::for_activity(activity_name) else {
            return Ok(Vec::new());
        };
        let Some(task_id) = singular_task_id_from_input(input) else {
            return Ok(Vec::new());
        };
        let tags = task::get_task(self, task_id)
            .map_err(TagInstructionFailure::Store)?
            .tags;
        let selected = match self.claimed_tag_instructions() {
            Some(captured) => captured.select(&tags, role),
            None => {
                let mut revision = LazyRevision::new(|| task::run_base_revision(self, run_id));
                select_tag_instructions(&tags, role, |tag| {
                    self.resolve_tag_instruction(tag, role, &mut revision)
                })
            }
        }
        .map_err(TagInstructionFailure::Refused)?;
        let overlays = crate::app::port::TagInstructionExperiment(self)
            .tag_instruction_experiment_overlays(run_id, activity_name, input)?;
        with_experiment_instructions(selected, &overlays, role)
    }

    /// Every instruction this host applies, with workspace files read at the
    /// claim's authoritative base: the last-fetched origin ref for PR delivery,
    /// or the local base for local delivery.
    pub(crate) fn captured_tag_instructions(
        &self,
        ship: &AdmissionShipContract,
    ) -> CapturedTagInstructions {
        let mut pairs = DEFAULT_TAG_INSTRUCTIONS
            .iter()
            .map(|(tag, role, _)| ((*tag).to_string(), *role))
            .chain(
                self.tag_instruction_settings()
                    .entries()
                    .map(|(tag, role, _)| (tag.to_string(), role)),
            )
            .collect::<Vec<_>>();
        pairs.sort();
        pairs.dedup();

        let mut revision = LazyRevision::new(|| self.claim_base_revision(ship));
        let mut captured = CapturedTagInstructions {
            schema_version: TAG_INSTRUCTIONS_SCHEMA_VERSION,
            revision: None,
            instructions: Vec::new(),
            refusals: Vec::new(),
        };
        let mut bytes = 0;
        for (tag, role) in pairs {
            match self.resolve_tag_instruction(&tag, role, &mut revision) {
                Ok(Some(instruction))
                    if bytes + instruction.text.len() > MAX_CAPTURED_TAG_INSTRUCTION_BYTES =>
                {
                    captured.refusals.push(TagInstructionRefusal {
                        tag,
                        role,
                        error: format!(
                            "tag_instructions_too_large: the owner's tag instructions exceed the \
                             {MAX_CAPTURED_TAG_INSTRUCTION_BYTES}-byte claim capture limit"
                        ),
                    });
                }
                Ok(Some(instruction)) => {
                    bytes += instruction.text.len();
                    captured.instructions.push(instruction);
                }
                Ok(None) => {}
                Err(error) => captured.refusals.push(TagInstructionRefusal {
                    tag,
                    role,
                    error: error.to_string(),
                }),
            }
        }
        captured.revision = revision.resolved();
        captured
    }

    /// The instruction `tag` (normalized) gives `role` on this host: the
    /// mapped workspace file, nothing when the mapping is `false`, or else
    /// Orbit's shipped default.
    fn resolve_tag_instruction(
        &self,
        tag: &str,
        role: TagInstructionRole,
        revision: &mut LazyRevision<'_>,
    ) -> Result<Option<TagInstruction>, TagInstructionError> {
        match self.tag_instruction_settings().setting(tag, role) {
            Some(TagInstructionSetting::Disabled) => Ok(None),
            Some(TagInstructionSetting::File(path)) => {
                let unreadable = |reason: String| TagInstructionError::Unreadable {
                    tag: tag.to_string(),
                    role: role.as_str(),
                    origin: path.clone(),
                    reason,
                };
                let revision = revision.get().map_err(unreadable)?;
                let bytes = read_blob_at(&self.paths().repo_root, &revision, path)
                    .map_err(|reason| unreadable(format!("at {revision}: {reason}")))?;
                TagInstruction::admit(
                    tag,
                    role,
                    TagInstructionSource::Workspace {
                        path: path.clone(),
                        revision,
                    },
                    path,
                    &bytes,
                )
                .map(Some)
            }
            None => DEFAULT_TAG_INSTRUCTIONS
                .iter()
                .find(|(default_tag, default_role, _)| *default_tag == tag && *default_role == role)
                .map(|(_, _, text)| {
                    TagInstruction::admit(
                        tag,
                        role,
                        TagInstructionSource::Default,
                        &format!("Orbit default {tag}/{}", role.as_str()),
                        text.as_bytes(),
                    )
                })
                .transpose(),
        }
    }

    /// The receipt's capture when this process executes a claimed leaf. A
    /// leaf whose admission is unreadable, or whose older owner captured
    /// nothing, resolves on this replica instead and says so.
    pub(crate) fn claimed_tag_instructions(&self) -> Option<CapturedTagInstructions> {
        if !self.role().is_worker() {
            return None;
        }
        let captured = crate::app::run::current_claimed_leaf(self).map(|leaf| {
            leaf.admission
                .receipt
                .and_then(|receipt| receipt.tag_instructions)
        });
        match captured {
            Ok(Some(captured)) => Some(captured),
            missing => {
                let reason = match missing {
                    Err(error) => format!("its admission could not be read: {error}"),
                    _ => "its admission captured none (an older owner)".to_string(),
                };
                tracing::warn!(
                    "claimed leaf applies this replica's `workflow.tag_instructions` and files, \
                     which may differ from the owner's: {reason}"
                );
                None
            }
        }
    }

    /// Match delivery worktree base spelling and mode without fetching during
    /// admission. An unavailable authoritative ref is a refusal, never another
    /// branch or this checkout's unrelated HEAD.
    pub(crate) fn claim_base_revision(
        &self,
        ship: &AdmissionShipContract,
    ) -> Result<String, String> {
        let base = ship.base_branch.trim();
        let branch = base.strip_prefix("origin/").unwrap_or(base).trim();
        if branch.is_empty() || branch.starts_with('-') {
            return Err(format!("invalid claim base branch: {base}"));
        }
        let reference = match ship.mode.as_str() {
            "pr" => format!("refs/remotes/origin/{branch}"),
            "local" => branch.to_string(),
            mode => return Err(format!("unsupported claim ship mode: {mode}")),
        };
        commit_at(&self.paths().repo_root, &reference)
    }
}

/// A revision looked up at most once, and only when a workspace file needs
/// it, so a task with only default instructions never touches Git.
pub(crate) struct LazyRevision<'a> {
    resolve: Box<dyn FnMut() -> Result<String, String> + 'a>,
    value: Option<Result<String, String>>,
}

impl<'a> LazyRevision<'a> {
    pub(crate) fn new(resolve: impl FnMut() -> Result<String, String> + 'a) -> Self {
        Self {
            resolve: Box::new(resolve),
            value: None,
        }
    }

    pub(crate) fn get(&mut self) -> Result<String, String> {
        if self.value.is_none() {
            self.value = Some((self.resolve)());
        }
        self.value
            .clone()
            .unwrap_or_else(|| Err("no revision".to_string()))
    }

    fn resolved(&self) -> Option<String> {
        self.value.clone().and_then(Result::ok)
    }
}

/// `selected` with live experiment arms applied after it: a suppressing arm
/// removes Orbit's shipped defaults, and each arm's instruction follows every
/// tag instruction. The total still fits the per-prompt cap.
fn with_experiment_instructions(
    mut selected: Vec<TagInstruction>,
    overlays: &[ExperimentActivityOverlay],
    role: TagInstructionRole,
) -> Result<Vec<TagInstruction>, TagInstructionFailure> {
    if overlays
        .iter()
        .any(|overlay| overlay.suppress_default_instructions)
    {
        selected.retain(|instruction| instruction.source != TagInstructionSource::Default);
    }
    selected.extend(
        overlays
            .iter()
            .filter_map(|overlay| overlay.instruction.clone()),
    );
    let bytes = selected
        .iter()
        .map(|instruction| instruction.text.len())
        .sum::<usize>();
    if bytes > MAX_TAG_INSTRUCTION_PROMPT_BYTES {
        return Err(TagInstructionFailure::Refused(
            TagInstructionError::PromptTooLarge {
                role: role.as_str(),
                bytes,
                limit: MAX_TAG_INSTRUCTION_PROMPT_BYTES,
            },
        ));
    }
    Ok(selected)
}
