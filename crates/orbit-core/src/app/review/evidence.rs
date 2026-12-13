//! Hold external checks without accepting a candidate or blocking for repairs.

use orbit_automation::review::{
    ValidationContext, combined_task_meaning_digest, same_host_command, task_meaning_digest,
    validation_evidence,
};
use orbit_common::OrbitError;
use orbit_types::record::OrbitEvent;
use orbit_types::task::{
    ArtifactWriter, DecisionBinding, DecisionGate, DecisionRequestState, Task, TaskStatus,
    canonical_artifact_path, validate_relative_artifact_path,
};
use orbit_types::workflow::automation::SourceRevision;
use orbit_types::workflow::{
    BUBBLEWRAP_DEFERRAL_PREFIX, EvidenceHostOs, FindingDisposition, HostSandboxCommand,
    LEGACY_BUBBLEWRAP_DEFERRAL_PREFIX, PS_DENIED_DEFERRAL_PREFIX, REVIEW_EVIDENCE_FINDINGS_EVENT,
    REVIEW_EVIDENCE_HOLD_ARTIFACT, REVIEW_EVIDENCE_RECEIVED_EVENT, REVIEW_GATE_ARTIFACT,
    ReviewCertificate, ReviewEvidenceCarried, ReviewEvidenceHold, ReviewEvidenceKind,
    ReviewEvidenceRequirement, ReviewEvidenceRerequestReason, ReviewExternalEvidence,
    ReviewGateHistoryEvent, ReviewGateHistoryNote, ReviewValidation, ReviewVerdict,
    SEATBELT_DEFERRAL_PREFIX, ValidationOutcome, ValidationRole, is_reserved_review_artifact,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;

use super::cargo_target::CargoOwners;
use crate::app::task;
use crate::app::task::TaskRecordUpdateParams;
use crate::app::task::TaskRecords;
use crate::app::task::{OwnerQuestionEvidence, TaskReviewPort};
use crate::runtime::Run;
use crate::runtime::Stored;

/// Repository-owned scheduling wrapper prefixes that execute their trailing
/// command verbatim after `--` without altering Cargo targets or build flags.
const BUILD_BUDGET_WRAPPERS: [&str; 2] = ["scripts/build-budget.py", "./scripts/build-budget.py"];

/// The escalation prefix a reviewer uses when an incomplete report also asks
/// the owner to decide something settlement must not answer by accepting.
/// A sandbox-gap sentence without this prefix stays an evidence-only hold.
pub(crate) const OWNER_DECISION_MARKER: &str = "Owner decision:";

/// A required `cargo test` record whose deferrals a host requirement can cover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RecordedCargoScope<'a> {
    /// One package and one `--test` target, with at most one positional filter.
    Integration { package: &'a str, target: &'a str },
    /// Several selected packages and one integration target.
    MultiIntegration {
        packages: Vec<&'a str>,
        target: &'a str,
    },
    /// One package and an explicit `--lib` target, with at most one positional filter.
    Library { package: &'a str },
    /// One package and no target selector, with at most one positional filter.
    Package { package: &'a str },
}

/// [ORB-14450] Whether evidence checked on the task's last settled candidate
/// counts for `head`, a candidate on `base` with another tree.
pub(crate) enum EvidenceCarry {
    /// Nothing to carry: no evidence on an earlier tree, or the same tree.
    None,
    /// The patch is unchanged, so that evidence counts for `head`.
    Carried(ReviewEvidenceCarried),
    /// The evidence does not count for `head` and is requested again.
    Rerequested {
        from_tree: String,
        to_tree: String,
        reason: ReviewEvidenceRerequestReason,
    },
}

impl EvidenceCarry {
    pub(crate) fn carried(&self) -> Option<&ReviewEvidenceCarried> {
        match self {
            Self::Carried(carried) => Some(carried),
            Self::None | Self::Rerequested { .. } => None,
        }
    }

    /// The admission output's `evidence_carry`.
    pub(crate) fn to_json(&self) -> Value {
        match self {
            Self::None => Value::Null,
            Self::Carried(carried) => json!({"outcome": "carried", "carried": carried}),
            Self::Rerequested {
                from_tree,
                to_tree,
                reason,
            } => json!({
                "outcome": "rerequested",
                "from_tree": from_tree,
                "to_tree": to_tree,
                "reason": reason,
            }),
        }
    }
}

/// Whether `escalation` asks the owner to decide something besides the
/// missing host evidence. The marker is a prefix the reviewer writes; leftover
/// words or a question mark are not, so a sandbox-gap sentence still holds.
pub(crate) fn asks_owner_question(escalation: Option<&str>) -> bool {
    escalation.is_some_and(|text| text.contains(OWNER_DECISION_MARKER))
}

/// Only named, unavailable external checks may hold a review. Failed checks,
/// open defects, malformed roles and dropped obligations remain escalations.
/// An owner question is not evidence-only either: the host requirements are
/// recorded separately and the review stays blocked until that decision is
/// answered [ORB-29978].
pub(crate) fn evidence_only(
    certificate: &ReviewCertificate,
    requirements: &[ReviewEvidenceRequirement],
    owners: &CargoOwners,
) -> bool {
    if asks_owner_question(certificate.escalation.as_deref())
        || certificate.verdict.passed()
        || certificate.task_ids.len() != 1
        || requirements.is_empty()
        || certificate
            .findings
            .iter()
            .any(|finding| finding.disposition == FindingDisposition::Open)
    {
        return false;
    }
    let Some(validation) =
        with_external_checks_passed(&certificate.validation, requirements, owners)
    else {
        return false;
    };
    validation_evidence(
        &validation,
        &ValidationContext {
            scope: &certificate.validation_scope,
            obligations: &certificate.retained_obligations,
            retired: &certificate.retired_validation,
            required_validation_commands: certificate.required_validation_commands.as_deref(),
            baseline_commands: &certificate.baseline_commands,
            known_red: &certificate.known_red,
        },
    )
    .is_ok()
}

/// [ORB-29978] Linux `host_sandbox_test` requirements an incomplete review
/// still records when its escalation asks an owner question. The report is
/// not evidence-only — a broader uncovered deferral, or the question itself,
/// keeps it from holding as awaiting evidence — but each admitted Linux
/// command that has its own required unavailable record, and whose filter is
/// not a scenario row, is still a requirement a Linux owner can run while
/// that decision stays open. `None` when nothing qualifies: a failed required
/// check, an open finding, another verdict, or no such command.
pub(crate) fn linux_owner_question_requirements(
    certificate: &ReviewCertificate,
    external: &[ReviewEvidenceRequirement],
    owners: &CargoOwners,
) -> Option<Vec<ReviewEvidenceRequirement>> {
    if certificate.verdict != ReviewVerdict::Incomplete
        || certificate.task_ids.len() != 1
        || !asks_owner_question(certificate.escalation.as_deref())
        || certificate
            .findings
            .iter()
            .any(|finding| finding.disposition == FindingDisposition::Open)
        || certificate.validation.iter().any(|record| {
            record.role == ValidationRole::Required && record.outcome == ValidationOutcome::Failed
        })
    {
        return None;
    }
    let requirements = canonical_requirements(external)?;
    let owner_required = certificate
        .required_validation_commands
        .clone()
        .unwrap_or_default();
    let recorded: Vec<ReviewEvidenceRequirement> = requirements
        .into_iter()
        .filter(|required| {
            required.kind == ReviewEvidenceKind::HostSandboxTest
                && required.os == Some(EvidenceHostOs::Linux)
                && HostSandboxCommand::admit(&required.command, &owner_required)
                    .is_ok_and(|command| !scenario_filter(&command, owners))
                && certificate.validation.iter().any(|record| {
                    record.command == required.command
                        && record.role == ValidationRole::Required
                        && matches!(
                            record.executed_outcome(),
                            ValidationOutcome::NotRun | ValidationOutcome::Denied
                        )
                })
        })
        .collect();
    (!recorded.is_empty()).then_some(recorded)
}

/// Whether an admitted command's filter names a consolidated scenario row.
/// A command with no filter, including an owner-required command, does not.
fn scenario_filter(command: &HostSandboxCommand, owners: &CargoOwners) -> bool {
    let filter = match command {
        HostSandboxCommand::CargoTest { filter, .. }
        | HostSandboxCommand::CargoLibTest { filter, .. } => filter.as_deref(),
        HostSandboxCommand::RequiredValidation(_) => None,
    };
    filter.is_some_and(|filter| owners.scenarios().is_row(filter))
}

/// Check the requirement shape and simulate receipt, without hiding failures
/// or treating an unnamed missing check as an external requirement. A
/// required record whose pass deferred its confined path ran nothing there,
/// so external evidence may stand in for it like a `not_run` one [ORB-14334].
/// [ORB-17043] A broader required run that passed only by deferring tests a
/// `host_sandbox_test` requirement each runs on its own ([`covers_deferral`])
/// counts as passed once those are received; one uncovered deferral leaves it
/// `not_run`. Each requirement still needs its own required record, which
/// the owner's handoff check binds to the host's result.
pub(crate) fn with_external_checks_passed(
    records: &[ReviewValidation],
    requirements: &[ReviewEvidenceRequirement],
    owners: &CargoOwners,
) -> Option<Vec<ReviewValidation>> {
    let requirements = canonical_requirements(requirements)?;
    let mut validation = records.to_vec();
    for required in &requirements {
        let mut matched = false;
        for record in &mut validation {
            if record.command == required.command && record.role == ValidationRole::Required {
                if !matches!(
                    record.executed_outcome(),
                    ValidationOutcome::NotRun | ValidationOutcome::Denied
                ) {
                    return None;
                }
                record.outcome = ValidationOutcome::Passed;
                record.deferred.clear();
                matched = true;
            }
        }
        if !matched {
            return None;
        }
    }
    for record in &mut validation {
        let covered = record.deferral().is_some()
            && record.deferred.iter().all(|notice| {
                notice.trim().is_empty()
                    || requirements
                        .iter()
                        .any(|required| covers_deferral(required, record, notice, owners))
            });
        if covered {
            record.deferred.clear();
        }
    }
    Some(validation)
}

/// [ORB-17043] Whether `required`, a `host_sandbox_test`, runs exactly the
/// test that the deferral `notice` of `record` names, so a passing host run
/// of it executed that deferred path. `notice` must be a Bubblewrap, Seatbelt
/// or ps-denied deferral, `<prefix> <test>: <detail>`. Supported record shapes
/// match (optionally prefixed with the repository-owned
/// `scripts/build-budget.py --` scheduling wrapper):
///
/// - a required `cargo test` naming one package (`-p`) and one integration
///   target (`--test`), covered by `cargo test -p <package> --test <target> <test>`;
/// - a multi-package integration record when the candidate proves a unique
///   owner among its selected packages, covered by that owner and exact test;
/// - a required `cargo test -p <package> --lib` naming one package and the
///   library target, covered by `cargo test -p <package> --lib <test>`;
/// - a required `cargo test -p <package>` with no target selector, covered by
///   `cargo test -p <package> --lib <test>` [ORB-24325].
///
/// Anything else covers nothing: a consolidated scenario row (`ScenarioRows`),
/// a requirement without a filter, a filter naming only the test's module, an
/// unadmitted command, a failed record, a `--test` requirement against a
/// library or package-wide record, a `--lib` requirement against a `--test`
/// record, a different package, an unknown wrapper, build-changing flags, or a
/// record carrying other target selectors.
pub(crate) fn covers_deferral(
    required: &ReviewEvidenceRequirement,
    record: &ReviewValidation,
    notice: &str,
    owners: &CargoOwners,
) -> bool {
    if required.kind != ReviewEvidenceKind::HostSandboxTest
        || record.role != ValidationRole::Required
        || record.outcome != ValidationOutcome::Passed
    {
        return false;
    }
    let Some(test) = deferred_test(notice) else {
        return false;
    };
    if owners.scenarios().is_row(test) {
        return false;
    }
    match (
        recorded_cargo_scope(&record.command),
        HostSandboxCommand::admit(&required.command, &[]),
    ) {
        (
            Some(RecordedCargoScope::Integration { package, target }),
            Ok(HostSandboxCommand::CargoTest {
                package: covered_package,
                target: covered_target,
                filter: Some(filter),
            }),
        ) if covered_package == package && covered_target == target && filter == test => true,
        (
            Some(RecordedCargoScope::MultiIntegration { packages, target }),
            Ok(HostSandboxCommand::CargoTest {
                package,
                target: covered_target,
                filter: Some(filter),
            }),
        ) if covered_target == target
            && filter == test
            && owners.unique_owner(&packages, target, &package) =>
        {
            true
        }
        (
            Some(RecordedCargoScope::Library { package } | RecordedCargoScope::Package { package }),
            Ok(HostSandboxCommand::CargoLibTest {
                package: covered_package,
                filter: Some(filter),
            }),
        ) if covered_package == package && filter == test => true,
        _ => false,
    }
}

/// The test a sandbox deferral notice names: `<prefix> <test>: <detail>`.
pub(crate) fn deferred_test(notice: &str) -> Option<&str> {
    let notice = notice.trim();
    let rest = [
        BUBBLEWRAP_DEFERRAL_PREFIX,
        LEGACY_BUBBLEWRAP_DEFERRAL_PREFIX,
        SEATBELT_DEFERRAL_PREFIX,
        PS_DENIED_DEFERRAL_PREFIX,
    ]
    .into_iter()
    .find_map(|prefix| notice.strip_prefix(prefix))?
    .trim_start();
    let test = rest.split_once(": ").map_or(rest, |(test, _)| test).trim();
    (!test.is_empty() && !test.contains(char::is_whitespace)).then_some(test)
}

/// The package, and the target selector when the record names one, of a
/// `cargo test` command before `--` (optionally prefixed with one
/// `scripts/build-budget.py --` or `./scripts/build-budget.py --` scheduling
/// wrapper). `None` when it names no package, combines `--lib`
/// with `--test`, selects multiple packages without one integration target,
/// repeats `--lib`, uses another target selector, carries shell
/// metacharacters, or uses an unknown wrapper. Flags that neither select a
/// target nor change the build (`--locked`, `--frozen`, `--offline`,
/// `--no-fail-fast`, `-q`, `--quiet`) are skipped. Every other option fails
/// closed: `--bins`, `--all-targets` and the other target selectors may add
/// targets, and `--release`, `--features`, `--profile` and `--target` change
/// the build that a host replay does not reproduce, so a record carrying them
/// stays uncovered.
pub(crate) fn recorded_cargo_scope(command: &str) -> Option<RecordedCargoScope<'_>> {
    if command.chars().any(|ch| !plain_scope_char(ch)) {
        return None;
    }
    let mut words = command.split_whitespace().peekable();
    if words
        .peek()
        .is_some_and(|word| BUILD_BUDGET_WRAPPERS.contains(word))
    {
        words.next();
        if words.next()? != "--" {
            return None;
        }
    }
    if words.next()? != "cargo" || words.next()? != "test" {
        return None;
    }
    let (mut package, mut target, mut filters) = (Vec::new(), Vec::new(), Vec::new());
    let mut lib = false;
    while let Some(word) = words.next() {
        let (slot, inline) = match word {
            "--" => break,
            "--locked" | "--frozen" | "--offline" | "--no-fail-fast" | "-q" | "--quiet" => continue,
            "--lib" => {
                if lib {
                    return None;
                }
                lib = true;
                continue;
            }
            "-p" | "--package" => (&mut package, None),
            "--test" => (&mut target, None),
            _ => match word.split_once('=') {
                Some(("--package", value)) => (&mut package, Some(value)),
                Some(("--test", value)) => (&mut target, Some(value)),
                _ if word.starts_with('-') => return None,
                _ => {
                    filters.push(word);
                    continue;
                }
            },
        };
        let value = inline.or_else(|| words.next())?;
        if value.is_empty() || value.starts_with('-') {
            return None;
        }
        slot.push(value);
    }
    match (
        package.as_slice(),
        target.as_slice(),
        lib,
        filters.as_slice(),
    ) {
        ([package], [target], false, []) | ([package], [target], false, [_]) => {
            Some(RecordedCargoScope::Integration { package, target })
        }
        (packages, [target], false, [] | [_]) if packages.len() > 1 => {
            Some(RecordedCargoScope::MultiIntegration {
                packages: packages.to_vec(),
                target,
            })
        }
        ([package], [], true, []) | ([package], [], true, [_]) => {
            Some(RecordedCargoScope::Library { package })
        }
        ([package], [], false, []) | ([package], [], false, [_]) => {
            Some(RecordedCargoScope::Package { package })
        }
        _ => None,
    }
}

/// Operator diagnostics for required Cargo library records whose deferrals
/// cannot be reconciled with `requirements`, naming the unresolved record and
/// giving a runnable native or fresh-review route. Non-Cargo records (such as
/// Make wrappers) stay out of this diagnostic.
pub(crate) fn unreconciled_library_deferrals(
    records: &[ReviewValidation],
    requirements: &[ReviewEvidenceRequirement],
    owners: &CargoOwners,
) -> Vec<String> {
    let eligible: Vec<ReviewEvidenceRequirement> = canonical_requirements(requirements)
        .unwrap_or_default()
        .into_iter()
        .filter(|required| requirement_eligible(required, records))
        .collect();
    let has_lib_requirement = requirements.iter().any(|required| {
        required.kind == ReviewEvidenceKind::HostSandboxTest
            && matches!(
                HostSandboxCommand::admit(&required.command, &[]),
                Ok(HostSandboxCommand::CargoLibTest { .. })
            )
    });
    let mut diagnostics = Vec::new();
    for record in records {
        if record.role != ValidationRole::Required
            || record.outcome != ValidationOutcome::Passed
            || record.deferral().is_none()
        {
            continue;
        }
        let scope = recorded_cargo_scope(&record.command);
        let library_pair = match scope {
            Some(RecordedCargoScope::Library { .. } | RecordedCargoScope::Package { .. }) => true,
            Some(
                RecordedCargoScope::Integration { .. }
                | RecordedCargoScope::MultiIntegration { .. },
            ) => false,
            None => {
                contains_cargo_test(&record.command)
                    && (has_lib_flag(&record.command) || has_lib_requirement)
            }
        };
        if !library_pair {
            continue;
        }
        let uncovered: Vec<&str> = record
            .deferred
            .iter()
            .map(String::as_str)
            .filter(|notice| {
                !notice.trim().is_empty()
                    && !names_scenario_row(owners, notice)
                    && !eligible.iter().any(|required| {
                        required.command == record.command
                            || covers_deferral(required, record, notice, &CargoOwners::default())
                    })
            })
            .collect();
        if uncovered.is_empty() {
            continue;
        }
        diagnostics.push(format_unreconciled_library_deferral(
            record, scope, &uncovered,
        ));
    }
    diagnostics
}

/// Explain deferrals in opaque required commands, whose test scope cannot be
/// established from the command. Focused receipts cannot establish that scope.
/// A command the admitted host contract (`host_required`) names must itself
/// be established, so its advice offers only the native rerun; fresh Cargo
/// records are offered for a reviewer-selected command alone.
pub(crate) fn unreconciled_opaque_deferrals(
    records: &[ReviewValidation],
    owners: &CargoOwners,
    host_required: Option<&[String]>,
) -> Vec<String> {
    records
        .iter()
        .filter(|record| {
            record.role == ValidationRole::Required
                && record.outcome == ValidationOutcome::Passed
                && record.deferral().is_some()
                && recorded_cargo_scope(&record.command).is_none()
                && !contains_cargo_test(&record.command)
        })
        .filter_map(|record| {
            // [ORB-29076] Scenario rows get their own diagnostic.
            let notices = record
                .deferred
                .iter()
                .filter(|notice| !notice.trim().is_empty() && !names_scenario_row(owners, notice))
                .map(|notice| format!("`{}`", notice.trim()))
                .collect::<Vec<_>>();
            if notices.is_empty() {
                return None;
            }
            let label = record.record_id().map_or_else(
                || format!("`{}`", record.command),
                |id| format!("`{id}` (`{}`)", record.command),
            );
            let host_contract = host_required.is_some_and(|commands| {
                commands
                    .iter()
                    .any(|command| same_host_command(record, command))
            });
            let route = if host_contract {
                "the admitted host contract requires that command itself, so fresh Cargo \
                 records cannot stand in for it; run it natively outside the sandbox \
                 without deferral and admit a fresh review with that result"
            } else {
                "run it natively outside the sandbox without deferral and admit a fresh \
                 review with that result, or admit a fresh review with supported Cargo \
                 records and matching host evidence"
            };
            Some(format!(
                "unreconciled_opaque_deferral: required record {label} has uncovered deferrals: \
                 {}; its command has no supported Cargo scope, so focused evidence alone \
                 cannot establish its coverage. For `{}`, {route}",
                notices.join(", "),
                record.command
            ))
        })
        .collect()
}

/// [ORB-29076] Whether `notice` names a consolidated scenario row. Such a row
/// has no Cargo filter that runs it, so only the scenario diagnostic names it.
fn names_scenario_row(owners: &CargoOwners, notice: &str) -> bool {
    deferred_test(notice).is_some_and(|test| owners.scenarios().is_row(test))
}

fn plain_scope_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric()
        || matches!(
            ch,
            ' ' | '\t' | '.' | '_' | '/' | ':' | '@' | '+' | '=' | '-'
        )
}

fn requirement_eligible(
    required: &ReviewEvidenceRequirement,
    records: &[ReviewValidation],
) -> bool {
    let mut matched = false;
    for record in records {
        if record.command == required.command && record.role == ValidationRole::Required {
            if !matches!(
                record.executed_outcome(),
                ValidationOutcome::NotRun | ValidationOutcome::Denied
            ) {
                return false;
            }
            matched = true;
        }
    }
    matched
}

fn contains_cargo_test(command: &str) -> bool {
    let mut words = command.split_whitespace();
    while let Some(word) = words.next() {
        if word == "cargo" && words.clone().next() == Some("test") {
            return true;
        }
    }
    false
}

fn has_lib_flag(command: &str) -> bool {
    command.split_whitespace().any(|word| word == "--lib")
}

fn format_unreconciled_library_deferral(
    record: &ReviewValidation,
    scope: Option<RecordedCargoScope<'_>>,
    uncovered: &[&str],
) -> String {
    let label = match record.record_id() {
        Some(id) => format!("`{id}` (`{}`)", record.command),
        None => format!("`{}`", record.command),
    };
    let parsed_tests: Option<Vec<&str>> = uncovered
        .iter()
        .map(|notice| deferred_test(notice))
        .collect();
    if let (
        Some(RecordedCargoScope::Library { package } | RecordedCargoScope::Package { package }),
        Some(tests),
    ) = (scope, parsed_tests)
    {
        let test_list = tests
            .iter()
            .map(|test| format!("`{test}`"))
            .collect::<Vec<_>>()
            .join(", ");
        let native_commands = tests
            .iter()
            .map(|test| format!("`cargo test -p {package} --lib {test} -- --nocapture`"))
            .collect::<Vec<_>>()
            .join(", ");
        return format!(
            "unreconciled_library_deferral: required record {label} still defers {test_list}, so \
             named external_evidence alone cannot settle it; run {native_commands} natively \
             outside the sandbox (or rerun `{}` without deferral) and admit a fresh review with \
             matching required and host_sandbox_test records",
            record.command,
        );
    }
    let deferred_desc = uncovered
        .iter()
        .map(|notice| deferred_test(notice).unwrap_or_else(|| notice.trim()))
        .map(|item| format!("`{item}`"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "unreconciled_library_deferral: required record {label} cannot be safely reconciled with \
         named external_evidence for {deferred_desc} (only plain or `scripts/build-budget.py --` \
         single-package `cargo test -p <crate> [--lib]` without build-changing flags is \
         reconcilable), so supplying named evidence alone cannot settle it; run `{}` natively \
         outside the sandbox without deferral or admit a fresh review with supported \
         single-package Cargo library records",
        record.command,
    )
}

/// Use the store's key for every evidence locator guard. Keep the review
/// contract's refusal of leading `./`, even though the store strips it.
pub(super) fn evidence_artifact_path(raw: &str) -> Option<String> {
    validate_relative_artifact_path(raw).ok()?;
    let path = canonical_artifact_path(raw).ok()?;
    (!is_reserved_review_artifact(&path)).then_some(path)
}

/// Normalize locators before persisting a hold or comparing requirements.
pub(crate) fn canonical_requirements(
    requirements: &[ReviewEvidenceRequirement],
) -> Option<Vec<ReviewEvidenceRequirement>> {
    let mut seen = std::collections::BTreeSet::new();
    requirements
        .iter()
        .map(|required| {
            let (artifact, log) =
                super::fulfilment::fulfilment_artifact_paths(&required.artifact).ok()?;
            // [ORB-14478] A host-run check must name the OS it runs on.
            if required.name.trim().is_empty()
                || required.command.trim().is_empty()
                || (required.kind == ReviewEvidenceKind::HostSandboxTest && required.os.is_none())
                || !seen.insert(artifact.clone())
                || !seen.insert(log)
            {
                return None;
            }
            Some(ReviewEvidenceRequirement {
                artifact,
                ..required.clone()
            })
        })
        .collect()
}

pub(crate) fn evidence_hold(
    runtime: &Stored,
    task_id: &str,
) -> Result<Option<ReviewEvidenceHold>, OrbitError> {
    let Some(artifact) = task::get_task_artifact(runtime, task_id, REVIEW_EVIDENCE_HOLD_ARTIFACT)?
    else {
        return Ok(None);
    };
    match serde_json::from_slice::<ReviewEvidenceHold>(&artifact.content) {
        Ok(hold) => Ok(Some(hold)),
        Err(error) => {
            tracing::warn!(
                task_id,
                artifact = REVIEW_EVIDENCE_HOLD_ARTIFACT,
                %error,
                "ignoring unreadable review evidence hold"
            );
            // Artifact upserts call `resume_evidence_hold` after they have
            // committed. Treat a partial or agent-written hold as absent so
            // that a malformed artifact cannot turn a successful write into
            // a reported failure, or make later review admission fail.
            Ok(None)
        }
    }
}

/// Re-read evidence rather than trusting a tag, task comment or summary.
pub(crate) fn evidence_ready(
    runtime: &Stored,
    task_id: &str,
    hold: &ReviewEvidenceHold,
) -> Result<bool, OrbitError> {
    if hold.schema_version != 1 || hold.requirements.is_empty() {
        return Ok(false);
    }
    let Some(requirements) = canonical_requirements(&hold.requirements) else {
        return Ok(false);
    };
    let evidence = satisfied_external_evidence(runtime, task_id, &hold.candidate)?;
    Ok(requirements.iter().all(|required| {
        evidence
            .values()
            .any(|result| result.matches_requirement(required, &hold.candidate))
    }))
}

/// [ORB-14530] Whether `writer` may supply a result of `kind`, or its log.
/// An operator may supply every kind; Orbit's own machinery only the checks
/// owner fulfilment runs: CodeQL and, on a Linux owner, `host_sandbox_test`
/// [ORB-14334]. An agent's put, a claimed worker's evidence and an
/// unclassified artifact never count, so the agent whose candidate is held
/// can never satisfy the check that holds it. A claimed leaf's own
/// `host_sandbox_test` runs [ORB-14478] count only in the settlement that ran
/// them, never through a later read of the artifact.
fn accepted_writer(kind: ReviewEvidenceKind, writer: Option<ArtifactWriter>) -> bool {
    match writer {
        Some(ArtifactWriter::Operator) => true,
        Some(ArtifactWriter::System) => matches!(
            kind,
            ReviewEvidenceKind::CodeQl | ReviewEvidenceKind::HostSandboxTest
        ),
        None => false,
    }
}

/// Collect passing result/log pairs on this tree from accepted writers.
/// Artifact paths and display names may change between reviews; they are
/// locators, not check identity.
pub(crate) fn satisfied_external_evidence(
    runtime: &Stored,
    task_id: &str,
    candidate: &SourceRevision,
) -> Result<BTreeMap<String, ReviewExternalEvidence>, OrbitError> {
    let writers: BTreeMap<String, Option<ArtifactWriter>> =
        task::get_task_artifact_manifest(runtime, task_id)?
            .into_iter()
            .map(|file| (file.path, file.writer))
            .collect();
    let mut satisfied = BTreeMap::new();
    for (path, writer) in &writers {
        if is_reserved_review_artifact(path) || writer.is_none() {
            continue;
        }
        let Some(artifact) = task::get_task_artifact(runtime, task_id, path)? else {
            continue;
        };
        let Ok(mut evidence) = serde_json::from_slice::<ReviewExternalEvidence>(&artifact.content)
        else {
            continue;
        };
        let Some(log_artifact) = evidence_artifact_path(&evidence.log_artifact) else {
            continue;
        };
        if evidence.schema_version != 1
            || candidate.tree.is_empty()
            || evidence.candidate.tree != candidate.tree
            || evidence.command.trim().is_empty()
            || evidence.outcome != ValidationOutcome::Passed
            || log_artifact == *path
            || !accepted_writer(evidence.kind, *writer)
            || !writers
                .get(&log_artifact)
                .is_some_and(|log_writer| accepted_writer(evidence.kind, *log_writer))
        {
            continue;
        }
        if task::get_task_artifact(runtime, task_id, &log_artifact)?
            .is_none_or(|log| log.content.is_empty())
        {
            continue;
        }
        evidence.log_artifact = log_artifact;
        satisfied.insert(path.clone(), evidence);
    }
    Ok(satisfied)
}

/// Compare `head`'s patch over `base` with the patch of the task's last
/// settled candidate over its base, when passing external evidence exists
/// on that candidate's tree or on the tree it was already carried from. A resumed held candidate on a moved base and a
/// completion-step rebase both land here: the evidence carries only when
/// `git patch-id --stable` of the whole change is unchanged.
pub(crate) fn evidence_carry(
    runtime: &Stored,
    task_id: &str,
    workspace_path: &Path,
    base: &SourceRevision,
    head: &SourceRevision,
) -> Result<EvidenceCarry, OrbitError> {
    let Some(certificate) = task::get_task_artifact(runtime, task_id, REVIEW_GATE_ARTIFACT)?
        .and_then(|artifact| serde_json::from_slice::<ReviewCertificate>(&artifact.content).ok())
    else {
        return Ok(EvidenceCarry::None);
    };
    let source = &certificate.final_candidate;
    if source.tree.is_empty() || source.tree == head.tree {
        return Ok(EvidenceCarry::None);
    }
    // The evidence was checked on the settled tree itself, or on the tree
    // that settlement already carried it from.
    let on_tree = |tree: &str| {
        let revision = SourceRevision {
            commit: String::new(),
            tree: tree.to_string(),
        };
        satisfied_external_evidence(runtime, task_id, &revision).map(|found| !found.is_empty())
    };
    let evidence_tree = if on_tree(&source.tree)? {
        source.tree.clone()
    } else {
        match certificate
            .evidence_carried
            .as_ref()
            .filter(|carried| carried.to_tree == source.tree)
        {
            Some(carried) if carried.from_tree != head.tree && on_tree(&carried.from_tree)? => {
                carried.from_tree.clone()
            }
            _ => return Ok(EvidenceCarry::None),
        }
    };
    let rerequested = |reason| EvidenceCarry::Rerequested {
        from_tree: evidence_tree.clone(),
        to_tree: head.tree.clone(),
        reason,
    };
    let Ok(from) = orbit_engine::review_gate::patch_id(
        runtime.base().env(),
        workspace_path,
        &certificate.base.commit,
        &source.commit,
    ) else {
        return Ok(rerequested(
            ReviewEvidenceRerequestReason::SourceUnavailable,
        ));
    };
    let to = orbit_engine::review_gate::patch_id(
        runtime.base().env(),
        workspace_path,
        &base.commit,
        &head.commit,
    )?;
    Ok(match (from, to) {
        (Some(from), Some(to)) if from == to => EvidenceCarry::Carried(ReviewEvidenceCarried {
            from_tree: evidence_tree.clone(),
            to_tree: head.tree.clone(),
            patch_id: to,
        }),
        _ => rerequested(ReviewEvidenceRerequestReason::PatchChanged),
    })
}

/// [ORB-14450] The passing result/log pairs on the tree `carry` came from,
/// restated for `candidate`. Empty unless `carry` leads to its tree.
pub(crate) fn carried_external_evidence(
    runtime: &Stored,
    task_id: &str,
    candidate: &SourceRevision,
    carry: Option<&ReviewEvidenceCarried>,
) -> Result<BTreeMap<String, ReviewExternalEvidence>, OrbitError> {
    let Some(carry) = carry.filter(|carry| carry.to_tree == candidate.tree) else {
        return Ok(BTreeMap::new());
    };
    let source = SourceRevision {
        commit: String::new(),
        tree: carry.from_tree.clone(),
    };
    Ok(satisfied_external_evidence(runtime, task_id, &source)?
        .into_iter()
        .map(|(path, mut evidence)| {
            evidence.candidate = candidate.clone();
            (path, evidence)
        })
        .collect())
}

/// Whether `hold` is still the in-progress task's latest delivery decision:
/// the task is linked to the held run or its checkpoint owner, its meaning
/// is unchanged, and no later status decision or review superseded the hold.
/// A stale artifact left behind after an operator changed the task or a
/// later review failed is never current.
pub(crate) fn hold_is_current(
    runtime: &Stored,
    task: &Task,
    hold: &ReviewEvidenceHold,
) -> Result<bool, OrbitError> {
    if task.status != TaskStatus::InProgress
        || hold.schema_version != 1
        || combined_task_meaning_digest(&[(
            task.id.to_string(),
            task_meaning_digest(task).map_err(super::automation_error)?,
        )])
        .map_err(super::automation_error)?
            != hold.task_meaning_digest
    {
        return Ok(false);
    }
    let Some(owner) = task.job_run_id.as_deref() else {
        return Ok(false);
    };
    // A follower's held leaf is linked by its own run ID. Only a local binding
    // may walk the held run's chain in this store; a foreign binding must match
    // the held run exactly, so a same-ID local run never stands in for it.
    if owner != hold.run_id
        && (!runtime.task_run_is_local(task)
            || !super::resumes_owner(runtime, &hold.run_id, owner)?)
    {
        return Ok(false);
    }
    let history = task::get_task_history(runtime, &task.id)?;
    if history.last().is_some_and(|entry| {
        matches!(
            entry.to_status,
            Some(
                TaskStatus::Blocked
                    | TaskStatus::Done
                    | TaskStatus::Archived
                    | TaskStatus::Rejected
            )
        )
    }) {
        return Ok(false);
    }
    let holds_evidence = |entry: &orbit_types::task::TaskHistoryEntry| {
        ReviewGateHistoryEvent::from_event(&entry.event)
            == Some(ReviewGateHistoryEvent::AwaitingEvidence)
    };
    Ok(history
        .iter()
        .rev()
        .find(|entry| entry.to_status.is_some() || holds_evidence(entry))
        .is_some_and(holds_evidence))
}

/// Called under the task write lock after an artifact update. All requirements
/// must match the held candidate and unchanged task meaning before requeueing.
/// This schedules another review; it never converts incomplete into accept.
/// A blocked owner-question hold requeues only once that decision is answered
/// and the host evidence is recorded [ORB-29978].
pub(crate) fn resume_evidence_hold(runtime: &Run, task_id: &str) -> Result<(), OrbitError> {
    let task = task::get_task(runtime.stored(), task_id)?;
    if task.status == TaskStatus::Blocked {
        // Evidence that arrives while the decision is open leaves the task
        // blocked. A dismiss, or a decision that has not been raised, does too.
        let ready = TaskReviewPort::owner_question_evidence(&super::TaskPort(runtime), task_id)?
            == OwnerQuestionEvidence::Ready;
        if !ready {
            return Ok(());
        }
        let history = task::get_task_history(runtime.stored(), task_id)?;
        let Some(episode) = history
            .iter()
            .rev()
            .find(|entry| entry.to_status == Some(TaskStatus::Blocked))
            .map(|entry| entry.at.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true))
        else {
            return Ok(());
        };
        let mut open = false;
        let mut answered = false;
        for request in task::get_task_decision_requests(runtime, task_id)? {
            if request.gate != DecisionGate::BlockTriage {
                continue;
            }
            let DecisionBinding::BlockEpisode { episode: bound } = &request.binding else {
                continue;
            };
            if bound != &episode {
                continue;
            }
            match request.state {
                DecisionRequestState::Open => open = true,
                DecisionRequestState::Answered
                    if request
                        .resolution
                        .as_ref()
                        .is_some_and(|resolution| resolution.answer_id != "dismiss") =>
                {
                    answered = true;
                }
                DecisionRequestState::Answered
                | DecisionRequestState::Superseded
                | DecisionRequestState::Expired => {}
            }
        }
        if open || !answered {
            return Ok(());
        }
        let Some(hold) = evidence_hold(runtime.stored(), task_id)? else {
            return Ok(());
        };
        runtime.base().with_mutation(|| {
            let updated = runtime.stored().stores().task_records().update(
                task_id,
                TaskRecordUpdateParams {
                    actor: "system".into(),
                    status: Some(TaskStatus::Backlog),
                    status_event: Some(REVIEW_EVIDENCE_RECEIVED_EVENT.into()),
                    status_note: Some(ReviewGateHistoryNote::evidence_received_text(
                        &hold.run_id,
                        "queued for fresh review now that the owner decision is answered and the \
                         host evidence is recorded",
                    )),
                    expected_status: Some(vec![TaskStatus::Blocked]),
                    ..Default::default()
                },
            )?;
            Ok((updated, OrbitEvent::TaskUpdated { id: task_id.into() }))
        })?;
        return Ok(());
    }
    if task.status != TaskStatus::InProgress {
        return Ok(());
    }
    let Some(hold) = evidence_hold(runtime.stored(), task_id)? else {
        return Ok(());
    };
    let Some(artifact) = task::get_task_artifact(runtime.stored(), task_id, REVIEW_GATE_ARTIFACT)?
    else {
        return Ok(());
    };
    let Ok(certificate) = serde_json::from_slice::<ReviewCertificate>(&artifact.content) else {
        return Ok(());
    };
    if certificate.attempt_id != hold.attempt_id
        || certificate.final_candidate != hold.candidate
        || certificate.task_meaning_digest != hold.task_meaning_digest
        || !evidence_only(
            &certificate,
            &hold.requirements,
            &CargoOwners::at(
                &runtime.base().paths().repo_root,
                &certificate.final_candidate.tree,
            ),
        )
        || !hold_is_current(runtime.stored(), &task, &hold)?
        || !evidence_ready(runtime.stored(), task_id, &hold)?
    {
        return Ok(());
    }
    // A hold for owed checks only resumes the held review without a
    // reviewer when the same candidate is rebuilt on the same base.
    let next = if hold.requirements.iter().all(|required| {
        certificate.owed_evidence.iter().any(|owed| {
            owed.kind == required.kind
                && owed.command == required.command
                && owed.artifact == required.artifact
        })
    }) {
        "queued to settle the held review and resume delivery"
    } else {
        "queued for fresh review"
    };
    runtime.base().with_mutation(|| {
        let updated = runtime.stored().stores().task_records().update(
            task_id,
            TaskRecordUpdateParams {
                actor: "system".into(),
                status: Some(TaskStatus::Backlog),
                status_event: Some(REVIEW_EVIDENCE_RECEIVED_EVENT.into()),
                status_note: Some(ReviewGateHistoryNote::evidence_received_text(
                    &hold.run_id,
                    next,
                )),
                expected_status: Some(vec![TaskStatus::InProgress]),
                ..Default::default()
            },
        )?;
        Ok((updated, OrbitEvent::TaskUpdated { id: task_id.into() }))
    })?;
    Ok(())
}

/// [ORB-18660] Queue the held task to repair its kept candidate: an owner
/// evidence run reported `results` findings on it, already attached as
/// `review-evidence-findings.json`. Findings are a verdict on the candidate,
/// so waiting on the hold would only wait for an operator. Requeues only
/// while `hold` is still the persisted, current hold; returns whether it
/// did. The task write lock keeps that check and the transition atomic with
/// task edits and newer review decisions. The next run resumes the held
/// candidate for its implementer.
pub(crate) fn route_evidence_findings(
    runtime: &Stored,
    task_id: &str,
    hold: &ReviewEvidenceHold,
    results: usize,
) -> Result<bool, OrbitError> {
    #[cfg(feature = "test-support")]
    super::fulfilment_test_support::before_findings_transition();
    let mut requeued = false;
    runtime
        .stores()
        .tasks()
        .with_task_write_lock(task_id, &mut || {
            let task = task::get_task(runtime, task_id)?;
            if evidence_hold(runtime, task_id)?.as_ref() != Some(hold)
                || !hold_is_current(runtime, &task, hold)?
            {
                return Ok(());
            }
            runtime.base().with_mutation(|| {
                #[cfg(feature = "test-support")]
                super::fulfilment_test_support::before_findings_write();
                let updated = runtime.stores().task_records().update(
                    task_id,
                    TaskRecordUpdateParams {
                        actor: "system".into(),
                        status: Some(TaskStatus::Backlog),
                        status_event: Some(REVIEW_EVIDENCE_FINDINGS_EVENT.into()),
                        status_note: Some(ReviewGateHistoryNote::evidence_findings_text(
                            &hold.run_id,
                            &hold.candidate.commit,
                            results,
                        )),
                        expected_status: Some(vec![TaskStatus::InProgress]),
                        ..Default::default()
                    },
                )?;
                Ok((updated, OrbitEvent::TaskUpdated { id: task_id.into() }))
            })?;
            requeued = true;
            Ok(())
        })?;
    Ok(requeued)
}
