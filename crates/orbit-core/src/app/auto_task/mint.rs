//! Shared manual mint admission and surface receipt projections.
//!
//! Manual mint always delegates task creation to [`super::crud::auto_task_mint`]
//! (unconditional, cursor-neutral, serialized under the cursor lock). This
//! module owns the unconditional-mint acknowledgement check and the per-surface
//! receipt projections, so CLI, plain MCP, acknowledged MCP and HTTP share one
//! rule and one projection table.

use orbit_common::OrbitError;
use serde_json::{Value, json};
use thiserror::Error;

use crate::{Core, Task};

/// Explanation returned when the dashboard panel or HTTP refusal describes
/// unconditional manual mint.
pub const UNCONDITIONAL_MINT_WARNING: &str = "Manual mint ignores this definition's schedule, \
enabled flag, and scheduler dedupe policy. It does not read or write the host-local cursor.";

/// Whether manual mint requires an explicit unconditional acknowledgement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AutoTaskMintAdmission {
    /// CLI and plain MCP: mint directly without requiring acknowledgement.
    Unconditional,
    /// Guarded MCP and HTTP: require `acknowledged == true` before minting.
    Acknowledged(bool),
}

/// What one completed manual mint created.
#[derive(Debug, Clone)]
pub struct AutoTaskMintReport {
    /// The definition name that minted the task.
    pub name: String,
    /// The created task.
    pub task: Task,
}

/// Success-receipt contracts over the same completed manual mint.
#[derive(Debug, Clone, Copy)]
pub enum AutoTaskMintProfile<'a> {
    /// Complete task document (`serialize_task`), used by CLI and plain MCP.
    Tool,
    /// Guarded operator MCP receipt echoing the requested workspace.
    Acknowledged {
        /// The workspace selector carried by the MCP request.
        workspace: &'a str,
    },
    /// Dashboard HTTP receipt with summary message.
    Http,
}

/// A manual mint refused before any task was created, stated structurally so
/// each surface maps the variant to its own contract rather than parsing text.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AutoTaskMintRefusal {
    /// An acknowledged mint surface did not confirm that schedule, `enabled`
    /// and dedupe are ignored.
    #[error("mint requires acknowledgement that schedule, enabled and dedupe are ignored")]
    UnconditionalNotAcknowledged,
}

impl AutoTaskMintRefusal {
    /// The refusal text reported on untyped tool surfaces.
    pub fn message(&self) -> &'static str {
        match self {
            Self::UnconditionalNotAcknowledged => {
                "mint requires acknowledgement that schedule, enabled and dedupe are ignored"
            }
        }
    }
}

impl From<AutoTaskMintRefusal> for OrbitError {
    fn from(refusal: AutoTaskMintRefusal) -> Self {
        OrbitError::InvalidInput(refusal.message().to_string())
    }
}

/// Why a typed manual mint failed: a pre-mint acknowledgement refusal, or any
/// other error raised by `crud::auto_task_mint`.
#[derive(Debug, Error)]
pub enum AutoTaskMintError {
    /// The mint was refused before any task was created.
    #[error(transparent)]
    Refusal(#[from] AutoTaskMintRefusal),
    /// Any other failure; carries the error the untyped entry point reports.
    #[error(transparent)]
    Other(#[from] OrbitError),
}

impl From<AutoTaskMintError> for OrbitError {
    fn from(error: AutoTaskMintError) -> Self {
        match error {
            AutoTaskMintError::Refusal(refusal) => refusal.into(),
            AutoTaskMintError::Other(error) => error,
        }
    }
}

/// Check whether a guarded manual mint request acknowledged unconditional
/// minting. The HTTP surface runs this before dashboard authorization, so an
/// unacknowledged request is refused the same way for every caller.
pub fn validate_mint_acknowledgement(acknowledged: bool) -> Result<(), AutoTaskMintRefusal> {
    if acknowledged {
        return Ok(());
    }
    Err(AutoTaskMintRefusal::UnconditionalNotAcknowledged)
}

/// Mint one task from `name` on demand under `admission`.
///
/// Refuses with [`AutoTaskMintRefusal::UnconditionalNotAcknowledged`] before
/// touching the store when `admission` requires acknowledgement and did not
/// receive `true`. Otherwise delegates to [`super::crud::auto_task_mint`].
/// Only the auto-task app's `exec` flows call this; surfaces mint through
/// [`super::Command`].
pub(super) fn auto_task_mint_command(
    core: &Core,
    name: &str,
    admission: AutoTaskMintAdmission,
) -> Result<AutoTaskMintReport, AutoTaskMintError> {
    // Keep the checkout-role refusal ahead of acknowledgement on replicas so
    // the caller gets the owner-machine guidance before any mint-specific prompt.
    if core.runtime().base().role().is_replica() {
        core.runtime()
            .stored()
            .ensure_coordination_task_write_permitted()?;
    }
    if let AutoTaskMintAdmission::Acknowledged(acknowledged) = admission {
        validate_mint_acknowledgement(acknowledged)?;
    }
    let task = super::crud::auto_task_mint(core.runtime(), name)?;
    Ok(AutoTaskMintReport {
        name: name.to_string(),
        task,
    })
}

/// Project a completed manual mint under the caller's surface profile.
pub fn project_auto_task_mint_receipt(
    core: &Core,
    report: &AutoTaskMintReport,
    profile: AutoTaskMintProfile<'_>,
) -> Result<Value, OrbitError> {
    match profile {
        AutoTaskMintProfile::Tool => crate::app::task::serialize_task(core.runtime(), &report.task),
        AutoTaskMintProfile::Acknowledged { workspace } => Ok(json!({
            "task_id": report.task.id,
            "schema_version": 1,
            "workspace": workspace,
            "action": "mint",
            "kind": "auto_task",
            "name": report.name,
        })),
        AutoTaskMintProfile::Http => Ok(json!({
            "name": report.name,
            "task_id": report.task.id,
            "status": report.task.status,
            "message": format!("Minted {} ({})", report.task.id, report.task.status),
        })),
    }
}
