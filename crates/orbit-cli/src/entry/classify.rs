use crate::output::common::timestamp::short_utc;

/// A clock tick refused because a breaking migration cannot run beside the
/// live processes stops routines and worktree GC on this host until they
/// exit. Say so on every refused tick, and keep the run of refusals for
/// `orbit doctor` [ORB-15260].
pub(super) fn report_refused_clock_tick(
    root: &std::path::Path,
    error: &orbit_common::OrbitError,
    env: &orbit_common::Env,
    emit_banner: bool,
) {
    let recorded = orbit_common::fs::generation::process_generation(env).and_then(|digest| {
        orbit_common::fs::generation::record_clock_upgrade_refusal(
            root,
            digest,
            chrono::Utc::now(),
            error,
        )
    });
    let run = match &recorded {
        Ok(hold) => format!(
            "{} tick(s) in a row since {}",
            hold.refused_ticks,
            short_utc(hold.started_at)
        ),
        Err(record_error) => format!("the refusal could not be recorded: {record_error}"),
    };
    tracing::error!(
        target: "orbit.cli.clock",
        error = %error,
        "clock tick refused by upgrade admission"
    );
    if emit_banner {
        eprintln!(
            "clock tick refused by upgrade admission ({run}): scheduled routines and worktree GC \
             are not running on this host until the live Orbit processes named below exit or \
             yield; `orbit doctor` reports this hold"
        );
    }
}
