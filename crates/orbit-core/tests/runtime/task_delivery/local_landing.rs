//! A local `git_merge` landing checkpoint read through public delivery
//! observation. A valid completion hold is deliberate no-landing evidence;
//! malformed output stays unavailable; a real fast-forward is still a landing.

use chrono::Duration;
use orbit_types::workflow::{
    CommitObservationStatus, DeliveryEvidenceGap, JobRunState, LandingMethod,
    LandingObservationStatus, PipelineState, RunDeliveryStatus,
};
use serde_json::{Value, json};
use std::path::Path;

use super::Fixture;

const RUN: &str = "local";

const JOB: &str = "fixture_local_delivery";

const JOB_YAML: &str = "schemaVersion: 2\nkind: Job\nmetadata:\n  name: fixture_local_delivery\nspec:\n  state: enabled\n  task_delivery: {}\n  steps:\n    - id: locks\n      target: activity:release_locks\n    - id: commit\n      target: activity:git_commit\n    - id: merge\n      target: activity:git_merge\n";

impl Fixture {
    /// The shipped local route: release locks, commit, then the real
    /// `git_merge` as the landing step.
    fn local_delivery_job(&self) {
        let resources = self._root.path().join("home/.orbit/resources");
        let activities = resources.join("activities");
        std::fs::create_dir_all(&activities).unwrap();
        for name in ["git_commit", "git_merge", "release_locks"] {
            std::fs::copy(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join(format!("assets/activities/{name}.yaml")),
                activities.join(format!("{name}.yaml")),
            )
            .unwrap();
        }
        std::fs::write(resources.join("jobs").join(format!("{JOB}.yaml")), JOB_YAML).unwrap();
    }
}

struct BoundedObservationFixture {
    _root: tempfile::TempDir,
    repo: std::path::PathBuf,
    runtime: orbit_core::runtime::Run,
    task_id: String,
    definition: orbit_types::workflow::AutoTaskDefinition,
    consumer: String,
}

impl BoundedObservationFixture {
    fn new() -> Self {
        use chrono::Utc;
        use orbit_types::task::{TaskPriority, TaskStatus, TaskType};
        use orbit_types::workflow::automation::{CoverageClass, DeliveryTrigger};
        use orbit_types::workflow::{
            AUTO_TASK_SCHEMA_VERSION, AutoTaskDefinition, AutoTaskSchedule, AutoTaskTemplate,
            DedupePolicy,
        };

        use crate::dispatch_admission::PressureProbe;

        let root =
            tempfile::TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
        let global = root.path().join("home/.orbit");
        let repo = root.path().join("repo");
        std::fs::create_dir_all(&global).unwrap();
        std::fs::create_dir_all(root.path().join("xdg")).unwrap();
        std::fs::write(root.path().join("empty-gitconfig"), "").unwrap();
        std::fs::create_dir_all(root.path().join("empty-git-template")).unwrap();
        std::fs::create_dir_all(repo.join(".orbit")).unwrap();
        std::fs::create_dir_all(repo.join("docs")).unwrap();
        std::fs::write(
            repo.join(".orbit/config.toml"),
            "[crews.fixture]\nmodel = \"fixture-model\"\nprovider = \"codex\"\nbackend = \"cli\"\n\
             [workflow]\ndefault_crew = \"fixture\"\n",
        )
        .unwrap();
        let runtime = orbit_core::runtime::with_automation_machine_identity(
            orbit_core::runtime::with_host_resource_probe(
                orbit_core::composition::from_roots(&global, &repo.join(".orbit")).unwrap(),
                PressureProbe::calm(),
            ),
            Some("fixture-machine".into()),
        );
        let task_id = orbit_core::app::task::add_task(
            &runtime,
            orbit_core::app::task::TaskAddParams {
                title: "Landed note".into(),
                description: "A documentation landing.".into(),
                acceptance_criteria: vec!["The note is updated.".into()],
                tags: vec![orbit_types::task::SKIP_REVIEW_TAG.into()],
                ..Default::default()
            },
        )
        .unwrap()
        .id;
        let now = Utc::now();
        let definition = AutoTaskDefinition {
            schema_version: AUTO_TASK_SCHEMA_VERSION,
            name: "landed-doc-review".into(),
            description: "Review landed documentation.".into(),
            enabled: true,
            schedule: AutoTaskSchedule::deliveries(DeliveryTrigger {
                owner_machine: Some("fixture-machine".into()),
                branch: "main".into(),
                threshold: 50,
                max_wait_minutes: 10_080,
                coverage: CoverageClass::LandedCodeReviewV1,
                max_items: 50,
                retries: 0,
                security_policy: None,
            }),
            skip_if_unchanged: None,
            skip_unless_blocked_candidates: false,
            completion: None,
            template: AutoTaskTemplate {
                title: "Review landed deliveries".into(),
                description: "Review landed documentation.".into(),
                acceptance_criteria: vec!["Review is recorded.".into()],
                task_type: TaskType::Chore,
                tags: vec![],
                context_files: vec![],
                required_tools: vec![],
                crew: Some("fixture".into()),
                priority: TaskPriority::Medium,
                complexity: None,
                status: TaskStatus::Backlog,
            },
            dedupe: DedupePolicy::SkipIfOpen,
            granted_tools: vec![],
            created_by: Some("system".into()),
            created_at: now.to_rfc3339(),
            updated_by: Some("system".into()),
            updated_at: now.to_rfc3339(),
        };
        let mut fixture = Self {
            _root: root,
            repo,
            runtime,
            task_id,
            definition,
            consumer: String::new(),
        };
        // Initialize with the fixture-owned empty template so an inherited
        // GIT_TEMPLATE_DIR cannot copy config (e.g. i18n.commitEncoding)
        // into this repository and reorder its pinned commit hashes.
        let template = fixture._root.path().join("empty-git-template");
        fixture.git(&[
            "init",
            "-b",
            "main",
            &format!("--template={}", template.display()),
        ]);
        std::fs::write(fixture.repo.join(".gitignore"), ".orbit/\n").unwrap();
        std::fs::write(fixture.repo.join("docs/landed.md"), "baseline\n").unwrap();
        fixture.git(&["add", "."]);
        fixture.git(&["commit", "-m", "baseline"]);
        let baseline = fixture.evaluate();
        assert_eq!(baseline.reason, "baselined", "{baseline:?}");
        fixture.consumer = baseline.state.unwrap().consumer;
        fixture
    }

    fn git(&self, args: &[&str]) -> String {
        let mut command = crate::git_test_support::command();
        // Git config environment variables are not part of the authority
        // scrub. In particular, inherited i18n.commitEncoding changes commit
        // bytes and can reorder the fixture's hash-sorted commit scan.
        // Removing GIT_CONFIG_GLOBAL alone re-enables discovery of
        // $XDG_CONFIG_HOME/git/config, so pin global config to the fixture's
        // empty file and point HOME/XDG_CONFIG_HOME inside the fixture root.
        // GIT_DEFAULT_HASH=sha256 would switch `git init` to SHA-256.
        // GIT_TEMPLATE_DIR is pinned to the fixture's empty template for
        // the same reason: a caller template's config is copied into the
        // new repository at init and read during commit creation.
        for (name, _) in std::env::vars_os() {
            if name == "GIT_CONFIG" || name.to_string_lossy().starts_with("GIT_CONFIG_") {
                command.env_remove(name);
            }
        }
        command.env_remove("GIT_DEFAULT_HASH");
        let output = command
            .args(args)
            .current_dir(&self.repo)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_TEMPLATE_DIR",
                self._root.path().join("empty-git-template"),
            )
            .env(
                "GIT_CONFIG_GLOBAL",
                self._root.path().join("empty-gitconfig"),
            )
            .env("HOME", self._root.path().join("home"))
            .env("USERPROFILE", self._root.path().join("home"))
            .env("XDG_CONFIG_HOME", self._root.path().join("xdg"))
            .env("GIT_AUTHOR_NAME", "Orbit Test")
            .env("GIT_AUTHOR_EMAIL", "orbit-test@example.com")
            .env("GIT_COMMITTER_NAME", "Orbit Test")
            .env("GIT_COMMITTER_EMAIL", "orbit-test@example.com")
            // Fixed commit dates make every object ID in this fixture
            // reproducible across runs and wall-clock time.
            .env("GIT_AUTHOR_DATE", "@1798768067 +0000")
            .env("GIT_COMMITTER_DATE", "@1798768067 +0000")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }

    fn head(&self) -> String {
        self.git(&["rev-parse", "HEAD"]).trim().to_string()
    }

    fn commit(&self, message: &str) -> String {
        std::fs::write(self.repo.join("docs/landed.md"), format!("{message}\n")).unwrap();
        self.git(&["add", "docs/landed.md"]);
        self.git(&["commit", "-m", message]);
        self.head()
    }

    fn record_direct(&self, run_id: &str, before: &str, after: &str, handoff_id: &str) {
        use orbit_engine::RunLifecycle;
        use orbit_types::workflow::automation::DirectLandingRequest;

        orbit_core::test_support::EngineHost::new(&self.runtime)
            .record_direct_landing_intent(&DirectLandingRequest {
                run_id: run_id.into(),
                branch: "main".into(),
                before_commit: before.into(),
                after_commit: after.into(),
                task_ids: vec![self.task_id.clone()],
                handoff_id: Some(handoff_id.into()),
            })
            .unwrap();
    }

    fn seed_no_pr_association(&self, sha: &str) {
        let store = self.runtime.stored().sqlite_store().unwrap();
        let previous = store
            .read()
            .and_then(|snapshot| snapshot.automation().state(&self.consumer))
            .unwrap()
            .unwrap();
        let mut next = previous.clone();
        next.generation = previous.generation + 1;
        next.associations.insert(sha.to_string(), None);
        assert!(
            store
                .write(|tx| tx.automation().replace_state(&previous, &next))
                .unwrap(),
            "non-PR association seed did not replace the checkpoint"
        );
    }

    fn seed_pr_associations(&self, shas: &[String]) {
        use chrono::Utc;
        use orbit_types::workflow::automation::DeliveryAssociation;

        let store = self.runtime.stored().sqlite_store().unwrap();
        let previous = store
            .read()
            .and_then(|snapshot| snapshot.automation().state(&self.consumer))
            .unwrap()
            .unwrap();
        let mut next = previous.clone();
        next.generation = previous.generation + 1;
        for (index, sha) in shas.iter().enumerate() {
            let number = index + 1;
            next.associations.insert(
                sha.clone(),
                Some(DeliveryAssociation {
                    key: format!("pr:{}:main:{number}", previous.repository),
                    anchor: sha.clone(),
                    reference: format!("pull-{number}"),
                    landed_at: Utc::now(),
                    head: Some(sha.clone()),
                }),
            );
        }
        assert!(
            store
                .write(|tx| tx.automation().replace_state(&previous, &next))
                .unwrap(),
            "association seed did not replace the checkpoint"
        );
    }

    fn state(&self) -> orbit_types::workflow::automation::AutomationState {
        let store = self.runtime.stored().sqlite_store().unwrap();
        store
            .read()
            .and_then(|snapshot| snapshot.automation().state(&self.consumer))
            .unwrap()
            .unwrap()
    }

    fn evaluate(&self) -> orbit_types::workflow::automation::AutomationDiagnostic {
        self.try_evaluate().unwrap()
    }

    fn try_evaluate(
        &self,
    ) -> Result<orbit_types::workflow::automation::AutomationDiagnostic, orbit_common::OrbitError>
    {
        use chrono::Utc;
        use std::time::Instant;

        let started = Instant::now();
        orbit_core::test_support::with_delivery_source_clock(
            move || started,
            || {
                orbit_core::app::automation::evaluate_auto_task(
                    &self.runtime,
                    &self.definition,
                    false,
                    Utc::now(),
                )
            },
        )
    }
}

/// A completion-authorized run whose commit was performed and whose local
/// landing checkpoint is `merge`.
fn local_run(fixture: &Fixture, merge: Value) -> String {
    fixture.local_delivery_job();
    let mut run = fixture.run(
        RUN,
        JOB,
        1,
        Some(json!({"task_ids": [fixture.task], "completion": "done"})),
    );
    run.state = JobRunState::Success;
    run.finished_at = Some(run.created_at + Duration::seconds(3));
    fixture.save_run(&run);
    fixture.step(&run, 1, "commit");
    fixture.step(&run, 2, "merge");
    let commit = json!({
        "phase": "commit",
        "decision": "performed",
        "committed": true,
        "task_id": fixture.task,
        "job_run_id": run.run_id,
        "base_sha": "a".repeat(40),
        "commit_sha": "b".repeat(40),
    });
    let mut state = PipelineState::new(run.run_id.clone(), run.job_id.clone(), json!({}));
    state.record_step(0, JobRunState::Success, Some(json!({})), None);
    state.record_pipeline_output("locks", json!({}));
    state.record_step(1, JobRunState::Success, Some(commit.clone()), None);
    state.record_pipeline_output("commit", commit);
    state.record_step(2, JobRunState::Success, Some(merge.clone()), None);
    state.record_pipeline_output("merge", merge);
    orbit_core::app::run::write_run_state(fixture.runtime.stored(), &run.run_id, &state).unwrap();
    run.run_id
}

/// Each case is a fresh fixture. Only the valid completion hold is a
/// deliberate no-landing; the malformed shapes keep the landing unavailable,
/// and a real fast-forward, including a historical one that omits `merged`,
/// is still merged.
pub(super) fn completion_held_local_merge_is_observed_as_no_landing() {
    for case in [
        "completion_held",
        "base_not_text",
        "merged_not_boolean",
        "merged_not_boolean_with_base",
        "merged_true_without_base",
        "local_fast_forward",
        "legacy_fast_forward_without_merged",
    ] {
        let fixture = Fixture::new();
        let merge = match case {
            "completion_held" => json!({
                "merged": false,
                "reason": "completion_held",
                "held_task_ids": [fixture.task],
                "completion_hold": {
                    "rule": "docs",
                    "field": "paths",
                    "pattern": "docs/**",
                    "matched": "docs/guide.md",
                    "run_id": RUN,
                },
            }),
            "base_not_text" => json!({"base": 7}),
            "merged_not_boolean" => json!({"merged": "false", "reason": "completion_held"}),
            "merged_not_boolean_with_base" => json!({"merged": "false", "base": "main"}),
            "merged_true_without_base" => json!({"merged": true}),
            "legacy_fast_forward_without_merged" => json!({"base": "main"}),
            "local_fast_forward" => json!({
                "merged": true,
                "base": "main",
                "base_commit": "c".repeat(40),
                "landed_commit": "c".repeat(40),
                "workspace_path": "/fixture/workspace",
                "workspace_branch": "orbit/fixture",
            }),
            _ => unreachable!(),
        };
        let run_id = local_run(&fixture, merge);
        let observed = orbit_core::app::run::observe_task_delivery(
            &fixture.runtime,
            &fixture.task,
            Some(&run_id),
        )
        .unwrap();
        assert_eq!(
            observed.commit.status,
            CommitObservationStatus::Committed,
            "{case}: {:?}",
            observed.commit
        );
        match case {
            "completion_held" => {
                assert_eq!(
                    observed.landing.status,
                    LandingObservationStatus::NotRequested,
                    "{case}: {:?}",
                    observed.landing
                );
                assert!(
                    observed.landing.reason.is_none(),
                    "{case}: {:?}",
                    observed.landing
                );
                assert_eq!(
                    observed.delivery_status,
                    RunDeliveryStatus::Committed,
                    "{case}: {observed:?}"
                );
            }
            "local_fast_forward" | "legacy_fast_forward_without_merged" => {
                assert_eq!(
                    observed.landing.status,
                    LandingObservationStatus::Merged,
                    "{case}: {:?}",
                    observed.landing
                );
                assert!(
                    matches!(
                        observed.landing.method,
                        Some(LandingMethod::LocalFastForward)
                    ),
                    "{case}: {:?}",
                    observed.landing
                );
                let expected_landed_commit = (case == "local_fast_forward").then(|| "c".repeat(40));
                assert_eq!(
                    observed.landing.landed_commit, expected_landed_commit,
                    "{case}: {:?}",
                    observed.landing
                );
                assert_eq!(
                    observed.delivery_status,
                    RunDeliveryStatus::Landed,
                    "{case}: {observed:?}"
                );
            }
            _ => {
                assert_eq!(
                    observed.landing.status,
                    LandingObservationStatus::Unavailable,
                    "{case}: {:?}",
                    observed.landing
                );
                assert!(
                    matches!(
                        observed.landing.reason,
                        Some(DeliveryEvidenceGap::OutputMalformed)
                    ),
                    "{case}: {:?}",
                    observed.landing
                );
                assert_eq!(
                    observed.delivery_status,
                    RunDeliveryStatus::Unavailable,
                    "{case}: {observed:?}"
                );
            }
        }
    }
}

/// Direct and combined observation pages stay within 50 deliveries. Landings
/// that do not fit stay unresolved and are observed on the next tick.
fn direct_landings_beyond_one_page_advance_across_ticks() {
    observe_bounded_page(0, 51);
}

fn combined_pull_request_and_direct_landings_advance_across_ticks() {
    observe_bounded_page(5, 46);
}

crate::scenario_table!(
    local_landing_observation_bounds,
    direct_landings_beyond_one_page_advance_across_ticks,
    combined_pull_request_and_direct_landings_advance_across_ticks,
    overlapping_direct_intents_at_slot_50_defer_ambiguity,
    direct_intent_overlapping_pr_after_50_directs_is_ambiguous,
    ineligible_claimed_prefix_does_not_hide_pr_conflict,
    ineligible_prefix_does_not_hide_direct_span_conflict,
);

/// 49 prior commits with one direct intent each followed by a 50th commit with
/// two overlapping direct intents never resolve only one of the 50th commit's
/// intents: the first tick leaves commit 50 unresolved and the second tick
/// raises `delivery_grouping_ambiguous`.
fn overlapping_direct_intents_at_slot_50_defer_ambiguity() {
    let fixture = BoundedObservationFixture::new();
    let mut slot_50 = (String::new(), String::new());
    for index in 0..50 {
        let before = fixture.head();
        let after = fixture.commit(&format!("direct {index}"));
        fixture.record_direct(
            &format!("run-{index}"),
            &before,
            &after,
            &format!("handoff-{index:02}"),
        );
        if index == 49 {
            slot_50 = (before, after);
        }
    }
    fixture.record_direct(
        "run-49-conflict",
        &slot_50.0,
        &slot_50.1,
        "handoff-49-conflict",
    );

    let tip = fixture.head();
    let first = fixture.evaluate();
    let first_state = first.state.as_ref().unwrap();
    assert_eq!(first_state.observed.commit, tip, "{first:?}");
    assert_eq!(first_state.pending_commits.len(), 1, "{first:?}");
    assert!(
        first_state.unresolved.contains_key(&slot_50.1),
        "slot 50 must remain unresolved on tick 1: {first:?}"
    );
    assert_eq!(first.reason, "evidence_unavailable", "{first:?}");

    let second = fixture
        .try_evaluate()
        .expect_err("slot 50 overlap must defer ambiguity on tick 2");
    assert!(
        matches!(
            second,
            orbit_common::OrbitError::Execution(ref message)
                if message.contains("delivery_grouping_ambiguous")
        ),
        "{second:?}"
    );
    let second_state = fixture.state();
    assert_eq!(second_state.observed.commit, tip, "{second_state:?}");
    assert!(
        second_state.unresolved.contains_key(&slot_50.1),
        "slot 50 must remain unresolved after ambiguity: {second_state:?}"
    );
}

/// 50 direct intents preceding a 51st commit already claimed by a PR delivery
/// that also carries a conflicting direct intent raise
/// `delivery_grouping_ambiguous` instead of silently advancing past commit 51.
fn direct_intent_overlapping_pr_after_50_directs_is_ambiguous() {
    let fixture = BoundedObservationFixture::new();
    let baseline = fixture.head();
    for index in 0..50 {
        let before = fixture.head();
        let after = fixture.commit(&format!("direct {index}"));
        fixture.record_direct(
            &format!("run-{index}"),
            &before,
            &after,
            &format!("handoff-{index:02}"),
        );
    }

    let pr_before = fixture.head();
    let pr_after = fixture.commit("pull request 51");
    fixture.record_direct(
        "run-pr-conflict",
        &pr_before,
        &pr_after,
        "handoff-pr-conflict",
    );
    // Mark commit 50 as confirmed non-PR so provider grouping emits the PR
    // delivery on commit 51 into `page.deliveries` on this tick.
    fixture.seed_no_pr_association(&pr_before);
    fixture.seed_pr_associations(std::slice::from_ref(&pr_after));

    let error = fixture
        .try_evaluate()
        .expect_err("PR vs direct overlap after 50 directs must defer ambiguity");
    assert!(
        matches!(
            error,
            orbit_common::OrbitError::Execution(ref message)
                if message.contains("delivery_grouping_ambiguous")
        ),
        "{error:?}"
    );
    let state = fixture.state();
    assert_eq!(
        state.observed.commit, baseline,
        "observation must not advance past the ambiguous PR commit: {state:?}"
    );
}

fn ineligible_claimed_prefix_does_not_hide_pr_conflict() {
    let fixture = BoundedObservationFixture::new();
    let baseline = fixture.head();
    let a = fixture.commit("claimed A");
    fixture.record_direct("seed", &baseline, &a, "seed");
    let store = fixture.runtime.stored().sqlite_store().unwrap();
    let seed = store
        .read()
        .unwrap()
        .automation()
        .delivery_intents(
            &fixture.state().repository,
            "main",
            std::slice::from_ref(&a),
        )
        .unwrap()
        .pop()
        .unwrap();
    store
        .write(|tx| {
            tx.automation()
                .delete_delivery_intent(&seed.key, &seed.after.commit)?;
            for index in 0..49 {
                let mut intent = seed.clone();
                intent.key = format!("{}-{index:02}", seed.key);
                intent.commits.insert(0, baseline.clone());
                tx.automation().insert_delivery_intent(&intent)?;
            }
            Ok(())
        })
        .unwrap();
    // All commit inputs are pinned, so A and B keep these object IDs on
    // every run and A sorts before B in the claimed-commit scan. The
    // guard stays so an input change fails here, not as a silent
    // reordering that stops exercising the ineligible prefix.
    let b = fixture.commit("claimed B");
    assert!(a < b, "fixture must scan A before B");
    fixture.record_direct("b1", &a, &b, "b1");
    fixture.record_direct("b2", &a, &b, "b2");
    fixture.seed_pr_associations(&[a, b]);
    let error = fixture.try_evaluate().expect_err("overlap must defer");
    assert!(
        matches!(error, orbit_common::OrbitError::Execution(ref message)
        if message.contains("delivery_grouping_ambiguous")),
        "{error:?}"
    );
    assert_eq!(fixture.state().observed.commit, baseline);
}

fn ineligible_prefix_does_not_hide_direct_span_conflict() {
    let fixture = BoundedObservationFixture::new();
    let baseline = fixture.head();
    let a = fixture.commit("span A");
    fixture.record_direct("seed", &baseline, &a, "seed");
    let store = fixture.runtime.stored().sqlite_store().unwrap();
    let seed = store
        .read()
        .unwrap()
        .automation()
        .delivery_intents(
            &fixture.state().repository,
            "main",
            std::slice::from_ref(&a),
        )
        .unwrap()
        .pop()
        .unwrap();
    store
        .write(|tx| {
            tx.automation()
                .delete_delivery_intent(&seed.key, &seed.after.commit)?;
            for index in 0..48 {
                let mut intent = seed.clone();
                intent.key = format!("{}-{index:02}", seed.key);
                intent.commits.insert(0, baseline.clone());
                tx.automation().insert_delivery_intent(&intent)?;
            }
            Ok(())
        })
        .unwrap();
    let b = fixture.commit("span B");
    fixture.record_direct("span", &baseline, &b, "span");
    fixture.record_direct("b1", &a, &b, "b1");
    fixture.record_direct("b2", &a, &b, "b2");
    fixture.seed_no_pr_association(&a);
    fixture.seed_no_pr_association(&b);
    let error = fixture.try_evaluate().expect_err("span overlap must defer");
    assert!(
        matches!(error, orbit_common::OrbitError::Execution(ref message)
        if message.contains("delivery_grouping_ambiguous")),
        "{error:?}"
    );
    assert_eq!(fixture.state().observed.commit, baseline);
}

fn observe_bounded_page(pull_requests: usize, directs: usize) {
    assert!(
        pull_requests + directs > 50,
        "the fixture must exceed one delivery page"
    );
    let fixture = BoundedObservationFixture::new();
    let mut pull_request_shas = Vec::with_capacity(pull_requests);
    for index in 0..pull_requests {
        pull_request_shas.push(fixture.commit(&format!("pull request {index}")));
    }
    for index in 0..directs {
        let before = fixture.head();
        let after = fixture.commit(&format!("direct {index}"));
        fixture.record_direct(
            &format!("run-{index}"),
            &before,
            &after,
            &format!("handoff-{index:02}"),
        );
    }
    if !pull_request_shas.is_empty() {
        fixture.seed_pr_associations(&pull_request_shas);
    }

    let tip = fixture.head();
    let remainder = pull_requests + directs - 50;
    let first = fixture.evaluate();
    let first_state = first.state.as_ref().unwrap();
    assert_eq!(first_state.observed.commit, tip, "{first:?}");
    assert!(first_state.active.is_none(), "{first:?}");
    assert_eq!(first_state.pending.len(), pull_requests, "{first:?}");
    assert_eq!(first_state.unresolved.len(), remainder, "{first:?}");
    // An all-excluded prefix is retired, so those landings leave `excluded`.
    // Pull-request deliveries stay pending and keep the prefix in place.
    if pull_requests == 0 {
        assert!(first_state.excluded.is_empty(), "{first:?}");
        assert_eq!(first_state.pending_commits.len(), remainder, "{first:?}");
    } else {
        assert_eq!(first_state.excluded.len(), 50 - pull_requests, "{first:?}");
    }
    assert_eq!(first.reason, "evidence_unavailable", "{first:?}");

    let second = fixture.evaluate();
    let second_state = second.state.as_ref().unwrap();
    assert_eq!(second_state.observed.commit, tip, "{second:?}");
    assert!(second_state.active.is_none(), "{second:?}");
    assert_eq!(second_state.pending.len(), pull_requests, "{second:?}");
    assert!(second_state.unresolved.is_empty(), "{second:?}");
    if pull_requests == 0 {
        assert_eq!(second_state.covered.commit, tip, "{second:?}");
        assert!(second_state.pending_commits.is_empty(), "{second:?}");
    } else {
        assert_eq!(second_state.excluded.len(), directs, "{second:?}");
    }
    assert_eq!(second.reason, "not_due", "{second:?}");
}
