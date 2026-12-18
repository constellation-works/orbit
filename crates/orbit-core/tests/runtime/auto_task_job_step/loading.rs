use orbit_core::app::run::JobRunListParams;
use orbit_core::app::task;
use serde_json::{Value, json};

use super::support::{add_auto_task, runtime_with_job};

const READINESS: &str = "\
schemaVersion: 3
kind: Job
metadata:
  name: release-readiness
spec:
  state: disabled
  expire_when: \"now >= job.started_at + duration('24h')\"
  steps:
    - id: qa
      target: auto-task:full-qa-sweep
      wait_until: board.empty
      require_result: release-readiness/v1
      reuse_when: \"result.status == 'passed' && result.revision == job.source_revision\"
    - id: security
      target: auto-task:security-review
      when: '{{ input.security }}'
      wait_until: \"self.prev.status == 'done' && board.empty\"
      expire_when: \"now >= self.wait_started_at + duration('8h')\"
";

/// An auto-task step nested in a parallel branch.
const NESTED_READINESS: &str = "\
schemaVersion: 3
kind: Job
metadata:
  name: release-readiness
spec:
  state: disabled
  expire_when: \"now >= job.started_at + duration('24h')\"
  steps:
    - id: checks
      parallel:
        join: { mode: all }
        branches:
          - id: qa
            target: auto-task:full-qa-sweep
            wait_until: board.empty
          - id: lint
            target: activity:agent_assess_diff
";

/// A schemaVersion 3 job with no auto-task field left.
const ORDINARY_V3: &str = "\
schemaVersion: 3
kind: Job
metadata:
  name: release-readiness
spec:
  state: disabled
  steps:
    - id: only
      target: activity:agent_assess_diff
";

pub(super) fn a_disabled_auto_task_job_loads_explains_and_is_not_submitted() {
    let runtime = runtime_with_job("release-readiness", READINESS);
    add_auto_task(&runtime, "full-qa-sweep");
    let tasks_before = task::list_tasks(runtime.stored()).unwrap().len();

    let entry =
        orbit_core::app::run::show_job_catalog_entry(runtime.host(), "release-readiness").unwrap();
    assert_eq!(entry.spec.auto_task_steps().len(), 2);
    assert_eq!(
        orbit_core::app::run::job_catalog_to_json_with_last_run(&entry, None)["schema_version"],
        3
    );

    let report = orbit_core::adapter::tool_execution::run_tool(
        &runtime,
        "orbit.automation.explain",
        json!({"definition": "job:release-readiness"}),
    )
    .unwrap();
    assert_eq!(report["definition"]["kind"], "job");
    assert_eq!(report["state"], "disabled");
    assert_eq!(report["schema_version"], 3);
    assert_eq!(report["expire_when"]["bound"], "after_start");
    assert_eq!(report["expire_when"]["after_start_seconds"], 24 * 3600);
    assert_eq!(report["pinned_revision"]["pinned"], true);
    assert_eq!(report["runtime"]["executable"], true);
    let steps = report["steps"].as_array().unwrap();
    let qa = &steps[0];
    assert_eq!(qa["target"]["auto_task"], "full-qa-sweep");
    assert_eq!(qa["target"]["resolution"], "resolved");
    assert_eq!(qa["target"]["admission_guard"]["kind"], "none");
    assert_eq!(
        qa["target"]["definition_digest"].as_str().map(str::len),
        Some(64),
        "the resolved definition is frozen by digest: {qa}"
    );
    assert_eq!(qa["require_result"], "release-readiness/v1");
    assert_eq!(qa["reads"]["board"], json!(["empty"]));
    assert_eq!(qa["status"], "not_evaluated");
    assert!(qa.get("prev").is_none(), "a first step has no self.prev");
    let security = &steps[1];
    assert_eq!(security["prev"], "qa");
    assert_eq!(security["when"], "{{ input.security }}");
    assert_eq!(
        security["target"]["resolution"], "missing",
        "an undefined target is reported, not resolved: {security}"
    );
    assert_eq!(
        security["expire_when"],
        "now >= self.wait_started_at + duration('8h')"
    );

    orbit_core::app::run::submit_job_run(&runtime, "release-readiness", json!({}), None)
        .expect_err("a disabled job must not be submitted");
    assert!(
        orbit_core::app::run::list_job_runs(&runtime, JobRunListParams::default())
            .unwrap()
            .is_empty(),
        "a refused submission must record no run"
    );
    assert_eq!(
        task::list_tasks(runtime.stored()).unwrap().len(),
        tasks_before,
        "explain and a refused submission mint no task"
    );
}

/// Each case changes one thing in a specimen that loads.
pub(super) fn ill_typed_auto_task_jobs_do_not_load() {
    for (case, yaml) in [
        ("nested", NESTED_READINESS.to_string()),
        (
            "enabled",
            READINESS.replace("state: disabled", "state: enabled"),
        ),
    ] {
        assert!(
            orbit_core::app::run::show_job_catalog_entry(
                runtime_with_job("release-readiness", &yaml).host(),
                "release-readiness"
            )
            .is_ok(),
            "{case}: the specimen loads under schemaVersion 3"
        );
    }
    for (case, yaml) in [
        (
            "forward reference",
            READINESS.replace(
                "wait_until: board.empty",
                "wait_until: \"steps['security'].status == 'done'\"",
            ),
        ),
        (
            "unbounded",
            READINESS.replace(
                "expire_when: \"now >= job.started_at + duration('24h')\"",
                "expire_when: \"now >= job.started_at + duration('200h')\"",
            ),
        ),
        (
            "unknown step key",
            READINESS.replace("require_result:", "require_results:"),
        ),
        (
            "auto-task fields hidden in schemaVersion 2",
            READINESS.replace("schemaVersion: 3", "schemaVersion: 2"),
        ),
        (
            "nested auto-task fields hidden in schemaVersion 2",
            NESTED_READINESS.replace("schemaVersion: 3", "schemaVersion: 2"),
        ),
        (
            "null step wait field in schemaVersion 2",
            ORDINARY_V3.replace("schemaVersion: 3", "schemaVersion: 2")
                + "      wait_until: null\n",
        ),
        (
            "null job expiry in schemaVersion 2",
            ORDINARY_V3
                .replace("schemaVersion: 3", "schemaVersion: 2")
                .replace("state: disabled", "state: disabled\n  expire_when: null"),
        ),
    ] {
        let runtime = runtime_with_job("release-readiness", &yaml);
        orbit_core::app::run::show_job_catalog_entry(runtime.host(), "release-readiness")
            .expect_err(case);
        let listed = orbit_core::app::run::list_job_catalog_with_last_run(
            runtime.host(),
            true,
            orbit_core::app::run::JobCatalogFilter::All,
        )
        .unwrap();
        assert!(
            listed
                .iter()
                .all(|(entry, _)| entry.job_id != "release-readiness"),
            "{case}: a refused job must not be listed"
        );
        let explained = orbit_core::adapter::tool_execution::run_tool(
            &runtime,
            "orbit.automation.explain",
            json!({"definition": "job:release-readiness"}),
        )
        .map(|value: Value| value.to_string());
        assert!(explained.is_err(), "{case}: explained a refused job");
    }
}

/// The declared version, not the remaining fields, is reported: a
/// schemaVersion 3 job whose fields are gone or null keeps it, and only an
/// explicit downgrade to 2 makes it ordinary.
pub(super) fn a_schema_version_3_job_keeps_its_version_without_its_fields() {
    for (case, yaml) in [
        ("no auto-task field", ORDINARY_V3.to_string()),
        (
            "a null step wait field",
            ORDINARY_V3.to_string() + "      wait_until: null\n",
        ),
    ] {
        let runtime = runtime_with_job("release-readiness", &yaml);
        let entry =
            orbit_core::app::run::show_job_catalog_entry(runtime.host(), "release-readiness")
                .unwrap_or_else(|error| panic!("{case}: {error}"));
        assert_eq!(
            orbit_core::app::run::job_catalog_to_json_with_last_run(&entry, None)["schema_version"],
            3,
            "{case}"
        );
    }

    let runtime = runtime_with_job(
        "release-readiness",
        &ORDINARY_V3.replace("schemaVersion: 3", "schemaVersion: 2"),
    );
    let entry =
        orbit_core::app::run::show_job_catalog_entry(runtime.host(), "release-readiness").unwrap();
    assert!(!entry.spec.is_auto_task_job(), "the downgrade is ordinary");
    assert_eq!(
        orbit_core::app::run::job_catalog_to_json_with_last_run(&entry, None)["schema_version"],
        2
    );
}
