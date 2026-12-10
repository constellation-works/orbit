//! Turn a host-collected repository security snapshot into ordinary backlog tasks.

use orbit_common::security::release::{sha256_hex, verify_sha256_digest};
use orbit_common::{NotFoundKind, OrbitError};
use orbit_types::OrbitId;
use orbit_types::task::{
    CODE_SCANNING_DISPOSITIONS_ARTIFACT, TaskComplexity, TaskHistoryEntry, TaskPriority,
    TaskStatus, TaskType,
};
use orbit_types::workflow::{PipelineState, RunDeliveryObservation};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

use super::code_groups;
use super::code_groups::{
    CodeGroupTaskRequest, CoveredAlert, alert_key, cause_key, code_group_task_params,
    group_alert_numbers, group_code_alerts, group_paths,
};
use super::codeql_bundle::{
    BundleHold, LocalCodeqlBundle, hold_section, open_prerequisite, prerequisite_task_params,
    report_bundle_drift,
};
use super::duplicates::{
    CodeScanningDeferralChecker, CompletedRepairEnv, code_duplicate_candidate,
    dependabot_duplicate_candidate, duplicate_lookup_error, secret_duplicate_candidate,
};
use crate::OrbitRuntime;
use crate::app::task;
use crate::app::task::{SourceGit, TaskAddParams, TaskAutomationPort};
use crate::unit::crew_pool::DEPENDABOT_TAG;
use crate::unit::sweep_filing::duplicate_tasks::{
    DuplicateMatchKind, DuplicateTaskLookup, DuplicateTaskMatch, SnapshotDuplicateLookup,
    find_covering_task,
};
use crate::unit::sweep_filing::{
    bounded_u64, digest, display, seeded_file_selectors, truncate_chars,
};

const SUPPORTED_SCHEMA_VERSION: u64 = 2;

pub(super) const DEPENDABOT_KEY_PREFIX: &str = "dependabot:";

const DEPENDABOT_TITLE_PREFIX: &str = "[dependabot-sweep] ";

pub(super) const CODE_KEY_PREFIX: &str = "code-scanning:";

pub(super) const CODE_GROUP_KEY_PREFIX: &str = "code-scanning-group:";

pub(super) const CODE_TITLE_PREFIX: &str = "[code-scanning-sweep] ";

const SECRET_TAG: &str = "secret-scanning-sweep";

pub(super) const SECRET_KEY_PREFIX: &str = "secret-scanning:";

const SECRET_TITLE_PREFIX: &str = "[secret-scanning-sweep] ";

const DEFAULT_MAX_TASKS: u64 = 10;

const MAX_TASKS: u64 = 50;

/// Minimum Dependabot and code-scanning severity the security sweep files
/// when its job input names none.
///
/// The former `security_alert_sweep.min_severity` default, fixed when the key was removed [ORB-22808].
pub(crate) const SECURITY_ALERT_MIN_SEVERITY: &str = "moderate";

struct PendingTask {
    params: TaskAddParams,
    result: Value,
    /// Prerequisite key of a code-scanning repair held for the local CodeQL
    /// bundle; the task depends on that prerequisite once it is filed.
    codeql_hold: Option<String>,
}

/// A bundle prerequisite the sweep files, or reuses, before its repairs.
struct PlannedBundleHold {
    hold: BundleHold,
    rules: BTreeSet<String>,
    existing: Option<OrbitId>,
}

struct RuntimeRepairEnv<'a> {
    runtime: &'a OrbitRuntime,
    source: Box<dyn SourceGit + 'a>,
}

impl CompletedRepairEnv for RuntimeRepairEnv<'_> {
    fn get_task_history(&self, task_id: &str) -> Result<Vec<TaskHistoryEntry>, OrbitError> {
        task::get_task_history(self.runtime.stored(), task_id)
    }

    fn read_disposition_artifact(&self, task_id: &str) -> Result<Option<Vec<u8>>, OrbitError> {
        let manifest = task::get_task_artifact_manifest(self.runtime.stored(), task_id)?;
        // A listed but missing blob is unreadable evidence, not a legacy record.
        let Some(file) = manifest
            .iter()
            .find(|file| file.path == CODE_SCANNING_DISPOSITIONS_ARTIFACT)
        else {
            return Ok(None);
        };
        let artifact = task::get_task_artifact(self.runtime.stored(), task_id, &file.path)?
            .ok_or_else(|| OrbitError::not_found(NotFoundKind::Artifact, &file.path))?;
        verify_sha256_digest(
            &sha256_hex(&artifact.content),
            &file.sha256,
            CODE_SCANNING_DISPOSITIONS_ARTIFACT,
        )?;
        Ok(Some(artifact.content))
    }

    fn find_task_delivery(
        &self,
        task_id: &str,
    ) -> Result<Option<RunDeliveryObservation>, OrbitError> {
        crate::app::run::find_task_delivery(self.runtime, task_id)
    }

    fn read_run_state(&self, run_id: &str) -> Result<Option<PipelineState>, OrbitError> {
        crate::app::run::read_run_state(self.runtime.stored(), run_id)
    }

    fn is_ancestor(&self, older: &str, newer: &str) -> bool {
        matches!(self.source.is_ancestor(older, newer), Ok(true))
    }
}

pub(crate) fn file_dependabot_alert_tasks(
    runtime: &OrbitRuntime,
    input: &Value,
) -> Result<Value, OrbitError> {
    file_dependabot_alert_tasks_with_lookup(runtime, input, runtime)
}

fn file_dependabot_alert_tasks_with_lookup<L>(
    runtime: &OrbitRuntime,
    input: &Value,
    lookup: &L,
) -> Result<Value, OrbitError>
where
    L: DuplicateTaskLookup + ?Sized,
{
    let snapshot = input.get("dependabot_snapshot").ok_or_else(|| {
        OrbitError::InvalidInput(
            "file_dependabot_alert_tasks requires the `dependabot_snapshot` produced by collect_dependabot_alerts"
                .to_string(),
        )
    })?;
    if !snapshot.is_object() {
        return Err(OrbitError::InvalidInput(
            "dependabot_snapshot must be an object".to_string(),
        ));
    }
    let version = snapshot
        .get("schema_version")
        .and_then(Value::as_u64)
        .unwrap_or(1);
    if version > SUPPORTED_SCHEMA_VERSION {
        return Err(OrbitError::InvalidInput(format!(
            "security-alert snapshot schema version {version} is newer than supported version {SUPPORTED_SCHEMA_VERSION}"
        )));
    }

    let (floor_name, floor_source) = severity_floor(input)?;
    let floor = severity_rank(&floor_name).ok_or_else(|| {
        OrbitError::InvalidInput(
            "input.min_severity must be one of low, moderate, high, or critical".to_string(),
        )
    })?;
    let max_tasks = bounded_u64(input, "max_tasks", DEFAULT_MAX_TASKS, MAX_TASKS)? as usize;
    let skip_pr = input
        .get("skip_when_dependabot_pr_open")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    let lookup = SnapshotDuplicateLookup::new(lookup);
    let mut pending_tasks = Vec::new();
    let mut skipped_existing = Vec::new();
    let mut skipped_dependabot_pr = Vec::new();
    let mut skipped_over_cap = Vec::new();
    let mut excluded_below_min_severity = Vec::new();
    let mut awaiting_post_fix_scan = Vec::new();
    let mut candidate_count = 0usize;

    if snapshot.get("collected").and_then(Value::as_bool) == Some(true) {
        let alerts = snapshot
            .get("open_alerts")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let mut grouped: BTreeMap<(String, String, String), Vec<Value>> = BTreeMap::new();
        for alert in alerts {
            let severity = field(alert, "severity").to_ascii_lowercase();
            let rank = severity_rank(&severity).unwrap_or(0);
            if rank < floor {
                excluded_below_min_severity.push(json!({
                    "family": "dependabot",
                    "number": alert.get("number"),
                    "ecosystem": field(alert, "ecosystem"),
                    "package": field(alert, "package"),
                    "manifest_path": field(alert, "manifest_path"),
                    "severity": severity,
                }));
                continue;
            }
            let key = (
                field(alert, "ecosystem"),
                field(alert, "package"),
                field(alert, "manifest_path"),
            );
            if key.0.is_empty() || key.1.is_empty() || key.2.is_empty() {
                continue;
            }
            grouped.entry(key).or_default().push(alert.clone());
        }

        let pull_requests = snapshot
            .get("open_dependabot_pull_requests")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        candidate_count += grouped.len();
        for ((ecosystem, package, manifest_path), mut cluster_alerts) in grouped {
            cluster_alerts
                .sort_by_key(|alert| alert.get("number").and_then(Value::as_u64).unwrap_or(0));
            let key = digest(&[&ecosystem, &package, &manifest_path]);
            if let Some(DuplicateTaskMatch {
                task_id,
                match_kind,
                evidence,
            }) = find_covering_task(
                &lookup,
                &dependabot_duplicate_candidate(&key, &package, &manifest_path),
            )
            .map_err(|error| duplicate_lookup_error("dependabot", &key, &error))?
            {
                skipped_existing.push(json!({
                    "family": "dependabot", "key": key, "task_id": task_id,
                    "ecosystem": ecosystem, "package": package, "manifest_path": manifest_path,
                    "match_kind": match_kind, "match_evidence": evidence,
                }));
                continue;
            }
            if skip_pr
                && let Some(pull_request) = pull_requests.iter().find(|pull_request| {
                    pull_request_bumps_package(pull_request, &ecosystem, &package)
                })
            {
                skipped_dependabot_pr.push(json!({
                    "family": "dependabot", "key": key, "ecosystem": ecosystem,
                    "package": package, "manifest_path": manifest_path,
                    "pull_request": pull_request,
                }));
                continue;
            }
            if pending_tasks.len() >= max_tasks {
                skipped_over_cap.push(json!({
                    "family": "dependabot", "key": key, "ecosystem": ecosystem,
                    "package": package, "manifest_path": manifest_path,
                }));
                continue;
            }

            let highest = cluster_alerts
                .iter()
                .filter_map(|alert| severity_rank(&field(alert, "severity").to_ascii_lowercase()))
                .max()
                .unwrap_or(floor);
            // Seed the manifest (and the alert-named lockfile, when present)
            // that exists at the filing base. The pilot and the run's own
            // widening still add the real repair site on top of this seed.
            let context_files = seeded_file_selectors(
                dependabot_seed_paths(&manifest_path, &cluster_alerts),
                &runtime.paths().repo_root,
            );
            let params = TaskAddParams {
                title: dependabot_task_title(&package, &manifest_path),
                description: dependabot_task_description(
                    snapshot,
                    &ecosystem,
                    &package,
                    &manifest_path,
                    &cluster_alerts,
                ),
                acceptance_criteria: vec![
                    format!("Bump `{package}` to a non-vulnerable version that resolves every alert listed in the task description."),
                    format!("`{manifest_path}` and the repository lockfile agree on the resolved `{package}` version."),
                    "The repository's documented pre-handoff checks pass without weakening security checks or suppressing the advisories.".to_string(),
                ],
                tags: vec![
                    DEPENDABOT_TAG.to_string(),
                    format!("{DEPENDABOT_KEY_PREFIX}{key}"),
                    "security".to_string(),
                ],
                required_tools: Vec::new(),
                context_files,
                priority: priority_for_rank(highest),
                complexity: TaskComplexity::Low,
                task_type: Some(TaskType::Bug),
                status: Some(TaskStatus::Backlog),
                system_created: true,
                crew: None,
                ..TaskAddParams::default()
            };
            pending_tasks.push(PendingTask {
                params,
                result: json!({
                "family": "dependabot", "key": key,
                "ecosystem": ecosystem, "package": package, "manifest_path": manifest_path,
                "alert_count": cluster_alerts.len(),
                }),
                codeql_hold: None,
            });
        }
    }

    let repository = snapshot
        .pointer("/repository/full_name")
        .and_then(Value::as_str)
        .unwrap_or("unknown repository");
    // Code scanning: one lookup per alert decides coverage, then the alerts
    // nobody owns are grouped by shared cause into bounded remediation tasks.
    // Coverage stays per alert, so an existing per-alert task keeps covering
    // its alert and a newly reported sibling becomes explicit delta work.
    let mut code_alerts = family_alerts(snapshot, "code_scanning");
    code_alerts.sort_by_key(alert_number);
    let mut uncovered_code_alerts = Vec::new();
    let mut covered_by_cause: BTreeMap<String, Vec<CoveredAlert>> = BTreeMap::new();
    let mut suppressed_code_alerts = 0usize;
    let automation = crate::app::port::TaskAutomation(runtime);
    let repair_env = RuntimeRepairEnv {
        runtime,
        source: TaskAutomationPort::bounded_source(&automation),
    };
    let mut completed_deferrals = CodeScanningDeferralChecker::new(&repair_env);
    for alert in code_alerts {
        let number = alert_number(&alert);
        if number == 0 {
            continue;
        }
        let security_severity = field(&alert, "security_severity").to_ascii_lowercase();
        let rank = severity_rank(&security_severity);
        if rank.is_none_or(|rank| rank < floor) {
            excluded_below_min_severity.push(json!({
                "family": "code_scanning",
                "alert_number": number,
                "rule_id": field(&alert, "rule_id"),
                "path": field(&alert, "path"),
                "security_severity": security_severity,
                "reason": if rank.is_some() {
                    "below_min_severity"
                } else {
                    "missing_or_unrecognized_security_severity"
                },
            }));
            continue;
        }
        let key = alert_key(repository, &alert);
        if let Some(DuplicateTaskMatch {
            task_id,
            match_kind,
            evidence,
        }) = find_covering_task(&lookup, &code_duplicate_candidate(&key, &alert))
            .map_err(|error| duplicate_lookup_error("code_scanning", &key, &error))?
        {
            // A rejected owner suppresses re-filing but owns nothing: the
            // alert's siblings must not be told open work covers it.
            if match_kind == DuplicateMatchKind::RejectedOwner {
                suppressed_code_alerts += 1;
            } else {
                covered_by_cause
                    .entry(cause_key(repository, &alert))
                    .or_default()
                    .push(CoveredAlert {
                        number,
                        task_id: task_id.clone(),
                    });
            }
            skipped_existing.push(json!({
                "family": "code_scanning", "key": key, "task_id": task_id,
                "alert_number": number,
                "match_kind": match_kind, "match_evidence": evidence,
            }));
            continue;
        }
        if let Some(deferred) = completed_deferrals
            .defer_if_awaiting_post_fix_scan(&lookup, repository, &alert)
            .map_err(|error| duplicate_lookup_error("code_scanning", &key, &error))?
        {
            awaiting_post_fix_scan.push(deferred.to_json());
            continue;
        }
        uncovered_code_alerts.push(alert);
    }

    let code_groups = group_code_alerts(repository, uncovered_code_alerts);
    // A Code scanning candidate is one unit of work the sweep judged: a group
    // it can file, an alert it found an owner for, or an alert awaiting a
    // post-fix scan.
    candidate_count += code_groups.len()
        + covered_by_cause.values().map(Vec::len).sum::<usize>()
        + suppressed_code_alerts
        + awaiting_post_fix_scan.len();
    let no_siblings: Vec<CoveredAlert> = Vec::new();
    // Probed once, and only when a CodeQL group is about to be filed.
    let mut local_bundle: Option<LocalCodeqlBundle> = None;
    let mut bundle_holds: BTreeMap<String, PlannedBundleHold> = BTreeMap::new();
    for group in &code_groups {
        let alert_numbers = group_alert_numbers(group);
        if pending_tasks.len() >= max_tasks {
            skipped_over_cap.push(json!({
                "family": "code_scanning", "key": group.cause_key,
                "alert_numbers": alert_numbers,
            }));
            continue;
        }
        let covered_siblings = covered_by_cause
            .get(&group.cause_key)
            .unwrap_or(&no_siblings);
        let mut params = code_group_task_params(&CodeGroupTaskRequest {
            snapshot,
            group,
            covered_siblings,
            repo_root: &runtime.paths().repo_root,
        });
        let mut result = json!({
            "family": "code_scanning", "key": group.cause_key,
            "rule_id": field(&group.alerts[0], "rule_id"),
            "paths": group_paths(group),
            "alert_numbers": alert_numbers,
            "alert_count": group.alerts.len(),
            "delta_covered_by": covered_alert_owners(covered_siblings),
        });
        let hold = if field(&group.alerts[0], "tool_name").eq_ignore_ascii_case("codeql") {
            local_bundle
                .get_or_insert_with(|| LocalCodeqlBundle::probe(runtime.stored()))
                .hold_for(&group.alerts[0])
        } else {
            None
        };
        let codeql_hold = match hold {
            None => None,
            Some(hold) => {
                params.description.push_str(&hold_section(&hold));
                result["held_for_codeql_bundle"] = json!({
                    "host": hold.host,
                    "hosted_version": hold.hosted_version,
                    "installed_version": hold.local_version,
                });
                let key = hold.prerequisite_key();
                if !bundle_holds.contains_key(&key) {
                    let existing = open_prerequisite(runtime.stored(), &key)?;
                    bundle_holds.insert(
                        key.clone(),
                        PlannedBundleHold {
                            hold: hold.clone(),
                            rules: BTreeSet::new(),
                            existing,
                        },
                    );
                }
                if let Some(planned) = bundle_holds.get_mut(&key) {
                    planned.rules.insert(hold.rule_id);
                }
                Some(key)
            }
        };
        pending_tasks.push(PendingTask {
            params,
            result,
            codeql_hold,
        });
    }

    let mut secret_alerts = family_alerts(snapshot, "secret_scanning");
    secret_alerts.sort_by_key(alert_number);
    candidate_count += secret_alerts.len();
    for alert in secret_alerts {
        let number = alert_number(&alert);
        if number == 0 {
            continue;
        }
        let key = digest(&["secret-scanning", repository, &number.to_string()]);
        if let Some(DuplicateTaskMatch {
            task_id,
            match_kind,
            evidence,
        }) = find_covering_task(&lookup, &secret_duplicate_candidate(&key, &alert))
            .map_err(|error| duplicate_lookup_error("secret_scanning", &key, &error))?
        {
            skipped_existing.push(json!({
                "family": "secret_scanning", "key": key, "task_id": task_id,
                "alert_number": number,
                "match_kind": match_kind, "match_evidence": evidence,
            }));
            continue;
        }
        if pending_tasks.len() >= max_tasks {
            skipped_over_cap.push(json!({
                "family": "secret_scanning", "key": key, "alert_number": number,
            }));
            continue;
        }
        let secret_type = field(&alert, "secret_type");
        let params = TaskAddParams {
            title: secret_task_title(&secret_type, number),
            description: secret_task_description(snapshot, &alert),
            acceptance_criteria: vec![
                "Remove the exposed credential from tracked content and repository history wherever applicable, without copying the credential into task updates, logs, commits, or artifacts.".to_string(),
                "Replace the credential use with the repository's approved secret-management or configuration mechanism.".to_string(),
                "Rotate or revoke the exposed credential and record explicit confirmation that rotation or revocation completed, without recording the credential value.".to_string(),
                "Run the repository's documented validation and security checks and verify that no credential material was added to the repository.".to_string(),
            ],
            tags: vec![
                SECRET_TAG.to_string(),
                format!("{SECRET_KEY_PREFIX}{key}"),
                "security".to_string(),
            ],
            required_tools: Vec::new(),
            priority: if field(&alert, "validity").eq_ignore_ascii_case("active") {
                TaskPriority::Critical
            } else {
                TaskPriority::High
            },
            complexity: TaskComplexity::Unassessed,
            task_type: Some(TaskType::Bug),
            status: Some(TaskStatus::Backlog),
            system_created: true,
            ..TaskAddParams::default()
        };
        pending_tasks.push(PendingTask {
            params,
            result: json!({
                "family": "secret_scanning", "key": key,
                "alert_number": number, "secret_type": secret_type,
            }),
            codeql_hold: None,
        });
    }

    // Duplicate lookups for every candidate completed above. Only now may the
    // action begin mutating task state, so a lookup failure cannot leave a
    // partial sweep behind.
    //
    // Bundle prerequisites and their drift record come first, so every held
    // repair is filed already depending on its prerequisite.
    let mut prerequisite_ids: BTreeMap<String, OrbitId> = BTreeMap::new();
    let mut codeql_bundle_prerequisites = Vec::with_capacity(bundle_holds.len());
    for (key, planned) in bundle_holds {
        let (task_id, created) = match planned.existing {
            Some(task_id) => (task_id, false),
            None => (
                task::add_task(
                    runtime,
                    prerequisite_task_params(&planned.hold, &planned.rules),
                )?
                .id,
                true,
            ),
        };
        let friction_id = report_bundle_drift(
            runtime.host(),
            &planned.hold,
            &task_id.to_string(),
            &planned.rules,
        )?;
        codeql_bundle_prerequisites.push(json!({
            "task_id": task_id, "created": created,
            "host": planned.hold.host,
            "hosted_version": planned.hold.hosted_version,
            "installed_version": planned.hold.local_version,
            "rule_ids": planned.rules,
            "drift_friction_id": friction_id,
        }));
        prerequisite_ids.insert(key, task_id);
    }
    let mut filed = Vec::with_capacity(pending_tasks.len());
    for mut pending in pending_tasks {
        if let Some(prerequisite) = pending
            .codeql_hold
            .as_ref()
            .and_then(|key| prerequisite_ids.get(key))
        {
            pending.params.dependencies.push(prerequisite.clone());
            pending.result["held_by"] = json!(prerequisite);
        }
        let task = task::add_task(runtime, pending.params)?;
        let mut result = pending.result;
        result["task_id"] = json!(task.id);
        filed.push(result);
    }

    let family_outcomes = json!({
        "dependabot": legacy_family_outcome(snapshot),
        "code_scanning": nested_family_outcome(snapshot, "code_scanning"),
        "secret_scanning": nested_family_outcome(snapshot, "secret_scanning"),
    });
    let collection_outcome = snapshot
        .get("collection_status")
        .and_then(Value::as_str)
        .unwrap_or_else(|| {
            if snapshot.get("collected").and_then(Value::as_bool) == Some(true) {
                "partially_collected"
            } else {
                "capability_unavailable"
            }
        });
    let outcome = overall_finding_outcome(&family_outcomes);

    Ok(json!({
        "outcome": outcome,
        "collection_outcome": collection_outcome,
        "family_outcomes": family_outcomes,
        "capability": snapshot.get("capability").cloned().unwrap_or(Value::Null),
        "clusters": candidate_count,
        "filed_count": filed.len(),
        "filed": filed,
        "skipped_existing": skipped_existing,
        "skipped_dependabot_pr": skipped_dependabot_pr,
        "skipped_over_cap": skipped_over_cap,
        "excluded_below_min_severity": excluded_below_min_severity,
        "awaiting_post_fix_scan": awaiting_post_fix_scan,
        "min_severity": floor_name,
        "min_severity_source": floor_source,
        "skip_when_dependabot_pr_open": skip_pr,
        "max_tasks": max_tasks,
        "code_scanning_group_bounds": code_groups::group_bounds(),
        "codeql_bundle_prerequisites": codeql_bundle_prerequisites,
    }))
}

fn severity_floor(input: &Value) -> Result<(String, &'static str), OrbitError> {
    match input.get("min_severity") {
        // The job renderer binds an absent optional string input as empty.
        None | Some(Value::Null) => {}
        Some(Value::String(value)) if value.trim().is_empty() => {}
        Some(Value::String(value)) => return Ok((value.trim().to_ascii_lowercase(), "input")),
        Some(_) => {
            return Err(OrbitError::InvalidInput(
                "input.min_severity must be one of low, moderate, high, or critical".to_string(),
            ));
        }
    }
    Ok((SECURITY_ALERT_MIN_SEVERITY.to_string(), "built-in"))
}

/// The open tasks that already own same-cause alerts left out of a group, as
/// the sweep reports them alongside the delta task it filed instead.
fn covered_alert_owners(covered: &[CoveredAlert]) -> Value {
    json!(
        covered
            .iter()
            .map(|sibling| json!({"alert_number": sibling.number, "task_id": sibling.task_id}))
            .collect::<Vec<_>>()
    )
}

fn family_alerts(snapshot: &Value, family: &str) -> Vec<Value> {
    snapshot
        .get(family)
        .filter(|value| value.get("collected").and_then(Value::as_bool) == Some(true))
        .and_then(|value| value.get("open_alerts"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn legacy_family_outcome(snapshot: &Value) -> Value {
    let collected = snapshot.get("collected").and_then(Value::as_bool) == Some(true);
    json!({
        "collected": collected,
        "collection": if collected {
            if snapshot.get("query_errors").and_then(Value::as_array).is_some_and(|errors| !errors.is_empty()) {
                "partially_collected"
            } else { "fully_collected" }
        } else { "capability_unavailable" },
        "outcome": snapshot.get("outcome_hint").and_then(Value::as_str).unwrap_or("capability_unavailable"),
        "capability": snapshot.get("capability").cloned().unwrap_or(Value::Null),
    })
}

fn nested_family_outcome(snapshot: &Value, family: &str) -> Value {
    let Some(value) = snapshot.get(family) else {
        return json!({
            "collected": false,
            "collection": "capability_unavailable",
            "outcome": "capability_unavailable",
            "capability": null,
        });
    };
    json!({
        "collected": value.get("collected").and_then(Value::as_bool).unwrap_or(false),
        "collection": value.get("collection_status").and_then(Value::as_str).unwrap_or("capability_unavailable"),
        "outcome": value.get("outcome_hint").and_then(Value::as_str).unwrap_or("capability_unavailable"),
        "capability": value.get("capability").cloned().unwrap_or(Value::Null),
    })
}

fn overall_finding_outcome(families: &Value) -> &'static str {
    let outcomes = ["dependabot", "code_scanning", "secret_scanning"].map(|family| {
        families
            .get(family)
            .and_then(|value| value.get("outcome"))
            .and_then(Value::as_str)
            .unwrap_or("capability_unavailable")
    });
    if outcomes.contains(&"open_alerts") {
        "open_alerts"
    } else if outcomes.contains(&"no_open_alerts") {
        "no_open_alerts"
    } else {
        "capability_unavailable"
    }
}

fn dependabot_task_title(package: &str, manifest_path: &str) -> String {
    let budget = 120usize.saturating_sub(DEPENDABOT_TITLE_PREFIX.chars().count());
    let body = format!("Update {package} in {manifest_path}");
    format!("{DEPENDABOT_TITLE_PREFIX}{}", truncate_chars(&body, budget))
}

/// Raw repository paths a Dependabot task seeds from: the cluster's manifest
/// plus any lockfile an alert in the cluster names. The caller filters them
/// against the filing base, so unknown lockfile keys simply contribute
/// nothing until the projection names them.
fn dependabot_seed_paths(manifest_path: &str, alerts: &[Value]) -> Vec<String> {
    const LOCKFILE_KEYS: &[&str] = &[
        "lockfile_path",
        "lock_file_path",
        "lockfile",
        "lock_file",
        "lock_path",
        "manifest_lock_path",
    ];
    let mut paths = vec![manifest_path.to_string()];
    for alert in alerts {
        for key in LOCKFILE_KEYS {
            let candidate = field(alert, key);
            if !candidate.is_empty() {
                paths.push(candidate);
            }
        }
    }
    paths
}

fn secret_task_title(secret_type: &str, number: u64) -> String {
    let budget = 120usize.saturating_sub(SECRET_TITLE_PREFIX.chars().count());
    let body = format!(
        "Rotate exposed {} from alert #{number}",
        display(secret_type)
    );
    format!("{SECRET_TITLE_PREFIX}{}", truncate_chars(&body, budget))
}

fn dependabot_task_description(
    snapshot: &Value,
    ecosystem: &str,
    package: &str,
    manifest_path: &str,
    alerts: &[Value],
) -> String {
    let mut patched = alerts
        .iter()
        .map(|alert| field(alert, "first_patched_version"))
        .filter(|value| !value.is_empty())
        .collect::<Vec<_>>();
    patched.sort();
    patched.dedup();
    let patched = if patched.is_empty() {
        "not published".to_string()
    } else {
        patched.join(", ")
    };
    let repository = repository_name(snapshot);
    let mut out = format!(
        "This task was filed from a bounded, redacted Dependabot snapshot collected on the host before the task existed. The implementing agent does not need GitHub credentials.\n\n## Dependency bump\n\n- Repository: `{repository}`\n- Ecosystem: `{ecosystem}`\n- Package: `{package}`\n- Manifest path: `{manifest_path}`\n- First patched version: `{patched}`\n\n## Open alerts\n\n"
    );
    for alert in alerts {
        let ghsa = field(alert, "ghsa_id");
        let cve = field(alert, "cve_id");
        let identifier = match (ghsa.is_empty(), cve.is_empty()) {
            (false, false) => format!("{ghsa} / {cve}"),
            (false, true) => ghsa,
            (true, false) => cve,
            (true, true) => format!("alert #{}", field(alert, "number")),
        };
        out.push_str(&format!(
            "- **{}** — severity `{}`; {}; vulnerable range `{}`; first patched version `{}`; {}\n",
            identifier,
            display(&field(alert, "severity")),
            display(&field(alert, "summary")),
            display(&field(alert, "vulnerable_version_range")),
            display(&field(alert, "first_patched_version")),
            display(&field(alert, "html_url")),
        ));
    }
    append_collection_bounds(&mut out, snapshot.get("truncation"));
    out.push_str("\nUpdate the dependency and regenerate the lockfile through the repository's normal package-manager workflow. Verify that the manifest and lockfile agree and run the documented pre-handoff checks.\n");
    out
}

fn secret_task_description(snapshot: &Value, alert: &Value) -> String {
    let mut out = format!(
        "This task was filed from a secret-scanning projection that structurally excluded the credential value on the engine-private host boundary. Do not attempt to recover or record the credential.\n\n## Non-secret alert evidence\n\n- Repository: `{}`\n- Alert: `#{}`\n- Secret type: `{}` ({})\n- Validity: `{}`\n- Publicly leaked: `{}`\n- Multi-repository: `{}`\n- Created: `{}`\n- Updated: `{}`\n- Alert URL: {}\n\n## Locations\n\n",
        repository_name(snapshot),
        field(alert, "number"),
        display(&field(alert, "secret_type")),
        display(&field(alert, "secret_type_display_name")),
        display(&field(alert, "validity")),
        display(&field(alert, "publicly_leaked")),
        display(&field(alert, "multi_repo")),
        display(&field(alert, "created_at")),
        display(&field(alert, "updated_at")),
        display(&field(alert, "html_url")),
    );
    let locations = alert
        .get("locations")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    if locations.is_empty() {
        out.push_str("- No non-secret location metadata was available; use the alert URL through an authorized human workflow.\n");
    } else {
        for location in locations {
            out.push_str(&format!(
                "- Type `{}`; path `{}`{}; commit `{}`; {}\n",
                display(&field(location, "type")),
                display(&field(location, "path")),
                line_suffix(location),
                display(&field(location, "commit_sha")),
                display(&location_url(location)),
            ));
        }
    }
    if alert
        .get("locations_at_cap")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        out.push_str(
            "- Location collection reached its configured cap; further locations may exist.\n",
        );
    }
    append_collection_bounds(&mut out, snapshot.pointer("/secret_scanning/truncation"));
    out.push_str("\nClean the repository and its history where applicable, migrate use to the approved secret mechanism, and rotate or revoke the credential. Confirm rotation or revocation without recording the credential value.\n");
    out
}

pub(super) fn append_collection_bounds(out: &mut String, truncation: Option<&Value>) {
    if let Some(truncation) = truncation {
        out.push_str("\n## Collection bounds\n\n");
        out.push_str(&format!(
            "```json\n{}\n```\n",
            serde_json::to_string_pretty(truncation).unwrap_or_default()
        ));
    }
}

fn location_url(location: &Value) -> String {
    for key in [
        "commit_url",
        "blob_url",
        "issue_url",
        "pull_request_url",
        "discussion_url",
    ] {
        let value = field(location, key);
        if !value.is_empty() {
            return value;
        }
    }
    "no location URL".to_string()
}

pub(super) fn line_suffix(value: &Value) -> String {
    let start = field(value, "start_line");
    let end = field(value, "end_line");
    match (start.is_empty(), end.is_empty(), start == end) {
        (true, _, _) => String::new(),
        (false, true, _) | (false, false, true) => format!(" line {start}"),
        (false, false, false) => format!(" lines {start}-{end}"),
    }
}

pub(super) fn repository_name(snapshot: &Value) -> &str {
    snapshot
        .pointer("/repository/full_name")
        .and_then(Value::as_str)
        .unwrap_or("unknown repository")
}

/// Match a candidate open Dependabot PR against an alert cluster using
/// identifiers the PR actually asserts — the bumped package parsed from its
/// title, and the package/ecosystem encoded in its `dependabot/<ecosystem>/…`
/// head ref — rather than a free-text substring search over the title and
/// body. A free-text search matched unrelated packages that merely appeared
/// in another package's changelog prose.
fn pull_request_bumps_package(pull_request: &Value, ecosystem: &str, package: &str) -> bool {
    let package = package.to_ascii_lowercase();
    if let Some(title_package) = dependabot_title_package(&field(pull_request, "title")) {
        return title_package == package;
    }
    dependabot_branch_names_package(&field(pull_request, "head_branch"), ecosystem, &package)
}

/// Parse the package a Dependabot PR title bumps, e.g. `Bump serde from 1.0.0
/// to 1.0.1`. Grouped-update titles (`Bump the aws-sdk group with 3 updates`)
/// name no single package and intentionally yield `None`.
fn dependabot_title_package(title: &str) -> Option<String> {
    let mut tokens = title.split_whitespace();
    if !tokens.next()?.eq_ignore_ascii_case("Bump") {
        return None;
    }
    let package = tokens.next()?;
    if package.eq_ignore_ascii_case("the") {
        return None;
    }
    let next = tokens.next()?;
    if next.eq_ignore_ascii_case("from") || next.eq_ignore_ascii_case("to") {
        Some(package.to_ascii_lowercase())
    } else {
        None
    }
}

/// Dependabot head refs follow `dependabot/<ecosystem>/<manifest path…>/<package>-<version>`.
/// Require the ecosystem segment to agree (alert ecosystems use API names, branches
/// use package-manager names) and the path tail to name the package followed by a
/// version-like suffix. Checking that suffix avoids treating a hyphenated sibling
/// package (e.g. `time-core`) as `time`.
fn dependabot_branch_names_package(head_branch: &str, ecosystem: &str, package: &str) -> bool {
    let mut segments = head_branch.split('/');
    if segments.next() != Some("dependabot") {
        return false;
    }
    let Some(branch_ecosystem) = segments.next() else {
        return false;
    };
    let expected_branch_ecosystem = if ecosystem.eq_ignore_ascii_case("npm") {
        "npm_and_yarn"
    } else if ecosystem.eq_ignore_ascii_case("rust") {
        "cargo"
    } else if ecosystem.eq_ignore_ascii_case("actions") {
        "github_actions"
    } else if ecosystem.eq_ignore_ascii_case("go") {
        "go_modules"
    } else if ecosystem.eq_ignore_ascii_case("rubygems") {
        "bundler"
    } else {
        ecosystem
    };
    if !branch_ecosystem.eq_ignore_ascii_case(expected_branch_ecosystem) {
        return false;
    }
    // Everything after the ecosystem segment is `<manifest path…>/<package>-<version>`.
    // Package names can themselves contain slashes (`actions/checkout`,
    // `@babel/core`, `github.com/org/module`), so match the whole name at a
    // path-segment boundary rather than only the final segment.
    let remainder = segments.collect::<Vec<_>>().join("/").to_ascii_lowercase();
    let name_start = |index: usize| index == 0 || remainder[..index].ends_with('/');
    if remainder == package || remainder.ends_with(&format!("/{package}")) {
        return true;
    }
    let versioned_prefix = format!("{package}-");
    remainder
        .match_indices(&versioned_prefix)
        .any(|(index, _)| {
            let version = &remainder[index + versioned_prefix.len()..];
            name_start(index)
                && !version.contains('/')
                && version
                    .chars()
                    .next()
                    .is_some_and(|character| character.is_ascii_digit())
        })
}

pub(super) fn severity_rank(value: &str) -> Option<u8> {
    match value {
        "low" | "note" | "warning" => Some(1),
        "moderate" | "medium" | "error" => Some(2),
        "high" => Some(3),
        "critical" => Some(4),
        _ => None,
    }
}

pub(super) fn priority_for_rank(rank: u8) -> TaskPriority {
    match rank {
        4.. => TaskPriority::Critical,
        3 => TaskPriority::High,
        2 => TaskPriority::Medium,
        _ => TaskPriority::Low,
    }
}

pub(super) fn alert_number(value: &Value) -> u64 {
    value.get("number").and_then(Value::as_u64).unwrap_or(0)
}

pub(super) fn field(value: &Value, key: &str) -> String {
    match value.get(key) {
        Some(Value::String(text)) => text.trim().to_string(),
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::Bool(value)) => value.to_string(),
        _ => String::new(),
    }
}
