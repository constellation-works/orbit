//! Runner and network stops hold auto-fix. Other non-repairable stops stay
//! unheld execution errors.

use orbit_common::OrbitError;
use orbit_types::workflow::{DeliveryRefusal, HeldStepCause};
use serde_json::{Value, json};

use crate::executor::automation::vcs::delivery::auto_fix::admission::AutoFix;
use crate::executor::automation::vcs::delivery::auto_fix::checks::{
    AutoFixPull, CheckRepair, repair_failed_checks,
};
use crate::executor::automation::vcs::operations::{
    CI_COMMIT_JOBS, CI_JOB_LOG, PR_REQUIRED_CHECKS,
};
use crate::executor::automation::vcs::pr::answer::PullRequestStatus;
use crate::impl_test_host;

const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

const PR: &str = "15379";

const CHECK: &str = "Check / Clippy / Test";

const WORKFLOW: &str = "CI";

/// The rustup-metadata DNS failure from a runner that could not resolve
/// `static.rust-lang.org`. The same log returned as `HeadCheckEvidence::Stop`
/// is an unheld `OrbitError::Execution` whose message contains `auto_fix_stopped`.
const DNS_LOG: &str = "error: could not download file from \
     'https://static.rust-lang.org/dist/channel-rust-1.98.1.toml.sha256' \
     ... client error (Connect): dns error: error resolving DNS: failed to \
     lookup address information: Temporary failure in name resolution";

struct CheckHost {
    job_conclusion: &'static str,
    check_conclusion: &'static str,
    log: Option<&'static str>,
}

impl_test_host! {
    impl HostEnvironment for CheckHost {
        fn run_private_vcs_operation(
            &self,
            operation: &str,
            input: Value,
        ) -> Result<Value, OrbitError> {
            let _ = input;
            match operation {
                PR_REQUIRED_CHECKS => Ok(required_checks(self.check_conclusion)),
                CI_COMMIT_JOBS => Ok(commit_jobs(self.job_conclusion)),
                CI_JOB_LOG => Ok(job_log(self.log.expect("this conclusion reads the job log"))),
                other => Err(OrbitError::Execution(format!(
                    "unexpected private operation {other}"
                ))),
            }
        }
    }
}

impl_test_host! { impl RuntimeHostRunSettings for CheckHost {} }

impl_test_host! { impl ReviewGate for CheckHost {} }

impl_test_host! {
    impl RunLifecycle for CheckHost {
        fn get_job_run(
            &self,
            _run_id: &str,
        ) -> Result<Option<orbit_types::workflow::JobRun>, OrbitError> {
            Ok(None)
        }
    }
}

fn required_checks(conclusion: &str) -> Value {
    json!({
        "pull_request": {
            "headRefOid": HEAD,
            "commits": {
                "nodes": [{
                    "commit": {
                        "oid": HEAD,
                        "statusCheckRollup": {
                            "contexts": {
                                "pageInfo": { "hasNextPage": false },
                                "nodes": [{
                                    "name": CHECK,
                                    "status": "COMPLETED",
                                    "conclusion": conclusion,
                                    "isRequired": true,
                                    "checkSuite": {
                                        "workflowRun": { "workflow": { "name": WORKFLOW } }
                                    }
                                }]
                            }
                        }
                    }
                }]
            }
        }
    })
}

fn commit_jobs(conclusion: &str) -> Value {
    json!({
        "commit": HEAD,
        "jobs": [{
            "run_id": 1001,
            "job_id": 2002,
            "workflow": WORKFLOW,
            "name": CHECK,
            "conclusion": conclusion
        }]
    })
}

fn job_log(log: &str) -> Value {
    json!({
        "log": log,
        "truncated": false,
        "source_complete": true,
        "source": "job_api_log"
    })
}

fn repair(host: &CheckHost) -> OrbitError {
    let input = json!({"auto_fix": true, "run_id": "jrun-runner-or-network"});
    let auto_fix = AutoFix::from_input(host, &input, &["task-1".to_string()], "batch")
        .expect("admission read")
        .expect("auto-fix input");
    let status = PullRequestStatus::from_status_response(&json!({
        "pull_request": { "headRefOid": HEAD, "number": 15379 }
    }));
    let failed = [(Some(WORKFLOW.to_string()), CHECK.to_string())];
    match repair_failed_checks(
        host,
        AutoFixPull {
            auto_fix: &auto_fix,
            input: &input,
            workspace_path: "/not-a-checkout",
            pr_number: PR,
            status: &status,
        },
        &failed,
        None,
        false,
    ) {
        CheckRepair::Ended(error) => error,
        CheckRepair::ReadDeferred(_) => panic!("a conclusive log is not a deferred read"),
        CheckRepair::Shared(_) | CheckRepair::SharedLanded(_) => {
            panic!("a runner failure shares no repair")
        }
    }
}

#[test]
fn dns_rustup_metadata_failure_holds_auto_fix_and_a_cancelled_job_stays_unheld() {
    let held = repair(&CheckHost {
        job_conclusion: "failure",
        check_conclusion: "FAILURE",
        log: Some(DNS_LOG),
    });
    match &held {
        OrbitError::DeliveryRefused {
            cause: Some(HeldStepCause::AutoFixStopped),
            refusal: DeliveryRefusal::RunnerOrNetwork,
            message,
        } => {
            assert!(
                message.contains("auto_fix_stopped: pull request #15379"),
                "{message}"
            );
            assert!(
                message.contains("Temporary failure in name resolution"),
                "{message}"
            );
            assert!(
                message.contains("the runner or the network failed, not the candidate"),
                "{message}"
            );
        }
        other => panic!("runner/network stop was not held: {other}"),
    }

    let stopped = repair(&CheckHost {
        job_conclusion: "cancelled",
        check_conclusion: "CANCELLED",
        log: None,
    });
    match stopped {
        OrbitError::Execution(message) => {
            assert!(
                message.contains("auto_fix_stopped: pull request #15379"),
                "{message}"
            );
            assert!(message.contains("concluded cancelled"), "{message}");
        }
        OrbitError::DeliveryRefused {
            refusal, message, ..
        } => {
            panic!("cancelled job was held as {refusal:?}: {message}")
        }
        other => panic!("cancelled job was not an unheld stop: {other}"),
    }
}
