//! The ruleset `cw-sandbox` opens on the running kernel from the grants Orbit
//! compiles: an enumerated grant that vanished is skipped, a named grant that
//! is missing is refused, and a denied path stays unreadable. [F2026-11-206]

#![cfg(target_os = "linux")]

use cw_sandbox::landlock::{MINIMUM_ABI, Ruleset, Scope, abi};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::{
    EnvironmentMode, ExecRequest, LandlockBoundary, LandlockPathGrant, StdinMode, grants_read,
    linux_landlock_boundary_grants,
};

/// Set to `1` in CI so a kernel without the required Landlock ABI fails
/// these regressions instead of skipping them (STD-04 §R8).
const REQUIRE_LANDLOCK_RULESET_ENV: &str = "ORBIT_REQUIRE_LANDLOCK_RULESET";

/// Only reads are confined, which every supported ABI can hold.
const READ_ONLY_SCOPE: Scope = Scope {
    confine_writes: false,
    deny_tcp: false,
};

/// A shared `TMPDIR` holding a foreign sibling and this fixture's own tree,
/// which contains a global root with a denied store beneath it: compiling the
/// host `TMPDIR` grant then has to walk the shared directory.
struct SharedTmpdir {
    _dir: tempfile::TempDir,
    sibling: PathBuf,
    canary: PathBuf,
    grants: Vec<LandlockPathGrant>,
}

fn kernel_ready() -> bool {
    let abi = abi();
    if abi >= MINIMUM_ABI {
        return true;
    }
    let detail = format!(
        "Landlock ABI {abi} is below the required ABI {MINIMUM_ABI}; Landlock is \
         unavailable or disabled on this kernel"
    );
    if std::env::var(REQUIRE_LANDLOCK_RULESET_ENV).as_deref() == Ok("1") {
        panic!("{REQUIRE_LANDLOCK_RULESET_ENV}=1: {detail}");
    }
    // Write past the test harness capture, as the bwrap and Seatbelt
    // guards do, so the skip is visible in any run's output.
    use std::io::Write;
    let _ = writeln!(
        std::io::stderr(),
        "SKIP: landlock ruleset regression: {detail}; set \
         {REQUIRE_LANDLOCK_RULESET_ENV}=1 to fail instead of skipping"
    );
    false
}

fn shared_tmpdir() -> SharedTmpdir {
    let dir = tempfile::tempdir().expect("shared TMPDIR");
    let shared = dir.path().canonicalize().expect("canonical shared");
    let sibling = shared.join(".tmpSibling");
    std::fs::create_dir(&sibling).expect("sibling dir");
    std::fs::write(sibling.join("public.txt"), "SIBLING").expect("sibling file");
    let global_root = shared.join(".tmpOwner/orbit-global");
    let store = global_root.join("state/decision-channels");
    std::fs::create_dir_all(&store).expect("store dir");
    let canary = store.join("channels.json");
    std::fs::write(&canary, "CHANNEL-STORE-CANARY").expect("canary");

    let request = ExecRequest {
        program: "/bin/cat".to_string(),
        args: vec![],
        current_dir: None,
        timeout_ms: None,
        stdin_mode: StdinMode::Null,
        environment_mode: EnvironmentMode::ClearAndSet(vec![
            ("PATH".to_string(), "/usr/bin:/bin".to_string()),
            ("TMPDIR".to_string(), shared.display().to_string()),
        ]),
        debug: false,
    };
    let boundary = LandlockBoundary {
        read: vec![global_root],
        read_denies: vec![store],
        ..LandlockBoundary::default()
    };
    let grants = linux_landlock_boundary_grants(&orbit_common::Env::capture(), &request, &boundary)
        .expect("compile boundary")
        .into_iter()
        // The device grants carry a write right, which this scope leaves out.
        .filter(|grant| !grant.writes(&grant.path))
        .collect();
    SharedTmpdir {
        _dir: dir,
        sibling,
        canary,
        grants,
    }
}

/// A sibling `TMPDIR/.tmpXXXX` another owner removes between the walk that
/// found it and the ruleset open must not fail the spawn.
#[test]
fn a_vanished_enumerated_grant_is_skipped_when_the_ruleset_opens() {
    if !kernel_ready() {
        return;
    }
    let shared = shared_tmpdir();
    // Found by enumeration, then removed before the ruleset opens: the
    // deterministic form of the sibling race, with no parallel scheduling.
    std::fs::remove_dir_all(&shared.sibling).expect("remove sibling before the ruleset opens");
    let ruleset = Ruleset::new(&shared.grants, READ_ONLY_SCOPE)
        .expect("a vanished enumerated grant grants nothing and must be skipped");
    assert_eq!(ruleset.vanished(), [shared.sibling]);
}

/// The same missing path named by the policy itself must still be refused,
/// not silently dropped.
#[test]
fn a_missing_named_grant_is_refused_when_the_ruleset_opens() {
    if !kernel_ready() {
        return;
    }
    let shared = tempfile::tempdir().expect("shared TMPDIR");
    let missing = shared.path().join("policy-named-missing");
    let error = Ruleset::new(
        &[LandlockPathGrant::read_tree(missing.clone())],
        READ_ONLY_SCOPE,
    )
    .map_err(crate::sandbox_error::sandbox_error)
    .expect_err("a missing policy-named grant must be refused");
    assert!(
        error
            .to_string()
            .contains(&format!("open landlock grant `{}`", missing.display())),
        "{error}"
    );
}

/// Grants compiled from the plugin boundary for a shared `TMPDIR` let the
/// child read a sibling found by walking it, while the decision store inside
/// the denied tree stays unreadable to a child under the real ruleset.
#[test]
fn boundary_grants_mark_shared_tmpdir_siblings_enumerated_and_keep_the_store_denied() {
    if !kernel_ready() {
        return;
    }
    let shared = shared_tmpdir();
    let public = shared.sibling.join("public.txt");
    assert!(grants_read(&shared.grants, &public), "{:?}", shared.grants);
    assert!(
        !grants_read(&shared.grants, &shared.canary),
        "the decision-channel store must stay ungranted: {:?}",
        shared.grants
    );

    let cat = |path: &Path| {
        let mut command = Command::new("/bin/cat");
        command.arg(path).stdin(Stdio::null());
        Ruleset::new(&shared.grants, READ_ONLY_SCOPE)
            .and_then(|ruleset| ruleset.confine(&mut command))
            .expect("confine cat");
        command.output().expect("run cat")
    };
    assert_eq!(cat(&public).stdout, b"SIBLING");
    let denied = cat(&shared.canary);
    assert!(
        !denied.status.success() && denied.stdout.is_empty(),
        "a confined child read the denied store: {denied:?}"
    );
}
