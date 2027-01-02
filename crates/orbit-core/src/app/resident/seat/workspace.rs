//! Which workspace a seat belongs to: seat names, aliases and host ownership.

use orbit_common::OrbitError;
use orbit_config::{ResidentSeatSettings, parse_resident_shift_start};
use orbit_registry::workspace_registry::{
    find_checkout_by_id, find_workspace, find_workspace_by_id, load_registry_from_read_only,
    registry_path_for,
};
use orbit_types::workspace::WorkspaceCheckoutRole;
use std::collections::{BTreeMap, BTreeSet};

use super::RESIDENT_SEATS_KEY;
use super::model::ConfiguredSeat;
use crate::runtime::workspace::catalog::WorkspaceScope;
use crate::runtime::{Base, Stored};

/// Verify every workspace key in `seats` is owned by this host.
pub(crate) fn validate_owned_seats(
    rt: &Stored,
    seats: &BTreeMap<String, String>,
) -> Result<(), OrbitError> {
    for seat in seats.keys() {
        if !workspace_is_owned(rt, seat)? {
            return Err(OrbitError::InvalidInput(format!(
                "{RESIDENT_SEATS_KEY}: workspace `{seat}` is not owned by this host"
            )));
        }
    }
    Ok(())
}

/// Whether `seat` names a workspace owned by this host (not a replica,
/// not checkoutless, not unknown).
pub(super) fn workspace_is_owned(rt: &Stored, seat: &str) -> Result<bool, OrbitError> {
    let seat = seat.trim();
    if seat.is_empty() {
        return Ok(false);
    }
    let registry_path = registry_path_for(&rt.base().global_root());
    if registry_path.exists() {
        let loaded = load_registry_from_read_only(&registry_path)?;
        if let Some(workspace) = find_workspace(&loaded.registry, seat)? {
            let owned = find_checkout_by_id(&loaded.registry, &workspace.id)
                .is_some_and(|checkout| checkout.role != Some(WorkspaceCheckoutRole::Replica));
            return Ok(owned);
        }
    }
    if current_workspace_aliases(rt.base()).contains(seat) {
        return Ok(!rt.base().role().is_replica());
    }
    if let Some(catalog) = rt.workspace_catalog()
        && let Ok(targets) =
            catalog.resolve_scope(&WorkspaceScope::Selectors(vec![seat.to_string()]))
        && targets.len() == 1
        && let Ok(opened) = catalog.open_observational(&targets[0])
    {
        return Ok(!opened.base().role().is_replica());
    }
    Ok(false)
}

/// The configured seat belonging to this runtime's workspace, if any.
pub(super) fn seat_for_workspace(
    rt: &Base,
    settings: &ResidentSeatSettings,
) -> Result<Option<ConfiguredSeat>, OrbitError> {
    if settings.seats.is_empty() {
        return Ok(None);
    }
    let (base_hour, base_minute) = parse_resident_shift_start(&settings.shift_start)?;
    let aliases = current_workspace_aliases(rt);
    for (index, (seat, crew)) in settings.seats.iter().enumerate() {
        if aliases.contains(seat.as_str()) {
            let hour = ((usize::from(base_hour) + index) % 24) as u8;
            return Ok(Some(ConfiguredSeat {
                seat: seat.clone(),
                crew: crew.clone(),
                start_hm: (hour, base_minute),
            }));
        }
    }
    Ok(None)
}

/// Refuse a seated mandate outside the seat's own workspace. The seat's
/// name is its workspace, and only that workspace's admission boundary
/// and task store can judge its one live mandate.
pub(in crate::app::resident) fn ensure_seat_is_this_workspace(
    rt: &Base,
    seat: &str,
) -> Result<(), String> {
    let seat = seat.trim();
    if current_workspace_aliases(rt).contains(seat) {
        return Ok(());
    }
    Err(format!(
        "mandate `seat` `{seat}` belongs to workspace `{seat}`; open it there, not in `{}`",
        rt.workspace_label()
    ))
}

fn current_workspace_aliases(rt: &Base) -> BTreeSet<String> {
    let mut aliases = BTreeSet::new();
    let label = rt.workspace_label();
    if !label.is_empty() {
        aliases.insert(label);
    }
    if let Ok(id) = rt.workspace_id() {
        aliases.insert(id.clone());
        let registry_path = registry_path_for(&rt.global_root());
        if registry_path.exists()
            && let Ok(loaded) = load_registry_from_read_only(&registry_path)
            && let Some(workspace) = find_workspace_by_id(&loaded.registry, &id)
        {
            aliases.insert(workspace.name.clone());
        }
    }
    aliases
}
