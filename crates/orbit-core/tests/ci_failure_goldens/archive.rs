//! Historical broad keys must not transfer an archive to a different cause.

use orbit_core::app::task;
use orbit_engine::Dispatch;

use super::*;

const DOWNLOAD: &str = "error: failed to download `aho-corasick` from registry\nCaused by: invalid argument while writing .cargo-ok (illegal byte sequence)";

const CODE: &str = "error: fields `stdout` and `stdout_over_cap` are never read\n --> crates/orbit-exec/src/build_sandbox/supervise.rs:25:5\n = note: `-D dead-code` implied by `-D warnings`";

#[test]
fn incomplete_archive_identity_holds_without_attributing_a_cover() {
    if !isolated("archive::incomplete_archive_identity_holds_without_attributing_a_cover") {
        return;
    }
    let (_root, runtime, commits) = operator_fixture("");
    let wrapper = "##[error]Process completed with exit code 1.";
    let first = file(&runtime, vec![failure(wrapper, 0, &commits[0])]);
    let owner = first["filed"][0]["task_id"].as_str().unwrap();
    let identity = CiFailureIdentity::from_history(&history(&runtime, owner))
        .unwrap()
        .unwrap();
    assert_eq!(identity.signature, None);
    assert_eq!(identity.excerpt_signature.unwrap().signature, None);
    let cover = add_titled(&runtime, "Unverified cover");
    archive_owner(&runtime, owner, TaskStatus::Archived, Some(&cover.id));
    for (index, commit) in commits.iter().enumerate().skip(1) {
        let held = file(&runtime, vec![failure(wrapper, index, commit)]);
        assert_eq!(held["filed_count"], 0, "{held}");
        assert_eq!(
            held["withheld"][0]["reason"],
            "archive_identity_unavailable"
        );
        assert!(held["withheld"][0].get("cover").is_none(), "{held}");
        assert!(held["withheld"][0]["owner"].is_null(), "{held}");
        assert_eq!(held["withheld"][0]["candidate_owner"], owner);
    }
}

#[test]
fn automatic_pilot_archive_reports_the_status_actor_without_rewriting_history() {
    if !isolated(
        "archive::automatic_pilot_archive_reports_the_status_actor_without_rewriting_history",
    ) {
        return;
    }
    let (_root, runtime, commits) = operator_fixture(
        "[workflow]\nbase_branch = \"main\"\ndefault_crew = \"fixture\"\n[crews.fixture]\nmodel = \"fixture-model\"\nprovider = \"codex\"\nbackend = \"cli\"\n",
    );
    let repo = &runtime.base().paths().repo_root;
    let output = git_test_support::command()
        .args(["branch", "-f", "main", &commits[2]])
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let first = file(&runtime, vec![failure(DOWNLOAD, 0, &commits[0])]);
    let owner = first["filed"][0]["task_id"].as_str().unwrap();
    let prepared = orbit_core::test_support::EngineHost::new(&runtime)
        .run_deterministic(
            "prepare_task_pilot",
            &json!({}),
            &json!({
                "workspace_path": repo, "task_ids": [owner], "base_branch": "main",
            }),
            ToolContext::default(),
        )
        .unwrap();
    let revision = prepared["source"]["source_revision"].as_str().unwrap();
    let tree = git_test_support::command()
        .args(["rev-parse", &format!("{revision}^{{tree}}")])
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(tree.status.success());
    let evidence = format!("The registry finding is resolved by commit {}.", commits[2]);
    let applied = orbit_core::test_support::EngineHost::new(&runtime)
        .run_deterministic("apply_task_pilot_results", &json!({}), &json!({
        "workspace_path": repo, "prepared": prepared,
        "ci_sweep_filing": first["filed"][0], "promotion_authorized": true,
        "results": [{"partition_index": 0, "task_ids": [owner],
            "observed_revision": revision, "observed_tree": String::from_utf8(tree.stdout).unwrap().trim(),
            "tasks": [{"task_id": owner, "context_files_after": [],
                "disposition": "verified_no_diff", "evidence": evidence,
                "already_landed": null, "duplicate_of": null,
                "recommended_crew": "fixture", "recommended_complexity": "low", "confidence": "high",
                "assessment_rationale": "The cited later commit resolves the finding.",
                "validation_approach": "Read the archive history and file the recurrence.",
                "evidence_gaps": [], "reassessment_triggers": [], "blocked_by": [],
                "adr_conflicts": [], "utility_warnings": [], "surface_warnings": [],
            }]}],
    }), ToolContext::default()).unwrap();
    assert_eq!(
        task::get_task(runtime.stored(), owner).unwrap().status,
        TaskStatus::Archived,
        "{applied}"
    );
    let history = task::get_task_history(runtime.stored(), owner).unwrap();
    assert_eq!(
        history
            .iter()
            .rev()
            .find(|entry| entry.to_status == Some(TaskStatus::Archived))
            .unwrap()
            .by,
        "system"
    );
    let comments = task::get_task_comments(runtime.stored(), owner).unwrap();
    let held = file(&runtime, vec![failure(DOWNLOAD, 1, &commits[1])]);
    assert_eq!(held["filed_count"], 0, "{held}");
    assert_eq!(held["withheld"][0]["reason"], "automation_archived");
    assert_eq!(held["withheld"][0]["archive_actor"], "system");
    assert_eq!(
        task::get_task_history(runtime.stored(), owner).unwrap(),
        history
    );
    assert_eq!(
        task::get_task_comments(runtime.stored(), owner).unwrap(),
        comments
    );
}

#[test]
fn archived_download_does_not_suppress_a_distinct_code_diagnostic() {
    if !isolated("archive::archived_download_does_not_suppress_a_distinct_code_diagnostic") {
        return;
    }
    #[derive(Debug)]
    enum ArchiveIdentity {
        DescriptionOnly,
        LegacyDecision,
        TypedExcerpt,
    }
    // The archived owner has the new cluster's broad key but retains registry/download evidence.
    for status in [TaskStatus::Archived, TaskStatus::Rejected] {
        for shape in [
            ArchiveIdentity::DescriptionOnly,
            ArchiveIdentity::LegacyDecision,
            ArchiveIdentity::TypedExcerpt,
        ] {
            let (_root, runtime, commits) = operator_fixture("");
            let (_probe_root, probe) = bare_runtime();
            let key = file(&probe, vec![failure(CODE, 1, &commits[1])])["filed"][0]["failure_key"]
                .as_str()
                .unwrap()
                .to_string();
            let first = file(&runtime, vec![failure(DOWNLOAD, 0, &commits[0])]);
            let original = first["filed"][0]["task_id"].as_str().unwrap();
            let task = task::get_task(runtime.stored(), original).unwrap();
            let covered = !matches!(shape, ArchiveIdentity::DescriptionOnly);
            let description = match shape {
                ArchiveIdentity::DescriptionOnly => task.description,
                ArchiveIdentity::LegacyDecision => task
                    .description
                    .lines()
                    .filter(|line| !line.starts_with("- Normalized error signature"))
                    .collect::<Vec<_>>()
                    .join("\n"),
                ArchiveIdentity::TypedExcerpt => {
                    format!("\n## Failed-step log excerpt\n\n```\n{CODE}\n```\n")
                }
            };
            let historical = task::add_task(
                &runtime,
                TaskAddParams {
                    title: task.title,
                    description,
                    tags: vec!["ci-failure-sweep".into(), format!("ci-failure:{key}")],
                    creation_decision: covered.then(|| {
                        let old_decision = json!({
                            "kind": "ci_failure_identity",
                            "failure_key": key,
                            "compiler_cause_digest": null,
                            "open_compiler_set": null,
                            "signature": null,
                            "tested_commit": commits[0],
                            "sources": [],
                        });
                        let mut decision: TaskDecision =
                            serde_json::from_value(old_decision.clone()).unwrap();
                        assert_eq!(serde_json::to_value(&decision).unwrap(), old_decision);
                        if matches!(shape, ArchiveIdentity::TypedExcerpt)
                            && let TaskDecision::CiFailureIdentity(identity) = &mut decision
                        {
                            let filed =
                                CiFailureIdentity::from_history(&history(&runtime, original))
                                    .unwrap()
                                    .unwrap();
                            let excerpt = filed.excerpt_signature.unwrap();
                            assert!(excerpt.complete && excerpt.signature.is_some());
                            identity.excerpt_signature = Some(excerpt);
                        }
                        decision
                    }),
                    system_created: true,
                    ..Default::default()
                },
            )
            .unwrap();
            let cover = covered.then(|| add_titled(&runtime, "Registry repair"));
            if status == TaskStatus::Rejected {
                // A rejected collision must not transfer ownership through
                // the shared deduper's inbound supersedes relation either.
                let superseding = add_titled(&runtime, "Download owner");
                task::update_task_as_human(
                    &runtime,
                    &superseding.id,
                    TaskUpdateParams {
                        relations: Some(vec![orbit_types::task::TaskRelation {
                            relation_type: orbit_types::task::TaskRelationType::Supersedes,
                            target: historical.id.clone(),
                            regression: None,
                        }]),
                        ..Default::default()
                    },
                    "human:fixture".into(),
                )
                .unwrap();
            }
            archive_owner(
                &runtime,
                &historical.id,
                status,
                cover.as_ref().map(|task| task.id.as_str()),
            );
            let history = task::get_task_history(runtime.stored(), &historical.id).unwrap();
            let observed = file(&runtime, vec![failure(CODE, 1, &commits[1])]);
            assert_eq!(
                observed["filed_count"], 1,
                "{status:?}, {shape:?}: {observed}"
            );
            assert!(
                observed["withheld"].as_array().unwrap().is_empty(),
                "{observed}"
            );
            let repair = task::get_task(
                runtime.stored(),
                observed["filed"][0]["task_id"].as_str().unwrap(),
            )
            .unwrap();
            assert!(repair.description.contains("stdout_over_cap"));
            assert!(repair.description.contains(&commits[1]));
            assert!(!repair.description.contains("aho-corasick"));
            assert_eq!(
                task::get_task_history(runtime.stored(), &historical.id).unwrap(),
                history
            );
            let repeat = file(&runtime, vec![failure(CODE, 2, &commits[2])]);
            assert_eq!(repeat["filed_count"], 0, "{repeat}");
            assert_eq!(repeat["skipped_existing"][0]["task_id"], repair.id);
        }
    }
}

fn find_task_bundle_dir(root: &Path, task_id: &str) -> PathBuf {
    let mut stack = vec![root.join("tasks/workspaces")];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            if path.file_name().and_then(|name| name.to_str()) == Some(task_id)
                && path.join("events.jsonl").is_file()
            {
                return path;
            }
            stack.push(path);
        }
    }
    panic!("task bundle dir for {task_id} under {root:?}");
}

fn first_artifact_blob(bundle_dir: &Path) -> PathBuf {
    let mut stack = vec![bundle_dir.join("artifacts/files")];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else {
                return path;
            }
        }
    }
    panic!("artifact blob under {bundle_dir:?}");
}

#[test]
fn unrelated_archive_unreadable_artifact_allows_compiler_filing() {
    if !isolated("archive::unrelated_archive_unreadable_artifact_allows_compiler_filing") {
        return;
    }
    for (status, remove_blob) in [(TaskStatus::Archived, true), (TaskStatus::Rejected, false)] {
        let (_root, runtime, commits) = operator_fixture("");
        let first = file(&runtime, vec![failure(&e0425_foo(300), 0, &commits[0])]);
        let unrelated = first["filed"][0]["task_id"].as_str().unwrap().to_string();
        patch_task(&runtime, &unrelated, |p| {
            let artifact = TaskArtifact::from_text("notes/report.txt", "unrelated payload");
            p.upsert_artifacts = vec![artifact];
        });
        archive_owner(&runtime, &unrelated, status, None);
        let unrelated_history = history(&runtime, &unrelated);
        assert!(
            CiFailureIdentity::from_history(&unrelated_history)
                .unwrap()
                .is_some(),
            "{status:?}"
        );

        let blob = first_artifact_blob(&find_task_bundle_dir(
            &runtime.base().global_root(),
            &unrelated,
        ));
        if remove_blob {
            std::fs::remove_file(&blob).unwrap();
        } else {
            std::fs::write(&blob, b"tampered artifact payload").unwrap();
        }
        assert!(
            task::get_task_artifact(runtime.stored(), &unrelated, "notes/report.txt").is_err(),
            "{status:?}: requested artifact retrieval must still validate payload"
        );
        assert!(
            task::get_task_artifacts(runtime.stored(), &unrelated).is_err(),
            "{status:?}: full artifact retrieval must still validate payloads"
        );

        let compiler_log = sandbox_at(277, 25);
        let filed = file(&runtime, vec![failure(&compiler_log, 1, &commits[1])]);
        assert_filed(
            &filed,
            1,
            &format!("{status:?}: unrelated unreadable artifact"),
        );
        assert_empty(&filed, "withheld", &format!("{status:?}"));
        let compiler_owner = filed_id(&filed, 0).to_string();
        assert_ne!(compiler_owner, unrelated);
        assert!(task_desc(&runtime, &compiler_owner).contains("git_sandbox"));
        assert_eq!(history(&runtime, &unrelated), unrelated_history);

        // Matching compiler covers retain their provenance and coverage behavior.
        let cover = add_titled(&runtime, "Compiler repair cover");
        archive_owner(&runtime, &compiler_owner, status, Some(&cover.id));
        let shifted = sandbox_at(280, 28);
        let held = file(&runtime, vec![failure(&shifted, 2, &commits[2])]);
        assert_filed(&held, 0, &format!("{status:?}: matching compiler cover"));
        assert_covered(
            &held,
            "operator_cover_open",
            &compiler_owner,
            &cover.id,
            &format!("{status:?}"),
        );
        assert_eq!(held["withheld"][0]["archive_actor"], "human:fixture");
    }
}

#[test]
fn unrelated_archive_with_damaged_history_still_fails_strictly() {
    if !isolated("archive::unrelated_archive_with_damaged_history_still_fails_strictly") {
        return;
    }
    let (_root, runtime, commits) = operator_fixture("");
    let first = file(&runtime, vec![failure(&e0425_foo(300), 0, &commits[0])]);
    let unrelated = first["filed"][0]["task_id"].as_str().unwrap().to_string();
    archive_owner(&runtime, &unrelated, TaskStatus::Archived, None);

    let events_path =
        find_task_bundle_dir(&runtime.base().global_root(), &unrelated).join("events.jsonl");
    let mut damaged = b"{not valid jsonl\n".to_vec();
    damaged.extend_from_slice(&std::fs::read(&events_path).unwrap());
    std::fs::write(&events_path, damaged).unwrap();

    let err = file_input(
        &runtime,
        evidence_input(
            vec![failure(&sandbox_at(277, 25), 1, &commits[1])],
            json!({}),
        ),
    )
    .unwrap_err();
    assert!(
        err.to_string().contains(&unrelated),
        "damaged history must still fail strictly: {err}"
    );
}

#[test]
fn owners_recorded_with_random_temp_names_still_match_their_failure() {
    if !isolated("archive::owners_recorded_with_random_temp_names_still_match_their_failure") {
        return;
    }
    const LOG: &str = "error: no such file /tmp/.tmpabc1x9/out";
    const RERUN: &str = "error: no such file /tmp/.tmpq7rzk2/out";
    // Shipped before temp names were collapsed: the digest of workflow, job,
    // step and LOG exactly as written.
    const SHIPPED_KEY: &str = "23333e2d95f44d0b";

    let (_root, runtime, commits) = operator_fixture("");
    let open = add_sweep_task(&runtime, "Persisted sweep finding", "", SHIPPED_KEY);
    let repeat = file_one(&runtime, LOG, 0, &commits[0]);
    assert_filed(&repeat, 0, "open owner with the shipped key");
    assert_skipped(&repeat, &open.id, "open owner with the shipped key");

    for status in [TaskStatus::Archived, TaskStatus::Rejected] {
        let (_root, runtime, commits) = operator_fixture("");
        let recorded = task::add_task(
            &runtime,
            TaskAddParams {
                title: "Persisted sweep finding".into(),
                tags: vec![
                    "ci-failure-sweep".into(),
                    format!("{CI_FAILURE_KEY_TAG_PREFIX}{SHIPPED_KEY}"),
                ],
                creation_decision: Some(
                    serde_json::from_value(json!({
                        "kind": "ci_failure_identity",
                        "failure_key": SHIPPED_KEY,
                        "compiler_cause_digest": null,
                        "open_compiler_set": null,
                        "signature": LOG,
                        "tested_commit": commits[0],
                        "sources": [],
                    }))
                    .unwrap(),
                ),
                system_created: true,
                ..Default::default()
            },
        )
        .unwrap();
        archive_owner(&runtime, &recorded.id, status, None);
        let held = file_one(&runtime, LOG, 1, &commits[1]);
        assert_filed(&held, 0, "closed owner with the shipped signature");
        assert_str(&held["withheld"][0], "reason", "operator_archived");
        assert_str(&held["withheld"][0], "owner", &recorded.id);
    }

    // New filings share one owner whatever name the run drew.
    let (_root, runtime, commits) = operator_fixture("");
    let first = file_one(&runtime, LOG, 0, &commits[0]);
    let rerun = file_one(&runtime, RERUN, 1, &commits[1]);
    assert_filed(&rerun, 0, "rerun with another temp name");
    assert_skipped(&rerun, filed_id(&first, 0), "rerun with another temp name");
}
