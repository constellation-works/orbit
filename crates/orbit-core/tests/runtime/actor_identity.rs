//! Process-envelope attribution through runtime bootstrap and a persisted task write.
//! Each case runs in a child so environment and mutable Orbit state stay isolated.

use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_core::runtime::context::ActorIdentity;
use orbit_core::runtime::context::ActorKind;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tracing::{Event, Subscriber};
use tracing_subscriber::Layer;
use tracing_subscriber::layer::Context;
use tracing_subscriber::prelude::*;

type ActorCase<'a> = (&'a [(&'a str, &'a str)], &'a str);

#[test]
fn agent_envelopes_never_fall_back_to_human_attribution() {
    let cases: &[ActorCase<'_>] = &[
        (
            &[
                ("ORBIT_AGENT_NAME", "copilot"),
                ("ORBIT_AGENT_MODEL", "claude-sonnet-5"),
            ],
            "unknown",
        ),
        (
            &[
                ("ORBIT_AGENT_NAME", "claude"),
                ("ORBIT_AGENT_MODEL", "gpt-5"),
            ],
            "unknown",
        ),
        (&[("ORBIT_AGENT_NAME", "agy")], "unknown"),
        (&[("ORBIT_AGENT_NAME", "cursor")], "unknown"),
        (&[("ORBIT_AGENT_MODEL", "unrecognized-model")], "unknown"),
        (&[("ORBIT_MANAGED_RUN_CONTEXT", "1")], "unknown"),
        (&[("ORBIT_TASK_ACTOR_KIND", "agent")], "unknown"),
        (
            &[
                ("ORBIT_AGENT_NAME", "copilot"),
                ("ORBIT_ACTOR", "named-human"),
                ("ORBIT_OPERATOR", "1"),
            ],
            "unknown",
        ),
        (
            &[
                ("ORBIT_MANAGED_RUN_CONTEXT", "1"),
                ("ORBIT_ACTOR", "named-human"),
                ("ORBIT_OPERATOR", "1"),
            ],
            "unknown",
        ),
        (
            &[
                ("ORBIT_AGENT_NAME", "claude"),
                ("ORBIT_AGENT_MODEL", "claude-sonnet-5"),
            ],
            "claude",
        ),
        (&[("ORBIT_AGENT_MODEL", "gpt-5")], "codex"),
        (
            &[
                ("ORBIT_AGENT_NAME", "muse"),
                ("ORBIT_AGENT_MODEL", "muse-wonder-1.0"),
            ],
            "muse",
        ),
        (&[("ORBIT_AGENT_MODEL", "muse-wonder-1.0")], "muse"),
        (
            &[
                ("ORBIT_AGENT_NAME", "muse"),
                ("ORBIT_AGENT_MODEL", "claude-sonnet-5"),
            ],
            "unknown",
        ),
        (&[], "human:fixture-user"),
        (&[("ORBIT_ACTOR", "named-human")], "named-human"),
        (&[("ORBIT_OPERATOR", "1")], "operator"),
    ];
    let child = "actor_identity::process_actor_is_used_for_task_attribution";
    for (env, expected) in cases {
        let mut command = Command::new(std::env::current_exe().unwrap());
        orbit_common::test_env::clear_inherited_authority(|key| {
            command.env_remove(key);
        });
        command
            .args(["--exact", child, "--ignored", "--nocapture"])
            .env("USER", "fixture-user")
            .env("USERNAME", "fixture-user")
            .env("LOGNAME", "fixture-user")
            .env("ORBIT_TEST_EXPECTED_ACTOR", expected)
            .envs(env.iter().copied());
        let output = command.output().unwrap();
        orbit_common::test_env::assert_child_test_passed(
            child,
            output.status,
            &output.stdout,
            &output.stderr,
        );
    }
}

struct ActorWarnings(Arc<AtomicUsize>);

impl<S: Subscriber> Layer<S> for ActorWarnings {
    fn on_event(&self, event: &Event<'_>, _context: Context<'_, S>) {
        if event.metadata().target() == "orbit.core.actor"
            && *event.metadata().level() == tracing::Level::WARN
        {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
}

#[test]
#[ignore = "isolated child entry point"]
fn process_actor_is_used_for_task_attribution() {
    let expected = std::env::var("ORBIT_TEST_EXPECTED_ACTOR").unwrap();
    let warnings = Arc::new(AtomicUsize::new(0));
    let subscriber = tracing_subscriber::registry().with(ActorWarnings(warnings.clone()));
    let _subscriber = tracing::subscriber::set_default(subscriber);
    let actor = ActorIdentity::from_env(&orbit_common::EnvSnapshot::capture());
    assert_eq!(actor.label, expected);
    let expected_kind = match expected.as_str() {
        "unknown" => ActorKind::Unknown,
        "claude" | "codex" | "muse" => ActorKind::Agent,
        _ => ActorKind::Human,
    };
    assert_eq!(actor.kind, expected_kind);
    assert_eq!(warnings.load(Ordering::SeqCst) > 0, expected == "unknown");

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("global");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Process actor attribution fixture".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(task.created_by.as_deref(), Some(expected.as_str()));
    assert_eq!(
        task::get_task(runtime.stored(), &task.id)
            .unwrap()
            .created_by,
        task.created_by
    );
}

#[test]
fn automated_attribution_ignores_ambient_agent_session_env() {
    let child = "actor_identity::automated_attribution_child";
    let mut command = Command::new(std::env::current_exe().unwrap());
    orbit_common::test_env::clear_inherited_authority(|key| {
        command.env_remove(key);
    });
    command
        .args(["--exact", child, "--ignored", "--nocapture"])
        .env("USER", "fixture-user")
        .env("USERNAME", "fixture-user")
        .env("LOGNAME", "fixture-user")
        .env("CLAUDE_CODE_SESSION_ID", "ambient-session")
        .env("ORBIT_AGENT_MODEL", "claude-sonnet-5-5");
    let logs = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let output = orbit_common::test_env::run_child_test(&mut command, child, logs.path());
    orbit_common::test_env::assert_child_test_passed(
        child,
        output.status,
        &output.stdout,
        &output.stderr,
    );
}

#[test]
#[ignore = "isolated child entry point"]
fn automated_attribution_child() {
    use chrono::Utc;
    use orbit_types::identity::RecordActorKind;
    use orbit_types::workflow::{JobRun, JobRunState};

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("global");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();

    let routine = runtime.host().automated_record_actor(None);
    assert_eq!(routine.actor_kind, RecordActorKind::Routine);
    assert_eq!(routine.label, "system");
    assert!(routine.session_id.is_none() && routine.formation_room.is_none());
    assert!(routine.seat.is_none() && routine.provider.is_none() && routine.model.is_none());

    let now = Utc::now();
    let run_id = "jrun-actor-identity-fixture";
    runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .write(|tx| {
            tx.job_run().put(
                &runtime.base().workspace_id().unwrap(),
                &JobRun {
                    build: None,
                    run_id: run_id.into(),
                    job_id: "task_pr_pipeline".into(),
                    attempt: 1,
                    state: JobRunState::Running,
                    scheduled_at: now,
                    created_at: now,
                    started_at: Some(now),
                    finished_at: None,
                    duration_ms: None,
                    pid: None,
                    pid_start_time: None,
                    input: None,
                    retry_source_run_id: None,
                    knowledge_metrics: None,
                    resolved_crew: Some("fixture-crew".into()),
                    crew_model: Some("gpt-5".into()),
                    steps: Vec::new(),
                    executed_on: None,
                },
                None,
            )
        })
        .unwrap();
    let actor = runtime.host().automated_record_actor(Some(run_id));
    assert_eq!(actor.actor_kind, RecordActorKind::JobRun);
    assert_eq!(actor.label, "codex");
    assert_eq!(actor.provider.as_deref(), Some("openai"));
    assert_eq!(actor.model.as_deref(), Some("gpt-5"));
    assert_eq!(actor.crew.as_deref(), Some("fixture-crew"));
    assert_eq!(actor.job_run_id.as_deref(), Some(run_id));
    assert!(actor.session_id.is_none() && actor.formation_room.is_none() && actor.seat.is_none());
}
