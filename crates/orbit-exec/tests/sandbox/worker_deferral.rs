//! When a sandbox test returns early: only in a managed run, and only when the
//! probe reports that the worker's own sandbox cannot hold another.

use orbit_common::env_vars::ORBIT_MANAGED_RUN_CONTEXT;
use orbit_exec::{BwrapProbeOutcome, HOST_BWRAP_PATH, defer_in_worker_sandbox_on};
use orbit_types::workflow::{
    BUBBLEWRAP_DEFERRAL_PREFIX, BUBBLEWRAP_NAMESPACE_REFUSALS, HOST_TEST_DEFERRED_PREFIX,
};
use std::process::Command;

const TEST: &str = "worker_deferral::only_a_managed_run_defers_and_only_its_sandbox_refusals";

/// The probe detail a child run is given instead of the host's.
const DETAIL_ENV: &str = "ORBIT_TEST_WORKER_DEFERRAL_DETAIL";

const SUCCEEDED: &str = "capability probe succeeded";

/// The child stands for a sandbox test: it defers, or does work that fails.
#[test]
fn only_a_managed_run_defers_and_only_its_sandbox_refusals() {
    if let Ok(detail) = std::env::var(DETAIL_ENV) {
        let probe = BwrapProbeOutcome {
            available: detail == SUCCEEDED,
            trusted_path: HOST_BWRAP_PATH.to_string(),
            detail: detail.clone(),
            source: None,
            version: None,
        };
        if defer_in_worker_sandbox_on(TEST, || probe) {
            return;
        }
        panic!("the sandbox work failed: {detail}");
    }

    let host_root = "Bubblewrap capability probe could not execute: sandbox host root must be \
                     root-owned and not writable by group or others"
        .to_string();
    let worker_refusals: Vec<String> = BUBBLEWRAP_NAMESPACE_REFUSALS
        .iter()
        .map(|refusal| format!("Bubblewrap capability probe failed: bwrap: {refusal}"))
        .chain([host_root])
        .collect();
    let other_results = [
        SUCCEEDED.to_string(),
        format!("trusted Bubblewrap not available at {HOST_BWRAP_PATH}"),
        "Bubblewrap capability probe could not execute: sandbox host root symlink must be \
         root-owned"
            .to_string(),
        "Bubblewrap capability probe could not execute: Permission denied (os error 13)"
            .to_string(),
        // A spawn failure that quotes a refusal is not one.
        format!(
            "Bubblewrap capability probe could not execute: {}",
            BUBBLEWRAP_NAMESPACE_REFUSALS[0]
        ),
        "Bubblewrap capability probe failed: bwrap: setting up uid map: Operation not permitted"
            .to_string(),
    ];

    for (details, is_worker_refusal) in [(&worker_refusals[..], true), (&other_results[..], false)]
    {
        for detail in details {
            for managed in [false, true] {
                let logs = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir())
                    .expect("child logs");
                let mut command = Command::new(std::env::current_exe().expect("test binary"));
                command
                    .args(["--exact", TEST, "--nocapture"])
                    .env(DETAIL_ENV, detail);
                if managed {
                    command.env(ORBIT_MANAGED_RUN_CONTEXT, "1");
                } else {
                    command.env_remove(ORBIT_MANAGED_RUN_CONTEXT);
                }
                let output =
                    orbit_common::test_env::run_child_test(&mut command, TEST, logs.path());
                let combined = format!(
                    "{}\n{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
                let defers = managed && is_worker_refusal;
                let case = format!("managed={managed} detail={detail}\n{combined}");
                assert_eq!(output.status.success(), defers, "{case}");
                assert_eq!(
                    combined.contains(HOST_TEST_DEFERRED_PREFIX),
                    defers,
                    "{case}"
                );
                if defers {
                    assert!(
                        combined
                            .contains(&format!("{BUBBLEWRAP_DEFERRAL_PREFIX} {TEST}: {detail}")),
                        "{case}"
                    );
                } else {
                    assert!(
                        combined.contains(&format!("the sandbox work failed: {detail}")),
                        "{case}"
                    );
                }
            }
        }
    }
}
