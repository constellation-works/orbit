//! Process-envelope attribution through runtime bootstrap and a persisted task write.
//! Each case runs in a child so environment and mutable Orbit state stay isolated.

use orbit_core::app::task;
use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
use orbit_core::runtime::context::ActorIdentity;
use orbit_core::runtime::context::ActorKind;
use orbit_types::identity::{RecordActorKind, is_automation_actor, is_unattributed_actor};
use orbit_types::task::is_human_attributed_task_actor;
use orbit_types::telemetry::{
    ACTOR_ALIAS_MAP_VERSION, ActorKind as AuditActorKind, canonical_actor_for_role_label,
};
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
        (&[], "unidentified"),
        (&[("ORBIT_ACTOR", "named-human")], "named-human"),
        (
            &[("ORBIT_ACTOR", "program:weekly-drain")],
            "program:weekly-drain",
        ),
        (&[("ORBIT_ACTOR", "program:")], "unknown"),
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
    let actor = ActorIdentity::from_env(&orbit_common::Env::capture());
    assert_eq!(actor.label, expected);
    let expected_kind = match expected.as_str() {
        "unknown" | "unidentified" => ActorKind::Unknown,
        "claude" | "codex" | "muse" => ActorKind::Agent,
        label if label.starts_with("program:") => ActorKind::Program,
        _ => ActorKind::Human,
    };
    assert_eq!(actor.kind, expected_kind);
    assert_eq!(
        actor.os_user(),
        (expected == "unidentified").then_some("fixture-user")
    );
    // Only the last-resort `unknown` warns: warning on the unidentified
    // fallback would create the JSONL log in quiet reads and confined
    // plugin children that must leave no log behind.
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
    let created_history = task::get_task_history(runtime.stored(), &task.id).unwrap();
    let created_entry = created_history
        .iter()
        .find(|entry| entry.event == "created")
        .expect("created history entry");
    assert_eq!(created_entry.by, expected);
    if expected == "unidentified" {
        let created_actor = created_entry
            .actor
            .as_deref()
            .expect("unidentified create records structured actor");
        assert_eq!(created_actor.actor_kind, RecordActorKind::Unknown);
        assert_eq!(created_actor.label, "unidentified");
        assert_eq!(created_actor.os_user.as_deref(), Some("fixture-user"));
    } else if expected.starts_with("program:") {
        let created_actor = created_entry
            .actor
            .as_deref()
            .expect("program create records structured actor");
        assert_eq!(created_actor.actor_kind, RecordActorKind::Routine);
        assert_eq!(created_actor.label, expected);
        assert_eq!(created_actor.os_user, None);
    }

    task::update_task_with_identity(
        &runtime,
        &task.id,
        TaskUpdateParams {
            comment: Some("attribution check comment".into()),
            priority: Some(orbit_types::task::TaskPriority::High),
            ..Default::default()
        },
        None,
        None,
    )
    .unwrap();
    let comments = task::get_task_comments(runtime.stored(), &task.id).unwrap();
    let comment = comments.last().expect("recorded comment");
    assert_eq!(comment.by, expected);
    if expected == "unidentified" {
        let comment_actor = comment
            .actor
            .as_deref()
            .expect("unidentified comment records structured actor");
        assert_eq!(comment_actor.actor_kind, RecordActorKind::Unknown);
        assert_eq!(comment_actor.label, "unidentified");
        assert_eq!(comment_actor.os_user.as_deref(), Some("fixture-user"));
    } else if expected.starts_with("program:") {
        let comment_actor = comment
            .actor
            .as_deref()
            .expect("program comment records structured actor");
        assert_eq!(comment_actor.actor_kind, RecordActorKind::Routine);
        assert_eq!(comment_actor.label, expected);
    }
}

#[cfg(unix)]
#[test]
fn interactive_terminal_without_name_records_human_os_user() {
    let child = "actor_identity::interactive_terminal_records_human_child";
    let mut command = Command::new(std::env::current_exe().unwrap());
    orbit_common::test_env::clear_inherited_authority(|key| {
        command.env_remove(key);
    });
    command
        .args(["--exact", child, "--ignored", "--nocapture"])
        .env("USER", "fixture-user")
        .env("USERNAME", "fixture-user")
        .env("LOGNAME", "fixture-user");
    let logs = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let output = orbit_common::test_env::run_child_test(&mut command, child, logs.path());
    orbit_common::test_env::assert_child_test_passed(
        child,
        output.status,
        &output.stdout,
        &output.stderr,
    );
}

#[cfg(unix)]
#[test]
#[ignore = "isolated child entry point"]
fn interactive_terminal_records_human_child() {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    struct Restore([(OwnedFd, libc::c_int); 2]);
    impl Drop for Restore {
        fn drop(&mut self) {
            for (saved, stream) in &self.0 {
                // SAFETY: `saved` is this stream's own open duplicate.
                unsafe { libc::dup2(saved.as_raw_fd(), *stream) };
            }
        }
    }

    let (mut master, mut slave) = (-1, -1);
    // SAFETY: both out-pointers are valid, and the optional ones may be null.
    let opened = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(opened, 0, "openpty: {}", std::io::Error::last_os_error());
    // SAFETY: a successful openpty returned two descriptors nothing else owns.
    let (_master, slave) = unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
    let _restore = Restore([libc::STDIN_FILENO, libc::STDERR_FILENO].map(|stream| {
        // SAFETY: both streams are open in this isolated child process.
        let saved = unsafe { OwnedFd::from_raw_fd(libc::dup(stream)) };
        // SAFETY: `slave` is open.
        assert_ne!(unsafe { libc::dup2(slave.as_raw_fd(), stream) }, -1);
        (saved, stream)
    }));

    let actor = ActorIdentity::from_env(&orbit_common::Env::capture());
    assert_eq!(actor.kind, ActorKind::Human);
    assert_eq!(actor.label, "human:fixture-user");
    assert_eq!(actor.os_user(), None);

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("global");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Interactive terminal attribution fixture".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(task.created_by.as_deref(), Some("human:fixture-user"));
    let history = task::get_task_history(runtime.stored(), &task.id).unwrap();
    let created = history.iter().find(|e| e.event == "created").unwrap();
    assert_eq!(created.by, "human:fixture-user");
    assert_eq!(
        created.actor.as_deref().map(|a| a.actor_kind),
        Some(RecordActorKind::Human)
    );
    assert_eq!(
        created.actor.as_deref().and_then(|a| a.os_user.as_deref()),
        None
    );
}

#[test]
fn unidentified_and_program_actors_are_excluded_from_human_and_classified_in_audit() {
    for (label, expected_human) in [
        // Agent families
        ("codex", false),
        ("claude", false),
        ("CLAUDE", false),
        ("gemini", false),
        ("grok", false),
        ("muse", false),
        // Model strings and shorthands named in actor-identity.md
        ("claude-opus-5-5", false),
        ("gpt-6-luna", false),
        ("opus", false),
        ("sonnet", false),
        ("claude-sonnet-5", false),
        ("fable-5.1", false),
        ("haiku", false),
        ("Haiku", false),
        ("HAIKU", false),
        (" haiku ", false),
        // System / synthetic labels
        ("admin", false),
        ("Admin", false),
        ("ADMIN", false),
        (" admin ", false),
        ("system", false),
        ("SYSTEM", false),
        ("program", false),
        ("PROGRAM", false),
        ("program:", false),
        ("program:clock", false),
        ("PROGRAM:clock", false),
        ("program:drain", false),
        ("program:run-worker", false),
        ("program:weekly-drain", false),
        ("hook", false),
        ("Hook", false),
        ("HOOK", false),
        (" hook ", false),
        // Unattributed and bare fallback labels
        ("unknown", false),
        ("UNKNOWN", false),
        ("unverified", false),
        ("UNVERIFIED", false),
        ("unidentified", false),
        ("UNIDENTIFIED", false),
        ("anonymous", false),
        ("ANONYMOUS", false),
        ("agent", false),
        ("AGENT", false),
        (" agent ", false),
        ("workflow", false),
        ("WORKFLOW", false),
        (" workflow ", false),
        // Reserved non-human task actors
        ("precedent", false),
        ("PRECEDENT", false),
        ("application", false),
        ("APPLICATION", false),
        ("application:foo", false),
        // Human and empty human-prefix labels
        ("human", true),
        ("HUMAN", true),
        ("operator", true),
        ("OPERATOR", true),
        ("dashboard", true),
        ("DASHBOARD", true),
        ("human:daniel", true),
        ("HUMAN:Daniel", true),
        ("named-human", true),
        ("human:", false),
        ("HUMAN:", false),
        ("human:   ", false),
        ("human:\t\n", false),
        (" human: ", false),
        // Blank labels
        ("", false),
        ("   ", false),
    ] {
        assert_eq!(
            is_human_attributed_task_actor(label),
            expected_human,
            "is_human_attributed_task_actor({label:?}) must be {expected_human}"
        );
    }

    // Direct automation / unattributed checks for non-human labels reconciled
    // with canonical_actor_for_role_label.
    for label in [
        "haiku",
        "Haiku",
        "HAIKU",
        " haiku ",
        "admin",
        "Admin",
        "ADMIN",
        " admin ",
        "hook",
        "Hook",
        "HOOK",
        " hook ",
        "system",
        "SYSTEM",
        "program:clock",
        "PROGRAM:clock",
        "claude",
        "CLAUDE",
    ] {
        assert!(
            is_automation_actor(label),
            "is_automation_actor({label:?}) must be true"
        );
        assert!(
            !is_unattributed_actor(label),
            "is_unattributed_actor({label:?}) must be false"
        );
    }
    for label in [
        "unknown",
        "UNKNOWN",
        "unverified",
        "UNVERIFIED",
        "unidentified",
        "UNIDENTIFIED",
        "anonymous",
        "ANONYMOUS",
        "agent",
        "AGENT",
        " agent ",
        "program",
        "PROGRAM",
        "program:",
        "human:",
        "HUMAN:",
        "human:   ",
    ] {
        assert!(
            is_unattributed_actor(label),
            "is_unattributed_actor({label:?}) must be true"
        );
        assert!(
            !is_automation_actor(label),
            "is_automation_actor({label:?}) must be false"
        );
    }

    // Parity between canonical audit actor classification and task/automation checks.
    for label in [
        "codex",
        "claude",
        "CLAUDE",
        "gemini",
        "grok",
        "muse",
        "claude-opus-5-5",
        "gpt-6-luna",
        "opus",
        "sonnet",
        "claude-sonnet-5",
        "fable-5.1",
        "haiku",
        "Haiku",
        " haiku ",
        "admin",
        "ADMIN",
        " admin ",
        "system",
        "SYSTEM",
        "hook",
        "HOOK",
        " hook ",
        "program:clock",
        "PROGRAM:clock",
        "program",
        "program:",
        "unknown",
        "unverified",
        "unidentified",
        "agent",
        "AGENT",
        "human",
        "HUMAN",
        "operator",
        "dashboard",
        "human:daniel",
        "HUMAN:Daniel",
        "human:",
        "human:   ",
        "",
        "   ",
    ] {
        let canonical = canonical_actor_for_role_label(label);
        match canonical.kind {
            AuditActorKind::Human => {
                assert!(
                    is_human_attributed_task_actor(label),
                    "parity failed for Human label {label:?}"
                );
                assert!(
                    !is_automation_actor(label),
                    "parity failed for Human label {label:?}: automation must be false"
                );
                assert!(
                    !is_unattributed_actor(label),
                    "parity failed for Human label {label:?}: unattributed must be false"
                );
            }
            AuditActorKind::System | AuditActorKind::Hook => {
                assert!(
                    is_automation_actor(label),
                    "parity failed for {:?} label {label:?}: automation must be true",
                    canonical.kind
                );
                assert!(
                    !is_human_attributed_task_actor(label),
                    "parity failed for {:?} label {label:?}: human must be false",
                    canonical.kind
                );
                assert!(
                    !is_unattributed_actor(label),
                    "parity failed for {:?} label {label:?}: unattributed must be false",
                    canonical.kind
                );
            }
            AuditActorKind::Unattributed => {
                assert!(
                    !is_human_attributed_task_actor(label),
                    "parity failed for Unattributed label {label:?}: human must be false"
                );
                assert!(
                    !is_automation_actor(label),
                    "parity failed for Unattributed label {label:?}: automation must be false"
                );
                if !label.trim().is_empty() {
                    assert!(
                        is_unattributed_actor(label),
                        "parity failed for Unattributed label {label:?}: unattributed must be true"
                    );
                }
            }
            AuditActorKind::Agent => {
                assert!(
                    canonical.family.is_some(),
                    "test table should cover only recognized agents, got {canonical:?} for {label:?}"
                );
                assert!(
                    is_automation_actor(label),
                    "parity failed for Agent label {label:?}: automation must be true"
                );
                assert!(
                    !is_human_attributed_task_actor(label),
                    "parity failed for Agent label {label:?}: human must be false"
                );
                assert!(
                    !is_unattributed_actor(label),
                    "parity failed for Agent label {label:?}: unattributed must be false"
                );
            }
        }
    }

    let haiku = canonical_actor_for_role_label("haiku");
    assert_eq!(haiku.kind, AuditActorKind::Agent);
    assert_eq!(haiku.id, "claude");
    assert_eq!(haiku.vendor.as_deref(), Some("anthropic"));
    assert_eq!(haiku.family.as_deref(), Some("claude"));
    assert_eq!(haiku.model.as_deref(), Some("haiku"));

    let admin = canonical_actor_for_role_label("admin");
    assert_eq!(admin.kind, AuditActorKind::System);
    assert_eq!(admin.id, "admin");

    let hook = canonical_actor_for_role_label("hook");
    assert_eq!(hook.kind, AuditActorKind::Hook);
    assert_eq!(hook.id, "hook");

    let unidentified = canonical_actor_for_role_label("unidentified");
    assert_eq!(unidentified.kind, AuditActorKind::Unattributed);
    assert_eq!(unidentified.id, "unidentified");

    let program = canonical_actor_for_role_label("program:clock");
    assert_eq!(program.kind, AuditActorKind::System);
    assert_eq!(program.id, "program:clock");

    let operator = canonical_actor_for_role_label("operator");
    assert_eq!(operator.kind, AuditActorKind::Human);
    assert_eq!(operator.id, "operator");

    for label in ["human:daniel", "HUMAN:Daniel", " human:daniel "] {
        let named_human = canonical_actor_for_role_label(label);
        assert_eq!(
            named_human.kind,
            AuditActorKind::Human,
            "{label:?} must classify as human"
        );
        assert_eq!(named_human.id, "human:daniel");
        assert_eq!(named_human.vendor, None);
        assert_eq!(named_human.family, None);
        assert_eq!(named_human.model, None);
        assert_eq!(named_human.alias_version, ACTOR_ALIAS_MAP_VERSION);
    }

    let bare_human = canonical_actor_for_role_label("human:");
    assert_eq!(bare_human.kind, AuditActorKind::Unattributed);
    assert_eq!(bare_human.id, "unknown");
    assert_eq!(bare_human.model, None);

    let dashboard = canonical_actor_for_role_label("dashboard");
    assert_eq!(dashboard.kind, AuditActorKind::Human);
    assert_eq!(dashboard.id, "dashboard");
    assert_eq!(dashboard.vendor, None);
    assert_eq!(dashboard.family, None);
    assert_eq!(dashboard.model, None);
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
