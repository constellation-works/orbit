//! The bundled Bubblewrap is authenticated against the signed release
//! manifest before `orbit init` may install it as root.

use chrono::NaiveDate;
use orbit_cmd::update::bundled_bwrap::{
    StagedBwrap, bundled_bwrap_asset_name, stage_bundled_bwrap,
};

use super::release_fixture::{Fixture, test_trusted_keys, version_entry};

const VERSION: &str = "0.9.0";

const BINARY: &[u8] = b"\x7fELF static bubblewrap";

fn asset() -> String {
    bundled_bwrap_asset_name("x86_64").expect("x86_64 asset")
}

fn stage(fixture: &Fixture) -> Result<StagedBwrap, String> {
    stage_bundled_bwrap(
        &fixture.source(),
        VERSION,
        &asset(),
        test_trusted_keys(),
        NaiveDate::from_ymd_opt(2026, 9, 5).expect("valid date"),
    )
    .map_err(|error| error.to_string())
}

fn a_signed_listed_binary_is_staged_executable_with_its_digest() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = Fixture::new(VERSION);
    fixture.publish_assets(VERSION, &[(asset().as_str(), BINARY)], true);

    let staged = stage(&fixture).expect("stage a signed binary");

    assert_eq!(std::fs::read(staged.path()).expect("staged bytes"), BINARY);
    assert_eq!(
        staged.sha256,
        orbit_common::security::release::sha256_hex(BINARY)
    );
    assert_eq!(staged.signing_key_id, "orbit-test-key-1");
    let mode = std::fs::metadata(staged.path())
        .expect("staged metadata")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o755);
    let directory = staged.path().parent().expect("staging dir").to_path_buf();
    drop(staged);
    assert!(!directory.exists(), "staging is removed with the handle");
}

fn unsigned_tampered_or_unlisted_binaries_are_refused() {
    let unsigned = Fixture::new(VERSION);
    unsigned.publish_assets(VERSION, &[(asset().as_str(), BINARY)], false);
    let error = stage(&unsigned).expect_err("an unsigned manifest is refused");
    assert!(error.contains("signature verification failed"), "{error}");
    assert!(!error.contains("publishes no signed"), "{error}");

    let tampered = Fixture::new(VERSION);
    tampered.publish_assets(VERSION, &[(asset().as_str(), BINARY)], true);
    std::fs::write(
        tampered.mirror_input(VERSION, &asset()),
        b"\x7fELF something else",
    )
    .expect("tamper with the published binary");
    let error = stage(&tampered).expect_err("a mismatched binary is refused");
    assert!(error.contains("checksum verification failed"), "{error}");
    assert!(!error.contains("publishes no signed"), "{error}");

    // A release published before Orbit shipped Bubblewrap lists no entry.
    let unlisted = Fixture::new(VERSION);
    unlisted.publish_assets(
        VERSION,
        &[("orbit-x86_64-unknown-linux-gnu.tar.gz", b"orbit")],
        true,
    );
    std::fs::write(unlisted.mirror_input(VERSION, &asset()), BINARY).expect("unlisted binary");
    let error = stage(&unlisted).expect_err("an unlisted binary is refused");
    assert!(
        error.contains("publishes no signed bundled Bubblewrap"),
        "{error}"
    );
}

fn a_binary_from_another_release_is_refused() {
    let twice = version_entry(VERSION).repeat(2);
    for (listed, reason) in [
        (version_entry("0.8.0"), "belongs to another release"),
        (String::new(), "does not list orbit-version.txt"),
        (twice, "lists `orbit-version.txt` more than once"),
    ] {
        let fixture = Fixture::new(VERSION);
        fixture.publish_listed(VERSION, &listed, &[(asset().as_str(), BINARY)], true);
        let error = stage(&fixture).expect_err("another release's binary is refused");
        assert!(error.contains(reason), "{error}");
    }
}

#[test]
fn bundled_bwrap_contracts() {
    if crate::isolated_test::run_in_child("update::bundled_bwrap::bundled_bwrap_contracts") {
        return;
    }
    for (name, check) in [
        (
            "a_signed_listed_binary_is_staged_executable_with_its_digest",
            a_signed_listed_binary_is_staged_executable_with_its_digest as fn(),
        ),
        (
            "unsigned_tampered_or_unlisted_binaries_are_refused",
            unsigned_tampered_or_unlisted_binaries_are_refused as fn(),
        ),
        (
            "a_binary_from_another_release_is_refused",
            a_binary_from_another_release_is_refused as fn(),
        ),
    ] {
        tracing::info!(case = name, "CLI contract row");
        check();
    }
}
