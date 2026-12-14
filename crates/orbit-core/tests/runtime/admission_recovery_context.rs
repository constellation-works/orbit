//! [ORB-36857] The admission recovery reconcile `ls-remote` probe must run
//! with the repository Git environment from the startup snapshot, not the
//! stripped delivery projection. A host that reaches origin through
//! `GIT_SSH_COMMAND` or a proxy used to see every replacement publication
//! reported as missing, so the recovery context was silently never
//! reconciled. The probe below is the exact `ls-remote` the reconciliation
//! issues, run through the same `Base::run_repository_git_within` the fix
//! routes it through, against a stand-in `git` that fails closed without
//! the transport variables, the way such a host fails.
#![cfg(unix)]

use orbit_common::fs::git::GIT_REMOTE_TIMEOUT;
use std::os::unix::fs::PermissionsExt;

use super::dispatch_admission::isolated;

const PROBE_SHA: &str = "0123456789abcdef0123456789abcdef01234567";

#[test]
fn recovery_ls_remote_probe_runs_with_the_repository_git_environment() {
    if !isolated(
        "admission_recovery_context::recovery_ls_remote_probe_runs_with_the_repository_git_environment",
    ) {
        return;
    }

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let bin = root.path().join("bin");
    let repo = root.path().join("repo");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(&repo).unwrap();
    let seen = root.path().join("seen-env");
    let real_git = find_real_git();
    // The stand-in records the transport variables every `git` child
    // inherits, answers the recovery probe's `ls-remote` only when the
    // transport variables reached it, and delegates everything else to the
    // real `git` so fixture setup keeps working.
    std::fs::write(
        bin.join("git"),
        format!(
            "#!/bin/sh\n\
             printf 'GIT_SSH_COMMAND=%s\\n' \"$GIT_SSH_COMMAND\" >> '{}'\n\
             printf 'HTTPS_PROXY=%s\\n' \"$HTTPS_PROXY\" >> '{}'\n\
             printf 'argv=%s\\n' \"$*\" >> '{}'\n\
             if [ \"$1\" = ls-remote ] && [ \"$2\" = --exit-code ] && [ \"$3\" = origin ]; then\n\
             case \"$GIT_SSH_COMMAND:$HTTPS_PROXY\" in\n\
             *fixture-key*|*proxy.invalid*)\n\
             printf '{PROBE_SHA}\\t%s\\n' \"$4\"\n\
             exit 0;;\n\
             esac\n\
             echo 'fatal: transport unavailable without SSH/proxy configuration' >&2\n\
             exit 1\n\
             fi\n\
             exec '{}' \"$@\"\n",
            seen.display(),
            seen.display(),
            seen.display(),
            real_git.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(bin.join("git"), std::fs::Permissions::from_mode(0o755)).unwrap();

    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var_os("PATH")
            .unwrap_or_default()
            .to_string_lossy()
    );
    let ceiling = std::fs::canonicalize(root.path())
        .unwrap_or_else(|_| root.path().to_path_buf())
        .to_string_lossy()
        .into_owned();
    // `git_command` spawns a bare `git`, so the stand-in must resolve
    // through the process PATH too, under the process-wide lock.
    let _env = orbit_common::test_env::scoped([
        ("PATH", Some(path.as_str())),
        ("GIT_CEILING_DIRECTORIES", Some(ceiling.as_str())),
    ]);

    let global = root.path().join("global");
    let workspace = repo.join(".orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    // The runtime env carries the fixture's transport variables, the way a
    // host that reaches origin through them holds them at startup.
    let env = orbit_common::Env::from_vars(
        runtime
            .base()
            .env()
            .vars()
            .filter(|(name, _)| {
                let name = name.to_string_lossy();
                name != "PATH" && name != "GIT_SSH_COMMAND" && name != "HTTPS_PROXY"
            })
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .chain([
                (
                    std::ffi::OsString::from("PATH"),
                    std::ffi::OsString::from(&path),
                ),
                (
                    std::ffi::OsString::from("GIT_SSH_COMMAND"),
                    std::ffi::OsString::from("ssh -i /tmp/fixture-key"),
                ),
                (
                    std::ffi::OsString::from("HTTPS_PROXY"),
                    std::ffi::OsString::from("http://proxy.invalid"),
                ),
            ]),
    );
    let runtime = runtime.map_host(|host| host.with_test_env(env));

    // The delivery projection the probe used to run under drops both
    // transport variables; the repository environment must keep them.
    let delivery = runtime.base().environment().delivery_environment();
    assert!(
        delivery.var("GIT_SSH_COMMAND").is_none(),
        "the delivery projection still drops GIT_SSH_COMMAND"
    );
    assert!(
        delivery.var("HTTPS_PROXY").is_none(),
        "the delivery projection still drops HTTPS_PROXY"
    );

    let remote = runtime
        .base()
        .run_repository_git_within(
            &repo,
            &[
                "ls-remote",
                "--exit-code",
                "origin",
                "refs/heads/orbit/fixture-branch",
            ],
            GIT_REMOTE_TIMEOUT,
        )
        .unwrap();
    assert!(
        remote.success,
        "the probe reaches origin once the transport variables are present: {}",
        remote.stderr
    );
    assert_eq!(
        remote.stdout.split_whitespace().next(),
        Some(PROBE_SHA),
        "the probe parses the ls-remote answer"
    );
    let seen = std::fs::read_to_string(&seen).unwrap();
    assert!(
        seen.contains("GIT_SSH_COMMAND=ssh -i /tmp/fixture-key"),
        "GIT_SSH_COMMAND reaches the recovery ls-remote child: {seen}"
    );
    assert!(
        seen.contains("HTTPS_PROXY=http://proxy.invalid"),
        "the proxy reaches the recovery ls-remote child: {seen}"
    );
    assert!(
        seen.contains("argv=ls-remote --exit-code origin refs/heads/orbit/fixture-branch"),
        "the recorded child is the recovery ls-remote probe: {seen}"
    );
}

/// The `git` the fixture delegations fall through to, resolved before the
/// stand-in goes on `PATH`.
fn find_real_git() -> std::path::PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|dir| dir.join("git"))
        .find(|git| git.is_file())
        .expect("a real git on PATH")
}
