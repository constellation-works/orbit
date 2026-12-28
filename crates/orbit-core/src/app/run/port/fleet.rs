//! Bounded reads across the workspaces of a single app command.

use crate::Core;
use crate::fan_out::{available_workers, fan_out};
use crate::runtime::Run;

/// Upper bound on the scoped threads one fleet request fans out to.
/// Each workspace read is independent (its own runtime and store), so the
/// aggregate waits for the slowest workspace instead of the sum; the bound
/// keeps a host with many registered workspaces from spawning a thread per
/// workspace per poll. Matches the fleet drains/tasks aggregates.
const MAX_FLEET_READERS: usize = 8;

pub(in crate::app::run) fn read<T: Send>(
    first: &Core,
    others: &[&Core],
    query: impl Fn(&Run) -> Result<T, crate::Error> + Sync,
) -> Vec<Result<T, crate::Error>> {
    let cores = std::iter::once(first)
        .chain(others.iter().copied())
        .collect::<Vec<_>>();
    fan_out(cores.len(), available_workers(MAX_FLEET_READERS), |index| {
        query(cores[index].run()?)
    })
}
