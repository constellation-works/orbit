//! Wildcard read-exclusion prefix resolution and malformed-rule refusal.

#![cfg(target_os = "linux")]

use std::fs;
use std::os::unix::fs::symlink;
use std::path::PathBuf;

use orbit_common::OrbitError;

use crate::linux_landlock::boundary::resolve_wildcard_exclusion;
use crate::{
    EnvironmentMode, ExecRequest, LandlockBoundary, StdinMode, grants_read,
    linux_landlock_boundary_grants,
};

fn minimal_request() -> ExecRequest {
    ExecRequest {
        program: "/bin/true".to_string(),
        args: vec![],
        current_dir: None,
        timeout_ms: None,
        stdin_mode: StdinMode::Null,
        environment_mode: EnvironmentMode::ClearAndSet(vec![(
            "PATH".to_string(),
            "/usr/bin:/bin".to_string(),
        )]),
        debug: false,
    }
}

/// A wildcard read exclusion written through a symbolic link must be resolved
/// physically before the overlap check against granted roots and before glob
/// expansion, so its existing matches are carved out while siblings stay
/// readable.
#[test]
fn a_wildcard_read_exclusion_through_a_symlink_prefix_is_carved() {
    let temp = tempfile::tempdir().expect("tempdir");
    let base = temp.path().canonicalize().expect("canonical tempdir");
    let real_root = base.join("real");
    let link_root = base.join("link");
    let secrets = real_root.join("secrets");
    let vault = real_root.join("vault-a");
    let public = real_root.join("public");
    fs::create_dir_all(&secrets).expect("create secrets");
    fs::create_dir_all(&vault).expect("create vault");
    fs::create_dir_all(&public).expect("create public");

    let secret_env = secrets.join("token.env");
    let secret_note = secrets.join("notes.txt");
    let vault_key = vault.join("key");
    let public_file = public.join("readme.txt");
    fs::write(&secret_env, "SECRET_TOKEN").expect("write secret env");
    fs::write(&secret_note, "NOTES").expect("write secret notes");
    fs::write(&vault_key, "VAULT_KEY").expect("write vault key");
    fs::write(&public_file, "PUBLIC").expect("write public");
    symlink(&real_root, &link_root).expect("symlink root");

    let boundary = LandlockBoundary {
        read: vec![real_root.clone()],
        read_exclusions: vec![
            format!("{}/secrets/*.env", link_root.display()),
            format!("{}/vault*/**", link_root.display()),
        ],
        ..LandlockBoundary::default()
    };
    let grants = linux_landlock_boundary_grants(
        &orbit_common::Env::capture(),
        &minimal_request(),
        &boundary,
    )
    .expect("compile boundary");

    assert!(
        !grants_read(&grants, &secret_env),
        "symlink-prefixed wildcard exclusion must carve matched file: {grants:?}"
    );
    assert!(
        !grants_read(&grants, &vault_key),
        "symlink-prefixed wildcard subtree exclusion must carve matched subtree: {grants:?}"
    );
    assert!(
        grants_read(&grants, &secret_note),
        "unmatched sibling in the same directory stays readable: {grants:?}"
    );
    assert!(
        grants_read(&grants, &public_file),
        "unrelated directory stays readable: {grants:?}"
    );
}

/// A wildcard exclusion whose prefix has no `/` before its first wildcard
/// must be refused with a typed error instead of panicking on `literal[..1]`.
#[test]
fn a_wildcard_read_exclusion_without_slash_before_wildcard_is_refused() {
    for rule in ["*.env", "dir*.env"] {
        let boundary = LandlockBoundary {
            read_exclusions: vec![rule.to_string()],
            ..LandlockBoundary::default()
        };
        let error = linux_landlock_boundary_grants(
            &orbit_common::Env::capture(),
            &minimal_request(),
            &boundary,
        )
        .expect_err("rule without slash before wildcard must be refused");
        assert!(
            matches!(error, OrbitError::InvalidInput(_)),
            "expected InvalidInput for `{rule}`, got: {error:?}"
        );
        assert!(
            error.to_string().contains(rule),
            "error should name the offending rule `{rule}`: {error}"
        );
    }
}

/// Rejoining a root-slash wildcard prefix must not produce a doubled leading
/// slash, and a linked prefix must preserve the glob tail verbatim.
#[test]
fn resolve_wildcard_exclusion_handles_root_and_symlink_prefixes() {
    assert_eq!(
        resolve_wildcard_exclusion("/*.env").expect("root wildcard"),
        (PathBuf::from("/"), "/*.env".to_string())
    );

    let temp = tempfile::tempdir().expect("tempdir");
    let base = temp.path().canonicalize().expect("canonical tempdir");
    let real_dir = base.join("real/sub");
    let link_root = base.join("link");
    fs::create_dir_all(&real_dir).expect("create real dir");
    symlink(base.join("real"), &link_root).expect("symlink root");

    let (prefix, rewritten) =
        resolve_wildcard_exclusion(&format!("{}/sub/a*.env", link_root.display()))
            .expect("linked wildcard");
    assert_eq!(prefix, real_dir);
    assert_eq!(rewritten, format!("{}/a*.env", real_dir.display()));
}
