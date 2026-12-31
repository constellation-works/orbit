use orbit_exec::sandbox_exec_program_for_audit;
use orbit_types::policy::ResolvedFsProfile;
use orbit_types::workflow::ExecutorSandboxKind;

use crate::activity_job::cli_runner::argv::try_audit_argv_for_dispatch;
use crate::activity_job::dispatcher::ResolvedSandbox;

fn macos_sandbox() -> ResolvedSandbox {
    ResolvedSandbox {
        kind: ExecutorSandboxKind::MacosSandboxExec,
        fs_profile: ResolvedFsProfile {
            name: "test-profile".to_string(),
            read: vec!["**".to_string()],
            modify: Vec::new(),
            skip_rustdoc_env_pages: false,
        },
        workspace_write_scope: None,
        allow_fallback: false,
        managed_worktree: false,
        runtime_write_authority: Vec::new(),
        mask: None,
    }
}

/// The audit argv must mirror the actual `sandbox-exec` launch, which
/// terminates the wrapper's own options with `--` before the program (see
/// `spawn_under_macos_sandbox`). Without the terminator an option-shaped
/// program would be recorded as a wrapper option rather than the program.
/// The inline SBPL profile stays redacted behind the `<profile>`
/// placeholder. This drives the dispatch audit-argv seam directly because
/// the wrapped public dispatch only executes where a trusted
/// `sandbox-exec` exists; sibling `spawn_diagnostics` tests use the same
/// seam-level placement.
#[test]
fn macos_audit_argv_records_option_terminator_before_program() {
    let sandbox = macos_sandbox();
    for (program, args) in [
        (
            "/usr/bin/codex",
            vec!["exec".to_string(), "--help".to_string()],
        ),
        (
            "-Dorbit_probe=1",
            vec!["/bin/echo".to_string(), "ran-as-option".to_string()],
        ),
    ] {
        let argv = try_audit_argv_for_dispatch(
            &orbit_common::Env::capture(),
            program,
            &args,
            Some(&sandbox),
            None,
        )
        .expect("macOS audit argv");
        let mut expected = vec![
            sandbox_exec_program_for_audit().to_string(),
            "-p".to_string(),
            "<profile>".to_string(),
            "--".to_string(),
            program.to_string(),
        ];
        expected.extend(args.iter().cloned());
        assert_eq!(argv, expected);
    }
}
