//! The approval drain's own step graph [ORB-15381]. The shipped
//! `workspace_auto_pipeline` job runs in this process the way its worker
//! would; every child it submits gets a substitute worker that never claims
//! its run. The test claims each pilot itself, so a pilot stays running until
//! the test ends it. Only the pilot's agent output is fixture data.

use orbit_core::app::run::DrainAdmissionsStopRequest;
use orbit_core::app::task;
use orbit_engine::RunLifecycle;
use std::time::{Duration, Instant};

use super::*;
use crate::dispatch_admission::PressureProbe;

pub(super) const PILOT_JOB: &str = "task_pilot_pipeline";

pub(super) const LEAF_JOB: &str = "task_auto_pipeline";

impl Workspace {
    /// Poll `probe` until it yields, failing after a generous deadline with
    /// what the drain `drain` last did.
    pub(super) fn wait_for<T>(
        &self,
        drain: &str,
        what: &str,
        mut probe: impl FnMut() -> Option<T>,
    ) -> T {
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            if let Some(found) = probe() {
                return found;
            }
            if Instant::now() >= deadline {
                let state = orbit_core::app::run::read_run_state(self.runtime.stored(), drain)
                    .unwrap()
                    .unwrap();
                let children = state
                    .child_dispatches
                    .iter()
                    .map(|child| {
                        let run = self.run(&child.child_run_id);
                        format!("{} {} {}", child.job_name, run.run_id, run.state)
                    })
                    .collect::<Vec<_>>();
                panic!(
                    "timed out waiting for {what}; drain {}: children {children:?}, last pass {}",
                    self.run(drain).state,
                    state.pipeline
                );
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// The `index`th pilot `drain` started, claimed by this process so it
    /// runs until the test ends it, whatever its substitute worker does.
    pub(super) fn claimed_pilot(&self, drain: &str, index: usize) -> String {
        let pilot = self.wait_for(drain, "an approval pilot", || {
            self.children(drain, PILOT_JOB).into_iter().nth(index)
        });
        let jobs = orbit_core::runtime::JobRuns::shared(
            self.runtime.stored().sqlite_store().unwrap(),
            self.runtime.base().workspace_id().unwrap(),
        );
        jobs.mark_job_run_running(&pilot, Utc::now(), std::process::id())
            .unwrap();
        pilot
    }
}

impl Workspace {
    /// The same fixture with every shipped job and activity deployed, as
    /// `orbit init` leaves a host.
    pub(super) fn with_shipped_jobs() -> Self {
        let mut workspace = Self::new();
        let global = workspace._root.path().join("home/.orbit");
        orbit_core::bootstrap::init::init_workspace_at_root(
            &orbit_common::EnvSnapshot::capture(),
            &global,
            orbit_core::bootstrap::init::InitOptions {
                global_only: true,
                refresh_defaults: true,
                ..Default::default()
            },
        )
        .unwrap();
        workspace.runtime = orbit_core::runtime::with_automation_machine_identity(
            orbit_core::runtime::with_host_resource_probe(
                orbit_core::composition::from_roots(&global, &workspace.repo.join(".orbit"))
                    .unwrap(),
                PressureProbe::calm(),
            ),
            Some("fixture-machine".into()),
        );
        workspace
    }

    /// A backlog task scoped to its own new file, so two never conflict.
    pub(super) fn backlog_task(&self, title: &str) -> Task {
        let file = format!("{title}.md");
        self.commit_file(&file, "fixture\n", title);
        task::add_task(
            &self.runtime,
            TaskAddParams {
                title: title.into(),
                description: format!("Ship {title}."),
                acceptance_criteria: vec!["The change is in place.".into()],
                plan: format!("Edit {file}."),
                status: Some(TaskStatus::Backlog),
                context_files: vec![format!("file:{file}")],
                complexity: TaskComplexity::Low,
                ..Default::default()
            },
        )
        .unwrap()
    }

    /// The children of `drain` running `job`, oldest first.
    pub(super) fn children(&self, drain: &str, job: &str) -> Vec<String> {
        orbit_core::app::run::read_run_state(self.runtime.stored(), drain)
            .unwrap()
            .map(|state| {
                state
                    .child_dispatches
                    .into_iter()
                    .filter(|child| child.job_name == job)
                    .map(|child| child.child_run_id)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The leaf `drain` started for `task`, once it has.
    pub(super) fn leaf_for(&self, drain: &str, task: &Task) -> Option<String> {
        self.children(drain, LEAF_JOB).into_iter().find(|leaf| {
            self.run(leaf).input.is_some_and(|input| {
                input["task_ids"]
                    .as_array()
                    .is_some_and(|ids| ids.contains(&json!(task.id)))
            })
        })
    }

    pub(super) fn run(&self, run_id: &str) -> orbit_types::workflow::JobRun {
        orbit_core::app::run::show_job_run(&self.runtime, run_id).unwrap()
    }

    pub(super) fn live(&self, run_id: &str) -> bool {
        !self.run(run_id).state.is_terminal()
    }

    /// A slot's task leaves the backlog and then its leaf ends, as a delivery
    /// that reaches review does. In the other order a pass between the two
    /// writes sees a free slot and the task still in the backlog, and admits
    /// it again: that duplicate never runs, so it holds the drain's only slot
    /// until its substitute worker gives up.
    pub(super) fn settle_leaf(&self, leaf: &str, task: &Task) {
        orbit_core::test_support::EngineHost::new(&self.runtime)
            .apply_task_automation_update(
                &task.id,
                orbit_engine::TaskAutomationUpdate {
                    status: Some(TaskStatus::Archived),
                    ..Default::default()
                },
            )
            .unwrap();
        self.finish(leaf, JobRunState::Success);
    }
}

#[test]
fn backlog_work_is_admitted_while_the_approval_pilot_runs_and_the_drain_waits_for_it() {
    if !crate::dispatch_admission::isolated(
        "drain_approval::step_graph::backlog_work_is_admitted_while_the_approval_pilot_runs_and_the_drain_waits_for_it",
    ) {
        return;
    }
    let workspace = Workspace::with_shipped_jobs();
    let release = workspace._root.path().join("release-workers");
    let mut owned_workers =
        crate::worker_fixture::install_owned_workers(&release, workspace.repo.clone());
    owned_workers.retain_workspace(workspace._root.clone());
    let proposed = workspace.task("proposed", &[], &["file:README.md"], TaskComplexity::Low);
    let eligible = workspace.backlog_task("eligible");

    let drain = orbit_core::app::run::submit_pipeline_run(
        &workspace.runtime,
        "workspace_auto_pipeline",
        json!({
            "for_seconds": 3600,
            "max_active_leaf_runs": 1,
            "completion": "review",
            "approve_proposed": true,
            "auto_concurrency": "enforce",
            "poll_sleep_seconds": 0,
            "idle_sleep_seconds": 600,
        }),
        None,
        None,
    )
    .unwrap()
    .run_id;
    let executor = {
        let runtime = workspace.runtime.clone();
        let drain = drain.clone();
        std::thread::spawn(move || {
            orbit_core::app::run::execute_pipeline_run_worker(&runtime, &drain)
        })
    };

    // The first pass starts the pilot, and admission does not wait for it.
    let pilot = workspace.claimed_pilot(&drain, 0);
    let initial_input = orbit_core::app::run::read_run_state(workspace.runtime.stored(), &drain)
        .unwrap()
        .unwrap()
        .initial_input;
    assert_eq!(
        initial_input["poll_sleep_seconds"], 0,
        "the shipped worker uses the timing submitted with the drain"
    );
    assert_eq!(
        initial_input["idle_sleep_seconds"], 600,
        "the shipped worker uses the timing submitted with the drain"
    );
    let eligible_leaf = workspace.wait_for(&drain, "the eligible task's leaf", || {
        workspace.leaf_for(&drain, &eligible)
    });
    assert!(
        workspace.live(&pilot),
        "the eligible task was admitted while the pilot ran"
    );

    // A slot freed mid-pilot is refilled while the pilot still runs, and the
    // idle passes in between waited on the pilot, not the idle sleep.
    workspace.settle_leaf(&eligible_leaf, &eligible);
    let refill = workspace.backlog_task("refill");
    let refill_leaf = workspace.wait_for(&drain, "the refill's leaf", || {
        workspace.leaf_for(&drain, &refill)
    });
    assert!(workspace.live(&pilot), "the slot was refilled mid-pilot");
    assert_eq!(
        workspace.children(&drain, PILOT_JOB),
        vec![pilot.clone()],
        "a live pilot's task is never piloted again, and no second pilot starts"
    );

    // The pilot approves its task and finishes: the pass that sees it records
    // the approval, admits the task and pilots what was filed meanwhile.
    workspace.settle_leaf(&refill_leaf, &refill);
    let late = workspace.task("late", &[], &["file:README.md"], TaskComplexity::Low);
    let applied = workspace
        .apply(
            &pilot,
            vec![assessment(&proposed)],
            json!({"drain_promotion": {"run_id": drain}}),
        )
        .unwrap();
    assert_eq!(applied["drain_approval"][0]["approved"], true, "{applied}");
    workspace.finish(&pilot, JobRunState::Success);
    workspace.wait_for(&drain, "the approved task's leaf", || {
        workspace.leaf_for(&drain, &proposed)
    });
    let second_pilot = workspace.claimed_pilot(&drain, 1);

    // Admissions close with that pilot still live: the loop ends, and the
    // drain stays open for it.
    orbit_core::app::run::stop_workspace_auto_admissions(
        &workspace.runtime,
        DrainAdmissionsStopRequest {
            actor: "operator",
            source: "fixture",
            reason: None,
            claim_token: None,
            force: false,
        },
    )
    .unwrap();
    workspace.wait_for(&drain, "the drain loop to end", || {
        let state =
            orbit_core::app::run::read_run_state(workspace.runtime.stored(), &drain).unwrap()?;
        (state.pipeline["drain"]["broke"] == true).then_some(())
    });
    // approval_join polls live pilots for up to its 3600s bound, so a claimed
    // pilot cannot let the drain end early. The apply below is the handshake
    // that this drain's authority is still valid.
    assert!(workspace.live(&drain), "the drain waits for its pilot");

    // So the pilot's apply step still finds the drain's authority valid.
    let applied = workspace
        .apply(
            &second_pilot,
            vec![assessment(&late)],
            json!({"drain_promotion": {"run_id": drain}}),
        )
        .unwrap();
    assert_eq!(applied["drain_approval"][0]["approved"], true, "{applied}");
    workspace.finish(&second_pilot, JobRunState::Success);
    executor.join().unwrap().unwrap();
    // Reap every substitute (the drain itself and each dispatched child)
    // before the release marker and temporary root are removed.
    let mut expected_workers = vec![drain.clone()];
    expected_workers.extend(
        orbit_core::app::run::read_run_state(workspace.runtime.stored(), &drain)
            .unwrap()
            .unwrap()
            .child_dispatches
            .iter()
            .map(|child| child.child_run_id.clone()),
    );
    owned_workers.release_and_wait(&expected_workers);

    // Pin actual graph execution, including the short active-pilot branch
    // and the final authority join; checking the job text would prove neither.
    let filter = orbit_store::contract::V2AuditEventFilter {
        workspace_id: workspace.runtime.base().workspace_id().unwrap(),
        run_id: Some(drain.clone()),
        limit: Some(100_000),
        oldest_first: true,
        ..Default::default()
    };
    let rows = workspace
        .runtime
        .stored()
        .stores()
        .host_store()
        .read()
        .unwrap()
        .v2_audit()
        .list(&filter)
        .unwrap();
    let events: Vec<Value> = rows
        .iter()
        .map(|row| serde_json::from_str(&row.payload_json).unwrap())
        .collect();
    for step in ["pilot_wait", "approval_join"] {
        assert!(
            events
                .iter()
                .any(|event| event["body_kind"] == "step_started" && event["step_id"] == step),
            "the real drain must execute {step}"
        );
    }
    assert_eq!(workspace.run(&drain).state, JobRunState::Success);
    assert_eq!(
        workspace.run(&drain).input.as_ref().unwrap()["auto_concurrency"],
        "enforce"
    );
    let state = orbit_core::app::run::read_run_state(workspace.runtime.stored(), &drain)
        .unwrap()
        .unwrap();
    assert_eq!(
        state
            .pull_drain
            .drain_last_pass
            .as_ref()
            .unwrap()
            .admission_forecast
            .as_ref()
            .unwrap()
            .mode,
        "enforce",
        "the shipped graph must forward its captured mode into real admission"
    );

    assert_eq!(workspace.status(&late), TaskStatus::Backlog);
    let report = orbit_core::app::run::read_run_state(workspace.runtime.stored(), &drain)
        .unwrap()
        .unwrap()
        .pull_drain
        .drain_approvals
        .unwrap();
    assert_eq!(report.approved_total, 2);
    assert_eq!(report.approved, vec![proposed.id.clone(), late.id.clone()]);
}
