//! Script grant persistence at the store/witness boundary: a grant row
//! round-trips, verifies only with its witness, and a tampered or
//! witness-less row is refused.

use orbit_store::Store;
use orbit_types::workflow::activity_job::{
    ScriptGrant, ScriptGrantLimits, ScriptHostRole, ScriptNetwork, script_grant_id,
    script_sha256_hex,
};

use crate::scripts::{
    forget_script_grant_witness, record_script_grant_witness, verify_script_grant_witness,
};

fn fixture_grant() -> (ScriptGrant, Vec<u8>, Vec<u8>) {
    let manifest = b"schemaVersion: 1\nkind: Script\n".to_vec();
    let entry = b"#!/bin/sh\nexit 0\n".to_vec();
    let digest = orbit_types::workflow::activity_job::script_content_digest(&manifest, &entry);
    let grant = ScriptGrant {
        grant_id: script_grant_id("ws_fixture", "package", &digest),
        workspace_id: "ws_fixture".to_string(),
        name: "package".to_string(),
        manifest_digest: script_sha256_hex(&manifest),
        entry_digest: script_sha256_hex(&entry),
        digest,
        interpreter_paths: vec!["/bin/sh".into()],
        network: ScriptNetwork::None,
        read_roots: Vec::new(),
        write_roots: vec!["/srv/backups".into()],
        env_pass: Vec::new(),
        limits: ScriptGrantLimits::default(),
        host_role: ScriptHostRole::Owner,
        grantor: "operator".to_string(),
        granted_at: "2026-10-29T00:00:00Z".to_string(),
        provenance: "cli".to_string(),
        expires_at: None,
    };
    (grant, manifest, entry)
}

#[test]
fn script_grant_round_trips_and_verifies_only_with_its_witness() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = Store::open(&dir.path().join("orbit.db")).expect("store opens");
    let (grant, manifest, entry) = fixture_grant();

    store
        .write(|tx| tx.script_grant().put(&grant))
        .expect("grant row writes");
    let stored = store
        .read()
        .and_then(|snapshot| snapshot.script_grant().get("ws_fixture", "package"))
        .expect("grant reads")
        .expect("grant exists");
    assert_eq!(stored, grant);

    // A row without a witness is refused, not authority.
    let refused =
        verify_script_grant_witness(dir.path(), &stored).expect_err("witness-less row refuses");
    assert!(refused.contains("no authorization witness"), "{refused}");

    record_script_grant_witness(dir.path(), &grant, &manifest, &entry).expect("witness writes");
    verify_script_grant_witness(dir.path(), &stored).expect("witnessed row verifies");

    // A row widened after granting (the forged-row shape) no longer
    // matches its witness.
    let mut widened = grant.clone();
    widened.network = ScriptNetwork::Any;
    store
        .write(|tx| tx.script_grant().put(&widened))
        .expect("widened row writes");
    let stored_widened = store
        .read()
        .and_then(|snapshot| snapshot.script_grant().get("ws_fixture", "package"))
        .expect("widened grant reads")
        .expect("widened grant exists");
    let refused =
        verify_script_grant_witness(dir.path(), &stored_widened).expect_err("widened row refuses");
    assert!(refused.contains("does not match"), "{refused}");

    // Revocation's halves: deleting the row and forgetting the witness
    // leaves nothing behind.
    assert!(
        store
            .write(|tx| tx.script_grant().delete("ws_fixture", "package"))
            .expect("grant deletes")
    );
    forget_script_grant_witness(dir.path(), "ws_fixture", "package").unwrap();
    assert!(
        store
            .read()
            .and_then(|snapshot| snapshot.script_grant().get("ws_fixture", "package"))
            .expect("grant reads after delete")
            .is_none()
    );
}

#[test]
fn forgetting_a_script_witness_reports_removal_failure() {
    let root = tempfile::tempdir().unwrap();
    let path = crate::scripts::script_grant_witness_path(root.path(), "workspace", "demo");
    std::fs::create_dir_all(&path).unwrap();
    assert!(forget_script_grant_witness(root.path(), "workspace", "demo").is_err());
    assert!(path.is_dir());
}

#[cfg(unix)]
#[test]
fn forgetting_a_script_witness_unlinks_a_dangling_leaf() {
    let root = tempfile::tempdir().unwrap();
    let path = crate::scripts::script_grant_witness_path(root.path(), "workspace", "demo");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(root.path().join("absent"), &path).unwrap();
    forget_script_grant_witness(root.path(), "workspace", "demo").unwrap();
    assert_eq!(
        path.symlink_metadata().unwrap_err().kind(),
        std::io::ErrorKind::NotFound
    );
}

#[test]
fn script_pass_through_refuses_invalid_and_fixed_environment_names() {
    use orbit_types::workflow::activity_job::validate_script_env_pass;
    for bad in ["", "ORBIT_OPERATOR", "PATH", "HOME", "2NAME", "BAD-NAME"] {
        assert!(validate_script_env_pass(bad).is_err(), "{bad}");
    }
    assert!(validate_script_env_pass("_PROJECT_TOKEN").is_ok());
}
