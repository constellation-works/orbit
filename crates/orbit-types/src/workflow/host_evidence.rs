//! Host-run review evidence that a confined agent lane cannot produce
//! [ORB-14478].
//!
//! Tests that exercise Orbit's own sandbox paths need to apply a sandbox: a
//! Seatbelt profile on macOS, Bubblewrap namespaces on Linux. Inside an agent
//! lane, which is already confined, the kernel refuses the nested sandbox, so
//! those tests skip or fail without saying anything about the candidate. A
//! reviewer names such a check as a `host_sandbox_test` requirement with the
//! host OS it needs, and Orbit's own machinery on a host of that OS runs it
//! outside the agent sandbox. One contract serves both hosts: the requirement
//! kind, [`EvidenceHostOs`], the closed command grammar
//! ([`HostSandboxCommand::admit`]) and the output judgement
//! ([`judge_host_test_output`]).

use serde::{Deserialize, Serialize};

/// Text a sandbox wrapper or a sandbox test prints when this host cannot
/// apply the sandbox at all.
const SANDBOX_UNAVAILABLE_MARKERS: &[&str] = &[
    SEATBELT_APPLY_REFUSAL,
    "sandbox-exec cannot apply a profile",
    BUBBLEWRAP_NAMESPACE_REFUSALS[0],
    BUBBLEWRAP_NAMESPACE_REFUSALS[1],
    BUBBLEWRAP_NAMESPACE_REFUSALS[2],
    BUBBLEWRAP_NAMESPACE_REFUSALS[3],
];

/// What `sandbox-exec` prints when an enclosing Seatbelt sandbox refuses to
/// apply another profile, as inside an agent lane on macOS. It exits
/// [`SEATBELT_APPLY_REFUSAL_EXIT`].
pub const SEATBELT_APPLY_REFUSAL: &str = "sandbox_apply: Operation not permitted";

/// The exit status `sandbox-exec` reports with [`SEATBELT_APPLY_REFUSAL`].
pub const SEATBELT_APPLY_REFUSAL_EXIT: i32 = 71;

/// What Bubblewrap prints when an enclosing sandbox refuses the nested user
/// namespace it needs, as inside an agent lane on Linux. The wording differs
/// by release: 0.11.1 prints `No permissions to create a new namespace`, and
/// 0.9.0 prints `No permissions to create new namespace`; namespace creation
/// can also fail with `Operation not permitted` or `Permission denied`.
/// Match a probe or a notice with [`is_bubblewrap_namespace_refusal`], never
/// with this constant alone.
pub const BUBBLEWRAP_NAMESPACE_REFUSAL: &str = "No permissions to create a new namespace";

/// Every known spelling of [`BUBBLEWRAP_NAMESPACE_REFUSAL`].
pub const BUBBLEWRAP_NAMESPACE_REFUSALS: &[&str] = &[
    BUBBLEWRAP_NAMESPACE_REFUSAL,
    "No permissions to create new namespace",
    "Creating new namespace failed: Operation not permitted",
    "Creating new namespace failed: Permission denied",
];

/// The line prefix a test prints when it returns without exercising its
/// sandbox-confined path because this host cannot apply the sandbox
/// [ORB-14334]. A reviewer records each such line in the validation
/// record's `deferred`.
pub const HOST_TEST_DEFERRED_PREFIX: &str = "DEFERRED:";

/// The deferral a Bubblewrap-gated test prints, followed by the test's name
/// and the lane's refusal: `DEFERRED: agent lane sandbox cannot nest Bubblewrap:
/// <test>: <detail>`.
pub const BUBBLEWRAP_DEFERRAL_PREFIX: &str = "DEFERRED: agent lane sandbox cannot nest Bubblewrap:";

/// The prefix older task evidence may use for a Bubblewrap deferral.
/// New notices use [`BUBBLEWRAP_DEFERRAL_PREFIX`], which identifies the lane
/// sandbox as the cause rather than implying Bubblewrap is missing from the
/// host.
// compat-until: 2026-12-28 (270572b9a855, ORB-29976)
pub const LEGACY_BUBBLEWRAP_DEFERRAL_PREFIX: &str = "DEFERRED: bubblewrap unavailable:";

/// The skip a Seatbelt-gated test prints when `sandbox-exec` refuses to apply
/// a profile, followed by the test's name and the refusal:
/// `SKIP: sandbox-exec cannot apply a profile: <test>: <detail>` [ORB-15409].
pub const SEATBELT_DEFERRAL_PREFIX: &str = "SKIP: sandbox-exec cannot apply a profile:";

/// The deferral a test prints when the sandbox refuses to exec `ps`, which it
/// needs to read a process start time, followed by the test's name and the
/// refusal: `DEFERRED: ps denied: <test>: <detail>`. A macOS agent lane's
/// Seatbelt sandbox refuses the setuid `ps`; only a claimed leaf on macOS may
/// defer it [ORB-15587].
pub const PS_DENIED_DEFERRAL_PREFIX: &str = "DEFERRED: ps denied:";

/// The diagnostic prefix a test prints when it skips an assertion that needs a
/// newer Git feature than the host's installed `git` supports.
///
/// Uses `test-note:` rather than [`HOST_TEST_DEFERRED_PREFIX`] (`DEFERRED:`)
/// because an older host Git is not a sandbox refusal: required validation,
/// [`judge_host_test_output`], and deferred-sandbox handoffs must not treat it
/// as a deferred sandbox path.
pub const GIT_FEATURE_NOTE_PREFIX: &str = "test-note: git feature unavailable:";

/// What a sandbox's refusal to exec `ps` reports: `EPERM`.
pub const PS_EXEC_REFUSAL: &str = "Operation not permitted";

/// Line prefixes a test prints when it returns without exercising its path.
const SKIP_PREFIXES: &[&str] = &["SKIP:", HOST_TEST_DEFERRED_PREFIX, "skipping:", "skipping "];

/// The host operating system a host-run check must execute on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceHostOs {
    Linux,
    Macos,
}

impl EvidenceHostOs {
    /// This process's host OS, when it is one a check can name.
    pub fn current() -> Option<Self> {
        match std::env::consts::OS {
            "linux" => Some(Self::Linux),
            "macos" => Some(Self::Macos),
            _ => None,
        }
    }

    /// The evidence OS of an admission host OS, when a check can name it.
    pub fn of_host(os: Option<crate::task::HostOs>) -> Option<Self> {
        match os? {
            crate::task::HostOs::Linux => Some(Self::Linux),
            crate::task::HostOs::Macos => Some(Self::Macos),
            crate::task::HostOs::Windows => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Linux => "linux",
            Self::Macos => "macos",
        }
    }
}

/// Why a host did not produce a passing `host_sandbox_test` result. Every
/// reason except [`Self::TestFailed`] leaves the evidence missing, so the
/// review holds rather than accepts; a failed test is a failed check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostEvidenceReason {
    /// The command contains a character outside the admitted word set: a
    /// shell metacharacter, quote, escape or control character. Never run.
    ShellMetacharacter,
    /// The command names a program or shape outside the allowlist. Never run.
    CommandNotAllowed,
    /// An argument is outside the `cargo test` grammar. Never run.
    ArgumentNotAllowed,
    /// The requirement names another host OS. Never run here.
    OsMismatch,
    /// The checkout is not clean at the held commit. Never run.
    CandidateChanged,
    /// The kernel refused the sandbox the test needs on this host too.
    SandboxUnavailable,
    /// The run passed but a test reported that it skipped or deferred.
    SelfSkipped,
    /// The run passed without executing a single test.
    NoTestsRan,
    /// A tool the command needs is missing from the validation environment.
    ToolMissing,
    /// The command exceeded its time limit.
    TimedOut,
    /// The command could not be started.
    RunFailed,
    /// The command ran and failed.
    TestFailed,
}

impl HostEvidenceReason {
    /// Stable name recorded in certificates, logs and escalations.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ShellMetacharacter => "shell_metacharacter",
            Self::CommandNotAllowed => "command_not_allowed",
            Self::ArgumentNotAllowed => "argument_not_allowed",
            Self::OsMismatch => "os_mismatch",
            Self::CandidateChanged => "candidate_changed",
            Self::SandboxUnavailable => "sandbox_unavailable",
            Self::SelfSkipped => "self_skipped",
            Self::NoTestsRan => "no_tests_ran",
            Self::ToolMissing => "tool_missing",
            Self::TimedOut => "timed_out",
            Self::RunFailed => "run_failed",
            Self::TestFailed => "test_failed",
        }
    }
}

/// A typed refusal with the detail that explains it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostEvidenceRefusal {
    pub reason: HostEvidenceReason,
    pub detail: String,
}

impl HostEvidenceRefusal {
    fn new(reason: HostEvidenceReason, detail: impl Into<String>) -> Self {
        Self {
            reason,
            detail: detail.into(),
        }
    }
}

/// A `host_sandbox_test` command a host admits to run outside the agent
/// sandbox. Every character is restricted to ASCII letters, digits, `.`,
/// `_`, `/`, `:`, `@`, `+`, `=`, `-`, or a space. This allowlist excludes
/// shell metacharacters, but an owner-required command is still parsed by a
/// shell. For example, `MODE=ci ./check` sets an environment variable before
/// running the relative executable `./check`; its words are not the same as
/// whitespace-split argv.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostSandboxCommand {
    /// `cargo test -p <crate> --test <target> [<filter>]`: one integration
    /// test target, optionally filtered. A single `--` may precede the filter.
    CargoTest {
        package: String,
        target: String,
        filter: Option<String>,
    },
    /// `cargo test -p <crate> --lib [<filter>]`: the crate's library unit
    /// tests, optionally filtered to one test. A single `--` may precede the
    /// filter. Not combined with `--test` or any other cargo option.
    CargoLibTest {
        package: String,
        filter: Option<String>,
    },
    /// One of the owner's captured required validation commands, verbatim.
    /// The leaf's own validation step runs the same command on the host.
    RequiredValidation(String),
}

impl HostSandboxCommand {
    /// Admit `command` or refuse it with a typed reason. The allowlist is
    /// closed: `cargo test -p <crate> --test <target> [<filter>]`,
    /// `cargo test -p <crate> --lib [<filter>]`, or an exact entry of
    /// `required_validation_commands` (the owner's captured list).
    pub fn admit(
        command: &str,
        required_validation_commands: &[String],
    ) -> Result<Self, HostEvidenceRefusal> {
        use HostEvidenceReason as R;
        if let Some(bad) = command.chars().find(|c| !plain_char(*c) && *c != ' ') {
            return Err(HostEvidenceRefusal::new(
                R::ShellMetacharacter,
                format!("`{command}` contains {bad:?}, outside [A-Za-z0-9._/:@+=-] and spaces"),
            ));
        }
        let words = command
            .split(' ')
            .filter(|word| !word.is_empty())
            .collect::<Vec<_>>();
        if words.is_empty() {
            return Err(HostEvidenceRefusal::new(
                R::CommandNotAllowed,
                "the command is empty",
            ));
        }
        let canonical = words.join(" ");
        if required_validation_commands
            .iter()
            .any(|required| required.trim() == canonical)
        {
            return Ok(Self::RequiredValidation(canonical));
        }
        if words[..2.min(words.len())] != ["cargo", "test"] {
            return Err(HostEvidenceRefusal::new(
                R::CommandNotAllowed,
                format!(
                    "`{canonical}` is neither `cargo test -p <crate> --test <target> [<filter>]`, \
                     `cargo test -p <crate> --lib [<filter>]`, nor one of the owner's required \
                     validation commands"
                ),
            ));
        }
        let mut package = None;
        let mut target = None;
        let mut lib = false;
        let mut filter = None;
        let mut rest = words[2..].iter();
        while let Some(word) = rest.next() {
            match *word {
                "-p" | "--package" => {
                    let Some(value) = rest.next().filter(|value| !value.starts_with('-')) else {
                        return Err(HostEvidenceRefusal::new(
                            R::ArgumentNotAllowed,
                            format!("`{word}` needs a value"),
                        ));
                    };
                    if package.replace(value.to_string()).is_some() {
                        return Err(HostEvidenceRefusal::new(
                            R::ArgumentNotAllowed,
                            format!("`{word}` is given twice"),
                        ));
                    }
                }
                "--test" => {
                    let Some(value) = rest.next().filter(|value| !value.starts_with('-')) else {
                        return Err(HostEvidenceRefusal::new(
                            R::ArgumentNotAllowed,
                            "`--test` needs a value",
                        ));
                    };
                    if lib {
                        return Err(HostEvidenceRefusal::new(
                            R::ArgumentNotAllowed,
                            "`--lib` cannot be combined with `--test`",
                        ));
                    }
                    if target.replace(value.to_string()).is_some() {
                        return Err(HostEvidenceRefusal::new(
                            R::ArgumentNotAllowed,
                            "`--test` is given twice",
                        ));
                    }
                }
                "--lib" => {
                    if lib {
                        return Err(HostEvidenceRefusal::new(
                            R::ArgumentNotAllowed,
                            "`--lib` is given twice",
                        ));
                    }
                    if target.is_some() {
                        return Err(HostEvidenceRefusal::new(
                            R::ArgumentNotAllowed,
                            "`--lib` cannot be combined with `--test`",
                        ));
                    }
                    lib = true;
                }
                "--" => {
                    let selector_ready =
                        package.is_some() && filter.is_none() && (target.is_some() != lib);
                    match rest.as_slice() {
                        [value] if !value.starts_with('-') && selector_ready => {
                            filter = Some(value.to_string());
                        }
                        _ => {
                            return Err(HostEvidenceRefusal::new(
                                R::ArgumentNotAllowed,
                                "`--` must follow `-p <crate>` and exactly one of `--test <target>` \
                                 or `--lib`, and precede the only test filter",
                            ));
                        }
                    }
                    break;
                }
                _ if word.starts_with('-') => {
                    return Err(HostEvidenceRefusal::new(
                        R::ArgumentNotAllowed,
                        format!("option `{word}` is not admitted"),
                    ));
                }
                _ => {
                    if filter.replace(word.to_string()).is_some() {
                        return Err(HostEvidenceRefusal::new(
                            R::ArgumentNotAllowed,
                            "only one test filter is admitted",
                        ));
                    }
                }
            }
        }
        match (package, target, lib) {
            (Some(package), Some(target), false) => Ok(Self::CargoTest {
                package,
                target,
                filter,
            }),
            (Some(package), None, true) => Ok(Self::CargoLibTest { package, filter }),
            (None, _, true) => Err(HostEvidenceRefusal::new(
                R::ArgumentNotAllowed,
                "`cargo test --lib` needs `-p <crate>`",
            )),
            _ => Err(HostEvidenceRefusal::new(
                R::ArgumentNotAllowed,
                "`cargo test` needs `-p <crate>` and either `--test <target>` or `--lib`",
            )),
        }
    }

    /// The command line the host runs. A `cargo test` run adds
    /// `-- --nocapture`, so a test's own skip notice reaches the judgement.
    pub fn host_command(&self) -> String {
        match self {
            Self::CargoTest {
                package,
                target,
                filter,
            } => {
                let mut words = vec!["cargo", "test", "-p", package, "--test", target];
                words.extend(filter.as_deref());
                words.extend(["--", "--nocapture"]);
                words.join(" ")
            }
            Self::CargoLibTest { package, filter } => {
                let mut words = vec!["cargo", "test", "-p", package, "--lib"];
                words.extend(filter.as_deref());
                words.extend(["--", "--nocapture"]);
                words.join(" ")
            }
            Self::RequiredValidation(command) => command.clone(),
        }
    }
}

/// One `host_sandbox_test` requirement as the executing host judged it, kept
/// on the review certificate. A passed record names its result and log
/// artifacts, which a claimed leaf's handoff pins for the owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostEvidenceRecord {
    pub name: String,
    /// The requirement's command, as the reviewer named it.
    pub command: String,
    /// The command line the host ran, absent when it was refused first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_command: Option<String>,
    pub os: EvidenceHostOs,
    /// The tree the command ran on.
    pub tree: String,
    pub passed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<HostEvidenceReason>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
    /// The result artifact, present only when the run passed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact: Option<String>,
    /// The log artifact, present whenever a log was attached.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_artifact: Option<String>,
}

fn plain_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '/' | ':' | '@' | '+' | '=' | '-')
}

/// Whether `output` carries Bubblewrap's nested-namespace refusal in any
/// known spelling.
pub fn is_bubblewrap_namespace_refusal(output: &str) -> bool {
    BUBBLEWRAP_NAMESPACE_REFUSALS
        .iter()
        .any(|refusal| output.contains(refusal))
}

/// Whether `notice` uses the current or a legacy Bubblewrap deferral prefix.
/// The legacy spelling remains readable for task evidence recorded before
/// the lane-specific wording was introduced.
pub fn is_bubblewrap_deferral_notice(notice: &str) -> bool {
    let notice = notice.trim_start();
    notice.starts_with(BUBBLEWRAP_DEFERRAL_PREFIX)
        || notice.starts_with(LEGACY_BUBBLEWRAP_DEFERRAL_PREFIX)
}

/// Whether `notice` is a Git-feature availability diagnostic emitted via
/// [`GIT_FEATURE_NOTE_PREFIX`].
pub fn is_git_feature_note(notice: &str) -> bool {
    notice.trim_start().starts_with(GIT_FEATURE_NOTE_PREFIX)
}

/// Judge one host run from its full output. Returns the number of tests the
/// libtest summaries report passed, or why the run is not passing evidence.
/// A `cargo test` run (`--test` or `--lib`) must report at least one passed
/// test; a required validation command need not run libtest at all. Neither may report a
/// skipped or deferred test, or a sandbox the host could not apply.
pub fn judge_host_test_output(
    command: &HostSandboxCommand,
    success: bool,
    timed_out: bool,
    output: &str,
) -> Result<u64, HostEvidenceRefusal> {
    use HostEvidenceReason as R;
    if timed_out {
        return Err(HostEvidenceRefusal::new(
            R::TimedOut,
            "the command exceeded its time limit",
        ));
    }
    if let Some(line) = output.lines().find(|line| {
        SANDBOX_UNAVAILABLE_MARKERS
            .iter()
            .any(|marker| line.contains(marker))
    }) {
        return Err(HostEvidenceRefusal::new(R::SandboxUnavailable, line.trim()));
    }
    if !success {
        return Err(HostEvidenceRefusal::new(
            R::TestFailed,
            output
                .lines()
                .rev()
                .find(|line| line.contains("test result: FAILED"))
                .unwrap_or("the command exited nonzero")
                .trim(),
        ));
    }
    if let Some(line) = output.lines().find(|line| {
        let line = line.trim_start();
        SKIP_PREFIXES.iter().any(|prefix| line.starts_with(prefix))
    }) {
        return Err(HostEvidenceRefusal::new(R::SelfSkipped, line.trim()));
    }
    let passed = output
        .lines()
        .filter_map(|line| line.trim().strip_prefix("test result: ok. "))
        .filter_map(|rest| rest.split(' ').next()?.parse::<u64>().ok())
        .sum::<u64>();
    if passed == 0
        && matches!(
            command,
            HostSandboxCommand::CargoTest { .. } | HostSandboxCommand::CargoLibTest { .. }
        )
    {
        return Err(HostEvidenceRefusal::new(
            R::NoTestsRan,
            "no libtest summary reports a passed test",
        ));
    }
    Ok(passed)
}
