//! The time limit a granted script runs with.

use orbit_types::workflow::activity_job::ScriptGrantLimits;

#[test]
fn a_script_never_runs_past_its_grant_or_the_built_in_limit() {
    let granted = |seconds| ScriptGrantLimits {
        timeout_max_seconds: seconds,
        ..ScriptGrantLimits::default()
    };
    // A grant that records more than the built-in limit still stops there.
    assert_eq!(granted(7200).effective_timeout_seconds(7200), 3600);
    assert_eq!(granted(7200).effective_timeout_seconds(60), 60);
    assert_eq!(granted(120).effective_timeout_seconds(7200), 120);
    assert_eq!(granted(7200).effective_timeout_seconds(0), 1);
}
