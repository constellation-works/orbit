use super::{
    BUBBLEWRAP_DEFERRAL_PREFIX, BUILD_BUDGET_WRAPPERS, CargoOwners, EvidenceHostOs,
    FindingDisposition, HostSandboxCommand, LEGACY_BUBBLEWRAP_DEFERRAL_PREFIX,
    OWNER_DECISION_MARKER, PS_DENIED_DEFERRAL_PREFIX, ReviewCertificate, ReviewEvidenceKind,
    ReviewEvidenceRequirement, ReviewValidation, ReviewVerdict, SEATBELT_DEFERRAL_PREFIX,
    ValidationContext, ValidationOutcome, ValidationRole, canonical_requirements,
    same_host_command, validation_evidence,
};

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
