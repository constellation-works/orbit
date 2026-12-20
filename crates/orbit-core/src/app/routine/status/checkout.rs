use super::*;
use crate::app::resident::RESIDENT_CYCLE_ROUTINE_TARGET;
use crate::app::routine::RoutineEnabledOutcome;
use crate::app::routine::toggle::toggle_enabled;
use crate::runtime::Run;

/// A selected checkout is the entire discovery scope: never another store by
/// cwd, never a client-supplied path.
pub(crate) struct SelectedCheckout<'a>(pub(crate) &'a Run);

/// Find the selected checkout's disabled cycle definition without building a
/// full status report. Discovery uses the same role and loader as the report.
impl SelectedCheckout<'_> {
    pub(crate) fn disabled_cycle_routine_name(&self) -> Option<String> {
        let runtime = self.0;
        let discovered = self
            .discover_workspaces(&runtime.base().global_root())
            .ok()?;
        let host = collect_host_routines(&discovered);
        first_disabled_cycle_name(&host.collection.routines, &runtime.base().paths().orbit_dir)
    }
}

impl RoutineWorkspaceProvider for SelectedCheckout<'_> {
    fn discover_workspaces(&self, _: &Path) -> Result<DiscoveredWorkspaces, OrbitError> {
        let runtime = self.0;
        let workspace = Workspace {
            id: runtime.base().workspace_id()?,
            name: runtime.base().workspace_label(),
            retired_names: Vec::new(),
            owner_machine_id: runtime
                .base()
                .workspace_runtime_binding()
                .and_then(|binding| binding.owner_machine_id.clone()),
            git_remote: None,
            ship_mode: None,
            base_branch: runtime.base().workspace_base_branch().into(),
            status: WorkspaceStatus::Active,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        Ok(DiscoveredWorkspaces::single_checkout(
            workspace,
            runtime.clone(),
        ))
    }
}

/// The name of the first disabled resident-cycle definition in `routines`
/// whose canonical source is the checkout at `orbit_dir`.
fn first_disabled_cycle_name<'a>(
    routines: impl IntoIterator<Item = &'a LoadedRoutine>,
    orbit_dir: &Path,
) -> Option<String> {
    let orbit_dir = std::fs::canonicalize(orbit_dir).ok()?;
    routines
        .into_iter()
        .find(|routine| {
            std::fs::canonicalize(&routine.source_orbit_dir)
                .ok()
                .as_ref()
                == Some(&orbit_dir)
                && routine.definition.target.as_ref_string() == RESIDENT_CYCLE_ROUTINE_TARGET
                && !routine.definition.enabled
        })
        .map(|routine| routine.definition.name.clone())
}

/// Routine status for one selected checkout, with the same replica rule the
/// host sweep applies.
pub(crate) fn checkout_routine_statuses(runtime: &Run) -> Result<RoutineStatusReport, OrbitError> {
    routine_statuses_from_store(
        &runtime.stored().sqlite_store()?,
        &runtime.base().global_root(),
        RoutineMachineIdentity {
            machine_id: runtime
                .stored()
                .automation_machine_identity()
                .unwrap_or("local")
                .into(),
            machine_name: "Selected host".into(),
        },
        &SelectedCheckout(runtime),
        Utc::now(),
    )
}

/// Toggle one routine definition in a selected checkout [ORB-14173].
///
/// An owner checkout keeps the general coordination-write guard. A replica
/// checkout may change only the replica-local definitions it schedules for
/// itself; a definition its owner schedules is refused with the owner named,
/// and a claimed worker never toggles anything.
pub(crate) fn toggle_checkout_routine(
    runtime: &Run,
    name: &str,
    target: &str,
    expected_enabled: bool,
    enabled: bool,
) -> Result<RoutineEnabledOutcome, OrbitError> {
    let report = checkout_edit_report(runtime)?;
    Ok(toggle_enabled(
        runtime.clone(),
        &report,
        name,
        None,
        target,
        expected_enabled,
        enabled,
    )??)
}

/// The routine report a selected-checkout edit selects from, after the role
/// guard: an owner checkout keeps the general coordination-write guard, a
/// replica checkout reaches selection (which refuses owner-only routines),
/// and a claimed worker is refused.
pub(crate) fn checkout_edit_report(runtime: &Run) -> Result<RoutineStatusReport, OrbitError> {
    let replica = runtime.base().role().is_replica();
    if !replica {
        runtime
            .stored()
            .ensure_coordination_task_write_permitted()?;
    }
    checkout_routine_statuses(runtime)
}
