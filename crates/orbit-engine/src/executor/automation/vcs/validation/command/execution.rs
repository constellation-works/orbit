//! Full command result and its bounded failure diagnostics.

use orbit_common::OrbitError;
use orbit_common::text::floor_char_boundary;
use orbit_exec::{ValidationEnvironment, program_on_path};
use orbit_types::workflow::{
    BaselineRedFailures, HostEvidenceRefusal, RequiredValidationFailureKind,
    VALIDATION_ENVIRONMENT_MARKER,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::OnceLock;

use super::diagnostic::VALIDATION_PATH_LINE;
use super::failure::normalize_output;
use super::guard::GuardReport;

/// A selection, as a candidate run's summary reported it, that the command
/// must test instead of choosing its own.
pub(super) use orbit_common::env_vars::ORBIT_VALIDATION_SELECTION as VALIDATION_SELECTION_ENV;
/// The file a required command may write its [`ValidationSummary`] to.
pub(super) use orbit_common::env_vars::ORBIT_VALIDATION_SUMMARY as VALIDATION_SUMMARY_ENV;

/// Diagnostic messages carry summaries and artifact references, never logs.
pub(in crate::executor::automation::vcs) const MAX_VALIDATION_MESSAGE_BYTES: usize = 16 * 1024;

/// One required command's captured result on the candidate.
pub(in crate::executor::automation::vcs) struct RequiredCommandRun {
    pub(in crate::executor::automation::vcs) command: String,
    pub(in crate::executor::automation::vcs) exit_code: i32,
    pub(in crate::executor::automation::vcs) timed_out: bool,
    pub(in crate::executor::automation::vcs) passed: bool,
    pub(in crate::executor::automation::vcs) output: String,
    /// Why the complete output cannot count as executed host coverage,
    /// independently of the exit status. Ordinary failed tests stay in
    /// `failures`; skips and sandbox refusals prevent known-red and flaky-test
    /// continuation.
    pub(in crate::executor::automation::vcs) host_output_refusal: Option<HostEvidenceRefusal>,
    /// The first `DEFERRED:` or Seatbelt `SKIP: sandbox-exec cannot apply a
    /// profile:` line the run printed: a test returned without running its
    /// sandbox-confined path. A failed run keeps it too, so its failures are
    /// never read as known red over a path that never ran [ORB-15546].
    pub(in crate::executor::automation::vcs) deferred_notice: Option<String>,
    /// The environment the command ran in.
    pub(in crate::executor::automation::vcs) environment: ValidationEnvironment,
    /// Set when the command failed because a tool was missing.
    pub(in crate::executor::automation::vcs) missing_tool: Option<MissingTool>,
    /// The supervisor's reason for stopping before a conclusive test result.
    pub(in crate::executor::automation::vcs) infrastructure_failure: Option<String>,
    /// The first failure the complete output shows, for a run the supervisor
    /// stopped ([`first_failure_cause`]).
    pub(in crate::executor::automation::vcs) first_failure: Option<String>,
    /// Reruns after a network-inconclusive failure [ORB-14258].
    pub(in crate::executor::automation::vcs) network_retries: u32,
    /// The line showing the failure was the network's, when it still was
    /// after every rerun.
    pub(in crate::executor::automation::vcs) network_evidence: Option<String>,
    /// What the command reported it ran, when it reports that.
    pub(in crate::executor::automation::vcs) summary: Option<ValidationSummary>,
    /// The failures a failed run's complete output names
    /// (`failure_identities`), before capture bounded it [ORB-15375].
    /// Empty for a run that passed.
    pub(in crate::executor::automation::vcs) failures: BTreeSet<String>,
    /// Normalized complete diagnostics, independent of bounded log capture.
    /// Absent for passing or identified runs and empty diagnostics; never known red.
    pub(in crate::executor::automation::vcs) diagnostic_fingerprint: Option<String>,
    /// The guards a failed `make ci-guards` run names as failed, with their
    /// own first diagnostic lines, for the step error.
    pub(super) guard_report: Option<GuardReport>,
    /// The timeout allowance in milliseconds the command ran under [ORB-15350].
    pub(in crate::executor::automation::vcs) timeout_ms: u64,
    /// Advisory elapsed and admission evidence; never used to judge a pass.
    pub(in crate::executor::automation::vcs) timing: Value,
}

impl RequiredCommandRun {
    /// The refusal both validation steps report for a command that did not
    /// pass, carrying a bounded summary. A missing tool is reported as the
    /// validation environment's failure, with the marker, full searched PATH
    /// and tool. PATH is not bounded: operators need every searched directory.
    pub(in crate::executor::automation::vcs) fn failure(
        &self,
        candidate: &str,
        baseline: &str,
        logs: &str,
    ) -> OrbitError {
        let summary = self.failure_summary(candidate, baseline, logs);
        if let Some(cause) = &self.infrastructure_failure {
            let cause = orbit_types::workflow::neutralize_control_plane_markers(cause);
            return OrbitError::Execution(format!(
                "{VALIDATION_ENVIRONMENT_MARKER} {summary} Stopped: {}.{} The candidate was not \
                 judged.",
                bounded_validation_text(&cause, 1024),
                self.first_failure
                    .as_deref()
                    .map_or_else(String::new, |first| {
                        let first = orbit_types::workflow::neutralize_control_plane_markers(first);
                        format!(
                            " First failure before the stop: {}",
                            bounded_validation_text(&first, 1024)
                        )
                    }),
            ));
        }
        let Some(missing) = &self.missing_tool else {
            return OrbitError::Execution(format!(
                "{summary} The required validation did not pass."
            ));
        };
        let evidence = orbit_types::workflow::neutralize_control_plane_markers(&missing.evidence);
        OrbitError::Execution(format!(
            "{VALIDATION_ENVIRONMENT_MARKER} {summary} {} the validation environment (source: {}, \
             Required validation PATH={}). The candidate was \
             not judged: make the tool available to the owner's login shell or set \
             `workflow.validation_env.path`, then resume the run. Evidence: {}",
            missing.tool.as_deref().map_or_else(
                || "a tool it runs is missing from".to_string(),
                |tool| format!(
                    "required tool `{}` is missing from",
                    bounded_validation_text(
                        &orbit_types::workflow::neutralize_control_plane_markers(tool),
                        256
                    )
                )
            ),
            self.environment.source.as_str(),
            self.environment.path().unwrap_or("<unset>"),
            bounded_validation_text(&evidence, 1024),
        ))
    }

    /// Mandatory evidence first, with independently bounded fields so even
    /// oversized commands and test identities cannot displace the log paths.
    pub(in crate::executor::automation::vcs) fn failure_summary(
        &self,
        candidate: &str,
        baseline: &str,
        logs: &str,
    ) -> String {
        // Named guard failures lead with the guard and its own diagnostic:
        // the output tail is only the last guards' timings.
        let failures = self
            .guard_report
            .as_ref()
            .filter(|_| self.failures.is_empty())
            .map(|report| {
                bounded_validation_text(
                    &orbit_types::workflow::neutralize_control_plane_markers(&report.describe()),
                    2048,
                )
            })
            .or_else(|| hold_failures(self.failures.iter().cloned(), &self.output).describe())
            .unwrap_or_else(|| "no failing test named".to_string());
        let command = orbit_types::workflow::neutralize_control_plane_markers(&self.command);
        let baseline = orbit_types::workflow::neutralize_control_plane_markers(baseline);
        format!(
            "required validation '{}' on candidate {} (exit {}{}; {}). {} Base verdict: {}",
            bounded_validation_text(&command, 4096),
            bounded_validation_text(candidate, 128),
            self.exit_code,
            if self.timed_out { ", timed out" } else { "" },
            failures,
            bounded_validation_text(logs, 2048),
            bounded_validation_text(&baseline, 2048),
        )
    }

    /// Coverage refusals use the same evidence as nonzero exits.
    pub(in crate::executor::automation::vcs) fn coverage_failure_with_evidence(
        &self,
        candidate: &str,
        replay: bool,
        baseline: &str,
        logs: &str,
    ) -> Option<OrbitError> {
        self.coverage_failure(candidate, replay).map(|error| {
            let message = format!(
                "{} {}",
                self.failure_summary(candidate, baseline, logs),
                bounded_validation_text(&error.to_string(), 2048)
            );
            // Preserve policy refusals and the environment marker for
            // recovery and settlement.
            match error {
                OrbitError::PolicyDenied(_) => OrbitError::PolicyDenied(message),
                _ => OrbitError::Execution(message),
            }
        })
    }

    /// The refusal for a command that exited zero but printed a deferral
    /// notice, so a sandbox-confined path never ran on the host that validates
    /// the candidate. Only a `DEFERRED:` line or the Seatbelt guard's
    /// `SKIP: sandbox-exec cannot apply a profile:` line counts [ORB-15409]:
    /// other `SKIP:` and `skipping` lines are common in other tools' output
    /// and stay with the host judge. Typed as the validation environment's
    /// failure, which no recovery repairs: the candidate was not judged.
    pub(in crate::executor::automation::vcs) fn deferral_failure(
        &self,
        candidate: &str,
    ) -> Option<OrbitError> {
        // The notice is the command's own output: neutralize it so a quoted
        // control-plane marker cannot classify this refusal.
        let notice = self.deferred_notice.as_ref().filter(|_| self.passed)?;
        let notice = orbit_types::workflow::neutralize_control_plane_markers(notice);
        Some(OrbitError::Execution(format!(
            "{VALIDATION_ENVIRONMENT_MARKER} required validation '{}' exited zero on candidate \
             {candidate} but deferred a sandbox-confined path, so it never ran before delivery \
             (`{notice}`). The candidate was not judged: this host cannot apply the sandbox the \
             path needs. Run the command outside any agent sandbox on a host of the OS that \
             printed the notice, then resume the run.",
            self.command
        )))
    }

    /// The refusal for a replayed deferral [ORB-15287] whose native run did
    /// not report executing a test, so it replayed nothing: the command is
    /// not an affected-test gate, or it selected nothing on this candidate.
    pub(in crate::executor::automation::vcs) fn replay_failure(
        &self,
        candidate: &str,
    ) -> Option<OrbitError> {
        let executed = self.summary.as_ref().and_then(|summary| summary.tests_run);
        (executed.unwrap_or(0) == 0).then(|| {
            OrbitError::PolicyDenied(format!(
                "required validation '{}' was handed off to replay the sandbox tests an \
                 agent sandbox deferred, but its native run on candidate {candidate} reported \
                 {} through `{VALIDATION_SUMMARY_ENV}`, so it replayed nothing. Only an \
                 affected-test gate that reports what it executed can carry a deferral.",
                self.command,
                executed.map_or_else(
                    || "no executed-test count".to_string(),
                    |_| { "0 executed tests".to_string() }
                )
            ))
        })
    }

    /// Coverage that must be resolved before either a pass or a known-red
    /// continuation: a successful deferral, or a replay that executed nothing.
    /// Missing tools, supervisor stops and timeouts keep their ordinary
    /// failure handling; none can reach a known-red continuation.
    pub(in crate::executor::automation::vcs) fn coverage_failure(
        &self,
        candidate: &str,
        replay: bool,
    ) -> Option<OrbitError> {
        if self.missing_tool.is_some() || self.infrastructure_failure.is_some() || self.timed_out {
            return None;
        }
        self.deferral_failure(candidate)
            .or_else(|| replay.then(|| self.replay_failure(candidate)).flatten())
    }

    /// How the environment was resolved, as recorded on logs and step output.
    pub(in crate::executor::automation::vcs) fn environment_record(&self) -> Value {
        environment_record(&self.environment)
    }

    /// `environment` when the command stopped, lacked a tool or deferred a path,
    /// `candidate` when it otherwise failed, `None` when it passed.
    pub(in crate::executor::automation::vcs) fn failure_kind(
        &self,
    ) -> Option<RequiredValidationFailureKind> {
        if self.infrastructure_failure.is_some() {
            return Some(RequiredValidationFailureKind::Environment);
        }
        match (&self.missing_tool, self.passed) {
            (_, true) if self.deferred_notice.is_some() => {
                Some(RequiredValidationFailureKind::Environment)
            }
            (_, true) => None,
            (Some(_), false) => Some(RequiredValidationFailureKind::Environment),
            (None, false) => Some(RequiredValidationFailureKind::Candidate),
        }
    }

    /// Bounded diagnostic explaining that retries still could not reach the
    /// network, neutralizing control-plane markers in the command's own output.
    pub(in crate::executor::automation::vcs) fn network_inconclusive_clause(
        &self,
    ) -> Option<String> {
        let network = self.network_evidence.as_deref()?;
        let network = orbit_types::workflow::neutralize_control_plane_markers(network);
        Some(format!(
            "Could not reach the network after {} retries ({}); the candidate was not judged.",
            self.network_retries,
            bounded_validation_text(&network, 1024)
        ))
    }

    pub(in crate::executor::automation::vcs) fn missing_tool_name(&self) -> Option<&str> {
        self.missing_tool
            .as_ref()
            .and_then(|missing| missing.tool.as_deref())
    }

    /// The selection the command reported testing, for a base rerun.
    pub(in crate::executor::automation::vcs) fn selection(&self) -> Option<&Value> {
        self.summary.as_ref().map(|summary| &summary.selection)
    }
}

/// What a command reported about its own run in [`VALIDATION_SUMMARY_ENV`]:
/// `{"schema_version": 1, "selection": ..., "tests_run": n | null}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationSummary {
    /// What the command chose to test, in its own terms. Only compared for
    /// equality and handed back through [`VALIDATION_SELECTION_ENV`].
    pub selection: Value,
    /// Tests executed, or `None` when the command could not count them.
    pub tests_run: Option<u64>,
    /// Normalized identities actually executed, from the runner's report.
    /// Older summaries and runners without identity evidence leave this absent.
    #[serde(default)]
    pub executed_tests: Option<BTreeSet<String>>,
}

impl ValidationSummary {
    pub(super) fn read(path: &Path) -> Option<Self> {
        #[derive(Deserialize)]
        struct Recorded {
            schema_version: u32,
            selection: Value,
            tests_run: Option<u64>,
            #[serde(default)]
            executed_tests: Option<BTreeSet<String>>,
        }
        let bytes = std::fs::read(path).ok()?;
        match serde_json::from_slice::<Recorded>(&bytes) {
            Ok(recorded) if recorded.schema_version == 1 && !recorded.selection.is_null() => {
                Some(Self {
                    selection: recorded.selection,
                    tests_run: recorded.tests_run,
                    executed_tests: recorded.executed_tests,
                })
            }
            Ok(_) | Err(_) => {
                tracing::warn!(
                    path = %path.display(),
                    "ignoring a required validation summary that is not schema version 1"
                );
                None
            }
        }
    }
}

/// Evidence that a failed command lacked a tool, not a passing candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MissingTool {
    /// The tool's name, when the output names it.
    pub(crate) tool: Option<String>,
    /// The output line (or exit status) that showed it.
    pub(crate) evidence: String,
}

/// Bound a diagnostic field on a UTF-8 boundary, leaving room for evidence.
pub(in crate::executor::automation::vcs) fn bounded_validation_text(
    text: &str,
    limit: usize,
) -> String {
    if text.len() <= limit {
        return text.to_string();
    }
    format!(
        "{}…",
        &text[..floor_char_boundary(text, limit.saturating_sub(3))]
    )
}

/// The recorded shape of a resolved validation environment: its source, PATH
/// and login-shell outcome.
pub(crate) fn environment_record(environment: &ValidationEnvironment) -> Value {
    json!({
        "source": environment.source.as_str(),
        "path": environment.path(),
        "login_shell": environment
            .login_shell
            .as_ref()
            .map(|shell| shell.display().to_string()),
        "login_shell_enabled": environment.login_shell_enabled,
        "login_shell_error": environment.login_shell_error,
        "probe_mode": environment.probe_mode.map(|mode| mode.as_str()),
        "fallback_reason": environment.fallback_reason,
        "config_path": environment.config_path,
        "path_mode": "prepend",
        "build_output": {
            "env": environment.build_output_env,
            "directory": environment.build_output_dir,
            "source": environment.build_output_source,
            "context": "host",
        },
    })
}

/// What a hold records as failing [ORB-15374]: `identities`, as
/// `failure_identities` parsed them from `output`, or the tail of `output`
/// without the `PATH` line Orbit appends to a failed run, which names the
/// host rather than the failure.
pub(in crate::executor::automation::vcs) fn hold_failures(
    identities: impl IntoIterator<Item = String>,
    output: &str,
) -> BaselineRedFailures {
    let output = output
        .lines()
        .filter(|line| !line.starts_with(VALIDATION_PATH_LINE))
        .collect::<Vec<_>>()
        .join("\n");
    BaselineRedFailures::new(identities, &output)
}

/// Whether a failed command's exit status and output show a missing tool.
///
/// Name-bearing shell diagnostics come first so the tool is reported; a
/// guardrail line only counts when the tool it names is absent from `path`,
/// so a test that merely prints "… is required" is still a candidate failure.
pub(crate) fn missing_tool(
    exit_code: Option<i32>,
    output: &str,
    path: &str,
) -> Option<MissingTool> {
    struct Patterns {
        not_found: Regex,
        zsh: Regex,
        exec_failed: Regex,
        cargo_subcommand: Regex,
        guardrail: Regex,
        make_127: Regex,
    }
    static PATTERNS: OnceLock<Option<Patterns>> = OnceLock::new();
    let patterns = PATTERNS
        .get_or_init(|| {
            Some(Patterns {
                // bash: line 1: rg: command not found / /bin/sh: 1: rg: not found
                not_found: Regex::new(
                    r#"(?m)^(?:.*?([^\s:'"`]+): command not found|\S*sh: (?:line )?\d+: ([^\s:'"`]+): not found)\s*$"#,
                )
                .ok()?,
                // zsh: command not found: rg
                zsh: Regex::new(r"(?m)command not found: (\S+)\s*$").ok()?,
                // make: rg: No such file or directory / env: 'rg': No such …
                exec_failed: Regex::new(
                    r"(?m)^(?:make(?:\[\d+\])?|env|xargs|nohup|exec): '?([^\s:']+)'?: No such file or directory\s*$",
                )
                .ok()?,
                // error: no such command: `nextest`
                cargo_subcommand: Regex::new(r"no such (?:sub)?command: `([^`\s]+)`").ok()?,
                // ci-guardrails: ripgrep (rg) is required; install it before running
                guardrail: Regex::new(
                    r"(?im)^\s*(?:[\w./-]+:\s+)?(?:error:\s+)?([A-Za-z][\w.+-]*)(?:\s+\(([A-Za-z][\w.+-]*)\))?\s+is required\b.*\binstall",
                )
                .ok()?,
                // make: *** [Makefile:3: ci] Error 127
                make_127: Regex::new(r"(?m)^make(?:\[\d+\])?: \*\*\* .*Error 127\s*$").ok()?,
            })
        })
        .as_ref()?;

    let named = |regex: &Regex| {
        regex.captures(output).map(|captures| MissingTool {
            tool: captures
                .iter()
                .skip(1)
                .flatten()
                .next()
                .map(|tool| tool.as_str().to_string()),
            evidence: captures
                .get(0)
                .map_or(String::new(), |line| line.as_str().trim().to_string()),
        })
    };
    if let Some(found) = named(&patterns.not_found)
        .or_else(|| named(&patterns.zsh))
        .or_else(|| named(&patterns.exec_failed))
    {
        return Some(found);
    }
    if let Some(captures) = patterns.cargo_subcommand.captures(output) {
        return Some(MissingTool {
            tool: captures
                .get(1)
                .map(|name| format!("cargo-{}", name.as_str())),
            evidence: captures
                .get(0)
                .map_or(String::new(), |line| line.as_str().trim().to_string()),
        });
    }
    for captures in patterns.guardrail.captures_iter(output) {
        let tool = captures
            .get(2)
            .or_else(|| captures.get(1))
            .map(|tool| tool.as_str().to_string());
        if tool
            .as_deref()
            .is_some_and(|tool| !program_on_path(tool, path))
        {
            return Some(MissingTool {
                tool,
                evidence: captures
                    .get(0)
                    .map_or(String::new(), |line| line.as_str().trim().to_string()),
            });
        }
    }
    if exit_code == Some(127) {
        return Some(MissingTool {
            tool: None,
            evidence: "the shell exited 127 (command not found)".to_string(),
        });
    }
    patterns.make_127.find(output).map(|line| MissingTool {
        tool: None,
        evidence: line.as_str().trim().to_string(),
    })
}

/// The first failure `output` shows, on one line: the first test panic with
/// the message lines after it (libtest and nextest both print
/// `thread '<test>' panicked at <location>:` and then the message), or else
/// the first compiler error with its location.
pub(super) fn first_failure_cause(output: &str) -> Option<String> {
    const MESSAGE_LINES: usize = 4;
    let lines = output.lines().map(normalize_output).collect::<Vec<_>>();
    let cause = if let Some(at) = lines
        .iter()
        .position(|line| line.starts_with("thread '") && line.contains(" panicked at "))
    {
        let message = lines[at + 1..]
            .iter()
            .take_while(|line| {
                !line.is_empty()
                    && !line.starts_with("note:")
                    && !line.starts_with("stack backtrace")
            })
            .take(MESSAGE_LINES);
        std::iter::once(&lines[at])
            .chain(message)
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(" ")
    } else {
        let at = lines
            .iter()
            .position(|line| line.starts_with("error: ") || line.starts_with("error["))?;
        let location = lines[at + 1..]
            .iter()
            .take(3)
            .find(|line| line.starts_with("--> "));
        match location {
            Some(location) => format!("{} {location}", lines[at]),
            None => lines[at].clone(),
        }
    };
    Some(bounded_validation_text(&cause, 1024))
}
