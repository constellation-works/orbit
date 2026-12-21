//! One required validation command, run the way both validation steps run it
//! [ORB-13915], in an environment resolved independently of the launcher and
//! classified when it fails for lack of a tool [ORB-13987].
//!
//! `claim_validate` and `candidate_validate` share this runner, so they see the
//! same shell, environment, timeout, output capture and failure text. The
//! environment is [`crate::HostEnvironment::validation_subprocess_environment`]: PATH
//! and toolchain locators from the owner's login shell (or configuration)
//! over the allowlisted agent environment. Which source decided PATH is
//! recorded on every run.
//!
//! A command that fails because a tool is missing — shell exit 127, a
//! `command not found`/`not found` diagnostic, `make`'s `Error 127`, a missing
//! cargo subcommand, or a guardrail's "`<tool>` is required … install" line
//! for a tool absent from the validation PATH — says nothing about the
//! candidate. Its failure carries the typed
//! `VALIDATION_ENVIRONMENT_MARKER` with the PATH and the missing tool, so
//! recovery, the failure handoff and claim settlement treat it as the host's
//! problem rather than the code's.
//!
//! A supervisor stop at the output capture limit or by a signal also says
//! nothing about the candidate. Its structured execution metadata supplies the
//! cause and carries the same validation-environment marker. Child output,
//! including printed supervision diagnostics, cannot establish a stop. The
//! refusal still names the first failure the captured output shows, so a stop
//! caused by a flood of identical failures says what they were [ORB-15870].
//!
//! Workspace-configured build output variables bind to host-owned output
//! outside the worker checkout, keyed by canonical source namespace. Commands
//! must honor these bindings; a workspace with no bindings allocates nothing.
//! This prevents reuse of binaries containing sandbox-only source paths.
//!
//! Captured output keeps a head, a tail and bounded nextest failure blocks
//! from each stream. A long stdout cannot drop short stderr; middle failure
//! blocks retain their scenario and nested assertion in durable evidence.
//! Omission markers disclose every cut. The failures a failed run names are read
//! from the complete streams first ([`RequiredCommandRun::failures`]), so a
//! failure in the dropped middle still counts [ORB-15375].
//! Host coverage refusals are also read from the complete streams, even on
//! nonzero exits: known-red failed tests cannot waive a skipped path.
//!
//! A command that exits zero after printing a `DEFERRED:` notice returned
//! without running a sandbox-confined path, because the host it ran on could
//! not apply the sandbox. Both validation steps run on the owner, outside any
//! agent sandbox, so a deferral there means the path was never executed
//! before delivery. [`RequiredCommandRun::deferral_failure`] refuses that
//! pass as the validation environment's failure. A command replayed for an
//! implementer's Bubblewrap deferral must also report executed tests
//! ([`RequiredCommandRun::replay_failure`]) [ORB-15287].
//! Replay coverage is checked before accepting known-red failures too.
//!
//! A command may also say what it ran [ORB-15131]. Every run gets
//! [`VALIDATION_SUMMARY_ENV`], naming a fresh file outside the checkout; a
//! command that writes a [`ValidationSummary`] there reports the selection it
//! tested and how many tests executed. A run given a selection gets it in
//! [`VALIDATION_SELECTION_ENV`] and must test exactly that, so a base rerun
//! of a diff-selecting command (`make ci-test-affected`) tests what the
//! candidate run tested rather than the base's own, empty, diff.

mod build_output;
mod capture;
mod diagnostic;
mod execution;
mod failure;
mod guard;

use orbit_common::OrbitError;
use orbit_exec::{SupervisedOutcome, ValidationEnvironment};
use orbit_types::workflow::{
    HOST_TEST_DEFERRED_PREFIX, HostSandboxCommand, SEATBELT_DEFERRAL_PREFIX, judge_host_test_output,
};
use regex::Regex;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use super::evidence::{self, CommandEvidence};
use crate::context::{
    DeliverySettings, HostEnvironment, VcsEnvironment, default_python_cache_prefix, retry_wait,
};
use diagnostic::VALIDATION_PATH_LINE;
use execution::{VALIDATION_SELECTION_ENV, VALIDATION_SUMMARY_ENV, first_failure_cause};
use guard::GuardReport;

pub use crate::context::validation_command::{CommandPort, CommandRequest};
pub(in crate::executor::automation::vcs) use build_output::{
    HOST_VALIDATION_TARGETS_DIR, bind_host_output, host_validation_source,
    host_validation_target_key,
};
pub(in crate::executor::automation::vcs) use capture::capture;
pub(in crate::executor::automation::vcs) use execution::{
    MAX_VALIDATION_MESSAGE_BYTES, RequiredCommandRun, ValidationSummary, bounded_validation_text,
    environment_record, hold_failures, missing_tool,
};
pub(super) use failure::{failure_identities, normalize_output};

/// Ceiling for one required validation command. Long enough for a real
/// repository check suite, short enough that a wedged command settles the
/// step instead of holding it open indefinitely.
pub(in crate::executor::automation::vcs) const VALIDATION_TIMEOUT_MS: u64 = 45 * 60 * 1000;

/// Reruns of a network-inconclusive failure, after the first attempt.
pub(in crate::executor::automation::vcs) const NETWORK_RETRIES: u32 = 2;

/// Wait before each rerun of a network-inconclusive failure.
const NETWORK_RETRY_BACKOFF: [Duration; NETWORK_RETRIES as usize] =
    [Duration::from_secs(2), Duration::from_secs(6)];

/// Delivery inputs are fixed for a validation. Resolve the child environment
/// only when starting an attempt, never while checking cached results.
pub(in crate::executor::automation::vcs) struct Command<'a> {
    port: &'a dyn CommandPort,
    process_env: DeliverySettings,
    build_output_env: Vec<String>,
    environment: Box<dyn Fn() -> ValidationEnvironment + Send + Sync + 'a>,
}

impl<'a> Command<'a> {
    pub(in crate::executor::automation::vcs) fn bind<H: HostEnvironment + ?Sized>(
        host: &'a H,
    ) -> Self {
        let settings = host.run_settings();
        Self {
            port: host.validation_command(),
            process_env: settings.execution.delivery.clone(),
            build_output_env: settings.validation_build_output_env.clone(),
            environment: Box::new(move || host.validation_subprocess_environment()),
        }
    }

    pub(in crate::executor::automation::vcs) fn process_env(&self) -> &dyn VcsEnvironment {
        &self.process_env
    }

    pub(in crate::executor::automation::vcs) fn build_output_env(&self) -> &[String] {
        &self.build_output_env
    }

    pub(super) fn environment(&self) -> ValidationEnvironment {
        (self.environment)()
    }

    /// Run an admitted required command or host replay using the same port.
    /// The caller owns its environment and interpretation of the result.
    pub(super) fn run(
        &self,
        workspace_path: &Path,
        command: &str,
        env: Vec<(String, String)>,
        timeout_ms: u64,
    ) -> Result<SupervisedOutcome, OrbitError> {
        self.port.run(CommandRequest {
            workspace: workspace_path,
            command,
            timeout_ms,
            environment: env,
            #[cfg(any(test, feature = "test-support"))]
            process_inputs: self.process_env.command_inputs(),
        })
    }

    /// Run one required command, rerunning a network-inconclusive failure with
    /// backoff. The returned run records how many reruns it took. `selection`,
    /// from a candidate run's summary, is what a base run must test.
    pub(in crate::executor::automation::vcs) fn run_validation_command(
        &self,
        workspace_path: &Path,
        command: &str,
        selection: Option<&Value>,
    ) -> Result<RequiredCommandRun, OrbitError> {
        self.run_validation_command_until(workspace_path, command, selection, None)
    }

    /// [`Self::run_validation_command`], ending by `deadline` when one is set: each
    /// attempt's timeout is shortened to what is left, and no rerun starts after
    /// it.
    pub(in crate::executor::automation::vcs) fn run_validation_command_until(
        &self,
        workspace_path: &Path,
        command: &str,
        selection: Option<&Value>,
        deadline: Option<Instant>,
    ) -> Result<RequiredCommandRun, OrbitError> {
        let started = Instant::now();
        let mut backoff_ms = 0_u64;
        let mut run = self.run_required_command(
            workspace_path,
            command,
            selection,
            attempt_timeout_ms(deadline),
        )?;
        for backoff in NETWORK_RETRY_BACKOFF {
            if run.passed
                || run.timed_out
                || run.missing_tool.is_some()
                || run.infrastructure_failure.is_some()
            {
                break;
            }
            let Some(evidence) = network_inconclusive(&run.output) else {
                break;
            };
            if deadline.is_some_and(|deadline| Instant::now() + backoff >= deadline) {
                break;
            }
            tracing::info!(
                command = run.command,
                evidence,
                retry = run.network_retries + 1,
                "required validation was network-inconclusive; retrying"
            );
            let wait_started = Instant::now();
            retry_wait::fixed_wait(backoff);
            backoff_ms = backoff_ms.saturating_add(
                u64::try_from(wait_started.elapsed().as_millis()).unwrap_or(u64::MAX),
            );
            let retries = run.network_retries + 1;
            let mut attempts = run.timing["attempts"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            run = self.run_required_command(
                workspace_path,
                command,
                selection,
                attempt_timeout_ms(deadline),
            )?;
            if let Some(new) = run.timing["attempts"].as_array() {
                attempts.extend(new.iter().cloned());
            }
            run.timing["attempts"] = serde_json::json!(attempts);
            run.network_retries = retries;
        }
        if !run.passed
            && !run.timed_out
            && run.missing_tool.is_none()
            && run.infrastructure_failure.is_none()
        {
            run.network_evidence = network_inconclusive(&run.output);
        }
        run.timing["elapsed_ms"] = serde_json::json!(started.elapsed().as_millis());
        run.timing["network_retry_backoff_ms"] = serde_json::json!(backoff_ms);
        Ok(run)
    }

    /// Run one required command in `workspace_path`, handing it `selection`
    /// to test when one is given, for at most `timeout_ms` (normally
    /// [`VALIDATION_TIMEOUT_MS`]).
    /// With configured output bindings, `workspace_path` must belong to a primary
    /// Git checkout for managed host output isolation.
    pub(in crate::executor::automation::vcs) fn run_required_command(
        &self,
        workspace_path: &Path,
        command: &str,
        selection: Option<&Value>,
        timeout_ms: u64,
    ) -> Result<RequiredCommandRun, OrbitError> {
        let started_at = chrono::Utc::now();
        let started = Instant::now();
        let command = command.trim();
        if command.is_empty() {
            return Err(OrbitError::PolicyDenied(
                "owner required validation contains an empty command".to_string(),
            ));
        }
        let mut environment = self.environment();
        bind_host_output(self.process_env(), &mut environment, workspace_path)?;
        let validation_path = environment
            .path()
            .unwrap_or("<unset; /bin/sh uses its default search path>")
            .to_string();
        // Outside the checkout, which must stay clean while the suite runs.
        let summary_dir = tempfile::Builder::new()
            .prefix("orbit-validation-")
            .tempdir()
            .map_err(|error| {
                OrbitError::Execution(format!("create the validation summary directory: {error}"))
            })?;
        let summary_path = summary_dir.path().join("summary.json");
        let evidence_dir = tempfile::Builder::new()
            .prefix("evidence-")
            .tempdir_in(summary_dir.path())
            .map_err(|error| {
                OrbitError::Execution(format!("create command evidence directory: {error}"))
            })?;
        // Hold the directory before the command runs: even a renamed/replaced parent
        // cannot redirect reads. Only flat, no-follow regular files are accepted.
        let evidence_anchor = std::fs::File::open(evidence_dir.path())?;
        let invocation = evidence_dir
            .path()
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| {
                OrbitError::Execution("command evidence invocation is not UTF-8".into())
            })?;
        let waits_path = summary_dir.path().join("waits");
        orbit_common::fs::io::create_private_dir(&waits_path).map_err(|error| {
            OrbitError::Execution(format!("create validation wait directory: {error}"))
        })?;
        let mut env = environment
            .env
            .iter()
            .filter(|(key, _)| {
                key != evidence::DIRECTORY_ENV
                    && key != evidence::INVOCATION_ENV
                    && key != VALIDATION_SUMMARY_ENV
                    && key != VALIDATION_SELECTION_ENV
                    && key != orbit_common::process::build_budget::WAIT_DIRECTORY_ENV
            })
            .cloned()
            .collect::<Vec<_>>();
        // Imports can still write bytecode if the command enables it. Confine the
        // default cache to this command's existing private temporary directory.
        default_python_cache_prefix(&mut env, &summary_dir.path().join("python-cache"));
        env.push((
            VALIDATION_SUMMARY_ENV.to_string(),
            summary_path.to_string_lossy().into_owned(),
        ));
        env.push((
            orbit_common::process::build_budget::WAIT_DIRECTORY_ENV.to_string(),
            waits_path.to_string_lossy().into_owned(),
        ));
        if let Some(selection) = selection {
            env.push((VALIDATION_SELECTION_ENV.to_string(), selection.to_string()));
        }
        env.push((
            evidence::DIRECTORY_ENV.into(),
            evidence_dir.path().to_string_lossy().into_owned(),
        ));
        env.push((evidence::INVOCATION_ENV.into(), invocation.to_string()));
        let setup_ms = started.elapsed().as_millis();
        let supervised = self.run(workspace_path, command, env, timeout_ms)?;
        let infrastructure_failure = supervised.stop_cause.map(|cause| cause.to_string());
        let outcome = supervised.result;
        // Reuse the wrapper's bounded monotonic snapshots. This grants no timeout
        // credit and introduces no build-tool default or output binding.
        let admission = orbit_common::process::build_budget::read_waits(&waits_path, 0);
        let phase_timings = std::fs::read(&summary_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .filter(|value| value["schema_version"] == 1)
            .map(|value| {
                json!({
                    "compile_ms": value["compile_ms"],
                    "test_ms": value["test_ms"],
                    "package_timings": value["package_timings"],
                })
            });
        let evidence_started = Instant::now();
        let command_evidence =
            CommandEvidence::capture(&evidence_anchor, invocation, workspace_path);
        let evidence_capture_ms = evidence_started.elapsed().as_millis();
        let timing = json!({
            "elapsed_ms": started.elapsed().as_millis(),
            "network_retry_backoff_ms": 0,
            "attempts": [{
                "started_at": started_at,
                "finished_at": chrono::Utc::now(),
                "setup_ms": setup_ms,
                "process_ms": outcome.duration_ms,
                "exit_code": outcome.exit_code,
                "timed_out": outcome.timed_out,
                "admission_waits": admission,
                "phase_timings": phase_timings,
                "command_evidence": command_evidence,
                "evidence_capture_ms": evidence_capture_ms,
            }],
        });
        let summary = ValidationSummary::read(&summary_path);
        // Judge the complete streams before `capture` bounds the log. A skip or
        // deferral in the middle of a large output must still refuse a host pass
        // or known-red continuation. Exit status is judged separately by `passed`
        // and `failures`, so ask the host judge about coverage even on a failed
        // run (its ordinary nonzero branch precedes its skip scan).
        let passed = outcome.success && !outcome.timed_out;
        let host_output_refusal = judge_host_test_output(
            &HostSandboxCommand::RequiredValidation(command.to_string()),
            true,
            outcome.timed_out,
            &format!("{}\n{}", outcome.stdout, outcome.stderr),
        )
        .err();
        let deferred_notice = outcome
            .stdout
            .lines()
            .chain(outcome.stderr.lines())
            .find(|line| {
                let line = line.trim_start();
                line.starts_with(HOST_TEST_DEFERRED_PREFIX)
                    || line.starts_with(SEATBELT_DEFERRAL_PREFIX)
            })
            .map(|line| line.trim().to_string());
        let failures = if passed {
            BTreeSet::new()
        } else {
            failure_identities(
                &format!("{}\n{}", outcome.stdout, outcome.stderr),
                workspace_path,
            )
        };
        let first_failure = infrastructure_failure
            .as_ref()
            .and_then(|_| first_failure_cause(&format!("{}\n{}", outcome.stdout, outcome.stderr)));
        // Fingerprints use the complete streams. `capture` below may insert
        // `[stdout truncated: …]` markers into the stored log; those markers are
        // not part of this input.
        let guard_report = (!passed)
            .then(|| GuardReport::parse(command, &outcome.stdout, &outcome.stderr))
            .flatten();
        let diagnostic_fingerprint = (!passed && failures.is_empty())
            .then(|| match &guard_report {
                // A named guard failure is compared by its guard names and their
                // own diagnostics; incomplete evidence has no fingerprint, never
                // the whole-output hash that successful guards' timings would
                // vary.
                Some(report) => report.fingerprint(workspace_path),
                None if GuardReport::has_failed_marker(command, &outcome.stderr) => None,
                None => diagnostic::diagnostic_fingerprint(
                    &format!("{}\n{}", outcome.stdout, outcome.stderr),
                    workspace_path,
                ),
            })
            .flatten();
        let mut output = capture(&outcome.stdout, &outcome.stderr);
        let missing_tool = (!passed && !outcome.timed_out)
            .then(|| missing_tool(outcome.exit_code, &output, environment.path().unwrap_or("")))
            .flatten();
        // Include failures below a build script too (e.g. make exits 2 when a
        // guardrail cannot resolve rg), rather than relying on shell exit 127.
        if !outcome.success {
            output.push_str(&format!("\n{VALIDATION_PATH_LINE}{validation_path}"));
        }
        Ok(RequiredCommandRun {
            command: command.to_string(),
            exit_code: outcome
                .exit_code
                .unwrap_or(if outcome.success { 0 } else { -1 }),
            timed_out: outcome.timed_out,
            passed,
            output,
            host_output_refusal,
            deferred_notice,
            environment,
            missing_tool,
            infrastructure_failure,
            first_failure,
            network_retries: 0,
            network_evidence: None,
            summary,
            failures,
            diagnostic_fingerprint,
            guard_report,
            timeout_ms,
            timing,
        })
    }
}

/// Evidence that a failed command could not reach the network. Landing reads
/// a failed hosted check's log with the same rule [ORB-15956].
pub(in crate::executor::automation::vcs) fn network_inconclusive(output: &str) -> Option<String> {
    static PATTERN: OnceLock<Option<Regex>> = OnceLock::new();
    let pattern = PATTERN
        .get_or_init(|| {
            Regex::new(
                r"(?im)^.*(?:\bstatus 000\b|\bhttp(?:_code)?[ :=]+000\b|\bcurl: \((?:5|6|7|28|35|56)\)|could not resolve (?:host|proxy)|temporary failure in name resolution|name or service not known|\beai_again\b|getaddrinfo .*(?:failed|enotfound)|tls handshake timeout|ssl connection timeout|handshake (?:timed out|operation timed out)|tls: handshake timeout).*$",
            )
            .ok()
        })
        .as_ref()?;
    pattern
        .find(output)
        .map(|line| line.as_str().trim().to_string())
}

/// One attempt's timeout: the validation ceiling, shortened to what is left
/// before `deadline`, and never zero.
fn attempt_timeout_ms(deadline: Option<Instant>) -> u64 {
    let left = deadline.map_or(u64::MAX, |deadline| {
        u64::try_from(
            deadline
                .saturating_duration_since(Instant::now())
                .as_millis(),
        )
        .unwrap_or(u64::MAX)
    });
    VALIDATION_TIMEOUT_MS.min(left).max(1)
}
