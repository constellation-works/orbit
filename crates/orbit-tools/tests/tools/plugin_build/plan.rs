use orbit_tools::plugin::ResolvedCommit;
use orbit_tools::plugin::{PluginBuildHostEnv, plan_plugin_build};

use super::spec;

/// A repository-controlled argv must stay one visible plan line even when it
/// contains terminal controls; the same escaping is used for output paths.
#[test]
fn a_build_plan_escapes_terminal_controls_in_repository_values() {
    let checkout = tempfile::tempdir().expect("checkout");
    let commit = ResolvedCommit {
        id: "a".repeat(40),
        committed_at: 1_700_000_000,
        checkout: checkout.path().to_path_buf(),
    };
    let mut build = spec(&[("out\n\u{1b}[2J", "bin/out")]);
    build.programs = vec!["/bin/sh".to_string()];
    build.command = vec![
        "/bin/sh".to_string(),
        "-c".to_string(),
        "true\n  source: forged\u{1b}[2J".to_string(),
    ];
    let plan = plan_plugin_build(
        &orbit_common::EnvSnapshot::capture(),
        &build,
        "git+https://example.test/demo.git#aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        &commit,
        &PluginBuildHostEnv::default(),
        &[],
    )
    .expect("plan");

    let rendered = plan.render();
    assert!(
        rendered.contains(r#""true\n  source: forged\u{1b}[2J""#),
        "the argv is rendered with control characters escaped: {rendered:?}"
    );
    assert!(
        rendered.contains(r#""out\n\u{1b}[2J" -> "bin/out""#),
        "output paths are rendered with control characters escaped: {rendered:?}"
    );
    assert!(
        !rendered.contains('\u{1b}'),
        "a repository value must not emit terminal control bytes"
    );
}

/// A rustup toolchains link must not make a lexical installation path bind
/// a forbidden workspace or credential tree into the build sandbox.
#[cfg(unix)]
#[test]
fn a_linked_toolchain_root_is_refused_before_a_build() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().expect("operator home");
    let bin = home.path().join(".cargo/bin");
    let rustup = home.path().join(".rustup");
    std::fs::create_dir_all(&bin).expect("cargo bin");
    std::fs::create_dir(&rustup).expect("rustup home");
    let cargo = bin.join("cargo");
    std::fs::write(&cargo, "#!/bin/sh\nexit 0\n").expect("proxy");
    std::fs::set_permissions(&cargo, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let forbidden = tempfile::tempdir().expect("workspace");
    std::os::unix::fs::symlink(forbidden.path(), rustup.join("toolchains")).expect("link");
    let host = PluginBuildHostEnv {
        path: Some(bin.into_os_string()),
        home: Some(home.path().to_path_buf()),
        locators: Vec::new(),
    };
    let mut build = spec(&[("out", "bin/out")]);
    build.programs = vec!["cargo".to_string()];
    build.command = vec!["cargo".to_string(), "build".to_string()];
    let commit = ResolvedCommit {
        id: "a".repeat(40),
        committed_at: 1_700_000_000,
        checkout: forbidden.path().to_path_buf(),
    };
    let error = plan_plugin_build(
        &orbit_common::EnvSnapshot::capture(),
        &build,
        "git+https://example.test/demo.git#aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        &commit,
        &host,
        &[forbidden.path().to_path_buf()],
    )
    .expect_err("a linked toolchain must not expose a forbidden tree");
    assert!(matches!(error, orbit_common::OrbitError::PolicyDenied(_)));
}

#[cfg(unix)]
fn write_program(path: &std::path::Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(path.parent().expect("program directory")).expect("mkdir");
    std::fs::write(path, "#!/bin/sh\nexit 0\n").expect("program");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
}

#[cfg(unix)]
fn plan_with_path(
    program: &str,
    path: std::ffi::OsString,
    home: Option<std::path::PathBuf>,
) -> Result<orbit_tools::plugin::PluginBuildPlan, orbit_common::OrbitError> {
    let checkout = tempfile::tempdir().expect("checkout");
    let mut build = spec(&[("out", "bin/out")]);
    build.programs = vec![program.to_string()];
    build.command = vec![program.to_string()];
    plan_plugin_build(
        &orbit_common::EnvSnapshot::capture(),
        &build,
        "git+https://example.test/demo.git#aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        &ResolvedCommit {
            id: "a".repeat(40),
            committed_at: 1_700_000_000,
            checkout: checkout.path().to_path_buf(),
        },
        &PluginBuildHostEnv {
            path: Some(path),
            home,
            locators: Vec::new(),
        },
        &[],
    )
}

/// A same-named non-executable file earlier on `PATH` is skipped by the one
/// lookup that supplies both the invoked entry and its canonical target, so
/// the plan names the executable and its recheck agrees.
#[cfg(unix)]
#[test]
fn a_non_executable_path_shadow_does_not_split_the_consent_plan() {
    let temp = tempfile::tempdir().expect("PATH roots");
    let root = temp.path().canonicalize().expect("physical root");
    let shadow = root.join("shadow");
    let real = root.join("real");
    write_program(&shadow.join("buildtool"), 0o644);
    write_program(&real.join("buildtool"), 0o755);
    let path = std::env::join_paths([&shadow, &real]).expect("PATH");

    let plan = plan_with_path("buildtool", path, None).expect("the executable entry is planned");
    assert_eq!(plan.programs.len(), 1);
    assert_eq!(plan.programs[0].invoked, real.join("buildtool"));
    assert_eq!(plan.programs[0].canonical, real.join("buildtool"));
}

/// A relative `PATH` entry depends on the enabling command's cwd, so it
/// never supplies a build program.
#[cfg(unix)]
#[test]
fn a_relative_path_entry_still_does_not_resolve_a_build_program() {
    let temp = tempfile::tempdir().expect("PATH roots");
    write_program(&temp.path().join("rel/buildtool"), 0o755);
    let relative = std::path::Path::new("rel");
    let error = plan_with_path("buildtool", relative.as_os_str().to_owned(), None)
        .expect_err("a relative PATH entry is not searched");
    assert!(
        error.to_string().contains("did not resolve"),
        "the refusal names the unresolved program: {error}"
    );
}

/// A rustup proxy keeps its `~/.cargo/bin` spelling as the invoked entry,
/// with a non-executable shadow ahead of it skipped the same way.
#[cfg(unix)]
#[test]
fn a_rustup_proxy_keeps_its_cargo_bin_spelling_past_a_shadow() {
    let home = tempfile::tempdir().expect("operator home");
    let home_path = home.path().canonicalize().expect("physical home");
    let bin = home_path.join(".cargo/bin");
    let toolchains = home_path.join(".rustup/toolchains");
    std::fs::create_dir_all(&toolchains).expect("toolchains");
    let rustup = home_path.join(".rustup-bin/rustup");
    write_program(&rustup, 0o755);
    std::fs::create_dir_all(&bin).expect("cargo bin");
    std::os::unix::fs::symlink(&rustup, bin.join("cargo")).expect("proxy link");
    let shadow = home_path.join("shadow");
    write_program(&shadow.join("cargo"), 0o600);
    let path = std::env::join_paths([&shadow, &bin]).expect("PATH");

    let plan = plan_with_path("cargo", path, Some(home_path.clone()))
        .expect("the proxy is planned under its rustup home");
    assert_eq!(plan.programs[0].invoked, bin.join("cargo"));
    assert_eq!(plan.programs[0].canonical, rustup);
    assert!(
        plan.toolchain_roots.contains(&toolchains),
        "the rustup toolchains root is consented: {:?}",
        plan.toolchain_roots
    );
}
