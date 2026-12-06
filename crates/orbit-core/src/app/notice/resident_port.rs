//! The resident reads notice needs, owned here and implemented by `resident`.

use orbit_common::OrbitError;

/// What notice reads of a resident mandate. `app::port` binds it to the
/// resident app, which owns the mandate and its control record.
pub(crate) trait NoticeResidentPort {
    /// The mandate's heartbeat in minutes, or `None` when the mandate
    /// cannot be read.
    fn heartbeat_minutes(&self, task_id: &str) -> Option<u32>;

    /// Whether manager control leaves the mandate free to cycle: `false`
    /// once it is paused, taken over or stopped.
    fn control_permits_cycling(&self, task_id: &str) -> Result<bool, OrbitError>;
}
