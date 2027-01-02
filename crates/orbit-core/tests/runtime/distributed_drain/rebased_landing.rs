//! A before-landing handoff the owner merged after its landing branch moved
//! is still covered when the provider merged the reviewed head and the
//! landing is exactly the reviewed change carried cleanly onto the moved base
//! [ORB-15193]. A conflicting base change or a head pushed after the review
//! stays an after-landing obligation.

use orbit_automation::review::REBASED_CLEAN_ASSURANCE;
use orbit_core::app::task;
use orbit_core::unit::landing;
use orbit_engine::HostEnvironment;
use orbit_engine::{ReviewGate, RunLifecycle};
use orbit_store::contract::{
    AdmissionIdentity, AdmissionLookup, AdmissionOrdering, AdmissionRequest,
    AdmissionReviewContract, AdmissionRunContext, AdmissionShipContract, ExecutionLocation,
};
use orbit_store::maintenance::task_registry::{TaskRegistryStore, task_registry_path};
use orbit_store::{AdmissionCall, TaskCoordination};
use orbit_types::task::{
    LightDeliveryDecision, LightDeliveryJudgement, SKIP_REVIEW_TAG, SKIP_VALIDATION_TAG,
    TaskEnvelopeV2,
};
use orbit_types::workflow::automation::AutomationState;

use super::before_pr::{ReviewedHandoff, revision};
use super::*;
use crate::admission_test_support::{
    admission_request, admission_review_contract, admission_ship_contract,
};

/// Land an unrelated change on `main` as pull request #41 after the review
/// settled, so the reviewed base is no longer the landing base.
fn advance_main(reviewed: &ReviewedHandoff, file: &str, content: &str) {
    std::fs::write(reviewed.repo.join(file), content).unwrap();
    git(&reviewed.repo, &["add", "-A"]);
    git(&reviewed.repo, &["commit", "-q", "-m", "Unrelated #41"]);
    let head = git(&reviewed.repo, &["rev-parse", "HEAD"])
        .trim()
        .to_string();
    reviewed.merged_pull_request(41, &head);
}

fn pending_keys(state: &AutomationState) -> Vec<&str> {
    state
        .pending
        .iter()
        .map(|delivery| delivery.key.as_str())
        .collect()
}

/// The reviewed head squash-lands onto a base an unrelated pull request
/// advanced. The landing is the conflict-free merge of the reviewed change
/// onto that base, so the after-landing consumer excludes it under the
/// distinct `rebased_clean` assurance and queues only the unrelated landing.
fn a_before_landing_handoff_squashed_onto_a_moved_base_is_excluded_as_rebased_clean() {
    let reviewed = ReviewedHandoff::accept(ReviewTiming::BeforeLanding);
    advance_main(&reviewed, "src/other.rs", "fn other() {}\n");
    let landed = reviewed.squash_merge(42, &reviewed.candidate.commit);
    assert_ne!(
        revision(&reviewed.repo, &landed).tree,
        reviewed.candidate.tree,
        "the landing is not the reviewed tree byte for byte"
    );

    let state = reviewed.observe();
    assert_eq!(
        pending_keys(&state),
        vec!["pr:owner/repository:main:41"],
        "{state:#?}"
    );
    let [excluded] = state.excluded.as_slice() else {
        panic!("one exclusion expected: {state:#?}");
    };
    assert_eq!(excluded.delivery.key, "pr:owner/repository:main:42");
    assert_eq!(excluded.delivery.after.commit, landed);
    assert_eq!(excluded.exclusion.assurance, REBASED_CLEAN_ASSURANCE);
    assert_eq!(
        excluded.exclusion.attempt_id,
        reviewed.certificate.attempt_id
    );
    assert_eq!(
        excluded.exclusion.final_candidate_tree,
        reviewed.candidate.tree
    );
}

/// Neither a base change the reviewed patch conflicts with, resolved by hand
/// at landing, nor a head pushed after the review settled is covered by the
/// rebased-clean rule: both landings stay pending for after-landing review.
fn a_conflicting_base_or_a_head_pushed_after_review_stays_pending() {
    // The base rewrote the line the reviewed patch extends; the landing is a
    // hand resolution the reviewer never saw, under the reviewed head.
    let reviewed = ReviewedHandoff::accept(ReviewTiming::BeforeLanding);
    advance_main(&reviewed, "src/work.rs", "fn work() { base() }\n");
    std::fs::write(
        reviewed.repo.join("src/work.rs"),
        "fn work() { base() }\n// reviewed\n",
    )
    .unwrap();
    git(&reviewed.repo, &["commit", "-q", "-am", "Squash-merge #42"]);
    reviewed.merged_pull_request(42, &reviewed.candidate.commit);
    let state = reviewed.observe();
    assert!(state.excluded.is_empty(), "conflict: {state:#?}");
    assert_eq!(
        pending_keys(&state),
        vec!["pr:owner/repository:main:41", "pr:owner/repository:main:42"],
        "conflict: {state:#?}"
    );

    // A commit pushed after the review leaves the reviewed tree unchanged,
    // so the landing equals the clean merge; the provider merged a head that
    // was never reviewed, and that alone keeps it pending.
    let reviewed = ReviewedHandoff::accept(ReviewTiming::BeforeLanding);
    advance_main(&reviewed, "src/other.rs", "fn other() {}\n");
    git(&reviewed.repo, &["checkout", "-q", &reviewed.branch]);
    git(
        &reviewed.repo,
        &["commit", "-q", "--allow-empty", "-m", "Pushed after review"],
    );
    let later = git(&reviewed.repo, &["rev-parse", "HEAD"])
        .trim()
        .to_string();
    git(&reviewed.repo, &["checkout", "-q", "main"]);
    reviewed.squash_merge(42, &later);
    let state = reviewed.observe();
    assert!(state.excluded.is_empty(), "later head: {state:#?}");
    assert_eq!(
        pending_keys(&state),
        vec!["pr:owner/repository:main:41", "pr:owner/repository:main:42"],
        "later head: {state:#?}"
    );
}

/// Both a recorded stop and a terminal owner job whose attempt remains
/// dispatched retain the foreign before-landing certificate. Already-merged
/// readback completes without another merge or replacement of the leaf binding.
fn public_retry_reconciles_an_already_merged_native_handoff_without_merging_again() {
    for stop in [true, false] {
        retry_native_handoff(false, true, stop);
    }
}

fn public_retry_adopts_an_already_merged_clean_provider_base_update() {
    retry_native_handoff(true, true, true);
}

fn public_retry_adopts_a_clean_provider_base_update_and_lands_normally() {
    retry_native_handoff(true, false, true);
}

fn handoff_ci_history_uses_the_claim_scoped_mutation() {
    use orbit_core::app::task::TaskUpdateParams;

    let reviewed = ReviewedHandoff::accept(ReviewTiming::BeforeLanding);
    let owner = &reviewed.owner;
    let claim_id = orbit_core::app::review::distributed_claim_console(owner).unwrap()["claims"][0]
        ["claim_id"]
        .as_str()
        .unwrap()
        .to_string();
    let accepted =
        orbit_core::app::review::accepted_task_handoff(owner.stored(), &claim_id).unwrap();
    let expected = orbit_core::app::review::ExpectedCandidate {
        candidate_commit: accepted.handoff.candidate.candidate.commit.clone(),
        base_commit: accepted.handoff.candidate.base.commit.clone(),
    };
    orbit_core::app::review::approve_handoff_as_operator(
        owner,
        &accepted.handoff_id,
        &expected,
        "operator",
        "approve-ci-history",
    )
    .unwrap();
    let landing = ClaimInvocation::trusted_operator(
        accepted.handoff.task_id.clone(),
        accepted.handoff.claim_id.clone(),
        "owner-landing".into(),
    );
    task::mutate_execution_claim(
        owner.host(),
        Some(&landing),
        "dispatch-ci-history",
        &ClaimMutation::DispatchLanding {
            handoff_id: accepted.handoff_id.clone(),
            job_run_id: None,
        },
    )
    .unwrap();

    for (event, note) in [
        ("ci_check_rerun", r#"{"run_id":7}"#),
        ("ci_base_suspect", r#"{"check":"CI"}"#),
        (
            "ci_infrastructure_retry_backoff",
            r#"{"classification":"transient","not_before_ms":123456}"#,
        ),
        (
            "ci_infrastructure_retry_exhausted",
            r#"{"classification":"transient","attempts":3}"#,
        ),
    ] {
        ReviewGate::record_handoff_landing_history(
            &orbit_core::test_support::EngineHost::new(owner),
            &accepted.handoff_id,
            event,
            note,
        )
        .unwrap();
    }
    let history = task::get_task_history(owner.stored(), &accepted.handoff.task_id).unwrap();
    for (event, note) in [
        ("ci_check_rerun", r#"{"run_id":7}"#),
        ("ci_base_suspect", r#"{"check":"CI"}"#),
        (
            "ci_infrastructure_retry_backoff",
            r#"{"classification":"transient","not_before_ms":123456}"#,
        ),
        (
            "ci_infrastructure_retry_exhausted",
            r#"{"classification":"transient","attempts":3}"#,
        ),
    ] {
        assert!(
            history
                .iter()
                .any(|row| row.event == event && row.note.as_deref() == Some(note)),
            "the handed-off claim records {event} through its scoped mutation"
        );
    }

    let unscoped = RunLifecycle::apply_task_automation_update(
        &orbit_core::test_support::EngineHost::new(owner),
        &accepted.handoff.task_id,
        orbit_engine::TaskAutomationUpdate {
            append_history: vec![orbit_types::task::TaskHistoryEntry {
                actor: None,
                at: Utc::now(),
                by: "system".into(),
                event: "unscoped-test-event".into(),
                note: Some("must remain fenced".into()),
                from_status: None,
                to_status: None,
                operation_id: None,
                decision: None,
                surface: None,
                caller: None,
            }],
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(
        unscoped
            .to_string()
            .contains("active execution claim requires a claim-scoped mutation"),
        "unscoped automation history remains fenced: {unscoped}"
    );
    assert!(
        task::update_task_as_human(
            owner,
            &accepted.handoff.task_id,
            TaskUpdateParams {
                tags: Some(vec!["operator-change".into()]),
                ..Default::default()
            },
            "human:fixture".into(),
        )
        .unwrap_err()
        .to_string()
        .contains("active execution claim requires a claim-scoped mutation"),
        "other unscoped task commits remain fenced"
    );

    let mutation = ClaimMutation::RecordLandingHistory {
        handoff_id: accepted.handoff_id.clone(),
        event: "ci_check_rerun".into(),
        note: "wrong invocation".into(),
        decision: None,
    };
    let other_claim = ClaimInvocation::trusted_operator(
        accepted.handoff.task_id.clone(),
        "different-claim".into(),
        "owner-landing".into(),
    );
    assert!(
        task::mutate_execution_claim(owner.host(), Some(&other_claim), "wrong-claim", &mutation)
            .is_err(),
        "a scoped mutation for another claim is refused"
    );
    let wrong_run = ClaimInvocation::trusted_worker(
        accepted.handoff.task_id.clone(),
        accepted.handoff.claim_id.clone(),
        accepted.handoff.machine_id.clone(),
        Some(orbit_store::contract::ClaimRun {
            machine_id: accepted.handoff.machine_id.clone(),
            run_id: "different-run".into(),
        }),
    );
    assert!(
        task::mutate_execution_claim(owner.host(), Some(&wrong_run), "wrong-run", &mutation)
            .is_err(),
        "a scoped mutation for another run is refused"
    );
    assert!(
        ReviewGate::record_handoff_landing_history(
            &orbit_core::test_support::EngineHost::new(owner),
            &accepted.handoff_id,
            "other_history_event",
            "must be refused",
        )
        .is_err(),
        "the scoped history capability rejects every event outside its supported-event allowlist"
    );
    let wrong_handoff = ClaimMutation::RecordLandingHistory {
        handoff_id: "different-handoff".into(),
        event: "ci_check_rerun".into(),
        note: "must be refused".into(),
        decision: None,
    };
    assert!(
        task::mutate_execution_claim(
            owner.host(),
            Some(&landing),
            "wrong-handoff",
            &wrong_handoff
        )
        .is_err(),
        "the scoped mutation rejects a different handoff identity"
    );
    let final_history = task::get_task_history(owner.stored(), &accepted.handoff.task_id).unwrap();
    assert_eq!(
        final_history
            .iter()
            .filter(|row| row.event == "ci_check_rerun" || row.event == "ci_base_suspect")
            .count(),
        2,
        "refused mutations append no history rows"
    );
}

fn retry_native_handoff(base_update: bool, already_merged: bool, stop: bool) {
    let reviewed = ReviewedHandoff::accept_with_commands(
        ReviewTiming::BeforeLanding,
        vec!["test -f src/work.rs".into()],
    );
    let owner = &reviewed.owner;
    let console = orbit_core::app::review::distributed_claim_console(owner).unwrap();
    let claim = &console["claims"][0];
    let claim_id = claim["claim_id"].as_str().unwrap();
    let accepted =
        orbit_core::app::review::accepted_task_handoff(owner.stored(), claim_id).unwrap();
    let original = task::get_task(owner.stored(), &accepted.handoff.task_id).unwrap();
    assert_eq!(
        accepted.required_commands,
        owner.base().workflow_required_validation_commands()
    );
    assert_eq!(
        accepted.handoff.validation.len(),
        1,
        "native evidence is pinned before the provider moves the head"
    );

    let jobs = owner.base().global_root().join("resources/jobs");
    std::fs::create_dir_all(&jobs).unwrap();
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/jobs/task_landing_pipeline.yaml"),
        jobs.join("task_landing_pipeline.yaml"),
    )
    .unwrap();
    orbit_core::test_support::install_substitute_pipeline_worker(["true".to_string()]);
    orbit_core::app::review::approve_handoff_as_operator(
        owner,
        &accepted.handoff_id,
        &orbit_core::app::review::ExpectedCandidate {
            candidate_commit: accepted.handoff.candidate.candidate.commit.clone(),
            base_commit: accepted.handoff.candidate.base.commit.clone(),
        },
        "operator",
        "approve-native-retry",
    )
    .unwrap();
    if stop {
        ReviewGate::record_handoff_landing(
            &orbit_core::test_support::EngineHost::new(owner),
            &orbit_engine::HandoffLandingUpdate {
                handoff_id: accepted.handoff_id.clone(),
                step: orbit_engine::HandoffLandingStep::Stop { repairable: false },
                observed: None,
                evidence: "provider review was not satisfied at the first owner attempt".into(),
            },
        )
        .unwrap();
    }
    let stopped = landing::landing_attempts(owner.stored()).unwrap().remove(0);
    orbit_core::runtime::JobRuns::shared(
        owner.stored().sqlite_store().unwrap(),
        owner.base().workspace_id().unwrap(),
    )
    .finalize_job_run(
        stopped.job_run_id.as_deref().unwrap(),
        JobRunState::Cancelled,
        Utc::now(),
        None,
    )
    .unwrap();

    let automatic = !base_update && !already_merged;
    if automatic {
        advance_main(
            &reviewed,
            ".github/workflows/ci.yml",
            "name: CI\non:\n  pull_request:\n    branches: [main]\njobs:\n  protected:\n    name: Protected (${{ matrix.language }})\n    strategy:\n      matrix:\n        language: [rust]\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo check\n",
        );
    }
    // [ORB-19393] An operator's second update-branch merge on top of the
    // first is still the accepted candidate plus base merges.
    let provider_head = if base_update {
        for (file, content) in [
            ("src/other.rs", "fn other() {}\n"),
            ("src/later.rs", "fn later() {}\n"),
        ] {
            advance_main(&reviewed, file, content);
            git(&reviewed.repo, &["checkout", "-q", &reviewed.branch]);
            git(
                &reviewed.repo,
                &["merge", "--no-ff", "-qm", "Provider base update", "main"],
            );
            git(&reviewed.repo, &["checkout", "-q", "main"]);
        }
        git(&reviewed.repo, &["checkout", "-q", &reviewed.branch]);
        let head = revision(&reviewed.repo, "HEAD").commit;
        git(&reviewed.repo, &["checkout", "-q", "main"]);
        head
    } else {
        reviewed.candidate.commit.clone()
    };
    let merge = already_merged.then(|| reviewed.squash_merge(42, &provider_head));
    // Preserve the provider slug when Git's fixture redirect resolves its URL.
    let remote = reviewed.repo.parent().unwrap().join("owner/repository.git");
    std::fs::create_dir_all(remote.parent().unwrap()).unwrap();
    git(
        remote.parent().unwrap(),
        &[
            "clone",
            "-q",
            "--bare",
            reviewed.repo.to_str().unwrap(),
            remote.to_str().unwrap(),
        ],
    );
    git(
        &reviewed.repo,
        &[
            "config",
            "--unset",
            &format!(
                "url.{}.insteadOf",
                reviewed.repo.with_file_name("origin.git").display()
            ),
        ],
    );
    git(
        &reviewed.repo,
        &[
            "config",
            &format!("url.{}.insteadOf", remote.display()),
            "https://github.com/owner/repository.git",
        ],
    );
    let provider = PathBuf::from(std::env::var("HOME").unwrap()).join("bin/gh");
    let response = provider.with_extension("json");
    std::fs::write(
        &response,
        json!({
            "number": 42,
            "author": {"login": "fixture"},
            "state": "MERGED",
            "mergedAt": "2026-10-14T16:34:09Z",
            "headRefName": reviewed.branch,
            "headRefOid": provider_head,
            "baseRefName": "main",
            "mergeCommit": {"oid": merge},
            "url": "https://github.com/owner/repository/pull/42",
            "mergeStateStatus": "UNKNOWN",
            "reviewDecision": "",
            "statusCheckRollup": [],
        })
        .to_string(),
    )
    .unwrap();
    // Every command is captured; this forge refuses any mutation, including
    // pr merge, rerun, branch update or an administrative bypass.
    std::fs::write(&provider, format!("#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}.calls'\n[ \"$1 $2 $3\" = 'pr view 42' ] || exit 1\nexec cat '{}'\n", provider.display(), response.display())).unwrap();
    if !already_merged {
        let forge = reviewed.repo.parent().unwrap().join("forge");
        std::fs::create_dir_all(&forge).unwrap();
        for (name, value) in [
            ("remote", remote.to_str().unwrap()),
            ("slug", "owner/repository"),
            ("pr-head", reviewed.branch.as_str()),
            ("pr-base", "main"),
            ("old-base", accepted.handoff.candidate.base.commit.as_str()),
        ] {
            std::fs::write(forge.join(name), value).unwrap();
        }
        if base_update {
            std::fs::write(forge.join("base-applied"), "yes").unwrap();
        }
        if automatic {
            let registry = orbit_store::maintenance::task_registry::TaskRegistryStore::open(
                &orbit_store::maintenance::task_registry::task_registry_path(
                    &owner.base().global_root(),
                ),
            )
            .unwrap();
            let binding = registry
                .find_task_binding(&accepted.handoff.task_id)
                .unwrap()
                .unwrap();
            std::fs::write(
                forge.join("owner-events"),
                binding
                    .canonical_path
                    .join(orbit_types::task::TASK_EVENTS_FILE_NAME)
                    .to_str()
                    .unwrap(),
            )
            .unwrap();
        }
        let script = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../orbit-engine/tests/engine/pr_landing/fixtures/base-refresh-forge.sh"),
        )
        .unwrap();
        std::fs::write(
            &provider,
            script.replace("__FORGE__", forge.to_str().unwrap()),
        )
        .unwrap();
    }
    let request = json!({
        "workspace": owner.base().workspace_id().unwrap(), "handoff_id": accepted.handoff_id,
        "expected_candidate_commit": accepted.handoff.candidate.candidate.commit,
        "expected_base_commit": accepted.handoff.candidate.base.commit,
        "expected_latest_attempt": stopped.attempt, "expected_latest_state":stopped.state,
        "reason":"provider reports the unchanged native head already merged", "request_key":"native-reconcile-1",
    });
    if base_update {
        assert!(
            orbit_engine::observe_published_candidate(
                &orbit_core::test_support::EngineHost::new(owner),
                &reviewed.repo,
                &accepted.handoff.candidate
            )
            .is_err(),
            "initial acceptance never adopts a different head"
        );
    }
    if base_update && already_merged {
        let pristine: Value = serde_json::from_slice(&std::fs::read(&response).unwrap()).unwrap();
        let base_side = git(
            &reviewed.repo,
            &["rev-parse", &format!("{provider_head}^2")],
        )
        .trim()
        .to_string();
        let non_merge = git(
            &reviewed.repo,
            &[
                "commit-tree",
                &reviewed.candidate.tree,
                "-p",
                &reviewed.candidate.commit,
                "-m",
                "Unreviewed source",
            ],
        )
        .trim()
        .to_string();
        let dirty = git(
            &reviewed.repo,
            &[
                "commit-tree",
                &reviewed.candidate.tree,
                "-p",
                &reviewed.candidate.commit,
                "-p",
                &base_side,
                "-m",
                "Dirty provider tree",
            ],
        )
        .trim()
        .to_string();
        let foreign_parent = git(
            &reviewed.repo,
            &[
                "commit-tree",
                &reviewed.candidate.tree,
                "-p",
                &base_side,
                "-m",
                "Foreign base",
            ],
        )
        .trim()
        .to_string();
        let multiple = git(
            &reviewed.repo,
            &[
                "commit-tree",
                &reviewed.candidate.tree,
                "-p",
                &reviewed.candidate.commit,
                "-p",
                &base_side,
                "-p",
                &foreign_parent,
                "-m",
                "Three parents",
            ],
        )
        .trim()
        .to_string();
        let foreign_tree = git(
            &reviewed.repo,
            &[
                "merge-tree",
                "--write-tree",
                &reviewed.candidate.commit,
                &foreign_parent,
            ],
        )
        .trim()
        .to_string();
        let foreign = git(
            &reviewed.repo,
            &[
                "commit-tree",
                &foreign_tree,
                "-p",
                &reviewed.candidate.commit,
                "-p",
                &foreign_parent,
                "-m",
                "Foreign base merge",
            ],
        )
        .trim()
        .to_string();
        for (field, value) in [
            ("headRefOid", json!(non_merge)),
            ("headRefOid", json!(dirty)),
            ("headRefOid", json!(multiple)),
            ("headRefOid", json!(foreign)),
            ("headRefName", json!("foreign/branch")),
            ("baseRefName", json!("foreign/base")),
            ("number", json!(43)),
            (
                "url",
                json!("https://github.com/foreign/repository/pull/42"),
            ),
            ("mergeCommit", Value::Null),
            ("mergeCommit", json!({"oid":"f".repeat(40)})),
            (
                "mergeCommit",
                json!({"oid":accepted.handoff.candidate.base.commit}),
            ),
        ] {
            let mut changed = pristine.clone();
            changed[field] = value;
            std::fs::write(&response, changed.to_string()).unwrap();
            assert!(
                orbit_core::test_support::EngineHost::new(owner)
                    .run_tool_with_context(
                        "orbit.task.retry_handoff",
                        request.clone(),
                        ToolContext {
                            session_context: ToolSessionContext {
                                effective_capabilities: BTreeSet::from([McpCapability::Operator]),
                                ..Default::default()
                            },
                            ..Default::default()
                        }
                    )
                    .is_err(),
                "{field} refuses before dispatch"
            );
            assert_eq!(
                landing::landing_attempts(owner.stored()).unwrap()[0],
                stopped,
                "refusal preserves original stop"
            );
        }
        std::fs::write(&response, pristine.to_string()).unwrap();
        let origin = git(&reviewed.repo, &["config", "--get", "remote.origin.url"])
            .trim()
            .to_string();
        git(
            &reviewed.repo,
            &[
                "remote",
                "set-url",
                "origin",
                "/nonexistent/owner/repository.git",
            ],
        );
        assert!(
            orbit_core::test_support::EngineHost::new(owner)
                .run_tool_with_context(
                    "orbit.task.retry_handoff",
                    request.clone(),
                    ToolContext {
                        session_context: ToolSessionContext {
                            effective_capabilities: BTreeSet::from([McpCapability::Operator]),
                            ..Default::default()
                        },
                        ..Default::default()
                    }
                )
                .is_err(),
            "cached proof cannot replace a fresh successful fetch"
        );
        git(&reviewed.repo, &["remote", "set-url", "origin", &origin]);
        assert_eq!(
            landing::landing_attempts(owner.stored()).unwrap()[0],
            stopped
        );
    }
    // Corrupt only this isolated fixture's certificate blob: the public retry
    // must re-read its pinned bytes. No handoff or authority row is rewritten.
    let manifest =
        task::get_task_artifact_manifest(owner.stored(), &accepted.handoff.task_id).unwrap();
    let certificate = manifest
        .iter()
        .find(|file| file.path == orbit_types::workflow::REVIEW_GATE_ARTIFACT)
        .unwrap();
    let registry = orbit_store::maintenance::task_registry::TaskRegistryStore::open(
        &orbit_store::maintenance::task_registry::task_registry_path(&owner.base().global_root()),
    )
    .unwrap();
    let binding = registry
        .find_task_binding(&accepted.handoff.task_id)
        .unwrap()
        .unwrap();
    let blob = binding
        .canonical_path
        .join(orbit_types::task::TASK_ARTIFACTS_DIR_NAME)
        .join(&certificate.blob);
    let native = manifest
        .iter()
        .find(|file| file.path == "validation/native-gate-0.json")
        .unwrap();
    let native_blob = binding
        .canonical_path
        .join(orbit_types::task::TASK_ARTIFACTS_DIR_NAME)
        .join(&native.blob);
    let history_before = task::get_task_history(owner.stored(), &accepted.handoff.task_id).unwrap();
    let native_bytes = std::fs::read(&native_blob).unwrap();
    std::fs::write(&native_blob, b"{}").unwrap();
    let update_request = orbit_types::workflow::PrBaseUpdateReservation {
        execution: accepted.handoff_id.clone(),
        repository: accepted.handoff.candidate.repository.clone(),
        pr_number: "42".into(),
        head_sha: accepted.handoff.candidate.candidate.commit.clone(),
        head_branch: accepted.handoff.candidate.source_branch.clone(),
        base_branch: accepted.handoff.candidate.base_branch.clone(),
        base_sha: accepted.handoff.candidate.base.commit.clone(),
        deadline_ms: u64::MAX,
        evidence: json!({"cause":"fixture-authority-control"}),
    };
    assert!(
        ReviewGate::admit_handoff_base_update(
            &orbit_core::test_support::EngineHost::new(owner),
            &accepted.handoff_id,
            &update_request
        )
        .is_err(),
        "native evidence is rechecked before reserving an external base update"
    );

    assert!(
        orbit_core::test_support::EngineHost::new(owner)
            .run_tool_with_context(
                "orbit.task.retry_handoff",
                request.clone(),
                ToolContext {
                    session_context: ToolSessionContext {
                        effective_capabilities: BTreeSet::from([McpCapability::Operator]),
                        ..Default::default()
                    },
                    ..Default::default()
                }
            )
            .is_err(),
        "unreadable pinned native evidence cannot dispatch a retry"
    );
    assert_eq!(
        landing::landing_attempts(owner.stored()).unwrap()[0],
        stopped
    );
    std::fs::write(&native_blob, native_bytes).unwrap();
    assert_eq!(
        task::get_task_history(owner.stored(), &accepted.handoff.task_id).unwrap(),
        history_before,
        "refused authority spends no base-update reservation"
    );
    let certified_bytes = std::fs::read(&blob).unwrap();
    std::fs::write(&blob, b"{}").unwrap();
    assert!(
        orbit_core::test_support::EngineHost::new(owner)
            .run_tool_with_context(
                "orbit.task.retry_handoff",
                request.clone(),
                ToolContext {
                    session_context: ToolSessionContext {
                        effective_capabilities: BTreeSet::from([McpCapability::Operator]),
                        ..Default::default()
                    },
                    ..Default::default()
                }
            )
            .is_err(),
        "an invalidated native certificate cannot reserve a retry"
    );
    std::fs::write(&blob, certified_bytes).unwrap();
    assert_eq!(
        landing::landing_attempts(owner.stored()).unwrap()[0],
        stopped
    );
    // Drive the retry in process while its substitute worker stays alive.
    // An early exit would let the supervisor stop the run before the merge.
    let mut worker = crate::worker_fixture::install_owned_workers(
        &owner.base().global_root().join("release-landing-retry"),
        reviewed.repo.clone(),
    );
    let submitted = orbit_core::test_support::EngineHost::new(owner)
        .run_tool_with_context(
            "orbit.task.retry_handoff",
            request.clone(),
            ToolContext {
                session_context: ToolSessionContext {
                    effective_capabilities: BTreeSet::from([McpCapability::Operator]),
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .unwrap();
    // [ORB-19393] A landing that waits for its base records why in task
    // history through the handed-off claim, which refuses unscoped writes.
    let wait = r#"{"state":"waiting_for_base","reason":"the base is still red"}"#;
    ReviewGate::record_handoff_landing_wait(
        &orbit_core::test_support::EngineHost::new(owner),
        &accepted.handoff_id,
        wait,
    )
    .unwrap();
    assert!(
        task::get_task_history(owner.stored(), &accepted.handoff.task_id)
            .unwrap()
            .iter()
            .any(
                |row| row.event == orbit_types::workflow::handoff::LANDING_WAITING_FOR_BASE_EVENT
                    && row.note.as_deref() == Some(wait)
            ),
        "the wait is in task history"
    );
    if stop {
        // Model a lost external reply via the normal trusted intent boundary.
        ReviewGate::record_handoff_landing(
            &orbit_core::test_support::EngineHost::new(owner),
            &orbit_engine::HandoffLandingUpdate {
                handoff_id: accepted.handoff_id.clone(),
                step: orbit_engine::HandoffLandingStep::PublishIntent {
                    intent_id: "native-merge-uncertain".into(),
                },
                observed: Some(accepted.handoff.candidate.clone()),
                evidence: "external merge reply was lost".into(),
            },
        )
        .unwrap();
    }
    let run_id = submitted["run_id"].as_str().expect("landing retry run");
    let result = orbit_engine::execute_deterministic_action(
        &orbit_core::test_support::EngineHost::new(owner).with_run_id(run_id),
        "handoff_land",
        &json!({}),
        &json!({"handoff_id":accepted.handoff_id,"run_id":submitted["run_id"]}),
        false,
        &Default::default(),
        None,
    )
    .unwrap();
    assert_eq!(result["phase"], "landed");
    let completed = task::get_task(owner.stored(), &accepted.handoff.task_id).unwrap();
    assert_eq!(completed.status.to_string(), "done");
    assert_eq!(completed.job_run_id, original.job_run_id);
    assert_eq!(completed.job_run_machine, original.job_run_machine);
    assert_eq!(
        orbit_core::app::review::accepted_task_handoff(owner.stored(), claim_id).unwrap(),
        accepted
    );
    let historical =
        landing::landing_attempt_record(owner.stored(), &accepted.handoff_id, stopped.attempt)
            .unwrap()
            .unwrap();
    if stop {
        assert_eq!(historical, stopped);
    } else {
        assert_eq!(
            historical.state,
            orbit_types::workflow::handoff::LandingAttemptState::Stopped
        );
        assert_eq!(historical.job_run_id, stopped.job_run_id);
        assert_eq!(historical.claim_id, stopped.claim_id);
        assert_eq!(historical.authorization_id, stopped.authorization_id);
        assert!(
            historical
                .evidence
                .unwrap()
                .contains(stopped.job_run_id.as_deref().unwrap())
        );
    }
    let settled = landing::landing_attempts(owner.stored()).unwrap();
    let replay = orbit_core::test_support::EngineHost::new(owner)
        .run_tool_with_context(
            "orbit.task.retry_handoff",
            request,
            ToolContext {
                session_context: ToolSessionContext {
                    effective_capabilities: BTreeSet::from([McpCapability::Operator]),
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(replay["run_id"], submitted["run_id"]);
    assert_eq!(replay["submitted"], false);
    assert_eq!(landing::landing_attempts(owner.stored()).unwrap(), settled);
    assert_eq!(
        owner
            .stored()
            .sqlite_store()
            .unwrap()
            .read()
            .and_then(|snapshot| snapshot
                .review()
                .certificate(&owner.base().workspace_id().unwrap(), "follower-attempt"))
            .unwrap(),
        Some(reviewed.certificate.clone()),
        "the original native certificate is never copied onto the provider head"
    );
    worker.release_and_wait(&[run_id.to_owned()]);
    if !already_merged {
        assert_eq!(
            std::fs::read_to_string(reviewed.repo.parent().unwrap().join("forge/mutations"))
                .unwrap(),
            if automatic {
                "update\nmerge\n"
            } else {
                "merge\n"
            },
            "one normal merge after the bounded automatic refresh or existing provider update"
        );
        if automatic {
            assert_eq!(
                orbit_types::workflow::pr_base_update_reservations(
                    &task::get_task_history(owner.stored(), &accepted.handoff.task_id).unwrap()
                )
                .unwrap()
                .len(),
                1,
                "the live claim's journal reserved before the provider update"
            );
        }
        return;
    }
    let calls = std::fs::read_to_string(provider.with_extension("calls")).unwrap_or_else(|_| {
        std::fs::read_to_string(format!("{}.calls", provider.display())).unwrap()
    });
    assert!(
        calls.lines().all(|call| call.starts_with("pr view 42 ")),
        "readback never repeats an external merge: {calls}"
    );
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    a_before_landing_handoff_squashed_onto_a_moved_base_is_excluded_as_rebased_clean_scenarios,
    a_before_landing_handoff_squashed_onto_a_moved_base_is_excluded_as_rebased_clean,
    a_conflicting_base_or_a_head_pushed_after_review_stays_pending,
    public_retry_reconciles_an_already_merged_native_handoff_without_merging_again,
    handoff_ci_history_uses_the_claim_scoped_mutation
);

crate::scenario_table!(
    public_retry_provider_update_already_merged,
    public_retry_adopts_an_already_merged_clean_provider_base_update
);

crate::scenario_table!(
    public_retry_provider_update_lands,
    public_retry_adopts_a_clean_provider_base_update_and_lands_normally
);

fn base_update_admission_rechecks_current_native_handoff_authority() {
    use orbit_types::workflow::{PrBaseUpdateAdmission, PrBaseUpdateReservation};
    let reviewed = ReviewedHandoff::accept_with_commands(
        ReviewTiming::BeforeLanding,
        vec!["test -f src/work.rs".into()],
    );
    let owner = &reviewed.owner;
    let claim =
        orbit_core::app::review::distributed_claim_console(owner).unwrap()["claims"][0]["claim_id"]
            .as_str()
            .unwrap()
            .to_string();
    let accepted = orbit_core::app::review::accepted_task_handoff(owner.stored(), &claim).unwrap();
    let expected = orbit_core::app::review::ExpectedCandidate {
        candidate_commit: accepted.handoff.candidate.candidate.commit.clone(),
        base_commit: accepted.handoff.candidate.base.commit.clone(),
    };
    orbit_core::app::review::approve_handoff_as_operator(
        owner,
        &accepted.handoff_id,
        &expected,
        "operator",
        "approve-update-authority",
    )
    .unwrap();
    let request = PrBaseUpdateReservation {
        execution: accepted.handoff_id.clone(),
        repository: accepted.handoff.candidate.repository.clone(),
        pr_number: "42".into(),
        head_sha: accepted.handoff.candidate.candidate.commit.clone(),
        head_branch: accepted.handoff.candidate.source_branch.clone(),
        base_branch: accepted.handoff.candidate.base_branch.clone(),
        base_sha: accepted.handoff.candidate.base.commit.clone(),
        deadline_ms: u64::MAX,
        evidence: json!({"cause":"inherited","classification":"fixture inherited failure"}),
    };
    assert!(matches!(
        ReviewGate::admit_handoff_base_update(
            &orbit_core::test_support::EngineHost::new(owner),
            &accepted.handoff_id,
            &request
        )
        .unwrap(),
        PrBaseUpdateAdmission::Reserved
    ));
    let reserved_entry = task::get_task_history(owner.stored(), &accepted.handoff.task_id)
        .unwrap()
        .into_iter()
        .find(|entry| entry.event == orbit_types::workflow::PR_BASE_UPDATE_RESERVED_EVENT)
        .expect("claim journal persisted base update reservation");
    assert_eq!(
        reserved_entry.decision,
        Some(orbit_types::task::TaskDecision::PrBaseUpdateReserved(
            request.clone()
        )),
        "claim journal persists the typed decision atomically on the reservation event"
    );
    assert_eq!(
        reserved_entry.note.as_deref(),
        Some(serde_json::to_string(&request).unwrap().as_str()),
        "claim journal retains the exact JSON note beside the typed decision"
    );
    assert!(
        matches!(
            ReviewGate::admit_handoff_base_update(
                &orbit_core::test_support::EngineHost::new(owner),
                &accepted.handoff_id,
                &request
            )
            .unwrap(),
            PrBaseUpdateAdmission::Observe(_)
        ),
        "authority recheck never grants another provider update"
    );
    let landing = ClaimInvocation::trusted_operator(
        accepted.handoff.task_id.clone(),
        accepted.handoff.claim_id.clone(),
        "owner-ci-retry".into(),
    );
    task::mutate_execution_claim(
        owner.host(),
        Some(&landing),
        "dispatch-ci-retry",
        &ClaimMutation::DispatchLanding {
            handoff_id: accepted.handoff_id.clone(),
            job_run_id: None,
        },
    )
    .unwrap();
    let retry = orbit_types::workflow::CiRerunPlan {
        schema_version: 1,
        repository: request.repository.clone(),
        repository_id: 1,
        pr_number: request.pr_number.clone(),
        head_sha: request.head_sha.clone(),
        head_branch: request.head_branch.clone(),
        base_branch: request.base_branch.clone(),
        accepted_base: request.base_sha.clone(),
        run_id: 700,
        run_attempt: 1,
        workflow_id: 600,
        roots: vec![orbit_types::workflow::CiRerunRoot {
            job_id: 1000,
            check: "test".into(),
            classification: "flaky".into(),
            signature: "observed failure".into(),
        }],
        failed_jobs: vec![json!({"id":1000})],
        authentication: json!({"fixture":"provider authenticated by engine"}),
    };
    let barrier = std::sync::Barrier::new(2);
    let decisions = std::thread::scope(|scope| {
        let first = scope.spawn(|| {
            barrier.wait();
            ReviewGate::admit_ci_rerun(
                &orbit_core::test_support::EngineHost::new(owner),
                std::slice::from_ref(&accepted.handoff.task_id),
                Some(&accepted.handoff_id),
                &retry,
                chrono::Utc::now().timestamp_millis() as u64,
            )
            .unwrap()
        });
        let second = scope.spawn(|| {
            barrier.wait();
            ReviewGate::admit_ci_rerun(
                &orbit_core::test_support::EngineHost::new(owner),
                std::slice::from_ref(&accepted.handoff.task_id),
                Some(&accepted.handoff_id),
                &retry,
                chrono::Utc::now().timestamp_millis() as u64,
            )
            .unwrap()
        });
        [first.join().unwrap(), second.join().unwrap()]
    });
    assert_eq!(
        decisions
            .iter()
            .filter(|decision| matches!(
                decision,
                orbit_types::workflow::CiRerunAdmission::Reserved
            ))
            .count(),
        1,
        "two observations share exactly one pre-action CI reservation"
    );
    assert_eq!(
        decisions
            .iter()
            .filter(|decision| matches!(
                decision,
                orbit_types::workflow::CiRerunAdmission::Observe(_)
            ))
            .count(),
        1
    );
    // Separate callers can observe the same failed send at once. Owner claim
    // admission must grant exactly one second send under its journal lock.
    let failure = orbit_types::workflow::CiCheckRerunSendFailedRecord {
        head: Some(retry.head_sha.clone()),
        pr_number: Some(42),
        run_id: Some(retry.run_id),
        run_attempt: Some(retry.run_attempt),
        attempt: Some(1),
        failed_at_ms: Some(1),
        error: Some("lost reply".into()),
    }
    .to_history_note()
    .unwrap();
    ReviewGate::record_handoff_landing_history(
        &orbit_core::test_support::EngineHost::new(owner),
        &accepted.handoff_id,
        orbit_types::workflow::CI_CHECK_RERUN_SEND_FAILED_EVENT,
        &failure,
    )
    .unwrap();
    let barrier = std::sync::Barrier::new(2);
    let claims = std::thread::scope(|scope| {
        let claim = || {
            barrier.wait();
            ReviewGate::claim_ci_rerun_second_send(
                &orbit_core::test_support::EngineHost::new(owner),
                std::slice::from_ref(&accepted.handoff.task_id),
                Some(&accepted.handoff_id),
                &retry,
                chrono::Utc::now().timestamp_millis() as u64,
            )
            .unwrap()
        };
        let a = scope.spawn(claim);
        let b = scope.spawn(claim);
        [a.join().unwrap(), b.join().unwrap()]
    });
    assert_eq!(claims.into_iter().filter(|claimed| *claimed).count(), 1);

    let reopened = calm_host(orbit_core::runtime::with_automation_machine_identity(
        orbit_core::composition::from_roots(
            &owner.base().paths().global_dir,
            &owner.base().paths().orbit_dir,
        )
        .unwrap(),
        Some(OWNER.to_string()),
    ));
    assert!(
        matches!(
            ReviewGate::admit_ci_rerun(
                &orbit_core::test_support::EngineHost::new(&reopened),
                std::slice::from_ref(&accepted.handoff.task_id),
                Some(&accepted.handoff_id),
                &retry,
                chrono::Utc::now().timestamp_millis() as u64,
            )
            .unwrap(),
            orbit_types::workflow::CiRerunAdmission::Observe(prior) if *prior == retry
        ),
        "a fresh runtime re-observes the durable authorization after an unknown reply, without admitting another send"
    );
    let reserved = task::get_task_history(reopened.stored(), &accepted.handoff.task_id)
        .unwrap()
        .into_iter()
        .filter(|entry| entry.event == orbit_types::workflow::CI_RERUN_RESERVED_EVENT)
        .collect::<Vec<_>>();
    assert_eq!(reserved.len(), 1);
    // [ORB-25127] The reservation note is one readable line (Orbit design
    // rules, "Records agents read and write"); the complete plan,
    // `authentication` included, is the entry's typed decision instead of a
    // serialized-JSON note.
    let note = reserved[0].note.as_deref().unwrap_or_default();
    assert!(
        !note.contains('\n') && note.chars().count() <= 200 && !note.contains("authentication"),
        "the reservation note is one line without the serialized plan: {note}"
    );
    assert_eq!(
        reserved[0].decision,
        Some(orbit_types::task::TaskDecision::CiRerunReserved(Box::new(
            retry.clone()
        ))),
        "the complete plan is recoverable from the typed decision"
    );
    let mut next = retry.clone();
    next.run_attempt = 2;
    next.roots[0].classification = "transient".into();
    next.roots[0].job_id = 1010;
    next.failed_jobs = vec![json!({"id":1010})];
    let later = chrono::Utc::now().timestamp_millis() as u64 + 60_000;
    assert!(
        matches!(
            ReviewGate::admit_ci_rerun(
                &orbit_core::test_support::EngineHost::new(&reopened),
                std::slice::from_ref(&accepted.handoff.task_id),
                Some(&accepted.handoff_id),
                &next,
                later
            )
            .unwrap(),
            orbit_types::workflow::CiRerunAdmission::Reserved
        ),
        "a later infrastructure attempt gets its own durable claim receipt"
    );
    assert!(
        matches!(ReviewGate::admit_ci_rerun(
        &orbit_core::test_support::EngineHost::new(&reopened),
        std::slice::from_ref(&accepted.handoff.task_id), Some(&accepted.handoff_id), &next, later).unwrap(),
        orbit_types::workflow::CiRerunAdmission::Observe(prior) if *prior == next),
        "the second reservation is replayed, never sent twice"
    );
    assert_eq!(
        task::get_task_history(reopened.stored(), &accepted.handoff.task_id)
            .unwrap()
            .iter()
            .filter(|entry| entry.event == orbit_types::workflow::CI_RERUN_RESERVED_EVENT)
            .count(),
        2
    );
    orbit_core::app::review::revoke_handoff_as_operator(
        owner.host(),
        &accepted.handoff_id,
        &expected,
        "operator",
        "authority withdrawn before provider call",
        "operator-revoke",
        "withdraw-update-authority",
    )
    .unwrap();
    let history = task::get_task_history(owner.stored(), &accepted.handoff.task_id).unwrap();
    assert!(
        ReviewGate::admit_handoff_base_update(
            &orbit_core::test_support::EngineHost::new(owner),
            &accepted.handoff_id,
            &request
        )
        .is_err(),
        "revocation refuses even a reserved mutation before the provider call"
    );
    assert!(
        ReviewGate::admit_ci_rerun(
            &orbit_core::test_support::EngineHost::new(owner),
            std::slice::from_ref(&accepted.handoff.task_id),
            Some(&accepted.handoff_id),
            &retry,
            chrono::Utc::now().timestamp_millis() as u64,
        )
        .is_err(),
        "a revoked source/PR lease cannot reauthorize a reserved CI action"
    );
    assert_eq!(
        task::get_task_history(owner.stored(), &accepted.handoff.task_id).unwrap(),
        history
    );
    assert_eq!(
        orbit_core::app::review::accepted_task_handoff(owner.stored(), &claim).unwrap(),
        accepted
    );

    // A docs/CI handoff that legitimately skipped validation or review uses
    // the same public boundary. Each tag is a separate candidate so an empty
    // required-command list cannot hide the review refusal.
    light_base_update(LightTag::SkipValidation, false);
    light_base_update(LightTag::SkipReview, false);
    light_base_update(LightTag::SkipValidation, true);
    light_base_update(LightTag::SkipReview, true);
}

/// Which light-delivery exemption the candidate is authorized to use.
#[derive(Clone, Copy)]
enum LightTag {
    /// Nonempty required commands, no validation logs, and no captured review.
    SkipValidation,
    /// Empty required commands, a captured before-PR review contract, and no
    /// review evidence.
    SkipReview,
}

impl LightTag {
    fn as_str(self) -> &'static str {
        match self {
            Self::SkipValidation => SKIP_VALIDATION_TAG,
            Self::SkipReview => SKIP_REVIEW_TAG,
        }
    }

    fn commands(self) -> Vec<String> {
        match self {
            Self::SkipValidation => vec!["make docs-check".into()],
            Self::SkipReview => Vec::new(),
        }
    }

    fn captured_review(self) -> bool {
        matches!(self, Self::SkipReview)
    }

    fn refusal(self) -> &'static str {
        match self {
            Self::SkipValidation => "required validation missing",
            Self::SkipReview => "review_evidence_missing",
        }
    }
}

/// Accept `tag` on a docs/CI candidate, or on a source path when `outside`.
///
/// The acceptance observation says the tag applies either way. A later base
/// update recomputes the owner's current judgement, so a source path is
/// refused even though acceptance was shown an applying decision.
fn light_base_update(tag: LightTag, outside: bool) {
    use orbit_types::workflow::{PrBaseUpdateAdmission, PrBaseUpdateReservation};
    let commands = tag.commands();
    let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    if !commands.is_empty() {
        let orbit = root.path().join(OWNER).join("repo/.orbit");
        std::fs::create_dir_all(&orbit).unwrap();
        std::fs::write(
            orbit.join("config.toml"),
            format!(
                "[workflow]\nrequired_validation_commands = {}\n",
                serde_json::to_string(&commands).unwrap()
            ),
        )
        .unwrap();
    }
    let (owner, repo) = open_runtime(root.path(), OWNER);
    let path = if outside {
        "src/lib.rs"
    } else {
        "docs/guide.md"
    };
    std::fs::create_dir_all(repo.join(path).parent().unwrap()).unwrap();
    let task_id = backlog_task(&owner, &repo, path, None);
    task::update_task_as_human(
        &owner,
        &task_id,
        orbit_core::app::task::TaskUpdateParams {
            tags: Some(vec![tag.as_str().into()]),
            ..Default::default()
        },
        "human:fixture".into(),
    )
    .expect("operator sets the light-delivery tag");
    assert!(
        task::get_task(owner.stored(), &task_id)
            .unwrap()
            .tags
            .iter()
            .any(|carried| carried == tag.as_str()),
        "the task carries the tag acceptance will recheck"
    );

    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join(".gitignore"), "/.orbit/\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "baseline"]);
    git(
        &repo,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/owner/repository.git",
        ],
    );
    let base = revision(&repo, "HEAD");
    let branch = format!("orbit/{task_id}");
    git(&repo, &["checkout", "-q", "-b", &branch]);
    std::fs::write(repo.join(path), "changed\n").unwrap();
    if !outside {
        // A docs change and a CI workflow, both inside the default allow-list.
        let workflow = repo.join(".github/workflows/ci.yml");
        std::fs::create_dir_all(workflow.parent().unwrap()).unwrap();
        std::fs::write(&workflow, "name: CI\non: [pull_request]\n").unwrap();
    }
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "candidate"]);
    let candidate = revision(&repo, "HEAD");
    git(&repo, &["checkout", "-q", "main"]);

    let captured_review = tag.captured_review();
    let ship = AdmissionShipContract {
        before_pr: captured_review,
        review: captured_review.then(|| AdmissionReviewContract {
            crew: Some("reviewer".into()),
            required_validation_commands: Some(commands.clone()),
            ..admission_review_contract()
        }),
        ..admission_ship_contract()
    };
    let boundary = TaskCoordination::open(
        owner.stored().sqlite_store().unwrap(),
        TaskRegistryStore::open(&task_registry_path(&owner.base().global_root())).unwrap(),
        owner.base().workspace_id().unwrap(),
    )
    .unwrap();
    let request = AdmissionRequest {
        review_gate: captured_review,
        // The owner admits only its own version, passed to `admit_task` below.
        caller_version: "test".into(),
        ..admission_request(
            format!("light-{path}"),
            AdmissionRunContext {
                run_id: "drain".into(),
                job_name: "workspace_pull_pipeline".into(),
                machine_name: None,
            },
            ship.clone(),
        )
    };
    let AdmissionLookup::Found { receipt, .. } = boundary
        .admit_task(AdmissionCall {
            identity: &AdmissionIdentity::trusted_remote(ExecutionLocation {
                machine_id: FOLLOWER.into(),
                machine_name: None,
            }),
            request: &request,
            ordering: &AdmissionOrdering::default(),
            owner_version: "test",
            repo_root: &repo,
            orbit_dir: &repo.join(".orbit"),
            admission_holds: &BTreeMap::new(),
            held: &BTreeMap::new(),
            validation_hold: &|_, _, _| Ok(None),
            effective_task: None,
            guidance_capture: None,
        })
        .expect("admit")
    else {
        panic!("no receipt");
    };
    let claim = receipt.claim.expect("claim");
    assert_eq!(claim.task_id, task_id);
    let run = ClaimRun {
        machine_id: FOLLOWER.into(),
        run_id: "leaf".into(),
    };
    task::mutate_execution_claim(
        owner.host(),
        Some(&ClaimInvocation::trusted_worker(
            task_id.clone(),
            claim.claim_id.clone(),
            FOLLOWER.into(),
            None,
        )),
        "bind",
        &ClaimMutation::Bind {
            run: run.clone(),
            ship,
        },
    )
    .expect("bind");
    let worker = ClaimInvocation::trusted_worker(
        task_id.clone(),
        claim.claim_id.clone(),
        FOLLOWER.into(),
        Some(run),
    );
    let carried = vec![tag.as_str().to_string()];
    let handoff = TaskHandoff {
        schema_version: 1,
        workspace_id: owner.base().workspace_id().unwrap(),
        task_id: task_id.clone(),
        claim_id: claim.claim_id.clone(),
        machine_id: FOLLOWER.into(),
        run_id: "leaf".into(),
        candidate: HandoffCandidate {
            repository: "owner/repository".into(),
            source_branch: branch,
            base_branch: "main".into(),
            landing_branch: "main".into(),
            candidate: candidate.clone(),
            base: base.clone(),
            delivery: HandoffDelivery::PullRequest { number: 42 },
        },
        review: HandoffReview::not_required(),
        execution_summary: "Outcome: success".into(),
        validation: vec![],
        footprint_widening: vec![],
        owed_criteria: vec![],
        unmet_criteria: Some(vec![]),
        regression_from: vec![],
        visual: None,
    };
    let observation = HandoffObservation {
        footprint_widening: vec![],
        candidate: handoff.candidate.clone(),
        required_commands: commands.clone(),
        owner_completion_authority: None,
        review: None,
        known_red: vec![],
        // Acceptance is shown an applying decision. The base-update recheck
        // judges the commits itself and does not reuse this value.
        light_delivery: vec![
            LightDeliveryDecision::decide(
                tag.as_str(),
                &[(task_id.as_str(), carried.as_slice())],
                &candidate.commit,
                LightDeliveryJudgement::Light { paths: 1 },
            )
            .expect("the delivered task carries the tag"),
        ],
    };
    orbit_core::app::review::accept_task_handoff(&owner, &worker, "handoff", handoff, observation)
        .expect("light handoff accepted without logs or review");
    let accepted =
        orbit_core::app::review::accepted_task_handoff(owner.stored(), &claim.claim_id).unwrap();
    assert!(
        accepted.handoff.validation.is_empty(),
        "a light handoff carries no validation logs"
    );
    assert_eq!(
        accepted.handoff.review,
        HandoffReview::not_required(),
        "a light handoff carries no review"
    );
    assert_eq!(accepted.required_commands, commands);
    let update = PrBaseUpdateReservation {
        execution: accepted.handoff_id.clone(),
        repository: accepted.handoff.candidate.repository.clone(),
        pr_number: "42".into(),
        head_sha: accepted.handoff.candidate.candidate.commit.clone(),
        head_branch: accepted.handoff.candidate.source_branch.clone(),
        base_branch: accepted.handoff.candidate.base_branch.clone(),
        base_sha: accepted.handoff.candidate.base.commit.clone(),
        deadline_ms: u64::MAX,
        evidence: json!({"cause":"light-delivery"}),
    };
    if outside {
        let history = task::get_task_history(owner.stored(), &task_id).unwrap();
        let error = ReviewGate::admit_handoff_base_update(
            &orbit_core::test_support::EngineHost::new(&owner),
            &accepted.handoff_id,
            &update,
        )
        .expect_err("a path outside the allow-list refuses the base update")
        .to_string();
        assert!(
            error.contains(tag.refusal()),
            "outside path refused for the tag's own check: {error}"
        );
        assert_eq!(
            task::get_task_history(owner.stored(), &task_id).unwrap(),
            history
        );
        assert_eq!(
            orbit_core::app::review::accepted_task_handoff(owner.stored(), &claim.claim_id)
                .unwrap(),
            accepted
        );
        return;
    }

    let expected = orbit_core::app::review::ExpectedCandidate {
        candidate_commit: accepted.handoff.candidate.candidate.commit.clone(),
        base_commit: accepted.handoff.candidate.base.commit.clone(),
    };
    orbit_core::app::review::approve_handoff_as_operator(
        &owner,
        &accepted.handoff_id,
        &expected,
        "operator",
        "approve-light-base-update",
    )
    .expect("operator approves the light handoff");
    assert!(matches!(
        ReviewGate::admit_handoff_base_update(
            &orbit_core::test_support::EngineHost::new(&owner),
            &accepted.handoff_id,
            &update
        )
        .expect("light handoff reserves a provider base update"),
        PrBaseUpdateAdmission::Reserved
    ));
    assert!(
        matches!(
            ReviewGate::admit_handoff_base_update(
                &orbit_core::test_support::EngineHost::new(&owner),
                &accepted.handoff_id,
                &update
            )
            .expect("replaying the same update observes the reservation"),
            PrBaseUpdateAdmission::Observe(_)
        ),
        "a second reserve observes the one already granted"
    );

    let envelope = task_envelope_path(&owner, &task_id);
    let original = std::fs::read(&envelope).unwrap();
    let mut document: TaskEnvelopeV2 =
        serde_yaml::from_slice(&original).expect("task envelope decodes");
    assert_eq!(document.id, task_id);
    // An active claim fences ordinary tag edits. The recheck still reads the
    // live envelope, so a withdrawn tag refuses the update that acceptance
    // authorized.
    document.tags.retain(|carried| carried != tag.as_str());
    std::fs::write(&envelope, serde_yaml::to_string(&document).unwrap()).unwrap();
    let history = task::get_task_history(owner.stored(), &task_id).unwrap();
    let error = ReviewGate::admit_handoff_base_update(
        &orbit_core::test_support::EngineHost::new(&owner),
        &accepted.handoff_id,
        &update,
    )
    .expect_err("withdrawing the tag refuses the reserved base update")
    .to_string();
    assert!(
        error.contains(tag.refusal()),
        "withdrawn tag refused for the tag's own check: {error}"
    );
    assert_eq!(
        task::get_task_history(owner.stored(), &task_id).unwrap(),
        history
    );
    std::fs::write(&envelope, original).unwrap();

    orbit_core::app::review::revoke_handoff_as_operator(
        owner.host(),
        &accepted.handoff_id,
        &expected,
        "operator",
        "authority withdrawn before provider call",
        "operator-revoke",
        "withdraw-light-base-update",
    )
    .unwrap();
    let history = task::get_task_history(owner.stored(), &task_id).unwrap();
    let error = ReviewGate::admit_handoff_base_update(
        &orbit_core::test_support::EngineHost::new(&owner),
        &accepted.handoff_id,
        &update,
    )
    .expect_err("revocation refuses the reserved base update")
    .to_string();
    assert!(
        error.contains("landing authority revoked"),
        "revoked authority is the refusal: {error}"
    );
    assert_eq!(
        task::get_task_history(owner.stored(), &task_id).unwrap(),
        history
    );
    assert_eq!(
        orbit_core::app::review::accepted_task_handoff(owner.stored(), &claim.claim_id).unwrap(),
        accepted
    );
}

/// The published envelope of `task_id` on `owner`.
fn task_envelope_path(owner: &Run, task_id: &str) -> PathBuf {
    let registry = TaskRegistryStore::open(&task_registry_path(&owner.base().global_root()))
        .expect("task registry");
    let binding = registry
        .find_task_binding(task_id)
        .expect("binding lookup")
        .expect("task binding");
    let path = binding.canonical_path.join("task.yaml");
    assert!(path.is_file(), "task envelope {}", path.display());
    path
}

crate::scenario_table!(
    current_base_update_authority,
    base_update_admission_rechecks_current_native_handoff_authority
);

fn public_retry_refreshes_absent_contexts_under_the_accepted_native_authority() {
    retry_native_handoff(false, false, true);
}

crate::scenario_table!(
    public_retry_automatic_base_refresh,
    public_retry_refreshes_absent_contexts_under_the_accepted_native_authority
);
