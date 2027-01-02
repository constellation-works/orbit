//! End-to-end tests for `orbit doctor artifact-blobs` strictly against
//! disposable temporary fixture task stores (never mutating live stores).

use assert_cmd::cargo::cargo_bin_cmd;
use orbit_common::security::release::sha256_hex;
use orbit_common::test_env;
use orbit_types::task::ArtifactManifestV2;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::{TempDir, tempdir};

struct Fixture {
    temp: TempDir,
    home: PathBuf,
    work: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempdir().expect("tempdir");
        let home = temp.path().join("home");
        let work = temp.path().join("work");
        fs::create_dir_all(&home).expect("create home");
        crate::git_repo::init(&work);
        let fixture = Self { temp, home, work };
        // A machine without an identity refuses its first task ID.
        fixture
            .orbit_operator()
            .args([
                "init",
                "--non-interactive",
                "--skip-host-prerequisites",
                "--machine-name",
                "blob-repair-host",
                "--task-prefix",
                "BLB",
            ])
            .assert()
            .success();
        fixture
            .orbit_operator()
            .args(["workspace", "init", "--name", "blob-repair-fixture"])
            .assert()
            .success();
        fixture
    }

    fn orbit(&self) -> assert_cmd::Command {
        let mut command = cargo_bin_cmd!("orbit");
        test_env::clear_inherited_authority(|name| {
            command.env_remove(name);
        });
        command
            .current_dir(&self.work)
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .env_remove("ORBIT_FORMAT")
            .env("RUST_LOG", "off");
        command.timeout(std::time::Duration::from_secs(30));
        command
    }

    fn orbit_operator(&self) -> assert_cmd::Command {
        let mut command = self.orbit();
        command.env("ORBIT_OPERATOR", "1");
        command
    }

    fn add_task_with_artifacts(&self, title: &str, artifacts: &[(&str, &[u8])]) -> String {
        let out = self
            .orbit_operator()
            .args([
                "task",
                "add",
                "--title",
                title,
                "--complexity",
                "low",
                "--type",
                "chore",
                "--tag",
                "no-diff-expected",
                "--json",
            ])
            .output()
            .expect("orbit task add");
        assert!(
            out.status.success(),
            "task add failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let doc: Value = serde_json::from_slice(&out.stdout).expect("parse task add json");
        let task_id = doc["id"].as_str().expect("task id").to_string();

        let staging = self.work.join(".orbit/tmp/fixture-artifacts");
        fs::create_dir_all(&staging).expect("create staging dir");
        for (index, (artifact_path, bytes)) in artifacts.iter().enumerate() {
            let source = staging.join(format!("upload-{index}.bin"));
            fs::write(&source, bytes).expect("write staging artifact");
            let put = self
                .orbit_operator()
                .args([
                    "task",
                    "artifact",
                    "put",
                    &task_id,
                    &source.display().to_string(),
                    "--path",
                    artifact_path,
                ])
                .output()
                .expect("orbit task artifact put");
            assert!(
                put.status.success(),
                "artifact put failed: {}",
                String::from_utf8_lossy(&put.stderr)
            );
        }
        task_id
    }

    fn complete_task(&self, task_id: &str) {
        for args in [
            vec![
                "task",
                "update",
                task_id,
                "--status",
                "in-progress",
                "--plan",
                "Fixture task plan",
            ],
            vec![
                "task",
                "update",
                task_id,
                "--status",
                "review",
                "--execution-summary",
                "Fixture completed",
            ],
            vec!["task", "update", task_id, "--status", "done"],
        ] {
            let out = self
                .orbit_operator()
                .args(&args)
                .output()
                .expect("orbit task update");
            assert!(
                out.status.success(),
                "task update {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }

    fn bundle_dir(&self, task_id: &str) -> PathBuf {
        let workspaces_dir = self.home.join(".orbit/tasks/workspaces");
        for entry in fs::read_dir(&workspaces_dir).expect("read workspaces dir") {
            let candidate = entry.expect("ws entry").path().join(task_id);
            if candidate.is_dir() {
                return candidate;
            }
        }
        panic!("bundle directory not found for {task_id}");
    }

    fn read_manifest(&self, task_id: &str) -> ArtifactManifestV2 {
        let manifest_path = self.bundle_dir(task_id).join("artifacts/manifest.yaml");
        let raw = fs::read_to_string(&manifest_path).expect("read manifest.yaml");
        serde_yaml::from_str(&raw).expect("parse manifest.yaml")
    }

    fn blob_path(&self, task_id: &str, artifact_path: &str) -> PathBuf {
        let manifest = self.read_manifest(task_id);
        let entry = manifest
            .files
            .iter()
            .find(|file| file.path == artifact_path)
            .unwrap_or_else(|| panic!("artifact '{artifact_path}' missing in manifest"));
        self.bundle_dir(task_id).join("artifacts").join(&entry.blob)
    }
}

fn parse_json_stdout(output: &std::process::Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        panic!(
            "JSON parse error: {err}\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

fn read_file_bytes(path: &Path) -> Vec<u8> {
    fs::read(path).unwrap_or_else(|err| panic!("read {}: {err}", path.display()))
}

#[test]
fn acknowledged_lost_pilot_assessment_degrades_decision_reads() {
    use orbit_core::test_support::fixture_engine::{RunLifecycle, TaskAutomationUpdate};
    use orbit_types::task::{
        DecisionBinding, DecisionGate, DecisionRequest, PilotAdmissionVerdict,
    };

    let fixture = Fixture::new();
    let assessment = br#"{"assessment":{"blocked_by":[]}}"#;
    let path = "pilot/assessment.json";
    let id = fixture.add_task_with_artifacts("Lost pilot evidence", &[(path, assessment)]);
    let backlog = fixture
        .orbit_operator()
        .args([
            "task", "update", &id, "--status", "backlog", "--tag", "fixture",
        ])
        .output()
        .expect("set backlog");
    assert!(
        backlog.status.success(),
        "{}",
        String::from_utf8_lossy(&backlog.stderr)
    );
    let shown = fixture
        .orbit_operator()
        .args(["workspace", "show", "--json"])
        .output()
        .expect("workspace show");
    let workspace = parse_json_stdout(&shown);
    let _authority = orbit_common::test_env::unset(
        orbit_common::test_env::INHERITED_AUTHORITY_ENV
            .iter()
            .copied(),
    );
    let runtime = orbit_core::composition::from_roots(
        &fixture.home.join(".orbit"),
        Path::new(workspace["orbit_root"].as_str().unwrap()),
    )
    .unwrap();
    let operation_id = "a".repeat(64);
    let decision = DecisionRequest::new(
        id.clone(),
        DecisionGate::PilotAdmission,
        PilotAdmissionVerdict::decision_answers(),
        DecisionBinding::PilotOperation {
            operation_id: operation_id.clone(),
        },
        "task_pilot".into(),
        chrono::Utc::now(),
    );
    orbit_core::test_support::EngineHost::new(&runtime)
        .apply_task_automation_update(
            &id,
            TaskAutomationUpdate {
                append_history: vec![decision.history_entry("task-pilot")],
                ..Default::default()
            },
        )
        .unwrap();
    let receipt = format!(
        "operation_id={operation_id}\n{}",
        serde_json::json!({
            "summary": "assessment",
            "assessment_artifact": path,
            "assessment_sha256": sha256_hex(assessment),
            "operation_id": operation_id,
        })
    );
    let comment = fixture
        .orbit_operator()
        .env("ORBIT_ACTOR", "task-pilot")
        .args(["task", "update", &id, "--comment", &receipt])
        .output()
        .expect("pilot receipt");
    assert!(
        comment.status.success(),
        "{}",
        String::from_utf8_lossy(&comment.stderr)
    );
    fs::remove_file(fixture.blob_path(&id, path)).expect("remove assessment blob");
    let repair = fixture
        .orbit_operator()
        .args([
            "doctor",
            "artifact-blobs",
            "--task",
            &id,
            "--acknowledge-loss",
            "--reason",
            "fixture loss",
            "--confirm",
            "--json",
        ])
        .output()
        .expect("acknowledge loss");
    assert!(
        repair.status.success(),
        "{}",
        String::from_utf8_lossy(&repair.stderr)
    );
    let strict = orbit_core::app::task::get_task_decision_requests(&runtime, &id)
        .expect_err("strict decision read must fail on lost evidence");
    assert!(matches!(
        strict,
        orbit_common::OrbitError::ArtifactPayloadAcknowledgedLost(_)
    ));
    let decisions = fixture
        .orbit_operator()
        .args(["decision", "list", "--json"])
        .output()
        .expect("decision list");
    assert!(
        decisions.status.success(),
        "{}",
        String::from_utf8_lossy(&decisions.stderr)
    );
    let list = parse_json_stdout(&decisions);
    let warnings = list["warnings"].to_string();
    assert!(
        warnings.contains(&id) && warnings.contains("operator-acknowledged loss"),
        "{list}"
    );
    assert!(!list["requests"].to_string().contains(&id), "{list}");
    let shown = fixture
        .orbit_operator()
        .args(["task", "show", &id, "--json"])
        .output()
        .expect("task show");
    assert!(
        shown.status.success(),
        "{}",
        String::from_utf8_lossy(&shown.stderr)
    );
    let shown = parse_json_stdout(&shown);
    assert!(
        shown["open_decisions_error"]
            .as_str()
            .is_some_and(|error| error.contains("operator-acknowledged loss")),
        "{shown}"
    );
    let get = fixture
        .orbit_operator()
        .args(["task", "artifact", "get", &id, path])
        .output()
        .expect("artifact get");
    assert!(!get.status.success());
    assert!(String::from_utf8_lossy(&get.stderr).contains("operator-acknowledged loss"));
}

#[test]
fn dry_run_preview_reports_exact_missing_entries_and_writes_nothing() {
    let fixture = Fixture::new();
    let recoverable_bytes = b"recoverable build log payload\nline 2\n";
    let unrecoverable_bytes = b"unrecoverable trace log payload\n";
    let task_id = fixture.add_task_with_artifacts(
        "Historical blob preview target",
        &[
            ("logs/recoverable.log", recoverable_bytes),
            ("logs/unrecoverable.log", unrecoverable_bytes),
        ],
    );
    fixture.complete_task(&task_id);

    let bundle_dir = fixture.bundle_dir(&task_id);
    let rec_blob = fixture.blob_path(&task_id, "logs/recoverable.log");
    let unrec_blob = fixture.blob_path(&task_id, "logs/unrecoverable.log");
    fs::remove_file(&rec_blob).expect("delete recoverable blob");
    fs::remove_file(&unrec_blob).expect("delete unrecoverable blob");

    let manifest_path = bundle_dir.join("artifacts/manifest.yaml");
    let events_path = bundle_dir.join("events.jsonl");
    let manifest_before = read_file_bytes(&manifest_path);
    let events_before = read_file_bytes(&events_path);

    let source_dir = fixture.temp.path().join("recovery-sources");
    fs::create_dir_all(&source_dir).expect("create source dir");
    fs::write(source_dir.join("backup-copy.log"), recoverable_bytes).expect("write backup copy");

    // Dry-run preview (no --confirm): reports exact missing entries & verified local match.
    let preview = fixture
        .orbit_operator()
        .args([
            "doctor",
            "artifact-blobs",
            "--source",
            &source_dir.display().to_string(),
            "--acknowledge-loss",
            "--reason",
            "accidental deletion in disposable fixture",
            "--json",
        ])
        .output()
        .expect("run dry-run preview");
    assert!(
        preview.status.success(),
        "preview failed: {}",
        String::from_utf8_lossy(&preview.stderr)
    );
    let doc = parse_json_stdout(&preview);
    assert_eq!(doc["dry_run"], true);
    assert_eq!(doc["affected_tasks"], 1);
    assert_eq!(doc["missing_entries"], 2);
    assert_eq!(doc["verified_local_matches"], 1);
    assert_eq!(doc["restored_entries"], 0);
    assert_eq!(doc["newly_acknowledged_entries"], 0);

    let entries = doc["entries"].as_array().expect("entries array");
    assert_eq!(entries.len(), 2);

    let rec = entries
        .iter()
        .find(|row| row["artifact_path"] == "logs/recoverable.log")
        .expect("recoverable entry");
    assert_eq!(rec["task_id"], task_id);
    assert_eq!(rec["expected_sha256"], sha256_hex(recoverable_bytes));
    assert_eq!(rec["expected_size_bytes"], recoverable_bytes.len() as u64);
    assert_eq!(rec["condition"], "missing");
    assert_eq!(rec["local_match"], true);
    assert_eq!(rec["action"], "would_restore");

    let unrec = entries
        .iter()
        .find(|row| row["artifact_path"] == "logs/unrecoverable.log")
        .expect("unrecoverable entry");
    assert_eq!(unrec["task_id"], task_id);
    assert_eq!(unrec["expected_sha256"], sha256_hex(unrecoverable_bytes));
    assert_eq!(
        unrec["expected_size_bytes"],
        unrecoverable_bytes.len() as u64
    );
    assert_eq!(unrec["condition"], "missing");
    assert_eq!(unrec["local_match"], false);
    assert_eq!(unrec["action"], "would_acknowledge_loss");

    // Zero mutations occurred during dry-run.
    assert!(!rec_blob.exists(), "dry-run must not restore blobs");
    assert!(!unrec_blob.exists(), "dry-run must not fabricate blobs");
    assert_eq!(
        read_file_bytes(&manifest_path),
        manifest_before,
        "dry-run must not mutate manifest.yaml"
    );
    assert_eq!(
        read_file_bytes(&events_path),
        events_before,
        "dry-run must not mutate events.jsonl"
    );
}

#[test]
fn operator_gating_and_input_validation_fail_closed() {
    let fixture = Fixture::new();

    // Non-operator (non-TTY, no ORBIT_OPERATOR) is refused.
    let no_op = fixture
        .orbit()
        .args(["doctor", "artifact-blobs", "--json"])
        .output()
        .expect("run without operator");
    assert!(!no_op.status.success(), "non-operator must be refused");

    // Agent-declared caller is refused even if ORBIT_OPERATOR is set.
    let agent = fixture
        .orbit_operator()
        .env("ORBIT_AGENT_NAME", "claude")
        .args(["doctor", "artifact-blobs", "--json"])
        .output()
        .expect("run as declared agent");
    assert!(!agent.status.success(), "declared agent must be refused");

    // --confirm without any action (--source or --acknowledge-loss) is refused.
    let no_action = fixture
        .orbit_operator()
        .args(["doctor", "artifact-blobs", "--confirm", "--json"])
        .output()
        .expect("run confirm without action");
    assert!(
        !no_action.status.success(),
        "--confirm without action must be refused"
    );

    // Absent --task target is refused (no absent-target bypass).
    let absent_task = fixture
        .orbit_operator()
        .args([
            "doctor",
            "artifact-blobs",
            "--task",
            "ORB-99999",
            "--acknowledge-loss",
            "--reason",
            "missing target check",
            "--confirm",
            "--json",
        ])
        .output()
        .expect("run with absent task");
    assert!(
        !absent_task.status.success(),
        "absent --task must be refused"
    );
}

#[test]
fn confirm_restores_verified_blobs_marks_acknowledged_loss_and_unblocks_search_and_decisions() {
    let fixture = Fixture::new();
    let recoverable_bytes = b"verified restore payload bytes\n";
    let lost_bytes = b"permanently lost log payload bytes\n";
    let intact_bytes = b"still intact summary payload\n";
    let unique_term = "quasar_blob_repair_needle_44829";
    let task_id = fixture.add_task_with_artifacts(
        &format!("Historical bundle {unique_term}"),
        &[
            ("logs/recoverable.log", recoverable_bytes),
            ("logs/lost.log", lost_bytes),
            ("notes/intact.txt", intact_bytes),
        ],
    );
    fixture.complete_task(&task_id);

    let bundle_dir = fixture.bundle_dir(&task_id);
    let rec_blob = fixture.blob_path(&task_id, "logs/recoverable.log");
    let lost_blob = fixture.blob_path(&task_id, "logs/lost.log");
    let manifest_before = fixture.read_manifest(&task_id);
    let original_lost_entry = manifest_before
        .files
        .iter()
        .find(|file| file.path == "logs/lost.log")
        .expect("original lost entry")
        .clone();
    let events_before = fs::read_to_string(bundle_dir.join("events.jsonl")).expect("read events");
    let events_before_lines: Vec<&str> = events_before.lines().collect();

    // Remove the two .log blobs on disk to simulate accidental deletion.
    fs::remove_file(&rec_blob).expect("remove recoverable blob");
    fs::remove_file(&lost_blob).expect("remove lost blob");

    // Before repair, decision list and search warn about the corrupt bundle.
    let decision_before = fixture
        .orbit_operator()
        .args(["decision", "list", "--all", "--json"])
        .output()
        .expect("decision list before repair");
    assert!(decision_before.status.success());
    let decision_before_json = parse_json_stdout(&decision_before);
    assert!(
        decision_before_json["warnings"]
            .as_array()
            .is_some_and(|warnings| !warnings.is_empty()),
        "decision list should warn before repair: {decision_before_json}"
    );

    let search_before = fixture
        .orbit_operator()
        .args(["search", unique_term, "--all", "--json"])
        .output()
        .expect("search before repair");
    assert!(search_before.status.success());
    let search_before_json = parse_json_stdout(&search_before);
    let search_before_notes = search_before_json["notes"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        search_before_notes
            .iter()
            .any(|note| note.as_str().unwrap_or_default().contains(&task_id)),
        "search should warn about unreadable bundle before repair: {search_before_json}"
    );

    // Stage a verified recovery copy of recoverable.log in a disposable source dir.
    let source_dir = fixture.temp.path().join("verified-sources");
    fs::create_dir_all(&source_dir).expect("create source dir");
    fs::write(source_dir.join("exact-copy.log"), recoverable_bytes).expect("write source copy");

    // Run confirmed repair: restore verified match + acknowledge unrecoverable loss.
    let repair = fixture
        .orbit_operator()
        .args([
            "doctor",
            "artifact-blobs",
            "--source",
            &source_dir.display().to_string(),
            "--acknowledge-loss",
            "--reason",
            "deleted by accidental find -delete",
            "--confirm",
            "--json",
        ])
        .output()
        .expect("run confirmed repair");
    assert!(
        repair.status.success(),
        "confirmed repair failed: {}",
        String::from_utf8_lossy(&repair.stderr)
    );
    let repair_doc = parse_json_stdout(&repair);
    assert_eq!(repair_doc["dry_run"], false);
    assert_eq!(repair_doc["restored_entries"], 1);
    assert_eq!(repair_doc["newly_acknowledged_entries"], 1);
    assert_eq!(repair_doc["corrupted_or_refused_entries"], 0);

    // 1. Recoverable blob is restored byte-identically on disk and readable via artifact get.
    assert_eq!(read_file_bytes(&rec_blob), recoverable_bytes);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&rec_blob)
            .expect("stat restored blob")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "restored blob must be owner-only 0600");
    }
    let get_restored = fixture
        .orbit_operator()
        .args(["task", "artifact", "get", &task_id, "logs/recoverable.log"])
        .output()
        .expect("artifact get restored");
    assert!(
        get_restored.status.success(),
        "artifact get restored failed: {}",
        String::from_utf8_lossy(&get_restored.stderr)
    );
    assert_eq!(get_restored.stdout, recoverable_bytes);

    // 2. Unrecoverable blob is NOT fabricated; manifest preserves original hash, size, metadata
    // and payload_loss.
    assert!(!lost_blob.exists(), "lost blob must not be fabricated");
    let manifest_after = fixture.read_manifest(&task_id);
    let lost_entry_after = manifest_after
        .files
        .iter()
        .find(|file| file.path == "logs/lost.log")
        .expect("lost entry must remain in manifest");
    assert_eq!(lost_entry_after.blob, original_lost_entry.blob);
    assert_eq!(lost_entry_after.sha256, original_lost_entry.sha256);
    assert_eq!(lost_entry_after.size_bytes, original_lost_entry.size_bytes);
    assert_eq!(lost_entry_after.media_type, original_lost_entry.media_type);
    assert_eq!(lost_entry_after.created_by, original_lost_entry.created_by);
    assert_eq!(lost_entry_after.created_at, original_lost_entry.created_at);
    let loss = lost_entry_after
        .payload_loss
        .as_ref()
        .expect("payload_loss must be populated");
    assert_eq!(loss.reason, "deleted by accidental find -delete");
    assert!(!loss.acknowledged_by.trim().is_empty());

    // 3. Full prior task history is preserved and an audit event was appended.
    let events_after = fs::read_to_string(bundle_dir.join("events.jsonl")).expect("read events");
    let events_after_lines: Vec<&str> = events_after.lines().collect();
    assert_eq!(events_after_lines.len(), events_before_lines.len() + 1);
    assert_eq!(
        &events_after_lines[..events_before_lines.len()],
        &events_before_lines[..]
    );
    let repair_event: Value =
        serde_json::from_str(events_after_lines.last().expect("last event")).expect("parse event");
    assert_eq!(repair_event["type"], "artifact_blobs_repaired");
    assert!(repair_event.get("to_status").is_none());

    // 3b. Host audit log recorded the doctor artifact-blobs invocation.
    let audit = fixture
        .orbit_operator()
        .args(["audit", "list", "--role", "admin", "--json"])
        .output()
        .expect("audit list");
    assert!(
        audit.status.success(),
        "audit list failed: {}",
        String::from_utf8_lossy(&audit.stderr)
    );
    let audit_doc = parse_json_stdout(&audit);
    let audit_rows = audit_doc
        .as_array()
        .or_else(|| audit_doc.get("events").and_then(Value::as_array))
        .expect("audit rows array");
    assert!(
        audit_rows.iter().any(|row| {
            row["command"] == "doctor"
                && row["subcommand"] == "artifact-blobs"
                && row["status"] == "success"
        }),
        "audit log must record successful doctor artifact-blobs invocation: {audit_doc}"
    );

    // 4. Task show succeeds, keeps status=done, and exposes payload_loss metadata honestly.
    let show = fixture
        .orbit_operator()
        .args(["task", "show", &task_id, "--json"])
        .output()
        .expect("task show after repair");
    assert!(
        show.status.success(),
        "task show failed: {}",
        String::from_utf8_lossy(&show.stderr)
    );
    let show_doc = parse_json_stdout(&show);
    assert_eq!(show_doc["status"], "done");
    let show_lost = show_doc["artifacts"]
        .as_array()
        .expect("artifacts array")
        .iter()
        .find(|item| item["path"] == "logs/lost.log")
        .expect("lost artifact metadata");
    assert_eq!(
        show_lost["payload_loss"]["reason"],
        "deleted by accidental find -delete"
    );

    // 5. Explicit `task artifact get` on acknowledged-lost payload refuses honestly (no fabricated
    // bytes).
    let get_lost = fixture
        .orbit_operator()
        .args(["task", "artifact", "get", &task_id, "logs/lost.log"])
        .output()
        .expect("artifact get lost");
    assert!(
        !get_lost.status.success(),
        "artifact get on acknowledged-lost blob must refuse"
    );
    let lost_err = String::from_utf8_lossy(&get_lost.stderr);
    assert!(
        lost_err.contains("operator-acknowledged loss")
            && lost_err.contains(&original_lost_entry.sha256),
        "refusal must state operator-acknowledged loss and original sha256, got: {lost_err}"
    );

    // 6. `orbit decision list` and `orbit search` now succeed with zero unreadable-bundle warnings!
    let decision_after = fixture
        .orbit_operator()
        .args(["decision", "list", "--all", "--json"])
        .output()
        .expect("decision list after repair");
    assert!(
        decision_after.status.success(),
        "decision list failed: {}",
        String::from_utf8_lossy(&decision_after.stderr)
    );
    let decision_after_json = parse_json_stdout(&decision_after);
    assert!(
        decision_after_json
            .get("warnings")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty),
        "decision list must have no warnings after repair: {decision_after_json}"
    );

    let search_after = fixture
        .orbit_operator()
        .args(["search", unique_term, "--all", "--json"])
        .output()
        .expect("search after repair");
    assert!(
        search_after.status.success(),
        "search failed: {}",
        String::from_utf8_lossy(&search_after.stderr)
    );
    let search_after_json = parse_json_stdout(&search_after);
    assert!(
        search_after_json
            .get("notes")
            .and_then(Value::as_array)
            .is_none_or(|notes| notes
                .iter()
                .all(|note| !note.as_str().unwrap_or_default().contains(&task_id))),
        "search must not warn about acknowledged-lost task: {search_after_json}"
    );
    assert!(
        search_after_json["results"]
            .as_array()
            .is_some_and(|results| results.iter().any(|hit| hit["id"] == task_id)),
        "search must return the task: {search_after_json}"
    );

    // 7. Acknowledged-lost blob can still be restored later if a verified copy turns up.
    let late_source = fixture.temp.path().join("late-backup.log");
    fs::write(&late_source, lost_bytes).expect("write late backup");
    let late_restore = fixture
        .orbit_operator()
        .args([
            "doctor",
            "artifact-blobs",
            "--source",
            &late_source.display().to_string(),
            "--confirm",
            "--json",
        ])
        .output()
        .expect("late restore");
    assert!(
        late_restore.status.success(),
        "late restore failed: {}",
        String::from_utf8_lossy(&late_restore.stderr)
    );
    let late_doc = parse_json_stdout(&late_restore);
    assert_eq!(late_doc["restored_entries"], 1);
    assert!(
        fixture
            .read_manifest(&task_id)
            .files
            .iter()
            .find(|file| file.path == "logs/lost.log")
            .expect("lost entry")
            .payload_loss
            .is_none(),
        "restoring a previously lost blob must clear payload_loss"
    );
    let get_now = fixture
        .orbit_operator()
        .args(["task", "artifact", "get", &task_id, "logs/lost.log"])
        .output()
        .expect("artifact get after late restore");
    assert!(get_now.status.success());
    assert_eq!(get_now.stdout, lost_bytes);
}

#[test]
fn hash_and_size_mismatches_and_corrupt_on_disk_blobs_are_refused() {
    let fixture = Fixture::new();
    let original_bytes = b"exact-twenty-bytes!!";
    let task_id = fixture.add_task_with_artifacts(
        "Mismatch refusal target",
        &[("logs/target.log", original_bytes)],
    );
    let blob_path = fixture.blob_path(&task_id, "logs/target.log");
    let blob_name = blob_path
        .file_name()
        .expect("blob filename")
        .to_string_lossy()
        .into_owned();
    fs::remove_file(&blob_path).expect("remove target blob");

    let wrong_hash = fixture.temp.path().join("same-size-wrong-hash.log");
    fs::write(&wrong_hash, b"WRONG-twenty-bytes!!").expect("write wrong hash");
    let wrong_size = fixture.temp.path().join("wrong-size.log");
    fs::write(&wrong_size, b"short").expect("write wrong size");
    let tampered_dir = fixture.temp.path().join("tampered-dir");
    fs::create_dir(&tampered_dir).expect("create tampered directory");
    let wrong_named_blob = tampered_dir.join(blob_name);
    fs::write(&wrong_named_blob, b"tampered content").expect("write tampered blob");

    let global_root = fixture.home.join(".orbit");
    let work_root = fixture.work.join(".orbit");
    let global_before = snapshot_tree(&global_root);
    let work_before = snapshot_tree(&work_root);
    let repair = |format| {
        let mut command = fixture.orbit_operator();
        command
            .args(["doctor", "artifact-blobs", "--format", format, "--source"])
            .arg(&wrong_hash)
            .arg("--source")
            .arg(&wrong_size)
            .arg("--source")
            .arg(&tampered_dir)
            .args([
                "--acknowledge-loss",
                "--reason",
                "fixture prefers loss without a match",
            ]);
        command
    };
    let preview = repair("json").output().expect("preview mismatched sources");
    assert!(preview.status.success(), "{preview:?}");
    let doc = parse_json_stdout(&preview);
    let mismatches = doc["source_mismatches"]
        .as_array()
        .expect("source diagnostics");
    assert_eq!(mismatches.len(), 3);
    for (detail, path) in mismatches
        .iter()
        .zip([&wrong_hash, &wrong_size, &wrong_named_blob])
    {
        assert!(
            detail
                .as_str()
                .expect("source diagnostic")
                .contains(path.to_str().unwrap()),
            "{detail}"
        );
    }
    assert_eq!(doc["entries"][0]["condition"], "missing");
    assert_eq!(doc["entries"][0]["action"], "refused");

    let text = repair("plain")
        .output()
        .expect("preview mismatches in plain text");
    assert!(text.status.success(), "{text:?}");
    let stdout = String::from_utf8_lossy(&text.stdout);
    assert!(
        stdout.contains("Confirmation would refuse these recovery sources"),
        "{stdout}"
    );
    for detail in mismatches {
        assert!(stdout.contains(detail.as_str().unwrap()), "{stdout}");
    }
    assert_eq!(snapshot_tree(&global_root), global_before);
    assert_eq!(snapshot_tree(&work_root), work_before);

    let confirmed = repair("json")
        .arg("--confirm")
        .output()
        .expect("confirm mismatches");
    assert!(!confirmed.status.success(), "{confirmed:?}");
    let stderr = String::from_utf8_lossy(&confirmed.stderr);
    assert!(stderr.contains("verified source mismatch"), "{stderr}");
    for detail in mismatches {
        assert!(stderr.contains(detail.as_str().unwrap()), "{stderr}");
    }
    assert!(
        !blob_path.exists(),
        "refused confirmation must leave the blob missing"
    );
    assert!(
        fixture.read_manifest(&task_id).files[0]
            .payload_loss
            .is_none()
    );

    // A corrupt blob on disk is reported as refused and can never be marked lost.
    fs::write(&blob_path, b"corrupted on disk!!!").expect("write corrupt on-disk blob");
    let preview = fixture
        .orbit_operator()
        .args(["doctor", "artifact-blobs", "--json"])
        .output()
        .expect("preview corrupt blob");
    assert!(preview.status.success());
    let preview_doc = parse_json_stdout(&preview);
    assert_eq!(preview_doc["corrupted_or_refused_entries"], 1);
    assert_eq!(preview_doc["entries"][0]["condition"], "digest_mismatch");
    assert_eq!(preview_doc["entries"][0]["action"], "refused");

    let confirm_corrupt = fixture
        .orbit_operator()
        .args([
            "doctor",
            "artifact-blobs",
            "--acknowledge-loss",
            "--reason",
            "should refuse corrupt",
            "--confirm",
            "--json",
        ])
        .output()
        .expect("confirm on corrupt blob");
    assert!(
        !confirm_corrupt.status.success(),
        "confirm must refuse corrupt on-disk blob"
    );
    assert!(
        fixture
            .read_manifest(&task_id)
            .files
            .iter()
            .find(|file| file.path == "logs/target.log")
            .expect("entry")
            .payload_loss
            .is_none(),
        "corrupt blob must never be marked acknowledged lost"
    );
}

#[cfg(unix)]
#[test]
fn symlink_ancestors_and_leaves_are_refused_on_source_and_bundle() {
    use std::os::unix::fs::symlink;

    let fixture = Fixture::new();
    let original_bytes = b"symlink containment test bytes\n";
    let task_id = fixture.add_task_with_artifacts(
        "Symlink containment target",
        &[("logs/contained.log", original_bytes)],
    );
    let bundle_dir = fixture.bundle_dir(&task_id);
    let blob_path = fixture.blob_path(&task_id, "logs/contained.log");
    let blob_name = blob_path
        .file_name()
        .expect("blob name")
        .to_string_lossy()
        .into_owned();
    fs::remove_file(&blob_path).expect("remove blob");

    let real_source_dir = fixture.temp.path().join("real-src");
    fs::create_dir_all(&real_source_dir).expect("create real source dir");
    let real_source_file = real_source_dir.join("good.log");
    fs::write(&real_source_file, original_bytes).expect("write real source file");

    // 1. Symlinked leaf --source file -> refused.
    let link_leaf = fixture.temp.path().join("link-leaf.log");
    symlink(&real_source_file, &link_leaf).expect("symlink leaf");
    let out = fixture
        .orbit_operator()
        .args([
            "doctor",
            "artifact-blobs",
            "--source",
            &link_leaf.display().to_string(),
            "--confirm",
            "--json",
        ])
        .output()
        .expect("run with symlink leaf source");
    assert!(!out.status.success(), "symlink leaf source must be refused");
    assert!(!blob_path.exists());

    // 2. Symlinked ancestor directory in --source path -> refused.
    let link_parent = fixture.temp.path().join("link-parent");
    symlink(&real_source_dir, &link_parent).expect("symlink parent");
    let through_link_parent = link_parent.join("good.log");
    let out = fixture
        .orbit_operator()
        .args([
            "doctor",
            "artifact-blobs",
            "--source",
            &through_link_parent.display().to_string(),
            "--confirm",
            "--json",
        ])
        .output()
        .expect("run with symlink ancestor source");
    assert!(
        !out.status.success(),
        "symlink ancestor source must be refused"
    );
    assert!(!blob_path.exists());

    // 3. Symlink nested inside --source directory -> refused.
    let dir_with_link = fixture.temp.path().join("dir-with-link");
    fs::create_dir_all(&dir_with_link).expect("create dir with link");
    symlink(&real_source_file, dir_with_link.join("nested.log")).expect("symlink inside dir");
    let out = fixture
        .orbit_operator()
        .args([
            "doctor",
            "artifact-blobs",
            "--source",
            &dir_with_link.display().to_string(),
            "--confirm",
            "--json",
        ])
        .output()
        .expect("run with symlink inside source dir");
    assert!(
        !out.status.success(),
        "symlink inside source dir must be refused"
    );
    assert!(!blob_path.exists());

    // 4. Dangling symlink at bundle blob leaf pointing outside bundle -> refused.
    let outside_dir = fixture.temp.path().join("outside-target");
    fs::create_dir_all(&outside_dir).expect("create outside dir");
    let outside_file = outside_dir.join("escaped.log");
    symlink(&outside_file, &blob_path).expect("create dangling blob symlink");

    let preview = fixture
        .orbit_operator()
        .args(["doctor", "artifact-blobs", "--json"])
        .output()
        .expect("preview dangling symlink");
    assert!(preview.status.success());
    let preview_doc = parse_json_stdout(&preview);
    assert_eq!(preview_doc["corrupted_or_refused_entries"], 1);
    assert_eq!(
        preview_doc["entries"][0]["condition"],
        "containment_violation"
    );
    assert_eq!(preview_doc["entries"][0]["action"], "refused");

    let out = fixture
        .orbit_operator()
        .args([
            "doctor",
            "artifact-blobs",
            "--source",
            &real_source_file.display().to_string(),
            "--confirm",
            "--json",
        ])
        .output()
        .expect("confirm on dangling blob symlink");
    assert!(
        !out.status.success(),
        "dangling blob symlink must be refused"
    );
    assert!(!outside_file.exists(), "must never write through symlink");
    fs::remove_file(&blob_path).expect("remove dangling symlink");

    // 5. Symlinked ancestor (`artifacts/files`) inside bundle pointing outside -> refused.
    let files_dir = bundle_dir.join("artifacts/files");
    fs::remove_dir_all(&files_dir).expect("remove real files dir");
    symlink(&outside_dir, &files_dir).expect("replace files dir with symlink");

    let out = fixture
        .orbit_operator()
        .args([
            "doctor",
            "artifact-blobs",
            "--source",
            &real_source_file.display().to_string(),
            "--confirm",
            "--json",
        ])
        .output()
        .expect("confirm on symlinked artifacts/files dir");
    assert!(
        !out.status.success(),
        "symlinked artifacts/files ancestor must be refused"
    );
    assert!(
        !outside_dir.join(&blob_name).exists(),
        "must never write through symlinked ancestor"
    );

    let ack_out = fixture
        .orbit_operator()
        .args([
            "doctor",
            "artifact-blobs",
            "--acknowledge-loss",
            "--reason",
            "must refuse symlinked ancestor",
            "--confirm",
            "--json",
        ])
        .output()
        .expect("acknowledge-loss on symlinked artifacts/files dir");
    assert!(
        !ack_out.status.success(),
        "acknowledge-loss must refuse symlinked ancestor"
    );
}

fn snapshot_tree(root: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
    fn walk(base: &Path, dir: &Path, out: &mut std::collections::BTreeMap<PathBuf, Vec<u8>>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let rel = path
                .strip_prefix(base)
                .expect("relative path")
                .to_path_buf();
            let meta = fs::symlink_metadata(&path).expect("stat snapshot entry");
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            // Exclude only per-process generation admission bookkeeping, SQLite's
            // regenerable read-open `-shm` wal-index, and zero-byte `-wal` (no
            // committed frames), matching readiness_report.rs. The read-only
            // chmod check below additionally verifies dry-run succeeds with zero
            // writes even when ~/.orbit and .orbit cannot be written at all.
            if name.starts_with(".generation")
                || name.ends_with("-shm")
                || (meta.is_file() && meta.len() == 0 && name.ends_with("-wal"))
            {
                continue;
            }
            if meta.is_dir() {
                walk(base, &path, out);
            } else if meta.is_file() {
                out.insert(rel, fs::read(&path).expect("read snapshot file"));
            }
        }
    }
    let mut out = std::collections::BTreeMap::new();
    walk(root, root, &mut out);
    out
}

#[cfg(unix)]
#[test]
fn repair_refuses_uncontained_or_nonregular_manifests_without_mutation() {
    use std::os::unix::fs::symlink;

    for kind in ["symlink", "directory", "fifo", "artifact_dir", "pending"] {
        let fixture = Fixture::new();
        let task_id = fixture.add_task_with_artifacts("Manifest refusal", &[("a.log", b"payload")]);
        let bundle = fixture.bundle_dir(&task_id);
        let artifacts = bundle.join("artifacts");
        let manifest = artifacts.join("manifest.yaml");
        let original = fs::read(&manifest).expect("read manifest");
        let version = fixture.read_manifest(&task_id).schema_version;
        let outside = fixture.temp.path().join("outside.yaml");
        fs::write(&outside, &original).expect("write outside manifest");

        if kind == "pending" {
            fs::write(
                artifacts.join(".repair-pending.yaml"),
                format!(
                    "schema_version: {version}\noperation_id: pending-test\n\
                     at: 2026-01-01T00:00:00Z\nby: test\nnote: pending\n"
                ),
            )
            .expect("write pending journal");
        }
        if kind == "artifact_dir" {
            let moved = fixture.temp.path().join("moved-artifacts");
            fs::rename(&artifacts, &moved).expect("move artifact directory");
            symlink(&moved, &artifacts).expect("link artifact directory");
        } else {
            fs::remove_file(&manifest).expect("remove manifest");
            match kind {
                "symlink" | "pending" => symlink(&outside, &manifest).expect("link manifest"),
                "directory" => fs::create_dir(&manifest).expect("create directory manifest"),
                "fifo" => {
                    let status = std::process::Command::new("mkfifo")
                        .arg(&manifest)
                        .status()
                        .expect("run mkfifo");
                    assert!(status.success());
                }
                _ => unreachable!(),
            }
        }

        let before = snapshot_tree(&bundle);
        for confirm in [false, true] {
            let mut command = fixture.orbit_operator();
            command.args(["doctor", "artifact-blobs", "--task", &task_id, "--json"]);
            if confirm {
                command.args([
                    "--acknowledge-loss",
                    "--reason",
                    "refusal test",
                    "--confirm",
                ]);
            }
            let output = command.output().expect("run repair");
            assert!(
                !output.status.success(),
                "{kind}, confirm={confirm}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(snapshot_tree(&bundle), before, "{kind}, confirm={confirm}");
            assert_eq!(fs::read(&outside).expect("read outside"), original);
        }
    }
}

#[test]
fn dry_run_inspection_preserves_whole_state_and_pending_layout_migration() {
    let fixture = Fixture::new();
    let payload = b"write-free inspection blob\n";
    let task_id =
        fixture.add_task_with_artifacts("Inspection write-free check", &[("logs/a.log", payload)]);
    let blob_path = fixture.blob_path(&task_id, "logs/a.log");
    fs::remove_file(&blob_path).expect("remove blob");

    // Rewind the workspace layout marker to simulate a pending layout upgrade.
    let marker = fixture.work.join(".orbit/state/layout.version");
    fs::create_dir_all(marker.parent().expect("state dir")).expect("create state dir");
    fs::write(&marker, "8\n").expect("rewind layout marker");

    // Capture whole-state snapshots of both global (~/.orbit) and workspace (.orbit) roots.
    let global_before = snapshot_tree(&fixture.home.join(".orbit"));
    let work_before = snapshot_tree(&fixture.work.join(".orbit"));

    let preview = fixture
        .orbit_operator()
        .args(["doctor", "artifact-blobs", "--json"])
        .output()
        .expect("run dry-run preview");
    assert!(
        preview.status.success(),
        "dry-run preview failed: {}",
        String::from_utf8_lossy(&preview.stderr)
    );
    let doc = parse_json_stdout(&preview);
    assert_eq!(doc["dry_run"], true);
    assert_eq!(doc["missing_entries"], 1);

    // Whole state under both ~/.orbit and .orbit (including the rewound layout
    // marker, SQLite files, locks, manifests, and events) must be untouched.
    assert_eq!(
        fs::read_to_string(&marker).expect("layout marker after preview"),
        "8\n",
        "dry-run inspection must not advance layout.version"
    );
    let global_after = snapshot_tree(&fixture.home.join(".orbit"));
    let work_after = snapshot_tree(&fixture.work.join(".orbit"));
    let changed_global: Vec<PathBuf> = global_before
        .keys()
        .chain(global_after.keys())
        .filter(|path| global_before.get(*path) != global_after.get(*path))
        .cloned()
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    let changed_work: Vec<PathBuf> = work_before
        .keys()
        .chain(work_after.keys())
        .filter(|path| work_before.get(*path) != work_after.get(*path))
        .cloned()
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    assert!(
        changed_global.is_empty(),
        "dry-run inspection must not create, remove, or modify files under ~/.orbit; changed: {changed_global:?}"
    );
    assert!(
        changed_work.is_empty(),
        "dry-run inspection must not create, remove, or modify files under .orbit; changed: {changed_work:?}"
    );

    // Even when the entire ~/.orbit and .orbit trees are read-only, dry-run
    // preview must succeed without writing a single byte.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        fn set_tree_readonly(root: &Path, readonly: bool) {
            fn walk(dir: &Path, readonly: bool) {
                if !readonly {
                    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o755));
                }
                let Ok(entries) = fs::read_dir(dir) else {
                    return;
                };
                for entry in entries.flatten() {
                    let path = entry.path();
                    let Ok(meta) = fs::symlink_metadata(&path) else {
                        continue;
                    };
                    if meta.is_dir() {
                        walk(&path, readonly);
                    } else if meta.is_file() {
                        let mode = if readonly { 0o444 } else { 0o644 };
                        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(mode));
                    }
                }
                if readonly {
                    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o555));
                }
            }
            walk(root, readonly);
        }

        let global_orbit = fixture.home.join(".orbit");
        let work_orbit = fixture.work.join(".orbit");
        set_tree_readonly(&global_orbit, true);
        set_tree_readonly(&work_orbit, true);
        let ro_preview = fixture
            .orbit_operator()
            .args(["doctor", "artifact-blobs", "--json"])
            .output();
        set_tree_readonly(&work_orbit, false);
        set_tree_readonly(&global_orbit, false);

        let ro_preview = ro_preview.expect("run dry-run preview on read-only store");
        assert!(
            ro_preview.status.success(),
            "dry-run preview must succeed on a read-only store: {}",
            String::from_utf8_lossy(&ro_preview.stderr)
        );
        let ro_doc = parse_json_stdout(&ro_preview);
        assert_eq!(ro_doc["dry_run"], true);
        assert_eq!(ro_doc["missing_entries"], 1);
    }
}

#[test]
fn replica_workspace_refuses_confirmed_blob_repair() {
    let fixture = Fixture::new();
    let replica = fixture.temp.path().join("replica-checkout");
    crate::git_repo::init(&replica);

    // A genuine replica checkout owned by another host.
    let replica_init = fixture
        .orbit_operator()
        .current_dir(&replica)
        .args([
            "workspace",
            "init",
            "--name",
            "blob-repair-replica",
            "--role",
            "replica",
            "--owner",
            "hm_0000000000000001",
        ])
        .output()
        .expect("replica workspace init");
    assert!(
        replica_init.status.success(),
        "replica workspace init failed: {}",
        String::from_utf8_lossy(&replica_init.stderr)
    );

    // Confirmed repair in a replica checkout MUST be refused by the owner/replica
    // coordination write fence.
    let out = fixture
        .orbit_operator()
        .current_dir(&replica)
        .args([
            "doctor",
            "artifact-blobs",
            "--acknowledge-loss",
            "--reason",
            "must refuse on replica",
            "--confirm",
            "--json",
        ])
        .output()
        .expect("confirmed repair in replica");
    assert!(
        !out.status.success(),
        "confirmed blob repair must be refused in a replica workspace"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("replica") || stderr.contains("owner"),
        "refusal should cite replica/owner coordination fence, got: {stderr}"
    );
}

#[test]
fn foreign_dependency_missing_blob_names_owning_workspace_and_previews_there() {
    let fixture = Fixture::new();
    let dep_work = fixture.temp.path().join("dep workspace");
    crate::git_repo::init(&dep_work);
    fixture
        .orbit_operator()
        .current_dir(&dep_work)
        .args(["workspace", "init", "--name", "dep-repair-fixture"])
        .assert()
        .success();

    let dep_ws_show = fixture
        .orbit_operator()
        .current_dir(&dep_work)
        .args(["workspace", "show", "--json"])
        .output()
        .expect("dep workspace show");
    assert!(
        dep_ws_show.status.success(),
        "dep workspace show failed: {}",
        String::from_utf8_lossy(&dep_ws_show.stderr)
    );
    let dep_ws_json = parse_json_stdout(&dep_ws_show);
    let dep_ws_id = dep_ws_json["workspace"]["id"]
        .as_str()
        .expect("dep workspace id")
        .to_string();

    let dep_fixture = Fixture {
        temp: tempdir().expect("unused placeholder tempdir"),
        home: fixture.home.clone(),
        work: dep_work,
    };
    let dep_id = dep_fixture.add_task_with_artifacts(
        "Foreign dependency blob target",
        &[("logs/dep.log", b"dependency artifact payload\n")],
    );
    dep_fixture.complete_task(&dep_id);
    fs::remove_file(dep_fixture.blob_path(&dep_id, "logs/dep.log")).expect("remove dep blob");

    // Doctor run in the first workspace stays workspace-scoped and rejects the
    // foreign task ID.
    let local_doctor = fixture
        .orbit_operator()
        .args(["doctor", "artifact-blobs", "--task", &dep_id, "--json"])
        .output()
        .expect("doctor in first workspace");
    assert!(
        !local_doctor.status.success(),
        "doctor in first workspace must stay scoped and refuse foreign task {dep_id}"
    );
    assert!(
        String::from_utf8_lossy(&local_doctor.stderr).contains("task not found"),
        "expected task not found, got: {}",
        String::from_utf8_lossy(&local_doctor.stderr)
    );

    // Reading the dependency from the first workspace surfaces the missing-blob
    // error naming the owning workspace and a working `--workspace` preview
    // command.
    let first_ws_show = fixture
        .orbit_operator()
        .args(["workspace", "show", "--json"])
        .output()
        .expect("first workspace show");
    assert!(
        first_ws_show.status.success(),
        "first workspace show failed: {}",
        String::from_utf8_lossy(&first_ws_show.stderr)
    );
    let first_ws_json = parse_json_stdout(&first_ws_show);
    let _authority = orbit_common::test_env::unset(
        orbit_common::test_env::INHERITED_AUTHORITY_ENV
            .iter()
            .copied(),
    );
    let runtime = orbit_core::composition::from_roots(
        &fixture.home.join(".orbit"),
        Path::new(first_ws_json["orbit_root"].as_str().unwrap()),
    )
    .expect("open first workspace runtime");

    let err = orbit_core::app::task::get_dependency_task(runtime.stored(), &dep_id)
        .expect_err("foreign dependency with missing blob must fail");
    let text = err.to_string();
    assert!(
        matches!(
            &err,
            orbit_common::OrbitError::TaskBundleCorrupt {
                task_id,
                payload_fault: Some(orbit_common::ArtifactPayloadFault::Missing),
                ..
            } if task_id == &dep_id
        ),
        "expected Missing TaskBundleCorrupt for {dep_id}, got: {err:?}"
    );
    assert!(
        text.contains("artifact manifest references missing file")
            && text.contains(&format!("workspace '{dep_ws_id}'"))
            && text.contains(&format!("doctor artifact-blobs --task {dep_id}")),
        "missing owning-workspace repair guidance: {text}"
    );

    let prefix = "`orbit --workspace ";
    let suffix = &format!(" doctor artifact-blobs --task {dep_id}`");
    let start = text
        .find(prefix)
        .unwrap_or_else(|| panic!("missing `{prefix}` in: {text}"))
        + prefix.len();
    let rest = &text[start..];
    let end = rest
        .find(suffix)
        .unwrap_or_else(|| panic!("missing `{suffix}` in: {text}"));
    let raw_selector = &rest[..end];
    let selector = raw_selector
        .strip_prefix('\'')
        .and_then(|s| s.strip_suffix('\''))
        .map(|s| s.replace("'\\''", "'"))
        .unwrap_or_else(|| raw_selector.to_string());
    assert!(
        raw_selector.starts_with('\'') && raw_selector.ends_with('\''),
        "selector containing a space must be POSIX-quoted: {raw_selector}"
    );

    let preview = fixture
        .orbit_operator()
        .args([
            "--workspace",
            &selector,
            "doctor",
            "artifact-blobs",
            "--task",
            &dep_id,
            "--json",
        ])
        .output()
        .expect("preview in owning workspace");
    assert!(
        preview.status.success(),
        "preview in owning workspace failed: {}",
        String::from_utf8_lossy(&preview.stderr)
    );
    let doc = parse_json_stdout(&preview);
    assert_eq!(doc["dry_run"], true);
    assert_eq!(doc["missing_entries"], 1);
    assert_eq!(doc["entries"][0]["task_id"], dep_id);
}
