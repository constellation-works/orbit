//! Security sweeps apply the fixed moderate floor, report what it excluded, and
//! consolidate historical per-alert tasks without losing duplicate owners.
//! Regression for the moderate alerts silently omitted on 2026-10-06/07.
//! Code scanning repairs whose rule the owner's installed CodeQL bundle lacks
//! are held behind one bundle prerequisite (ORB-26147, ORB-26162).
// The installed-CodeQL fixture is a POSIX shell script.
#![cfg(unix)]

use orbit_core::adapter::command::ToolEntryPoint;
use orbit_core::app::task;
use orbit_core::app::task::EXTERNAL_MERGE_SETTLED_EVENT;
use orbit_core::app::task::TaskAddParams;
use orbit_core::runtime::Run;
use orbit_core::test_support::EngineHost;
use orbit_engine::Dispatch as _;
use orbit_engine::DispatchError;
use orbit_engine::RunLifecycle as _;
use orbit_engine::TaskAutomationUpdate;
use orbit_store::contract::TaskArtifactUpdateParams;
use orbit_store::maintenance::task_registry::TaskRegistryStore;
use orbit_store::maintenance::task_registry::task_registry_path;
use orbit_tools::ToolContext;
use orbit_types::task::{
    CODE_SCANNING_DISPOSITIONS_ARTIFACT, CodeScanningAlertDisposition, CodeScanningAlertEvidence,
    CodeScanningDispositionEntry, CodeScanningDispositionReport, Task, TaskArtifact,
    TaskComplexity, TaskDecision, TaskHistoryEntry, TaskRelation, TaskRelationType, TaskStatus,
};
use orbit_types::tool::{McpCapability, ToolSessionContext};
use orbit_types::workflow::JobRunState;
use orbit_types::workflow::PipelineState;
use orbit_types::workflow::handoff::ExternalMergeSettlementEvidence;
use serde_json::{Value, json};
use std::path::Path;

const AGENT_MAIN_REF: &str = "refs/heads/agent-main";

const CODE_SCANNING_SWEEP_TAG: &str = "code-scanning-sweep";

const DEFAULT_CODEQL_RULE: &str = "rust/cleartext-logging";

const FIXED_507_SUMMARY: &str = "## Per-alert disposition\n- #507: `fixed`";

const ORBIT_REPO: &str = "constellation-works/orbit";

struct CodeScanningHistory {
    pre_fix_sha: String,
    landed_shas: [String; 3],
    post_fix_sha: String,
    diverged_sha: String,
}

/// A grouped task filed before its identity was typed and one filed after.
#[derive(Clone, Copy, Debug)]
enum GroupShape {
    DescriptionOnly,
    TypedDecision,
}

fn fixture() -> (tempfile::TempDir, Run) {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global_root = root.path().join("home/.orbit");
    let workspace_root = root.path().join("repo/.orbit");
    for path in [&global_root, &workspace_root] {
        std::fs::create_dir_all(path).unwrap();
        std::fs::write(path.join("config.toml"), "").unwrap();
    }
    // Every rule these fixtures report is offered by the installed bundle,
    // so filing does not depend on the host's own CodeQL installation.
    install_codeql_bundle(
        root.path(),
        "2.27.1",
        &[
            "rust/cleartext-logging",
            "rust/path-injection",
            "rust/example",
        ],
    );
    let runtime = orbit_core::composition::from_roots(&global_root, &workspace_root).unwrap();
    (root, runtime)
}

/// A `codeql` CLI reporting `version` and resolving one query per rule,
/// placed ahead of the owner's resolved validation PATH.
fn install_codeql_bundle(root: &Path, version: &str, rules: &[&str]) {
    use std::os::unix::fs::PermissionsExt as _;
    let bin = root.join("codeql-bin");
    let queries = root.join("codeql-queries");
    for dir in [&bin, &queries] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let paths: Vec<_> = rules
        .iter()
        .enumerate()
        .map(|(index, rule)| {
            let path = queries.join(format!("Query{index}.ql"));
            let ql =
                format!("/**\n * @name Fixture\n * @kind problem\n * @id {rule}\n */\nselect 1\n");
            std::fs::write(&path, ql).unwrap();
            path.display().to_string()
        })
        .collect();
    let script = format!(
        "#!/bin/sh\ncase \"$1\" in\n  version) printf '%s\\n' '{}' ;;\n  resolve) printf '%s\\n' '{}' ;;\n  *) exit 2 ;;\nesac\n",
        json!({"version": version}),
        json!(paths),
    );
    let cli = bin.join("codeql");
    std::fs::write(&cli, script).unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
    let cfg = format!(
        "[workflow.validation_env]\npath = [{:?}]\n",
        bin.display().to_string()
    );
    std::fs::write(root.join("repo/.orbit/config.toml"), cfg).unwrap();
}

fn snapshot() -> Value {
    let row = |num, sev, eco, pkg, path| {
        json!({
            "number": num, "severity": sev, "ecosystem": eco,
            "package": pkg, "manifest_path": path,
        })
    };
    dependabot_snapshot_for(vec![
        row(71, "moderate", "rust", "rustls", "Cargo.lock"),
        row(72, "low", "npm", "low-package", "website/package-lock.json"),
    ])
}

fn file(runtime: &Run, snapshot: Value) -> Value {
    try_file(runtime, snapshot, None).unwrap()
}

fn file_with_severity(runtime: &Run, snapshot: Value, severity: &str) -> Value {
    try_file(runtime, snapshot, Some(severity)).unwrap()
}

fn file_orbit(runtime: &Run, alerts: Vec<Value>) -> Value {
    file(runtime, orbit_snapshot(alerts))
}

fn try_file(
    runtime: &Run,
    snapshot: Value,
    severity: Option<&str>,
) -> Result<Value, DispatchError> {
    let mut input = json!({"dependabot_snapshot": snapshot});
    if let Some(severity) = severity {
        input["min_severity"] = json!(severity);
    }
    EngineHost::new(runtime).run_deterministic(
        "file_dependabot_alert_tasks",
        &json!({}),
        &input,
        ToolContext::default(),
    )
}

fn consolidate(runtime: &Run, apply: bool) -> Value {
    EngineHost::new(runtime)
        .run_deterministic(
            "consolidate_code_scanning_tasks",
            &json!({}),
            &json!({"apply": apply}),
            ToolContext::default(),
        )
        .unwrap()
}

fn filed_id(report: &Value) -> &str {
    report["filed"][0]["task_id"].as_str().unwrap()
}

fn apply_update(runtime: &Run, task_id: &str, update: TaskAutomationUpdate) {
    EngineHost::new(runtime)
        .apply_task_automation_update(task_id, update)
        .unwrap();
}

fn mark_done(runtime: &Run, task_id: &str, summary: &str, note: &str) {
    apply_update(
        runtime,
        task_id,
        TaskAutomationUpdate {
            status: Some(TaskStatus::Done),
            execution_summary: Some(summary.to_string()),
            status_note: Some(note.to_string()),
            ..Default::default()
        },
    );
}

fn settle_done_with_event(
    runtime: &Run,
    task_id: &str,
    summary: &str,
    event: &str,
    note: &str,
    decision: Option<TaskDecision>,
) {
    apply_update(
        runtime,
        task_id,
        TaskAutomationUpdate {
            status: Some(TaskStatus::Done),
            execution_summary: Some(summary.to_string()),
            status_event: Some(event.to_string()),
            status_note: Some(note.to_string()),
            status_decision: decision,
            ..Default::default()
        },
    );
}

fn reject_with(runtime: &Run, task_id: &str, reason: &str, comment: Option<&str>) {
    task::reject_task(
        runtime.host(),
        task_id,
        reason.to_string(),
        comment.map(str::to_owned),
    )
    .unwrap();
}

fn legacy_alert_description(
    number: u64,
    rule: &str,
    rule_name: &str,
    guid: &str,
    message: &str,
) -> String {
    format!(
        "## Alert evidence\n\n\
         - Repository: `acme/orbit`\n\
         - Alert: `#{number}`\n\
         - Rule: `{rule}` ({rule_name})\n\
         - Security severity: `high`\n\
         - Tool: `CodeQL` (version `1`, guid `{guid}`)\n\
         - Message: {message}\n\
         - Ref: `refs/heads/main`\n\
         - Commit: `fixture`\n\
         - Location: `src/lib.rs` line {number}\n"
    )
}

fn add_code_scanning_task(
    runtime: &Run,
    title: impl Into<String>,
    description: impl Into<String>,
    number: u64,
    creation_decision: Option<TaskDecision>,
) -> Task {
    task::add_task(
        runtime,
        TaskAddParams {
            title: title.into(),
            description: description.into(),
            tags: vec![
                CODE_SCANNING_SWEEP_TAG.to_string(),
                format!("code-scanning:fixture-{number}"),
            ],
            complexity: TaskComplexity::Medium,
            status: Some(TaskStatus::Backlog),
            creation_decision,
            ..Default::default()
        },
    )
    .unwrap()
}

fn reopen_runtime(root: &Path) -> Run {
    orbit_core::composition::from_roots(&root.join("home/.orbit"), &root.join("repo/.orbit"))
        .unwrap()
}

fn created_decision(runtime: &Run, task_id: &str) -> Option<TaskDecision> {
    let hist = task::get_task_history(runtime.stored(), task_id).unwrap();
    hist.into_iter()
        .find(|entry| entry.event == "created")
        .unwrap()
        .decision
}

fn item_ids(items: &Value) -> Vec<String> {
    items
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            item.as_str()
                .or_else(|| item["task_id"].as_str())
                .unwrap()
                .to_string()
        })
        .collect()
}

fn add_backlog_task(runtime: &Run, title: &str, tags: Vec<String>) -> Task {
    task::add_task(
        runtime,
        TaskAddParams {
            title: title.to_string(),
            tags,
            complexity: TaskComplexity::Low,
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .unwrap()
}

fn assert_task_statuses(runtime: &Run, ids: &[&str], expected: TaskStatus) {
    for id in ids {
        assert_eq!(
            task::get_task(runtime.stored(), id).unwrap().status,
            expected
        );
    }
}

fn assert_single_group(report: &Value, outcome: &str, ids: &[String], alerts: Value) -> Value {
    assert_eq!(report["outcome"], outcome, "{report}");
    assert_eq!(report["group_count"], 1, "{report}");
    let group = report["groups"][0].clone();
    assert_eq!(group["source_task_ids"], json!(ids));
    assert_eq!(group["alert_numbers"], alerts);
    group
}

fn file_one_task(runtime: &Run, snap: Value) -> Task {
    let filed = file(runtime, snap);
    assert_eq!(filed["filed_count"], 1, "{filed}");
    task::get_task(runtime.stored(), filed_id(&filed)).unwrap()
}

fn code_tag_count(task: &Task) -> usize {
    task.tags
        .iter()
        .filter(|tag| tag.starts_with("code-scanning:"))
        .count()
}

fn default_legacy_desc(number: u64, guid: &str) -> String {
    legacy_alert_description(number, "rust/example", "Unsafe input", guid, "Unsafe input")
}

fn consolidation_retires_every_duplicate_alert_owner_once() {
    // Duplicate owners alone also need consolidation even though the group
    // contains only one unique alert.
    for numbers in [vec![81, 81], vec![81, 81, 82]] {
        let (root, runtime) = fixture();
        let prerequisite = add_backlog_task(&runtime, "Shared prerequisite", Vec::new());
        let mut source_ids = Vec::new();
        let mut selectors = Vec::new();
        for (index, number) in numbers.iter().enumerate() {
            let path = format!("source-{index}.rs");
            write_repo_file(&root, &path);
            let selector = format!("file:{path}");
            let dep = source_ids
                .first()
                .cloned()
                .unwrap_or_else(|| prerequisite.id.clone());
            // Only the earlier duplicate carries this external dependency;
            // dependencies on replaced owners disappear.
            let source = task::add_task(
                &runtime,
                TaskAddParams {
                    title: format!("Historical alert {number}, owner {index}"),
                    description: default_legacy_desc(*number, "rust"),
                    dependencies: vec![dep],
                    tags: vec![
                        CODE_SCANNING_SWEEP_TAG.into(),
                        format!("code-scanning:fixture-{number}"),
                    ],
                    context_files: vec![selector.clone()],
                    complexity: TaskComplexity::Medium,
                    status: Some(TaskStatus::Backlog),
                    ..Default::default()
                },
            )
            .unwrap();
            source_ids.push(source.id);
            selectors.push(selector);
        }
        source_ids.sort();
        let id_refs: Vec<_> = source_ids.iter().map(String::as_str).collect();
        let mut unique_numbers = numbers.clone();
        unique_numbers.sort_unstable();
        unique_numbers.dedup();

        let preview = consolidate(&runtime, false);
        assert_eq!(preview["scanned_source_tasks"], numbers.len());
        assert_eq!(preview["unchanged_single_source"], json!([]));
        assert_eq!(preview["skipped"], json!([]));
        assert_single_group(&preview, "dry_run", &source_ids, json!(unique_numbers));
        assert_task_statuses(&runtime, &id_refs, TaskStatus::Backlog);

        let applied = consolidate(&runtime, true);
        let group = assert_single_group(&applied, "applied", &source_ids, json!(unique_numbers));
        assert!(group["applied"] == true && group["sources_not_retired"] == json!([]));
        let rep = task::get_task(
            runtime.stored(),
            group["replacement_task_id"].as_str().unwrap(),
        )
        .unwrap();
        assert_eq!(rep.status, TaskStatus::Backlog);
        assert_eq!(rep.dependencies(), vec![prerequisite.id]);
        assert_eq!(rep.context_files, selectors);
        let superseded: Vec<_> = rep
            .relations
            .iter()
            .filter(|rel| rel.relation_type == TaskRelationType::Supersedes)
            .map(|rel| rel.target.clone())
            .collect();
        assert_eq!(superseded, source_ids);
        let tags = code_tag_count(&rep);
        assert_eq!(tags, unique_numbers.len(), "one key per unique alert");
        assert_task_statuses(&runtime, &id_refs, TaskStatus::Rejected);
        let repeated = consolidate(&runtime, true);
        assert!(repeated["outcome"] == "nothing_to_consolidate" && repeated["groups"] == json!([]));
    }
}

fn filing_applies_the_fixed_floor_and_reports_its_source() {
    let (_root, runtime) = fixture();
    let out = file(&runtime, snapshot());
    assert_eq!(out["min_severity"], "moderate");
    assert_eq!(out["min_severity_source"], "built-in");
    assert_eq!(
        out["filed_count"], 1,
        "moderate findings must not silently disappear"
    );
    let excluded = out["excluded_below_min_severity"].as_array().unwrap();
    let numbers: Vec<_> = excluded
        .iter()
        .map(|a| a["number"].as_u64().unwrap())
        .collect();
    assert_eq!(numbers, vec![72]);
    let task = task::get_task(runtime.stored(), filed_id(&out)).unwrap();
    assert!(task.tags.iter().any(|tag| tag == "dependabot-sweep"));
    assert!(task.description.contains("rustls"));
}

fn input_overrides_the_floor_for_one_filing_and_secrets_ignore_it() {
    let (_root, runtime) = fixture();
    let mut snapshot = snapshot();
    snapshot["code_scanning"] = json!({"collected": true, "open_alerts": [{
        "number": 81, "security_severity": "moderate", "rule_id": "rust/example",
        "path": "src/lib.rs", "message": "Unsafe input", "tool_name": "CodeQL"
    }]});
    snapshot["secret_scanning"] = json!({"collected": true, "open_alerts": [{
        "number": 91, "secret_type": "fixture_token", "secret_type_display_name": "Fixture token", "locations": []
    }]});
    let over = file_with_severity(&runtime, snapshot.clone(), "critical");
    assert_eq!(over["min_severity"], "critical");
    assert_eq!(over["min_severity_source"], "input");
    assert_eq!(over["filed_count"], 1);
    assert_eq!(over["filed"][0]["family"], "secret_scanning");
    let excluded = &over["excluded_below_min_severity"];
    assert_eq!(excluded.as_array().unwrap().len(), 3);
    assert_eq!(excluded[2]["alert_number"], 81);

    let cfg = file(&runtime, snapshot);
    assert_eq!(cfg["min_severity"], "moderate");
    assert_eq!(cfg["min_severity_source"], "built-in");
    assert_eq!(cfg["filed_count"], 2);
    assert_eq!(cfg["excluded_below_min_severity"][0]["number"], 72);
}

fn code_alert(number: u64, rule: &str, path: &str, line: u64) -> Value {
    json!({
        "number": number, "rule_id": rule, "rule_name": "Cleartext logging",
        "security_severity": "high", "path": path, "start_line": line,
        "end_line": line, "message": "Logs sensitive data",
        "tool_name": "CodeQL", "tool_version": "2", "tool_guid": "codeql",
        "ref": "refs/heads/main", "commit_sha": "fixture",
    })
}

fn code_alerts_snapshot(alerts: Vec<Value>) -> Value {
    json!({
        "schema_version": 2, "collected": false,
        "repository": {"full_name": "acme/orbit"},
        "open_alerts": [],
        "open_dependabot_pull_requests": [],
        "code_scanning": {
            "collected": true,
            "collection_status": "fully_collected",
            "outcome_hint": "open_alerts",
            "open_alerts": alerts,
        },
    })
}

fn code_snapshot(number: u64, rule: &str, path: &str) -> Value {
    code_alerts_snapshot(vec![code_alert(number, rule, path, 12)])
}

fn write_repo_file(root: &tempfile::TempDir, path: &str) {
    let full = root.path().join("repo").join(path);
    if let Some(parent) = full.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(full, "fixture\n").unwrap();
}

fn dependabot_alert(number: u64, package: &str, manifest_path: &str) -> Value {
    json!({
        "number": number, "severity": "high", "ecosystem": "cargo", "package": package,
        "manifest_path": manifest_path, "scope": "runtime",
        "ghsa_id": "GHSA-fixture", "cve_id": "", "summary": "fixture advisory",
        "vulnerable_version_range": "< 1.0.1", "first_patched_version": "1.0.1",
        "created_at": "fixture", "updated_at": "fixture",
        "html_url": "https://example.invalid/advisory",
    })
}

fn dependabot_snapshot_for(alerts: Vec<Value>) -> Value {
    json!({
        "schema_version": 2, "collected": true,
        "collection_status": "fully_collected",
        "repository": {"full_name": "acme/orbit"},
        "open_alerts": alerts,
        "open_dependabot_pull_requests": [],
    })
}

fn sweep_tasks_seed_file_selectors_from_alert_locations() {
    let (root, runtime) = fixture();
    for path in [
        "crates/a/src/lib.rs",
        "crates/b/src/lib.rs",
        "Cargo.toml",
        "Cargo.lock",
    ] {
        write_repo_file(&root, path);
    }
    let code = code_alerts_snapshot(vec![
        code_alert(484, DEFAULT_CODEQL_RULE, "crates/a/src/lib.rs", 12),
        code_alert(485, DEFAULT_CODEQL_RULE, "crates/b/src/lib.rs", 12),
    ]);
    assert_eq!(
        file_one_task(&runtime, code).context_files,
        vec!["file:crates/a/src/lib.rs", "file:crates/b/src/lib.rs"],
        "a code-scanning group carries one selector per distinct alert path"
    );

    let (root, runtime) = fixture();
    write_repo_file(&root, "Cargo.toml");
    write_repo_file(&root, "Cargo.lock");
    let mut alert = dependabot_alert(71, "serde", "Cargo.toml");
    alert["lockfile_path"] = json!("Cargo.lock");
    let files = file_one_task(&runtime, dependabot_snapshot_for(vec![alert])).context_files;
    assert_eq!(
        files,
        vec!["file:Cargo.lock", "file:Cargo.toml"],
        "manifest + lockfile"
    );
}

fn sweep_tasks_drop_missing_and_git_orbit_paths() {
    let (root, runtime) = fixture();
    for path in ["crates/a/src/lib.rs", ".git/seeded.rs", ".orbit/seeded.rs"] {
        write_repo_file(&root, path);
    }
    let snapshot = code_alerts_snapshot(vec![
        code_alert(484, DEFAULT_CODEQL_RULE, "crates/a/src/lib.rs", 12),
        code_alert(485, DEFAULT_CODEQL_RULE, "crates/missing/src/lib.rs", 12),
        code_alert(486, DEFAULT_CODEQL_RULE, ".git/seeded.rs", 12),
        code_alert(487, DEFAULT_CODEQL_RULE, ".orbit/seeded.rs", 12),
    ]);
    assert_eq!(
        file_one_task(&runtime, snapshot).context_files,
        vec!["file:crates/a/src/lib.rs"],
        "missing and .git/.orbit alert paths are dropped, not filed"
    );

    let (_root, runtime) = fixture();
    let missing =
        dependabot_snapshot_for(vec![dependabot_alert(71, "serde", "missing/Manifest.toml")]);
    let files = file_one_task(&runtime, missing).context_files;
    assert!(
        files.is_empty(),
        "a missing manifest seeds no selector: {files:?}"
    );
}

fn skipped_for_alert(report: &Value, number: u64) -> Vec<&Value> {
    report["skipped_existing"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["alert_number"] == number)
        .collect()
}

fn assert_rejected_owner(report: &Value, number: u64, owner: &str) {
    let matched = skipped_for_alert(report, number);
    assert_eq!(matched.len(), 1, "{report}");
    assert_eq!(matched[0]["family"], "code_scanning");
    assert_eq!(matched[0]["match_kind"], "rejected_owner");
    assert_eq!(matched[0]["task_id"], owner);
    assert!(
        matched[0]["match_evidence"]["matched_fields"]
            .as_array()
            .unwrap()
            .iter()
            .any(|field| field["field"] == "rejected_task_id" && field["value"] == owner),
        "the audit must name the rejected task: {matched:?}"
    );
}

fn assert_rejected_alert_refiles(initial: &Value, changed_cases: &[Value]) {
    for changed in changed_cases {
        let (_root, runtime) = fixture();
        let first = file(&runtime, initial.clone());
        let owner = filed_id(&first).to_string();
        reject_with(&runtime, &owner, "false positive", None);
        let refiled = file(&runtime, changed.clone());
        assert_eq!(refiled["filed_count"], 1, "{refiled}");
        assert_eq!(refiled["skipped_existing"], json!([]));
    }
}

fn code_tasks(runtime: &Run) -> usize {
    task::list_tasks(runtime.stored())
        .unwrap()
        .iter()
        .filter(|task| task.tags.iter().any(|tag| tag == CODE_SCANNING_SWEEP_TAG))
        .count()
}

/// A rejected implementer verdict on an unchanged alert must stick: the sweep
/// re-filed alert #484 thirteen minutes after its owner was rejected as a false
/// positive (on-call ORB-15178, failure class B10).
fn reject_and_check_suppressed(runtime: &Run, snap: &Value, owner: &str, reason: &str) {
    reject_with(runtime, owner, reason, None);
    let suppressed = file(runtime, snap.clone());
    assert_eq!(suppressed["filed_count"], 0, "{suppressed}");
    assert_eq!(suppressed["clusters"], 1);
    assert_rejected_owner(&suppressed, 484, owner);
}

fn assert_rejected_suppression_flow(path: &str, reason: &str, check_open: bool, changed: &[Value]) {
    let (_root, runtime) = fixture();
    let initial = code_snapshot(484, DEFAULT_CODEQL_RULE, path);
    let first = file(&runtime, initial.clone());
    assert_eq!(first["filed_count"], 1, "{first}");
    let owner = filed_id(&first).to_string();
    if check_open {
        let covered = file(&runtime, initial.clone());
        assert_eq!(covered["filed_count"], 0);
        assert_eq!(covered["skipped_existing"][0]["match_kind"], "exact_key");
    }
    reject_and_check_suppressed(&runtime, &initial, &owner, reason);
    if check_open {
        assert_eq!(code_tasks(&runtime), 1);
    }
    assert_rejected_alert_refiles(&initial, changed);
}

fn rejected_code_scanning_owner_suppresses_refiling_until_the_alert_changes() {
    let path = "crates/a/src/lib.rs";
    let changed = [
        code_snapshot(484, DEFAULT_CODEQL_RULE, "crates/b/src/lib.rs"),
        code_snapshot(484, "rust/path-injection", path),
    ];
    assert_rejected_suppression_flow(
        path,
        "false positive: trusted_* name heuristic",
        true,
        &changed,
    );
}

/// Rejection binds the alert's exact rule and path. A path or rule that differs
/// only by punctuation or case is a different finding and files again, while a
/// longer rule or line number sharing the recorded prefix does not inherit the
/// suppression either.
fn rejected_owner_distinguishes_punctuation_only_path_and_rule_changes() {
    let path = "crates/foo-bar/src/lib.rs";
    let changed = [
        code_snapshot(484, DEFAULT_CODEQL_RULE, "crates/foo_bar/src/lib.rs"),
        code_snapshot(484, "rust/cleartext_logging", path),
        code_snapshot(484, "Rust/Cleartext-Logging", path),
        code_snapshot(484, "rust/cleartext-logging-v2", path),
        code_alerts_snapshot(vec![code_alert(484, DEFAULT_CODEQL_RULE, path, 120)]),
    ];
    assert_rejected_suppression_flow(path, "false positive", false, &changed);
}

/// A rejected group records one ledger bullet per alert. Moving one alert onto
/// a sibling's old location must file that alert again; the unchanged sibling
/// stays suppressed by the same rejected task.
fn rejected_grouped_owner_refills_alert_moved_onto_a_sibling_location() {
    let (_root, runtime) = fixture();
    let original = code_alerts_snapshot(vec![
        code_alert(484, DEFAULT_CODEQL_RULE, "crates/a/src/lib.rs", 12),
        code_alert(485, DEFAULT_CODEQL_RULE, "crates/b/src/lib.rs", 12),
    ]);

    let first = file(&runtime, original.clone());
    assert_eq!(first["filed_count"], 1, "{first}");
    assert_eq!(first["filed"][0]["alert_numbers"], json!([484, 485]));
    assert_eq!(first["filed"][0]["alert_count"], 2);
    let owner = filed_id(&first).to_string();

    let covered = file(&runtime, original.clone());
    assert_eq!(covered["filed_count"], 0, "{covered}");
    for number in [484, 485] {
        let matched = skipped_for_alert(&covered, number);
        assert!(
            matched.len() == 1
                && matched[0]["match_kind"] == "exact_key"
                && matched[0]["task_id"] == owner.as_str()
        );
    }

    reject_with(&runtime, &owner, "false positive", None);
    let suppressed = file(&runtime, original);
    assert_eq!(suppressed["filed_count"], 0, "{suppressed}");
    assert_eq!(suppressed["skipped_existing"].as_array().unwrap().len(), 2);
    assert_rejected_owner(&suppressed, 484, &owner);
    assert_rejected_owner(&suppressed, 485, &owner);
    assert_eq!(code_tasks(&runtime), 1);

    // Alert 484 now sits at alert 485's recorded location; the sibling cannot certify it.
    let moved = code_alerts_snapshot(vec![
        code_alert(484, DEFAULT_CODEQL_RULE, "crates/b/src/lib.rs", 12),
        code_alert(485, DEFAULT_CODEQL_RULE, "crates/b/src/lib.rs", 12),
    ]);
    let refiled = file(&runtime, moved);
    assert_eq!(refiled["filed_count"], 1, "{refiled}");
    assert_eq!(refiled["filed"][0]["alert_numbers"], json!([484]));
    assert_eq!(refiled["filed"][0]["alert_count"], 1);
    assert_ne!(refiled["filed"][0]["task_id"], owner.as_str());
    assert_eq!(refiled["skipped_existing"].as_array().unwrap().len(), 1);
    assert_rejected_owner(&refiled, 485, &owner);
    assert_eq!(code_tasks(&runtime), 2);
}

/// Consolidation and duplicate rejections point at another owner. They are not
/// a verdict on the alert, so a still-open alert whose covering task finished
/// must be filed again.
fn rejection_naming_a_covering_task_does_not_suppress_code_scanning_refiling() {
    let (_root, runtime) = fixture();
    let snap = code_snapshot(484, DEFAULT_CODEQL_RULE, "crates/a/src/lib.rs");
    let first = file(&runtime, snap.clone());
    let comment = "Consolidated into covering task ORB-1: one task owns the repair.";
    reject_with(&runtime, filed_id(&first), "Consolidated", Some(comment));
    assert_eq!(file(&runtime, snap)["filed_count"], 1);
}

fn rejected_source_uses_supersedes_before_legacy_consolidation_comments() {
    for (typed, terminal) in [(true, false), (true, true), (false, false)] {
        let (root, runtime) = fixture();
        let snap = code_snapshot(484, DEFAULT_CODEQL_RULE, "crates/a/src/lib.rs");
        let source_id = filed_id(&file(&runtime, snap.clone())).to_string();
        let decoy = add_code_scanning_task(&runtime, "Unrelated repair", "", 0, None);
        let rel = TaskRelation {
            relation_type: TaskRelationType::Supersedes,
            target: source_id.clone(),
            regression: None,
        };
        // No copied exact tag or matching prose: only the inbound relation
        // (or the old consolidation comment) can identify this owner.
        let owner = task::add_task(
            &runtime,
            TaskAddParams {
                title: "Replacement repair".into(),
                relations: if typed { vec![rel] } else { Vec::new() },
                complexity: TaskComplexity::Medium,
                ..Default::default()
            },
        )
        .unwrap();
        if typed && !terminal {
            put_disposition_artifact(&runtime, &owner.id, b"owner artifact fixture".to_vec());
            remove_disposition_blob(&runtime, &owner.id);
            assert!(
                task::get_task(runtime.stored(), &owner.id).is_err(),
                "the live confirmed-duplicate owner must have an unreadable payload"
            );
        }
        if terminal {
            reject_with(&runtime, &owner.id, "No longer covers the alert", None);
        }
        let named = if typed { &decoy.id } else { &owner.id };
        let comment = format!(
            "Consolidated into covering task {named}: the same rule, scanner message, \
             and analysis cover every alert in that group, so one task now owns the shared \
             repair. This task's per-alert evidence and dependencies were carried over."
        );
        reject_with(
            &runtime,
            &source_id,
            &format!("Consolidated into covering task {named}"),
            Some(&comment),
        );
        assert!(
            task::get_task(runtime.stored(), &source_id)
                .unwrap()
                .relations
                .is_empty()
        );
        // Reopen persisted state, including the legacy record with only a comment.
        drop(runtime);
        let repeated = file(&reopen_runtime(root.path()), snap);
        if terminal {
            assert_eq!(repeated["filed_count"], 1, "{repeated}");
            assert_eq!(repeated["skipped_existing"], json!([]), "{repeated}");
        } else {
            assert_eq!(repeated["filed_count"], 0, "{repeated}");
            assert_eq!(repeated["skipped_existing"][0]["task_id"], owner.id);
            assert_eq!(
                repeated["skipped_existing"][0]["match_kind"],
                "confirmed_duplicate"
            );
        }
    }
}

fn typed_evidence_with_guid(number: u64, line: u64, tool_guid: &str) -> CodeScanningAlertEvidence {
    CodeScanningAlertEvidence {
        repository: "acme/orbit".to_string(),
        number,
        rule_id: "rust/example".to_string(),
        rule_name: "Unsafe input".to_string(),
        security_severity: "high".to_string(),
        tool_name: "CodeQL".to_string(),
        tool_version: "1".to_string(),
        tool_guid: tool_guid.to_string(),
        message: "Unsafe input".to_string(),
        git_ref: "refs/heads/main".to_string(),
        commit_sha: "fixture".to_string(),
        path: "src/lib.rs".to_string(),
        start_line: Some(line),
        end_line: Some(line),
        created_at: String::new(),
        updated_at: String::new(),
        html_url: String::new(),
    }
}

fn typed_evidence(number: u64, line: u64) -> CodeScanningAlertEvidence {
    typed_evidence_with_guid(number, line, "rust")
}

/// New per-alert tasks carry typed evidence on their creation history.
/// Consolidation matches on that struct, so edited description prose does
/// not change grouping, while a mismatched creation decision never falls
/// through to the legacy markdown reader.
fn typed_code_scanning_evidence_consolidates_despite_edited_prose() {
    // Filing a single alert records the typed decision and renders the
    // same human-readable evidence bullets from it.
    let (_root, runtime) = fixture();
    let filed_task = file_one_task(
        &runtime,
        code_snapshot(484, DEFAULT_CODEQL_RULE, "crates/a/src/lib.rs"),
    );
    let decision = created_decision(&runtime, &filed_task.id);
    let Some(TaskDecision::CodeScanningAlert(evidence)) = &decision else {
        panic!("filed task must carry typed evidence, got {decision:?}");
    };
    assert_eq!(evidence.repository, "acme/orbit");
    assert_eq!(evidence.number, 484);
    assert_eq!(evidence.rule_id, DEFAULT_CODEQL_RULE);
    assert_eq!(evidence.path, "crates/a/src/lib.rs");
    assert_eq!(evidence.start_line, Some(12));
    assert_eq!(evidence.git_ref, "refs/heads/main");
    assert!(
        filed_task.description.contains(
            "## Alert evidence\n\n- Repository: `acme/orbit`\n- Alert: `#484`\n- Rule: `rust/cleartext-logging` (Cleartext logging)\n- Security severity: `high`\n- Tool: `CodeQL` (version `2`, guid `codeql`)\n- Message: Logs sensitive data\n- Ref: `refs/heads/main`\n- Commit: `fixture`\n- Location: `crates/a/src/lib.rs` line 12\n- Created: `unknown`\n- Updated: `unknown`\n- Alert URL: unknown\n"
        ),
        "rendered description must stay byte-identical:\n{}",
        filed_task.description
    );

    // Typed records whose prose was edited past recognition still group.
    let (_root, runtime) = fixture();
    let mut source_ids: Vec<_> = [81_u64, 82]
        .into_iter()
        .map(|num| {
            let dec = Some(TaskDecision::CodeScanningAlert(typed_evidence(num, num)));
            add_code_scanning_task(
                &runtime,
                format!("Typed alert {num}"),
                "Edited prose.",
                num,
                dec,
            )
            .id
        })
        .collect();
    source_ids.sort();
    let id_refs: Vec<_> = source_ids.iter().map(String::as_str).collect();
    assert_single_group(
        &consolidate(&runtime, false),
        "dry_run",
        &source_ids,
        json!([81, 82]),
    );
    assert_eq!(consolidate(&runtime, true)["outcome"], "applied");
    assert_task_statuses(&runtime, &id_refs, TaskStatus::Rejected);

    // A creation entry carrying a different decision is mismatched: the
    // valid legacy markdown in its description must not be consulted.
    let (_root, runtime) = fixture();
    for num in [81_u64, 82] {
        let held = Some(TaskDecision::DrainApprovalHeld {
            classification: "fixture".into(),
        });
        add_code_scanning_task(
            &runtime,
            format!("Bad {num}"),
            default_legacy_desc(num, "rust"),
            num,
            held,
        );
    }
    let refused = consolidate(&runtime, false);
    assert!(
        refused["group_count"] == 0 && refused["scanned_source_tasks"] == 0,
        "{refused}"
    );
    let skipped = refused["skipped"].as_array().unwrap();
    let reasons: Vec<_> = skipped
        .iter()
        .map(|item| item["reason"].as_str().unwrap())
        .collect();
    assert_eq!(reasons, vec!["unparsable_evidence", "unparsable_evidence"]);
}

fn find_group_for_pair<'a>(groups: &'a [Value], pair: [&str; 2], message: &str) -> &'a Value {
    let mut expected = pair;
    expected.sort();
    groups
        .iter()
        .find(|group| {
            let mut ids = item_ids(&group["source_task_ids"]);
            ids.sort();
            ids.iter().map(String::as_str).collect::<Vec<_>>() == expected
        })
        .unwrap_or_else(|| panic!("{message} must consolidate into one group"))
}

fn mixed_legacy_and_typed_code_scanning_evidence_with_missing_guid_consolidates() {
    let (_root, runtime) = fixture();
    let add_legacy = |num, rule, name, guid, msg| {
        let desc = legacy_alert_description(num, rule, name, guid, msg);
        add_code_scanning_task(&runtime, format!("Legacy #{num}"), desc, num, None).id
    };
    let add_typed = |num, guid| {
        let dec = Some(TaskDecision::CodeScanningAlert(typed_evidence_with_guid(
            num, num, guid,
        )));
        add_code_scanning_task(
            &runtime,
            format!("Typed #{num}"),
            "Prose ignored.",
            num,
            dec,
        )
        .id
    };

    // 1. Mixed missing-GUID pair (`unknown` + ""). 2. Distinct scanner control.
    // 3. Present-GUID mixed pair. 4. Legacy-only missing-GUID pair.
    let l81 = add_legacy(
        81,
        "rust/example",
        "Unsafe input",
        "unknown",
        "Unsafe input",
    );
    let t82 = add_typed(82, "");
    let d83 = add_typed(83, "distinct-scanner");
    let l84 = add_legacy(84, "rust/example", "Unsafe input", "rust", "Unsafe input");
    let t85 = add_typed(85, "rust");
    let l86 = add_legacy(86, "rust/other", "Other issue", "unknown", "Other issue");
    let l87 = add_legacy(87, "rust/other", "Other issue", "unknown", "Other issue");

    let preview = consolidate(&runtime, false);
    assert_eq!(preview["outcome"], "dry_run", "{preview}");
    assert_eq!(preview["scanned_source_tasks"], 7);
    assert_eq!(preview["group_count"], 3, "{preview}");
    assert_eq!(
        item_ids(&preview["unchanged_single_source"]),
        vec![d83.clone()]
    );

    let groups = preview["groups"].as_array().unwrap();
    for (left, right, alerts, msg) in [
        (&l81, &t82, json!([81, 82]), "missing-guid mixed pair"),
        (&l84, &t85, json!([84, 85]), "present-guid mixed pair"),
        (&l86, &l87, json!([86, 87]), "legacy-only missing-guid pair"),
    ] {
        let pair = [left.as_str(), right.as_str()];
        assert_eq!(
            find_group_for_pair(groups, pair, msg)["alert_numbers"],
            alerts
        );
    }

    let applied = consolidate(&runtime, true);
    assert_eq!(applied["outcome"], "applied", "{applied}");
    assert_eq!(applied["group_count"], 3);
    assert_eq!(
        task::get_task(runtime.stored(), &d83).unwrap().status,
        TaskStatus::Backlog
    );
    assert_task_statuses(
        &runtime,
        &[&l81, &t82, &l84, &t85, &l86, &l87],
        TaskStatus::Rejected,
    );
}

fn held_code_alert(number: u64, rule: &str, path: &str, message: &str) -> Value {
    let mut alert = code_alert(number, rule, path, 12);
    alert["tool_version"] = json!("2.27.5");
    alert["message"] = json!(message);
    alert
}

fn drift_frictions(runtime: &Run) -> Vec<Value> {
    let response =
        orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
            runtime,
            "orbit.attention",
            json!({"kind": "friction_untriaged"}),
            None,
            None,
            ToolEntryPoint::Mcp,
            ToolSessionContext {
                effective_capabilities: [McpCapability::Operator].into(),
                ..Default::default()
            },
        )
        .unwrap()
        .value;
    response["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| {
            item["reason"]
                .as_str()
                .is_some_and(|reason| reason.contains("CodeQL bundle drift"))
        })
        .cloned()
        .collect()
}

fn task_ids_tagged(runtime: &Run, tag: &str) -> Vec<String> {
    let mut ids = task::list_tasks(runtime.stored())
        .unwrap()
        .into_iter()
        .filter(|task| task.tags.iter().any(|candidate| candidate == tag))
        .map(|task| task.id.to_string())
        .collect::<Vec<_>>();
    ids.sort();
    ids
}

fn assert_single_drift(runtime: &Run, expected: &[&str]) {
    let drift = drift_frictions(runtime);
    assert_eq!(drift.len(), 1, "{drift:?}");
    let reason = drift[0]["reason"].as_str().unwrap();
    for needle in expected {
        assert!(reason.contains(needle), "drift missing {needle}: {reason}");
    }
}

fn assert_one_prereq(report: &Value, expected_count: usize, installed: Option<&str>) -> Value {
    assert_eq!(report["filed_count"], expected_count, "{report}");
    let prereqs = report["codeql_bundle_prerequisites"].as_array().unwrap();
    assert_eq!(
        prereqs.len(),
        1,
        "one prerequisite per host and version: {report}"
    );
    assert_eq!(prereqs[0]["installed_version"], json!(installed));
    prereqs[0].clone()
}

/// ORB-26147: hosted CodeQL 2.27.5 raised `rust/unsafe-deserialization`,
/// which the host's 2.27.1 bundle does not offer; the sweep filed a drainable
/// repair that could only block `validation_unavailable`.
fn code_scanning_rule_missing_from_installed_bundle_waits_on_one_prerequisite() {
    let (_root, runtime) = fixture();
    let rule = "rust/unsafe-deserialization";
    let (pa, pb) = ("crates/a/src/lib.rs", "crates/b/src/lib.rs");
    let snapshot = code_alerts_snapshot(vec![
        code_alert(484, DEFAULT_CODEQL_RULE, pa, 12),
        held_code_alert(505, rule, pa, "Deserializes untrusted data"),
        held_code_alert(506, rule, pb, "Deserializes request bodies"),
    ]);
    let first = file(&runtime, snapshot.clone());
    let prereq_entry = assert_one_prereq(&first, 3, Some("2.27.1"));
    assert_eq!(prereq_entry["created"], true);
    assert_eq!(prereq_entry["hosted_version"], "2.27.5");
    let prereq_id = prereq_entry["task_id"].as_str().unwrap().to_string();
    let prereq = task::get_task(runtime.stored(), &prereq_id).unwrap();
    assert_eq!(prereq.status, TaskStatus::Proposed);
    assert!(
        prereq.title.contains("CodeQL bundle 2.27.5"),
        "{}",
        prereq.title
    );

    for entry in first["filed"].as_array().unwrap() {
        let task = task::get_task(runtime.stored(), entry["task_id"].as_str().unwrap()).unwrap();
        if entry["rule_id"] == rule {
            assert_eq!(entry["held_by"], prereq_id.as_str(), "{entry}");
            assert_eq!(
                task.dependencies(),
                vec![prereq_id.clone()],
                "held repair waits on prereq"
            );
        } else {
            // The rule the bundle offers files exactly as before.
            assert!(
                entry.get("held_by").is_none() && entry.get("held_for_codeql_bundle").is_none()
            );
            assert!(task.dependencies().is_empty());
            assert!(
                !task
                    .description
                    .contains("Waiting on the local CodeQL bundle")
            );
            assert_eq!(task.status, TaskStatus::Backlog);
        }
    }

    assert_single_drift(
        &runtime,
        &["2.27.5", "2.27.1", prereq_entry["host"].as_str().unwrap()],
    );

    // A second sweep over the same alerts files nothing new.
    let tasks_before = task::list_tasks(runtime.stored()).unwrap().len();
    let second = file(&runtime, snapshot);
    assert_eq!(second["filed_count"], 0, "{second}");
    assert_eq!(second["codeql_bundle_prerequisites"], json!([]), "{second}");
    assert_eq!(
        task::list_tasks(runtime.stored()).unwrap().len(),
        tasks_before
    );
    assert_eq!(drift_frictions(&runtime).len(), 1);

    // A later alert of a missing rule joins the same prerequisite.
    let newer = held_code_alert(
        507,
        "rust/another-new-query",
        "crates/c/src/lib.rs",
        "New finding",
    );
    let third = file(&runtime, code_alerts_snapshot(vec![newer]));
    assert_eq!(third["filed_count"], 1, "{third}");
    assert_eq!(third["codeql_bundle_prerequisites"][0]["created"], false);
    assert_eq!(third["filed"][0]["held_by"], prereq_id.as_str());
    assert_eq!(
        task_ids_tagged(&runtime, "codeql-bundle-prerequisite"),
        vec![prereq_id]
    );
    assert_eq!(drift_frictions(&runtime).len(), 1);
}

/// With no CodeQL CLI on the owner's validation PATH, every CodeQL repair is
/// held the way a missing rule is.
fn code_scanning_without_installed_bundle_waits_on_a_prerequisite() {
    let (root, runtime) = fixture();
    drop(runtime);
    use std::os::unix::fs::PermissionsExt as _;
    let empty = root.path().join("no-codeql");
    std::fs::create_dir_all(&empty).unwrap();
    let cli = empty.join("codeql");
    std::fs::write(&cli, "#!/bin/sh\nexit 1\n").unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
    let config = format!(
        "[workflow.validation_env]\npath = [{:?}]\n",
        empty.display().to_string()
    );
    std::fs::write(root.path().join("repo/.orbit/config.toml"), config).unwrap();
    let runtime = reopen_runtime(root.path());
    let env = runtime.base().validation_environment().env;
    let path = env
        .iter()
        .find(|(key, _)| key == "PATH")
        .unwrap()
        .1
        .as_str();
    assert_eq!(
        std::env::split_paths(path).next().as_deref(),
        Some(empty.as_path())
    );
    let output = std::process::Command::new("codeql")
        .args(["version", "--format=json"])
        .env_clear()
        .envs(env)
        .output()
        .unwrap();
    assert!(
        !output.status.success(),
        "the effective probe must use the unavailable fixture"
    );

    let alert = held_code_alert(
        484,
        DEFAULT_CODEQL_RULE,
        "crates/a/src/lib.rs",
        "Logs sensitive data",
    );
    let env_runtime =
        orbit_core::test_support::with_runtime_env(runtime.clone(), orbit_common::Env::capture());
    let first = file(&env_runtime, code_alerts_snapshot(vec![alert.clone()]));
    let prereq_entry = assert_one_prereq(&first, 1, None);
    assert_eq!(
        first["filed"][0]["held_by"],
        prereq_entry["task_id"].as_str().unwrap()
    );
    assert_single_drift(&runtime, &["none installed"]);

    let second = file(&env_runtime, code_alerts_snapshot(vec![alert]));
    assert_eq!(second["filed_count"], 0, "{second}");
    assert_eq!(drift_frictions(&runtime).len(), 1);
}

fn git(repo: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(repo)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn init_code_scanning_git_history(root: &Path) -> CodeScanningHistory {
    let repo = root.join("repo");
    git(&repo, &["init", "-b", "agent-main"]);
    git(&repo, &["config", "user.name", "Fixture"]);
    git(&repo, &["config", "user.email", "fixture@example.invalid"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    let commit = |file: &str, body: &str, msg: &str| -> String {
        std::fs::write(repo.join(file), body).unwrap();
        git(&repo, &["add", file]);
        git(&repo, &["commit", "-qm", msg]);
        git(&repo, &["rev-parse", "HEAD"])
    };
    let pre_fix_sha = commit("lib.rs", "pub fn base() {}\n", "pre-fix base");
    git(&repo, &["checkout", "-qb", "diverged"]);
    let diverged_sha = commit("diverged.rs", "pub fn other() {}\n", "diverged commit");
    git(&repo, &["checkout", "-q", "agent-main"]);
    let landed: Vec<String> = (1..=3)
        .map(|idx| {
            commit(
                &format!("fix_{idx}.rs"),
                "pub fn fix() {}\n",
                &format!("landed fix {idx}"),
            )
        })
        .collect();
    let post_fix_sha = commit("later.rs", "pub fn later() {}\n", "post-fix descendant");
    CodeScanningHistory {
        pre_fix_sha,
        landed_shas: landed.try_into().unwrap(),
        post_fix_sha,
        diverged_sha,
    }
}

fn code_alert_at(
    number: u64,
    rule: &str,
    path: &str,
    line: u64,
    git_ref: &str,
    commit_sha: &str,
) -> Value {
    let mut alert = code_alert(number, rule, path, line);
    alert["ref"] = json!(git_ref);
    alert["commit_sha"] = json!(commit_sha);
    alert["message"] = json!(format!("Finding for {rule}"));
    alert
}

fn orbit_snapshot(alerts: Vec<Value>) -> Value {
    let mut snapshot = code_alerts_snapshot(alerts);
    snapshot["repository"] = json!({"full_name": ORBIT_REPO});
    snapshot
}

fn assert_disposition_brief(task: &Task) {
    assert!(
        task.required_tools
            .iter()
            .any(|tool| tool == "orbit.task.artifact:put")
    );
    assert!(
        task.description
            .contains(CODE_SCANNING_DISPOSITIONS_ARTIFACT)
    );
}

fn disposition_entry(
    alert_number: u64,
    disposition: CodeScanningAlertDisposition,
    covering_revision: Option<&str>,
) -> CodeScanningDispositionEntry {
    CodeScanningDispositionEntry {
        alert_number,
        disposition,
        evidence: "crates/a.rs:12 — observed source and checked the local rule".into(),
        covering_revision: covering_revision.map(str::to_owned),
    }
}

fn disposition_report(dispositions: Vec<CodeScanningDispositionEntry>) -> Vec<u8> {
    serde_json::to_vec(&CodeScanningDispositionReport {
        schema_version: 1,
        dispositions,
    })
    .unwrap()
}

fn put_disposition_artifact(runtime: &Run, id: &str, content: Vec<u8>) {
    runtime
        .stored()
        .stores()
        .task_artifacts()
        .upsert_task_artifacts(
            id,
            TaskArtifactUpdateParams {
                actor: "executor".into(),
                upsert_artifacts: vec![TaskArtifact::from_bytes(
                    CODE_SCANNING_DISPOSITIONS_ARTIFACT,
                    content,
                )],
                ..Default::default()
            },
        )
        .unwrap();
}

fn remove_disposition_blob(runtime: &Run, id: &str) {
    let registry =
        TaskRegistryStore::open(&task_registry_path(&runtime.base().global_root())).unwrap();
    let bundle = registry
        .canonical_task_bundle_path(&runtime.base().workspace_id().unwrap(), id)
        .unwrap();
    let file = task::get_task_artifact_manifest(runtime.stored(), id)
        .unwrap()
        .into_iter()
        .find(|entry| entry.path == CODE_SCANNING_DISPOSITIONS_ARTIFACT)
        .unwrap();
    std::fs::remove_file(bundle.join("artifacts").join(file.blob)).unwrap();
}

fn single_disposition_bytes(
    disposition: CodeScanningAlertDisposition,
    covering_revision: Option<&str>,
) -> Vec<u8> {
    disposition_report(vec![disposition_entry(507, disposition, covering_revision)])
}

fn agent_main_alert(number: u64, rule: &str, path: &str, line: u64, commit_sha: &str) -> Value {
    code_alert_at(number, rule, path, line, AGENT_MAIN_REF, commit_sha)
}

fn settlement_note(pr_number: u64, branch: &str, merge_commit: &str) -> String {
    format!(
        "settled from pull request #{pr_number}, merged into {branch} \
         at 2026-11-27T00:33:03Z as {merge_commit} outside Orbit"
    )
}

fn external_merge_decision(pr_number: u64, merge_commit: &str) -> TaskDecision {
    TaskDecision::ExternalMergeSettled(ExternalMergeSettlementEvidence {
        pr_number,
        base_branch: "agent-main".into(),
        merge_commit: merge_commit.into(),
    })
}

fn settle_main(rt: &Run, id: &str, pr_num: u64, sha: &str, summary: &str) {
    settle_task_external_merge(rt, id, pr_num, "agent-main", sha, summary);
}

fn awaiting_after_replay<'a>(report: &'a Value, expected: usize, ctx: &str) -> &'a [Value] {
    assert_eq!(report["filed_count"], 0, "{ctx}: {report}");
    let awaiting = report["awaiting_post_fix_scan"].as_array().unwrap();
    assert_eq!(awaiting.len(), expected, "{ctx}: {report}");
    awaiting
}

fn pr_delivery(runtime: &Run, task_id: &str, landed_commit: &str, no_change: bool) {
    install_pr_delivery_run(runtime, task_id, "agent-main", landed_commit, no_change);
}

fn settle_task_external_merge(
    runtime: &Run,
    task_id: &str,
    pr_number: u64,
    branch: &str,
    merge_commit: &str,
    execution_summary: &str,
) {
    settle_done_with_event(
        runtime,
        task_id,
        execution_summary,
        EXTERNAL_MERGE_SETTLED_EVENT,
        &settlement_note(pr_number, branch, merge_commit),
        None,
    );
}

fn pre_fix_fixture() -> (tempfile::TempDir, Run, CodeScanningHistory) {
    let (root, runtime) = fixture();
    let history = init_code_scanning_git_history(root.path());
    (root, runtime, history)
}

fn pre_fix_alert_507_on(git_ref: &str, sha: &str) -> Value {
    code_alert_at(507, DEFAULT_CODEQL_RULE, "crates/a.rs", 12, git_ref, sha)
}

fn pre_fix_alert_507(commit_sha: &str) -> Value {
    pre_fix_alert_507_on(AGENT_MAIN_REF, commit_sha)
}

fn put_fixed_507_disposition(runtime: &Run, task_id: &str) {
    put_disposition_artifact(
        runtime,
        task_id,
        single_disposition_bytes(CodeScanningAlertDisposition::Fixed, None),
    );
}

fn replay_after_completion(
    setup: impl FnOnce(&Path, &Run, &str, &CodeScanningHistory),
    replay_alert: impl FnOnce(&CodeScanningHistory) -> Value,
) -> Result<Value, DispatchError> {
    let (root, runtime, history) = pre_fix_fixture();
    let first = file_orbit(&runtime, vec![pre_fix_alert_507(&history.pre_fix_sha)]);
    let owner = filed_id(&first).to_string();
    setup(&root.path().join("repo"), &runtime, &owner, &history);
    try_file(&runtime, orbit_snapshot(vec![replay_alert(&history)]), None)
}

fn assert_replay_eligible(
    label: &str,
    setup: impl FnOnce(&Path, &Run, &str, &CodeScanningHistory),
    replay_alert: impl FnOnce(&CodeScanningHistory) -> Value,
) {
    let replay = replay_after_completion(setup, replay_alert).unwrap();
    assert_eq!(
        replay["awaiting_post_fix_scan"],
        json!([]),
        "{label}: must not defer: {replay}"
    );
    assert_eq!(
        replay["filed_count"], 1,
        "{label}: must file afresh: {replay}"
    );
}

fn assert_pre_fix_replay_eligible(
    label: &str,
    setup: impl FnOnce(&Run, &str, &CodeScanningHistory),
) {
    assert_replay_eligible(
        label,
        |_repo, runtime, id, history| setup(runtime, id, history),
        |history| pre_fix_alert_507(&history.pre_fix_sha),
    );
}

fn install_pr_delivery_run(
    runtime: &Run,
    task_id: &str,
    base_branch: &str,
    landed_commit: &str,
    no_change: bool,
) {
    install_pr_delivery_run_with_evidence(
        runtime,
        task_id,
        base_branch,
        landed_commit,
        landed_commit,
        no_change,
    );
}

/// Installs a `pr_complete` run shaped as the engine persists it: the merge
/// outcome sits under `merge`, and its delivery evidence under
/// `merge.delivery_evidence`. `evidence_merge_commit` is the commit the evidence
/// records; it differs from `landed_commit` only in the mismatch case.
fn install_pr_delivery_run_with_evidence(
    runtime: &Run,
    task_id: &str,
    base_branch: &str,
    landed_commit: &str,
    evidence_merge_commit: &str,
    no_change: bool,
) {
    let resources = runtime.base().paths().global_dir.join("resources");
    for sub in ["activities", "jobs"] {
        std::fs::create_dir_all(resources.join(sub)).unwrap();
    }
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    for act in ["git_commit", "pr_complete"] {
        let rel = format!("activities/{act}.yaml");
        std::fs::copy(manifest_dir.join("assets").join(&rel), resources.join(rel)).unwrap();
    }
    std::fs::write(
        resources.join("jobs/fixture_delivery.yaml"),
        "schemaVersion: 2\nkind: Job\nmetadata:\n  name: fixture_delivery\nspec:\n  \
         state: enabled\n  task_delivery: {}\n  steps:\n    - id: commit\n      \
         target: activity:git_commit\n    - id: complete_pr\n      target: activity:pr_complete\n",
    )
    .unwrap();
    let args = Some(json!({"task_ids": [task_id]}));
    let mut run = EngineHost::new(runtime)
        .insert_job_run("fixture_delivery", 1, chrono::Utc::now(), args, None)
        .unwrap();
    run.state = JobRunState::Success;
    let ws = runtime.base().workspace_id().unwrap();
    runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .write(|tx| tx.job_run().put(&ws, &run, None))
        .unwrap();
    let commit_output = if no_change {
        json!({
            "phase": "commit", "decision": "verified_no_diff",
            "committed": false, "job_run_id": run.run_id, "task_id": task_id,
        })
    } else {
        json!({
            "phase": "commit", "decision": "performed", "committed": true,
            "commit_sha": landed_commit, "base_sha": "a".repeat(40),
            "job_run_id": run.run_id, "task_id": task_id,
        })
    };
    let complete = json!({
        "phase": "complete",
        "merge": {
            "merged": true, "pr_number": "11490", "landed_commit": landed_commit,
            "delivery_evidence": {
                "pr_number": "11490", "merged_at": "2026-11-27T21:00:00Z",
                "head_ref": "orbit/fixture-repair", "base_ref": base_branch,
                "head_sha": "b".repeat(40), "merge_commit": evidence_merge_commit,
            },
        },
    });
    let mut state = PipelineState::new(run.run_id.clone(), run.job_id.clone(), json!({}));
    for (idx, step, out) in [(0, "commit", commit_output), (1, "complete_pr", complete)] {
        state.record_step(idx, JobRunState::Success, Some(out.clone()), None);
        state.record_pipeline_output(step, out);
    }
    orbit_core::app::run::write_run_state(runtime.stored(), &run.run_id, &state).unwrap();
}

fn settle_507(rt: &Run, id: &str, ev: &str, note: &str, dec: Option<TaskDecision>) {
    settle_done_with_event(rt, id, FIXED_507_SUMMARY, ev, note, dec);
}

fn replay_branch_or_sha(label: &str, pr: u64, branch: &str, rref: &str, mode: usize) {
    let settle = |_repo: &Path, rt: &Run, id: &str, his: &CodeScanningHistory| {
        settle_task_external_merge(rt, id, pr, branch, &his.landed_shas[0], FIXED_507_SUMMARY);
    };
    assert_replay_eligible(label, settle, |his| {
        pre_fix_alert_507_on(
            rref,
            [&his.pre_fix_sha, &his.diverged_sha, "not-a-full-sha"][mode],
        )
    });
}

/// ORB-29223: Replay of the 18 pre-fix alert instances across 3 landed repairs
/// files no duplicate tasks and reports every alert as awaiting a post-fix scan.
/// Also verifies run-delivery (`pr_complete`) and `landing_completed` evidence.
fn assert_awaiting_fixed(entry: &Value, number: u64, pre: &str, covering: &str, landed: &str) {
    assert_eq!(entry["family"], "code_scanning");
    assert_eq!(entry["alert_number"], number);
    assert_eq!(entry["repository"], ORBIT_REPO);
    assert_eq!(entry["ref"], AGENT_MAIN_REF);
    assert_eq!(entry["analyzed_sha"], pre);
    assert_eq!(entry["covering_task_id"], covering);
    assert_eq!(entry["landed_sha"], landed);
    assert_eq!(entry["disposition"], "fixed");
    assert_eq!(entry["status"], "awaiting_post_fix_scan");
}

fn complete_with_landing_history(runtime: &Run, task_id: &str, candidate: &str) {
    let note = json!({
        "reconciled": "local_target_contains_candidate",
        "landing_ref": AGENT_MAIN_REF,
        "candidate": candidate,
    });
    apply_update(
        runtime,
        task_id,
        TaskAutomationUpdate {
            status: Some(TaskStatus::Done),
            execution_summary: Some("The source check and its evidence are attached.".into()),
            status_note: Some("completed".into()),
            append_history: vec![TaskHistoryEntry {
                actor: None,
                at: chrono::Utc::now(),
                by: "system".into(),
                event: "landing_completed".into(),
                note: Some(note.to_string()),
                from_status: None,
                to_status: None,
                operation_id: None,
                decision: None,
                surface: None,
                caller: None,
            }],
            ..Default::default()
        },
    );
}

fn pre_fix_code_scanning_replay_defers_all_18_alerts_until_post_fix_scan() {
    let (_root, runtime, history) = pre_fix_fixture();
    let pre = &history.pre_fix_sha;
    let mut all_18 = Vec::new();
    let mut add = |num, rule, path: &str, line| {
        all_18.push(agent_main_alert(num, rule, path, line, pre));
    };
    let (tp, fp, lp) = (
        "crates/orbit-types/src/task.rs",
        "crates/orbit-store/src/file",
        "crates/orbit-common/src/lock",
    );
    for (idx, num) in (507_u64..=508).enumerate() {
        add(num, DEFAULT_CODEQL_RULE, tp, 417 + idx as u64 * 17);
    }
    for (idx, num) in (509_u64..=516).enumerate() {
        let p2 = format!("{fp}_{}.rs", idx / 3);
        add(num, "rust/path-injection", &p2, 70 + idx as u64 * 10);
    }
    for (idx, num) in (517_u64..=524).enumerate() {
        let p3 = format!("{lp}_{}.rs", idx / 2);
        add(num, "rust/example", &p3, 210 + idx as u64 * 12);
    }

    let initial = file_orbit(&runtime, all_18.clone());
    assert_eq!(initial["filed_count"], 3, "{initial}");
    let task_ids = item_ids(&initial["filed"]);

    // Settle the three grouped tasks with the three real summary disposition formats.
    let s1 = "## Alert dispositions\n\n\
              - #507 (line 417): fixed (source side). Hosted alert NOT closed.\n\
              - #508 (line 434): fixed (source side). Same caveat.\n\
              - Not already-covered and not not-reproducible-in-source.";
    let s2 = (509..=516)
        .map(|num| format!("- Alert #{num} (`bundle.rs:{num}`, `read`): `fixed` — validated path."))
        .collect::<Vec<_>>()
        .join("\n");
    let sum2 = format!(
        "Outcome: success\n\nPer-alert disposition (source-side coverage; hosted alerts remain open):\n{s2}\n\nValidation:\n- passed"
    );
    let s3 = (517..=524)
        .map(|num| {
            format!(
                "- Alert `#{num}` (`crates/orbit-common/src/lock.rs:{num}`): `fixed` (source-side)."
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let sum3 = format!("Outcome: success\n\nPer-alert disposition (requires hosted rescan):\n{s3}");
    let [sha0, sha1, sha2] = &history.landed_shas;
    settle_main(&runtime, &task_ids[0], 11408, sha0, s1);
    settle_main(&runtime, &task_ids[1], 11410, sha1, &sum2);
    settle_main(&runtime, &task_ids[2], 11411, sha2, &sum3);

    // Seed an archived duplicate carrying the same exact tags (like ORB-29173).
    let tags = task::get_task(runtime.stored(), &task_ids[0]).unwrap().tags;
    let archived = add_backlog_task(&runtime, "Archived duplicate", tags);
    apply_update(
        &runtime,
        &archived.id,
        TaskAutomationUpdate {
            status: Some(TaskStatus::Archived),
            status_note: Some("duplicate archived".into()),
            ..Default::default()
        },
    );

    let replay = file_orbit(&runtime, all_18);
    assert_eq!(replay["filed"], json!([]));
    assert_eq!(replay["skipped_existing"], json!([]));
    assert_eq!(replay["clusters"], 18, "{replay}");
    let awaiting = awaiting_after_replay(&replay, 18, "all 18 pre-fix alerts");
    for (idx, number) in (507_u64..=524).enumerate() {
        let oi = match number {
            507..=508 => 0,
            509..=516 => 1,
            _ => 2,
        };
        let (cov, sha) = (&task_ids[oi], &history.landed_shas[oi]);
        assert_awaiting_fixed(&awaiting[idx], number, pre, cov, sha);
    }

    // Verify single-alert typed tasks also defer under pr_complete run delivery
    // and landing_completed history notes.
    let single_alerts = vec![
        agent_main_alert(601, DEFAULT_CODEQL_RULE, "crates/a.rs", 10, pre),
        agent_main_alert(602, "rust/path-injection", "crates/b.rs", 20, pre),
    ];
    let single_filed = file_orbit(&runtime, single_alerts.clone());
    assert_eq!(single_filed["filed_count"], 2, "{single_filed}");
    let single_a = single_filed["filed"][0]["task_id"].as_str().unwrap();
    let single_b = single_filed["filed"][1]["task_id"].as_str().unwrap();
    assert_disposition_brief(&task::get_task(runtime.stored(), single_b).unwrap());

    let sum_a = "## Per-alert disposition\n- #601: `fixed`";
    mark_done(&runtime, single_a, sum_a, "completed");
    pr_delivery(&runtime, single_a, &history.landed_shas[0], false);

    let sha1 = &history.landed_shas[1];
    let cov = disposition_entry(
        602,
        CodeScanningAlertDisposition::AlreadyCovered,
        Some(sha1),
    );
    put_disposition_artifact(&runtime, single_b, disposition_report(vec![cov]));
    complete_with_landing_history(&runtime, single_b, sha1);

    let single_replay = file_orbit(&runtime, single_alerts);
    let single_awaiting = awaiting_after_replay(&single_replay, 2, "single typed replay");
    assert_eq!(single_awaiting[0]["covering_task_id"], single_a);
    assert_eq!(single_awaiting[1]["covering_task_id"], single_b);
    assert_eq!(single_awaiting[1]["disposition"], "already-covered");
}

/// A later scan containing the landed fix (either at landed_sha or a descendant)
/// and any new alert on the pre-fix scan are eligible for remediation.
fn post_fix_code_scanning_scan_and_new_alerts_remain_eligible() {
    let (_root, runtime, history) = pre_fix_fixture();
    let pre = &history.pre_fix_sha;
    let b508 = agent_main_alert(508, DEFAULT_CODEQL_RULE, "crates/b.rs", 24, pre);
    let initial = file_orbit(&runtime, vec![pre_fix_alert_507(pre), b508]);
    assert_eq!(initial["filed_count"], 1, "{initial}");
    let owner = filed_id(&initial).to_string();
    let sum = "## Per-alert disposition\n- #507: `fixed`\n- #508: `fixed`";
    settle_main(&runtime, &owner, 11408, &history.landed_shas[0], sum);

    // 1. Scan at landed_sha (#507) and descendant (#508): both are re-filed!
    let post = &history.post_fix_sha;
    let post_b508 = agent_main_alert(508, DEFAULT_CODEQL_RULE, "crates/b.rs", 24, post);
    let s0 = &history.landed_shas[0];
    let post_fix = file_orbit(&runtime, vec![pre_fix_alert_507(s0), post_b508]);
    assert_eq!(post_fix["filed_count"], 1, "{post_fix}");
    assert_eq!(post_fix["awaiting_post_fix_scan"], json!([]));
    assert_eq!(post_fix["filed"][0]["alert_numbers"], json!([507, 508]));

    // 2. New alert #599 on pre_fix_sha is filed while #507 on pre_fix_sha is
    // deferred under `done_owner` (and #599 is not told open work covers #507).
    let (_root, runtime, history) = pre_fix_fixture();
    let pre = &history.pre_fix_sha;
    let first = file_orbit(&runtime, vec![pre_fix_alert_507(pre)]);
    let landed0 = &history.landed_shas[0];
    settle_main(
        &runtime,
        filed_id(&first),
        11408,
        landed0,
        FIXED_507_SUMMARY,
    );
    let c599 = agent_main_alert(599, DEFAULT_CODEQL_RULE, "crates/c.rs", 99, pre);
    let mixed = file_orbit(&runtime, vec![pre_fix_alert_507(pre), c599]);
    assert_eq!(mixed["filed_count"], 1, "{mixed}");
    assert_eq!(mixed["filed"][0]["alert_numbers"], json!([599]));
    assert_eq!(mixed["awaiting_post_fix_scan"].as_array().unwrap().len(), 1);
    assert_eq!(mixed["awaiting_post_fix_scan"][0]["alert_number"], 507);
    assert_eq!(mixed["filed"][0]["delta_covered_by"], json!([]));

    // 3. Offline attribution resolves typed ExternalMergeSettled decisions
    // (including revoked verified-head display notes and opaque notes) as well
    // as historical verified-head and owner-decision notes without a decision.
    let head = "1234567890abcdef1234567890abcdef12345678";
    let ev = EXTERNAL_MERGE_SETTLED_EVENT;
    for (case, pr, verified_head, with_dec) in [
        ("typed verified-head settlement", 11420_u64, true, true),
        ("legacy verified-head note", 11421, true, false),
        ("legacy owner-decision note", 11422, false, false),
    ] {
        let (_root, runtime, history) = pre_fix_fixture();
        let landed = &history.landed_shas[0];
        let pre = &history.pre_fix_sha;
        let first = file_orbit(&runtime, vec![pre_fix_alert_507(pre)]);
        let note = if verified_head {
            let base = settlement_note(pr, "agent-main", landed);
            format!("{base}; verified accepted candidate plus base merges at head {head}")
        } else {
            format!(
                "settled from pull request #{pr}, merged into agent-main as {landed} by owner decision"
            )
        };
        let dec = with_dec.then(|| external_merge_decision(pr, landed));
        settle_507(&runtime, filed_id(&first), ev, &note, dec);
        let replay = file_orbit(&runtime, vec![pre_fix_alert_507(pre)]);
        let awaiting = awaiting_after_replay(&replay, 1, case);
        assert_eq!(
            awaiting[0]["landed_sha"],
            landed.as_str(),
            "{case}: {replay}"
        );
    }
}

/// Unmatched branches/refs, missing/non-fix/contradictory delivery evidence,
/// missing/refused dispositions, and diverged SHAs remain eligible.
fn unmatched_branch_or_missing_and_contradictory_evidence_remain_eligible() {
    type Disp = CodeScanningAlertDisposition;
    let ev = EXTERNAL_MERGE_SETTLED_EVENT;

    // 1–3, 7–8. Unmatched alert ref / target branch / non-branch ref / diverged or non-full SHA.
    replay_branch_or_sha("unmatched alert ref", 1, "agent-main", "refs/heads/main", 0);
    replay_branch_or_sha("unmatched target branch", 2, "main", AGENT_MAIN_REF, 0);
    replay_branch_or_sha(
        "non-branch alert ref",
        3,
        "agent-main",
        "refs/pull/42/merge",
        0,
    );
    replay_branch_or_sha("diverged analysis sha", 7, "agent-main", AGENT_MAIN_REF, 1);
    replay_branch_or_sha("non-full analysis sha", 8, "agent-main", AGENT_MAIN_REF, 2);

    // 4. Missing delivery evidence (plain `Done` transition without landing proof).
    assert_pre_fix_replay_eligible("missing delivery evidence", |rt, id, _his| {
        mark_done(rt, id, FIXED_507_SUMMARY, "manually closed");
    });
    // 5. VerifiedNoDiff delivery (no fix commit landed by this task).
    assert_pre_fix_replay_eligible("verified no diff", |rt, id, his| {
        mark_done(rt, id, FIXED_507_SUMMARY, "no diff");
        pr_delivery(rt, id, &his.landed_shas[0], true);
    });
    // 6. Contradictory delivery evidence (run delivery vs external_merge_settled disagree).
    assert_pre_fix_replay_eligible("contradictory run vs external merge", |rt, id, his| {
        put_fixed_507_disposition(rt, id);
        settle_main(rt, id, 6, &his.landed_shas[0], FIXED_507_SUMMARY);
        pr_delivery(rt, id, &his.landed_shas[1], false);
    });
    // 6b. Real-shaped pr_complete run whose `merge.delivery_evidence` records another commit.
    assert_pre_fix_replay_eligible(
        "mismatched delivery_evidence merge_commit",
        |rt, id, his| {
            mark_done(rt, id, FIXED_507_SUMMARY, "completed");
            let (s0, s1) = (&his.landed_shas[0], &his.landed_shas[1]);
            install_pr_delivery_run_with_evidence(rt, id, "agent-main", s0, s1, false);
        },
    );
    // 6c. Contradictory typed ExternalMergeSettled vs run delivery also refuses attribution.
    assert_pre_fix_replay_eligible(
        "contradictory typed external merge vs run",
        |rt, id, his| {
            put_fixed_507_disposition(rt, id);
            let note = settlement_note(66, "agent-main", &his.landed_shas[0]);
            let dec = Some(external_merge_decision(66, &his.landed_shas[0]));
            settle_507(rt, id, ev, &note, dec);
            pr_delivery(rt, id, &his.landed_shas[1], false);
        },
    );

    // 6d. Abbreviated SHA, malformed suffix, malformed/unrelated typed decision
    // (never falling through to a valid note), and unrelated event grant no evidence.
    let kinds = [
        "abbreviated_sha",
        "malformed_suffix",
        "malformed_typed_decision",
        "unrelated_typed_decision",
        "unrelated_event",
    ];
    for (kind, case) in kinds.into_iter().enumerate() {
        assert_pre_fix_replay_eligible(case, |rt, id, his| {
            let full = &his.landed_shas[0];
            let short = &full[..12];
            let note = settlement_note(67, "agent-main", if kind == 0 { short } else { full });
            let held = TaskDecision::DrainApprovalHeld {
                classification: "other".into(),
            };
            let (event, note, dec) = match kind {
                0 => (ev, note, None),
                1 => (ev, format!("{note}; unexpected suffix"), None),
                2 => (ev, note, Some(external_merge_decision(67, short))),
                3 => (ev, note, Some(held)),
                _ => ("status_changed", note, None),
            };
            settle_507(rt, id, event, &note, dec);
        });
    }

    // 9. Present reports decide even when the legacy summary would defer.
    let fixed = disposition_entry(507, Disp::Fixed, None);
    let encoded_fixed = disposition_report(vec![fixed.clone()]);
    let mut unclear = fixed.clone();
    unclear.evidence = " ".into();
    let future =
        serde_json::to_vec(&json!({"schema_version": 2, "dispositions": [fixed]})).unwrap();
    let bad_disp = br#"{"schema_version":1,"dispositions":
        [{"alert_number":507,"disposition":"unknown","evidence":"fixture"}]}"#;
    let reports = [
        single_disposition_bytes(Disp::NotReproducibleInSource, None),
        disposition_report(vec![fixed.clone(), fixed.clone()]),
        disposition_report(vec![
            fixed.clone(),
            disposition_entry(599, Disp::Fixed, None),
        ]),
        disposition_report(vec![fixed, disposition_entry(0, Disp::Fixed, None)]),
        single_disposition_bytes(Disp::AlreadyCovered, None),
        disposition_report(vec![unclear]),
        disposition_report(vec![]),
        future,
        bad_disp.to_vec(),
        b"truncated JSON".to_vec(),
        vec![0xff],
    ];
    let land = |rt: &Run, id: &str, his: &CodeScanningHistory| {
        settle_main(rt, id, 9, &his.landed_shas[0], FIXED_507_SUMMARY);
    };
    for (idx, report) in reports.into_iter().enumerate() {
        assert_pre_fix_replay_eligible(&format!("disposition report #{idx}"), |rt, id, his| {
            put_disposition_artifact(rt, id, report);
            land(rt, id, his);
        });
    }
    // An unreadable disposition cannot establish a completed repair, so the
    // alert remains eligible after the metadata-only coverage scan.
    let missing_blob = replay_after_completion(
        |_repo, rt, id, his| {
            put_disposition_artifact(rt, id, encoded_fixed);
            land(rt, id, his);
            remove_disposition_blob(rt, id);
        },
        |his| pre_fix_alert_507(&his.pre_fix_sha),
    )
    .expect("missing disposition payload must not abort the covering scan");
    assert_eq!(missing_blob["outcome"], "open_alerts", "{missing_blob}");
    assert_eq!(missing_blob["filed_count"], 1, "{missing_blob}");
    assert_eq!(missing_blob["filed"][0]["alert_numbers"], json!([507]));
    assert_eq!(missing_blob["awaiting_post_fix_scan"], json!([]));
    for use_div in [true, false] {
        assert_pre_fix_replay_eligible(&format!("already-covered div={use_div}"), |rt, id, his| {
            let rev = if use_div {
                &his.diverged_sha
            } else {
                &his.pre_fix_sha.to_ascii_uppercase()
            };
            let bytes = single_disposition_bytes(Disp::AlreadyCovered, Some(rev));
            put_disposition_artifact(rt, id, bytes);
            land(rt, id, his);
        });
    }

    // 10. Missing per-alert disposition for #507 does not defer.
    assert_pre_fix_replay_eligible("missing per-alert disposition", |rt, id, his| {
        let msg = "Outcome: success\nNo per-alert disposition recorded.";
        let s0 = &his.landed_shas[0];
        settle_main(rt, id, 10, s0, msg);
    });

    // 11. Contradictory repository on run delivery (origin remote is another GitHub repo).
    assert_replay_eligible(
        "contradictory origin remote",
        |repo, rt, owner, his| {
            let url = "https://github.com/acme/other.git";
            git(repo, &["remote", "add", "origin", url]);
            mark_done(rt, owner, FIXED_507_SUMMARY, "completed");
            pr_delivery(rt, owner, &his.landed_shas[0], false);
        },
        |his| pre_fix_alert_507(&his.pre_fix_sha),
    );
}

/// File `snapshot` as one group in a scratch workspace and copy that task
/// into `runtime` in `shape`: the same rendered fields, with or without the
/// typed creation decision.
fn group_task_in_shape(runtime: &Run, snapshot: Value, shape: GroupShape) -> String {
    let (_scratch_root, scratch) = fixture();
    let task = file_one_task(&scratch, snapshot);
    let decision = created_decision(&scratch, &task.id);
    let Some(TaskDecision::CodeScanningGroup(group)) = &decision else {
        panic!("a group task must carry its typed identity, got {decision:?}");
    };
    assert_eq!(group.alerts.len(), code_tag_count(&task));
    let creation_decision = matches!(shape, GroupShape::TypedDecision)
        .then_some(decision)
        .flatten();
    task::add_task(
        runtime,
        TaskAddParams {
            title: task.title,
            description: task.description,
            acceptance_criteria: task.acceptance_criteria,
            tags: task.tags,
            complexity: TaskComplexity::Unassessed,
            status: Some(TaskStatus::Backlog),
            system_created: true,
            creation_decision,
            ..Default::default()
        },
    )
    .unwrap()
    .id
}

/// A group task records repository, ref, cause and alerts as a typed creation
/// decision, renders the same description as before, and both that shape and
/// the older description-only shape give the same rejected-owner suppression
/// and post-fix-scan deferral.
fn grouped_code_scanning_identity_reads_typed_decision_or_legacy_description() {
    type Disp = CodeScanningAlertDisposition;
    let (_root, runtime) = fixture();
    let (pa, pb) = ("crates/a/src/lib.rs", "crates/b/src/lib.rs");
    let pair = |p1, p2| {
        let alerts = vec![
            code_alert(484, DEFAULT_CODEQL_RULE, p1, 12),
            code_alert(485, DEFAULT_CODEQL_RULE, p2, 12),
        ];
        code_alerts_snapshot(alerts)
    };
    let filed_task = file_one_task(&runtime, pair(pa, pb));
    let decision = created_decision(&runtime, &filed_task.id);
    let Some(TaskDecision::CodeScanningGroup(group)) = &decision else {
        panic!("group task must carry typed identity, got {decision:?}");
    };
    assert_eq!(group.repository, "acme/orbit");
    assert_eq!(group.git_ref, "refs/heads/main");
    assert!(!group.cause_key.is_empty());
    let group_tag = format!("code-scanning-group:{}", group.cause_key);
    assert!(filed_task.tags.contains(&group_tag));
    let numbers: Vec<u64> = group.alerts.iter().map(|alert| alert.number).collect();
    assert_eq!(numbers, vec![484, 485]);
    assert_eq!(group.alerts[1].path, pb);
    assert_eq!(group.alerts[1].start_line, Some(12));
    assert_disposition_brief(&filed_task);
    let desc = &filed_task.description;
    for rendered in [
        "## Shared cause\n\n- Repository: `acme/orbit`\n- Rule: `rust/cleartext-logging` (Cleartext logging)\n- Highest open security severity: `high`\n- Tool: `CodeQL` (version `2`, guid `codeql`)\n- Ref: `refs/heads/main`\n- Message: Logs sensitive data\n",
        "\n## Per-alert evidence ledger\n\n- **Alert `#484`** — location `crates/a/src/lib.rs` line 12; security severity `high`; analyzed commit `fixture`; created `unknown`; updated `unknown`; alert URL: unknown\n- **Alert `#485`** — location `crates/b/src/lib.rs` line 12;",
    ] {
        assert!(desc.contains(rendered), "desc changed:\n{desc}");
    }

    for shape in [GroupShape::DescriptionOnly, GroupShape::TypedDecision] {
        // Rejected-owner suppression binds each alert to its own location.
        let (_root, runtime) = fixture();
        let original = pair(pa, pb);
        let owner = group_task_in_shape(&runtime, original.clone(), shape);
        reject_with(&runtime, &owner, "false positive", None);
        let suppressed = file(&runtime, original);
        assert_eq!(suppressed["filed_count"], 0, "{shape:?}: {suppressed}");
        assert_rejected_owner(&suppressed, 484, &owner);
        assert_rejected_owner(&suppressed, 485, &owner);
        let refiled = file(&runtime, pair(pb, pb));
        assert_eq!(refiled["filed_count"], 1, "{shape:?}: {refiled}");
        assert_eq!(refiled["filed"][0]["alert_numbers"], json!([484]));
        assert_rejected_owner(&refiled, 485, &owner);

        // Post-fix-scan deferral reads the same repository, ref and alerts.
        let (_root, runtime, history) = pre_fix_fixture();
        let pre = &history.pre_fix_sha;
        let alerts = vec![
            agent_main_alert(507, DEFAULT_CODEQL_RULE, "crates/a.rs", 417, pre),
            agent_main_alert(508, DEFAULT_CODEQL_RULE, "crates/a.rs", 434, pre),
        ];
        let owner = group_task_in_shape(&runtime, orbit_snapshot(alerts.clone()), shape);
        let [s0, s1, _] = &history.landed_shas;
        let summary = match shape {
            GroupShape::DescriptionOnly => {
                "Per-alert disposition:\n- Alert `#507`: `fixed`.\n- Alert `#508`: `fixed`."
            }
            GroupShape::TypedDecision => {
                let d507 = disposition_entry(507, Disp::Fixed, None);
                let d508 = disposition_entry(508, Disp::AlreadyCovered, Some(s0));
                put_disposition_artifact(&runtime, &owner, disposition_report(vec![d507, d508]));
                "See the attached source disposition evidence."
            }
        };
        settle_main(&runtime, &owner, 11408, s1, summary);
        let replay = file_orbit(&runtime, alerts);
        let awaiting = awaiting_after_replay(&replay, 2, &format!("{shape:?}"));
        assert_eq!(awaiting[0]["disposition"], "fixed");
        let second = if matches!(shape, GroupShape::DescriptionOnly) {
            "fixed"
        } else {
            "already-covered"
        };
        assert_eq!(awaiting[1]["disposition"], second);
        for (entry, number) in awaiting.iter().zip([507, 508]) {
            assert_eq!(entry["alert_number"], number);
            assert_eq!(entry["covering_task_id"], owner.as_str());
            assert_eq!(entry["repository"], ORBIT_REPO);
            assert_eq!(entry["ref"], AGENT_MAIN_REF);
        }
    }
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    consolidation_retires_every_duplicate_alert_owner_once_scenarios,
    consolidation_retires_every_duplicate_alert_owner_once,
    filing_applies_the_fixed_floor_and_reports_its_source,
    input_overrides_the_floor_for_one_filing_and_secrets_ignore_it,
    mixed_legacy_and_typed_code_scanning_evidence_with_missing_guid_consolidates,
    rejected_code_scanning_owner_suppresses_refiling_until_the_alert_changes,
    rejected_owner_distinguishes_punctuation_only_path_and_rule_changes,
    rejected_grouped_owner_refills_alert_moved_onto_a_sibling_location,
    grouped_code_scanning_identity_reads_typed_decision_or_legacy_description,
    rejection_naming_a_covering_task_does_not_suppress_code_scanning_refiling,
    rejected_source_uses_supersedes_before_legacy_consolidation_comments,
    typed_code_scanning_evidence_consolidates_despite_edited_prose,
    sweep_tasks_seed_file_selectors_from_alert_locations,
    sweep_tasks_drop_missing_and_git_orbit_paths,
    code_scanning_rule_missing_from_installed_bundle_waits_on_one_prerequisite,
    code_scanning_without_installed_bundle_waits_on_a_prerequisite,
    pre_fix_code_scanning_replay_defers_all_18_alerts_until_post_fix_scan,
    post_fix_code_scanning_scan_and_new_alerts_remain_eligible,
    unmatched_branch_or_missing_and_contradictory_evidence_remain_eligible
);
