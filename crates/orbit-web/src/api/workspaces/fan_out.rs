//! Bounded parallel reads across every registered workspace.

/// Run one app query for the opened workspaces, keeping each open or read
/// failure in that workspace's original slot.
pub(in crate::api) fn read_opened<T>(
    opened: Vec<Result<std::sync::Arc<orbit_core::Core>, String>>,
    query: impl FnOnce(
        &orbit_core::Core,
        &[&orbit_core::Core],
    )
        -> Result<Vec<Result<T, orbit_common::OrbitError>>, orbit_common::OrbitError>,
) -> Result<Vec<Result<T, String>>, orbit_common::OrbitError> {
    let cores: Vec<_> = opened
        .iter()
        .filter_map(|entry| entry.as_ref().ok().map(AsRef::as_ref))
        .collect();
    let mut results = match cores.split_first() {
        Some((first, others)) => query(first, others)?,
        None => Vec::new(),
    }
    .into_iter();
    opened
        .into_iter()
        .map(|entry| match entry {
            Err(error) => Ok(Err(crate::file_limit::plain(error))),
            Ok(_) => results
                .next()
                .map(|value| value.map_err(|error| crate::file_limit::plain(error.to_string())))
                .ok_or_else(|| {
                    orbit_common::OrbitError::Execution("missing workspace query result".into())
                }),
        })
        .collect()
}
