use orbit_common::OrbitError;
use std::time::Instant;

use crate::app::workspace::replica_report::{
    ReadinessState, probe_doctor_row, probe_owner_probe_row_with_deadline, probe_providers_row,
};

#[test]
fn providers_row_skips_when_provider_auth_is_empty() {
    let probe = |check: &str| (check == "provider-auth").then(Vec::new);
    let row = probe_providers_row(&probe);
    assert_eq!(row.name, "providers");
    assert_eq!(row.state, ReadinessState::Skipped);
    assert_eq!(row.checks, vec!["provider-auth"]);
    assert!(row.fix.is_none());
    assert!(row.message.contains("provider-auth"), "{}", row.message);
    assert!(
        row.message.contains("no provider account is excluded"),
        "{}",
        row.message
    );
}

#[test]
fn doctor_row_skips_without_provider_auth_prose_when_empty() {
    let probe = |check: &str| (check == "forge-remote").then(Vec::new);
    let row = probe_doctor_row("forge", &["forge-remote"], &probe);
    assert_eq!(row.name, "forge");
    assert_eq!(row.state, ReadinessState::Skipped);
    assert_eq!(row.checks, vec!["forge-remote"]);
    assert!(row.fix.is_none());
    assert_eq!(row.message, "`forge-remote` reported nothing");
    assert!(
        !row.message.contains("provider"),
        "unexpected provider prose: {}",
        row.message
    );
}

#[test]
fn owner_probe_row_accepts_ok_at_deadline_and_times_out_err_at_deadline() {
    let deadline = Instant::now();
    let ok = probe_owner_probe_row_with_deadline(Some("owner/ws"), deadline, |_, _| Ok(()));
    assert_eq!(ok.state, ReadinessState::Pass);
    assert!(ok.message.contains("admits this replica"), "{}", ok.message);
    assert!(ok.fix.is_none());

    let err = probe_owner_probe_row_with_deadline(Some("owner/ws"), deadline, |_, _| {
        Err(OrbitError::UnknownSelector("owner/ws".to_string()))
    });
    assert_eq!(err.state, ReadinessState::Fail);
    assert!(err.message.contains("timed out"), "{}", err.message);
    assert_eq!(err.fix.as_deref(), Some("orbit host show owner"));
}
