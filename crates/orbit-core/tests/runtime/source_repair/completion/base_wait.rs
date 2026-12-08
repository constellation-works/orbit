//! A published completion that fails on the same required check as its base.

use orbit_core::test_support::EngineHost;
use orbit_types::workflow::{FinalRecoveryAfter, FinalRecoveryDecision};

use super::*;

pub(crate) fn completion_requeues_under_base_wait_before_asking_recovery() {
    let (f, _) = fixture_with_auto_fix(false);
    tail_forge(&f, "lost_read");
    std::fs::write(f._root.path().join("lost-read"), "reads succeed").unwrap();
    let job = f
        ._root
        .path()
        .join("global/resources/jobs/task_pr_pipeline.yaml");
    let mut spec: Value = serde_yaml::from_str(&std::fs::read_to_string(&job).unwrap()).unwrap();
    spec["spec"]["steps"]
        .as_array_mut()
        .unwrap()
        .last_mut()
        .unwrap()["default_input"]["max_wait_seconds"] = json!(0);
    std::fs::write(&job, serde_yaml::to_string(&spec).unwrap()).unwrap();

    let failed = json!({
        "__typename":"CheckRun", "name":"native", "status":"COMPLETED",
        "conclusion":"FAILURE", "isRequired":true,
        "checkSuite":{"workflowRun":{"workflow":{"name":"CI"}}}
    });
    let contexts = json!({"contexts":{"pageInfo":{"hasNextPage":false},"nodes":[failed]}});
    let answer = json!({"data":{"repository":{"pullRequest":{
        "headRefOid":f.head,
        "commits":{"nodes":[{"commit":{"oid":f.head,"statusCheckRollup":contexts}}]},
        "baseRef":{"target":{"statusCheckRollup":contexts}}
    }}}});
    let required = f._root.path().join("required-checks.json");
    std::fs::write(&required, answer.to_string()).unwrap();

    let gh = f._root.path().join("bin/gh");
    let script = std::fs::read_to_string(&gh).unwrap();
    let line = script
        .lines()
        .find(|line| line.contains("*isRequired*)"))
        .unwrap();
    let script = script.replace(
        line,
        &format!("     *isRequired*) cat '{}' ;;", required.display()),
    );
    std::fs::write(&gh, script).unwrap();

    let mut published: Value = serde_json::from_slice(&std::fs::read(&f.answer).unwrap()).unwrap();
    published["mergeStateStatus"] = json!("BLOCKED");
    published["statusCheckRollup"] = json!([failed]);
    std::fs::write(&f.answer, published.to_string()).unwrap();
    let (result, attempts) = run_tail_expect(&f, 1);
    assert!(!result.is_ok_and(|outcome| outcome.success));
    assert_eq!(attempts, ["complete_pr"]);
    let state = orbit_core::app::run::read_run_state(&f.runtime, &f.source.run_id)
        .unwrap()
        .unwrap();
    assert!(matches!(
        state.final_recovery.and_then(|recovery| recovery.decision),
        Some(FinalRecoveryDecision::Requeue {
            after: Some(FinalRecoveryAfter::BaseGreen),
            ..
        })
    ));
    assert_eq!(
        task::get_task(&f.runtime, &f.task).unwrap().status,
        TaskStatus::Backlog
    );
    assert!(
        task::get_task_decision_requests(&f.runtime, &f.task)
            .unwrap()
            .is_empty()
    );
    assert!(
        RunLifecycle::admit_task_for_workflow(
            &EngineHost::new(&f.runtime),
            &f.task,
            "worktree_setup",
        )
        .is_err()
    );
}
