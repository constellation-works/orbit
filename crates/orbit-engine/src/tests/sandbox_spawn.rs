use orbit_types::policy::ResolvedFsProfile;
use orbit_types::workflow::ExecutorSandboxKind;

use crate::ResolvedSandbox;
use crate::sandbox_spawn::{
    prepare_sandbox_for_dispatch, prepare_sandbox_for_dispatch_with_macos_availability,
};

fn macos_sandbox(allow_fallback: bool) -> ResolvedSandbox {
    ResolvedSandbox {
        kind: ExecutorSandboxKind::MacosSandboxExec,
        fs_profile: ResolvedFsProfile {
            name: "test".to_string(),
            read: Vec::new(),
            modify: Vec::new(),
            skip_rustdoc_env_pages: false,
        },
        workspace_write_scope: None,
        allow_fallback,
        managed_worktree: false,
        runtime_write_authority: Vec::new(),
        mask: None,
    }
}

#[test]
fn usable_macos_wrapper_records_trusted_wrapper_in_audit_metadata() {
    let sandbox = macos_sandbox(false);
    let prepared =
        prepare_sandbox_for_dispatch_with_macos_availability(Some(&sandbox), true).unwrap();
    assert!(prepared.effective.is_some());
    assert_eq!(
        prepared.metadata.backend.as_deref(),
        Some("macos-sandbox-exec")
    );
    assert_eq!(
        prepared.metadata.trusted_wrapper.as_deref(),
        Some(orbit_exec::sandbox_exec_program_for_audit())
    );
}

#[test]
fn unavailable_macos_wrapper_with_fallback_records_trusted_wrapper() {
    let sandbox = macos_sandbox(true);
    let prepared =
        prepare_sandbox_for_dispatch_with_macos_availability(Some(&sandbox), false).unwrap();
    assert!(prepared.effective.is_none());
    assert_eq!(prepared.metadata.backend.as_deref(), Some("bare-fallback"));
    assert_eq!(
        prepared.metadata.trusted_wrapper.as_deref(),
        Some(orbit_exec::sandbox_exec_program_for_audit())
    );
}

#[test]
fn prepare_sandbox_for_dispatch_records_macos_trusted_wrapper_metadata() {
    // Portable on any host: a usable wrapper reaches the active arm and an
    // unusable one with allow_fallback reaches bare-fallback; both record
    // the audit wrapper. Only metadata is inspected, nothing is spawned.
    let sandbox = macos_sandbox(true);
    let prepared = prepare_sandbox_for_dispatch(Some(&sandbox)).unwrap();
    assert_eq!(
        prepared.metadata.trusted_wrapper.as_deref(),
        Some(orbit_exec::sandbox_exec_program_for_audit())
    );
}

#[test]
#[cfg(target_os = "linux")]
fn post_run_guard_seam_restores_outer_scope_on_nested_drop() {
    crate::sandbox_spawn::with_post_run_guard_without_user_namespace(|| {
        assert!(crate::sandbox_spawn::post_run_guard_without_user_namespace_for_tests());
        crate::sandbox_spawn::with_post_run_guard_without_user_namespace(|| {
            assert!(crate::sandbox_spawn::post_run_guard_without_user_namespace_for_tests());
        });
        assert!(crate::sandbox_spawn::post_run_guard_without_user_namespace_for_tests());
    });
    assert!(!crate::sandbox_spawn::post_run_guard_without_user_namespace_for_tests());
}
