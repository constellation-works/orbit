//! The retained drain entry points that admit workspace delivery work
//! [ORB-12500]. Job submission names the one it serves, and the distributed
//! drain decides admission for it.

/// A retained entry point that admits workspace delivery work [ORB-12500].
///
/// Every one of these existed before the distributed drain and keeps its own
/// surface, schedule and enablement. What they no longer keep is a private
/// idea of what the host is already doing: they all ask
/// [`drain_entry_admission`](crate::unit::distributed::drain_entry_admission)
/// to apply destination authority, live task claims, shutdown warnings and
/// resource-pressure rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrainEntryPoint {
    /// `orbit run auto`.
    OwnerDrain,
    /// `orbit run ship`, `orbit.workflow.ship`, and the dashboard endpoint —
    /// the explicit shipment surfaces, with or without named tasks.
    ExplicitShip,
    /// Whole-run replay from the CLI or dashboard.
    Replay,
}

impl DrainEntryPoint {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            DrainEntryPoint::OwnerDrain => "orbit.workflow.auto",
            DrainEntryPoint::ExplicitShip => "orbit.workflow.ship",
            DrainEntryPoint::Replay => "orbit.job.replay",
        }
    }
}
