//! The drain reads `orbit run` serves: forecast accuracy, backlog
//! readiness, claim settlements and their hydration.

use chrono::{DateTime, Utc};
use orbit_registry::{MachineIdentityState, inspect_machine_identity};

use crate::OrbitError;
use crate::app::exec::Operation;
use crate::app::run::{Command, WaitingTasks};
use crate::runtime::host_resource::accuracy::{AccuracySelection, ForecastAccuracy};
use crate::unit::distributed::LeafSettlement;
use crate::unit::distributed::{FollowerRunObserver, LeafHydrationReport, LeafHydrationRequest};

/// Read forecast accuracy for a selection.
pub fn accuracy<'a>(
    selection: AccuracySelection,
    at: DateTime<Utc>,
) -> Command<'a, ForecastAccuracy> {
    Command::new(
        Operation::command("run", "profiles")
            .target(Some("host"), Some("resource_profiles".into())),
        move |core| {
            crate::unit::workspace_auto::forecast_accuracy_selected(
                core.runtime().stored(),
                selection,
                at,
            )
        },
    )
}

/// Read claim settlements.
pub fn settlements<'a>(
    since: Option<DateTime<Utc>>,
    reconcile: bool,
) -> Command<'a, Vec<LeafSettlement>> {
    Command::new(
        Operation::command("run", "settlements").target(Some("execution_claim"), None),
        move |core| {
            crate::unit::distributed::leaf_settlements(core.runtime().stored(), since, reconcile)
        },
    )
}

/// Read the backlog admission report and its task statuses.
pub fn readiness<'a>(
    ids: &'a [String],
    concurrency: Option<u32>,
    limit: usize,
    crews: &'a [String],
) -> Command<'a, (serde_json::Value, WaitingTasks)> {
    Command::new(
        Operation::command("run", "readiness")
            .target(Some("workspace"), Some("auto_readiness".into())),
        move |core| {
            let rt = core.runtime();
            let (payload, statuses) =
                crate::unit::workspace_auto::workspace_auto_readiness_with_statuses(
                    rt,
                    ids,
                    concurrency,
                    limit,
                    crews,
                )?;
            Ok((
                payload,
                WaitingTasks {
                    statuses,
                    host_fleet: std::collections::BTreeMap::new(),
                },
            ))
        },
    )
}

/// Hydrate selected settlement evidence through an operator observer.
pub fn hydrate<'a, O: FollowerRunObserver>(
    make_observer: impl FnOnce(
        std::path::PathBuf,
        String,
    ) -> Result<(LeafHydrationRequest, O), OrbitError>
    + 'a,
) -> Command<'a, LeafHydrationReport> {
    Command::new(
        Operation::command("run", "settlements-hydrate")
            .target(Some("execution_claim"), None)
            .require_native_operator(
                "hydrating settlement evidence reads follower run records and requires the \
             operator; an agent or managed scan reads `orbit run settlements --no-reconcile` \
             instead",
            ),
        move |core| {
            let rt = core.runtime();
            let root = rt.base().global_root();
            let caller = match inspect_machine_identity(&root)? {
                MachineIdentityState::Present(identity) => identity.id,
                MachineIdentityState::Absent => {
                    return Err(OrbitError::InvalidInput(
                        "this machine has no [machine] identity yet; run `orbit init` first".into(),
                    ));
                }
            };
            let (request, observer) = make_observer(root, caller)?;
            crate::unit::distributed::hydrate_leaf_run_evidence(rt.stored(), &request, &observer)
        },
    )
}
