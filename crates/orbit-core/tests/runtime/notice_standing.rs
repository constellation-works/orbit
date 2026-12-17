//! The `notice_standing` state trigger: one member per standing warn notice,
//! keyed and fingerprinted by the notice id. A re-post does not mint another
//! member. The member settles when the notice closes or expires, and member
//! state persisted before the variant existed still loads.

use chrono::{Duration, Utc};
use orbit_core::app::automation::{consumer_key, evaluate_routine};
use orbit_core::app::notice::{
    NoticeCaller, NoticePostRequest, NoticeSelector, close_notice, post_notice,
};
use orbit_core::app::task;
use orbit_core::runtime::JobRuns;
use orbit_core::runtime::Run;
use orbit_core::test_support::with_notice_post_time;
use orbit_engine::HostEnvironment;
use orbit_types::record::{
    AuthorClass, EffectiveStatus, Notice, NoticeAuthor, NoticeKind, NoticeReports, NoticeScope,
    NoticeWorkspace, resident_status_notice_key,
};
use orbit_types::tool::{McpCapability, ToolSessionContext};
use orbit_types::workflow::automation::members::MemberState;
use orbit_types::workflow::{JobRunState, RoutineDefinition};
use serde_json::json;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tempfile::TempDir;

const CONFIG: &str = "\
[workflow]\n\
default_crew = \"sol\"\n\
\n\
[crews.sol]\n\
provider = \"codex\"\n\
model = \"test\"\n\
";

struct Fixture {
    _root: TempDir,
    global: PathBuf,
    repo: PathBuf,
    runtime: Run,
    jobs: Arc<JobRuns>,
}

impl Fixture {
    fn register_channel(&self) {
        task::register_decision_channel(
            self.runtime.base(),
            "email",
            "human:operator",
            "mail",
            vec![],
        )
        .unwrap();
    }

    fn digest(&self, runtime: &Run) -> serde_json::Value {
        orbit_core::test_support::EngineHost::new(runtime)
            .run_tool_with_context(
                "orbit.decision.digest",
                json!({"channel": "email"}),
                orbit_tools::ToolContext {
                    session_context: ToolSessionContext {
                        effective_capabilities: [McpCapability::Operator].into(),
                        ..Default::default()
                    },
                    ..Default::default()
                },
            )
            .unwrap()
    }

    fn automation_runtime(&self) -> Run {
        orbit_core::runtime::with_automation_machine_identity(
            orbit_core::composition::from_roots(&self.global, &self.repo.join(".orbit")).unwrap(),
            Some("fixture-machine".into()),
        )
    }

    fn install_job(&self) {
        let jobs = self.global.join("resources/jobs");
        let activities = self.global.join("resources/activities");
        std::fs::create_dir_all(&jobs).unwrap();
        std::fs::create_dir_all(&activities).unwrap();
        std::fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("assets/activities/pipeline_success_guard.yaml"),
            activities.join("pipeline_success_guard.yaml"),
        )
        .unwrap();
        std::fs::write(
            jobs.join("notice_standing_pipeline.yaml"),
            "schemaVersion: 2\nkind: Job\nmetadata:\n  name: notice_standing_pipeline\nspec:\n  state: enabled\n  kind: workflow\n  max_active_runs: 3\n  steps:\n    - id: notify\n      target: activity:pipeline_success_guard\n      default_input:\n        context: notice notification\n        result: {}\n",
        )
        .unwrap();
    }

    fn routine_state(&self) -> orbit_types::workflow::automation::AutomationState {
        let consumer = consumer_key(
            self.automation_runtime().stored(),
            "routine",
            "notice-standing-fixture",
        )
        .unwrap();
        self.runtime
            .stored()
            .sqlite_store()
            .unwrap()
            .read()
            .and_then(|snapshot| snapshot.automation().state(&consumer))
            .unwrap()
            .unwrap()
    }

    fn members(&self) -> MemberState {
        self.routine_state().members.unwrap()
    }

    fn task(&self) -> String {
        let task = orbit_core::adapter::tool_execution::run_tool(
            &self.runtime,
            "orbit.task.add",
            json!({
                "title": "Clear a standing notice",
                "description": "Notice-standing fixture task.",
                "acceptance_criteria": ["The notice can link this task."],
                "complexity": "low",
                "type": "chore",
                "workspace": self.repo.to_string_lossy(),
                "model": "codex"
            }),
        )
        .unwrap();
        task["id"].as_str().unwrap().to_string()
    }
}

struct Posted {
    kind: NoticeKind,
    title: &'static str,
    key: &'static str,
    scope: Option<NoticeScope>,
    linked_task: Option<String>,
    opened_minutes_ago: i64,
}

fn fixture_with(extra_config: &str) -> Fixture {
    crate::scenarios::require_isolated_mutable_fixture("notice_standing::fixture");
    let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("global");
    let repo = root.path().join("repo");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(repo.join(".orbit")).unwrap();
    std::fs::write(
        repo.join(".orbit/config.toml"),
        format!("{CONFIG}{extra_config}"),
    )
    .unwrap();
    let git = |args: &[&str]| {
        let status = crate::git_test_support::command()
            .args([
                "-c",
                "user.name=Orbit Test",
                "-c",
                "user.email=orbit-test@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(&repo)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    std::fs::write(repo.join(".gitignore"), ".orbit/\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "seed"]);
    let runtime = orbit_core::composition::from_roots(&global, &repo.join(".orbit")).unwrap();
    let jobs = JobRuns::shared(
        runtime.stored().sqlite_store().unwrap(),
        runtime.base().workspace_id().unwrap(),
    );
    Fixture {
        _root: root,
        global,
        repo,
        runtime,
        jobs,
    }
}

fn fixture() -> Fixture {
    fixture_with("")
}

fn notice_routine() -> RoutineDefinition {
    serde_json::from_value(json!({
        "schemaVersion": 1, "name": "notice-standing-fixture", "enabled": true,
        "target": "job:notice_standing_pipeline",
        "trigger": {"state": {
            "kind": "notice_standing", "owner_machine": "fixture-machine", "branch": "main",
            "debounce_minutes": 1, "max_wait_minutes": 10, "max_items": 50,
            "retries": 1, "deadline_minutes": 90,
        }},
    }))
    .unwrap()
}

fn caller(capability: McpCapability, orchestrator: Option<&str>) -> NoticeCaller {
    NoticeCaller {
        session: ToolSessionContext {
            effective_capabilities: [capability].into(),
            ..Default::default()
        },
        orchestrator: orchestrator.map(str::to_string),
        model: orchestrator.map(|_| "codex".to_string()),
        ..Default::default()
    }
}

fn orchestrator() -> NoticeCaller {
    caller(McpCapability::Agent, Some("sol"))
}

fn operator() -> NoticeCaller {
    caller(McpCapability::Operator, None)
}

fn post_at(fx: &Fixture, caller: &NoticeCaller, posted: Posted) -> Notice {
    let opened = Utc::now() - Duration::minutes(posted.opened_minutes_ago);
    with_notice_post_time(opened, || {
        post_notice(
            &fx.runtime,
            caller,
            NoticePostRequest {
                kind: posted.kind,
                title: posted.title.into(),
                body: None,
                scope: posted.scope,
                dedupe_key: Some(posted.key.into()),
                linked_task: posted.linked_task,
                close_on_linked_done: Some(false),
                evidence: Vec::new(),
                hosts: Vec::new(),
                expires_in_hours: None,
                expires_at: None,
            },
        )
        .unwrap_or_else(|error| panic!("post {} failed: {error}", posted.key))
        .notice
    })
}

fn insert_status_line(fx: &Fixture) -> String {
    let opened = Utc::now() - Duration::minutes(90);
    let id = "ntc_statusline000001".to_string();
    let workspace_id = fx.runtime.base().workspace_id().unwrap();
    let notice = Notice {
        id: id.clone(),
        workspace: NoticeWorkspace {
            id: workspace_id.clone(),
            name: "fixture".into(),
        },
        scope: NoticeScope::Workspace,
        kind: NoticeKind::Info,
        title: "Resident status".into(),
        body: String::new(),
        dedupe_key: resident_status_notice_key("ORB-1"),
        author: NoticeAuthor {
            class: AuthorClass::Agent,
            crew: Some("sol".into()),
            model: None,
            task_id: Some("ORB-1".into()),
            run_id: None,
            machine_id: None,
        },
        linked_task: None,
        close_on_linked_done: false,
        evidence: Vec::new(),
        hosts: Vec::new(),
        expires_at: Utc::now() + Duration::hours(24),
        opened_at: opened,
        updated_at: opened,
        revision: 1,
        reports: NoticeReports {
            count: 1,
            last_at: opened,
        },
        closed: None,
        status: EffectiveStatus::Open,
    };
    let row = orbit_store::contract::NoticeRow {
        workspace_id,
        id: id.clone(),
        scope: "workspace".into(),
        kind: "info".into(),
        dedupe_key: notice.dedupe_key.clone(),
        author_class: "agent".into(),
        author_crew: notice.author.crew.clone(),
        author_task_id: notice.author.task_id.clone(),
        linked_task_id: None,
        close_on_linked_done: false,
        expires_at: notice.expires_at,
        opened_at: opened,
        updated_at: opened,
        closed_at: None,
        revision: 1,
        record_json: serde_json::to_string(&notice).unwrap(),
    };
    fx.runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .write(|tx| tx.notice().put(&row))
        .unwrap();
    id
}

fn expire_notice(fx: &Fixture, id: &str) {
    let past = Utc::now() - Duration::hours(1);
    fx.runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .write(|tx| {
            let mut row = tx.notice().get(id)?.expect("notice row");
            row.expires_at = past;
            let mut notice: Notice = serde_json::from_str(&row.record_json).unwrap();
            notice.expires_at = past;
            row.record_json = serde_json::to_string(&notice).unwrap();
            let revision = row.revision;
            assert!(tx.notice().replace_open(&row, revision)?);
            Ok(())
        })
        .unwrap();
}

/// Observe `notice`, prove a due pass would fire it, then claim it through
/// the store with a real run bound to the claim. Returns the run id.
fn fire(fx: &Fixture, notice_id: &str, now: chrono::DateTime<Utc>) -> String {
    use orbit_automation::delivery::digest;
    use orbit_store::contract::KeyedJobRunAdmission;
    use orbit_types::workflow::automation::members::{MemberAttempt, StateTriggerKind};
    let runtime = fx.automation_runtime();
    let routine = notice_routine();
    let observed = evaluate_routine(&runtime, &routine, false, now).unwrap();
    assert_eq!(observed.reason, "debouncing", "{observed:?}");
    assert!(
        fx.members().pending.contains_key(notice_id),
        "{:?}",
        fx.members()
    );
    let due = evaluate_routine(&runtime, &routine, true, now + Duration::minutes(2)).unwrap();
    assert_eq!(due.reason, "would_fire", "{due:?}");
    assert!(
        due.batch.iter().any(|member| member.key == notice_id),
        "{due:?}"
    );

    let store = fx.runtime.stored().sqlite_store().unwrap();
    let state = fx.routine_state();
    let member = state.members.as_ref().unwrap().pending[notice_id].clone();
    let id = digest(format!("attempt:{notice_id}").as_bytes());
    let mut attempt = MemberAttempt {
        consumer: state.consumer.clone(),
        kind: StateTriggerKind::NoticeStanding,
        action_key: format!("automation:{id}:1"),
        id,
        member,
        members: Vec::new(),
        attempt: 1,
        max_attempts: 2,
        deadline: now + Duration::minutes(90),
        retry_after: now,
        action_id: None,
        exhausted: false,
    };
    attempt.members = vec![attempt.member.clone()];
    let mut claimed = state.clone();
    claimed.generation += 1;
    claimed.members.as_mut().unwrap().active = Some(attempt.clone());
    assert!(
        store
            .write(|tx| orbit_automation::checkpoint::commit_state(tx, &state, &claimed, None))
            .unwrap()
    );
    let KeyedJobRunAdmission::Admitted(run) = fx
        .jobs
        .insert_automation_job_run(
            "notice_standing_pipeline",
            json!({"state_automation": attempt}),
            &attempt.action_key,
        )
        .unwrap()
    else {
        panic!("a fresh fixture attempt must admit its own run");
    };
    attempt.action_id = Some(run.run_id.clone());
    let mut acknowledged = claimed.clone();
    acknowledged.generation += 1;
    acknowledged.members.as_mut().unwrap().active = Some(attempt);
    assert!(
        store
            .write(|tx| orbit_automation::checkpoint::commit_state(
                tx,
                &claimed,
                &acknowledged,
                None
            ))
            .unwrap()
    );
    run.run_id
}

fn stop_run(fx: &Fixture, run_id: &str, state: JobRunState) {
    let mut owner = crate::git_test_support::command()
        .args(["hash-object", "--stdin"])
        .current_dir(&fx.repo)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    fx.jobs
        .mark_job_run_running(run_id, Utc::now(), owner.id())
        .unwrap();
    drop(owner.stdin.take());
    assert!(owner.wait().unwrap().success());
    fx.jobs
        .finalize_job_run(run_id, state, Utc::now(), None)
        .unwrap();
}

fn a_standing_warn_is_one_member_and_other_notices_are_not() {
    let fx = fixture_with("[decision_channel]\nenabled = true\n");
    fx.register_channel();
    assert!(fx.digest(&fx.runtime).get("notices").is_none());
    assert_eq!(
        fx.runtime.base().decision_channel_notice_after(),
        Some(3600),
        "unset notice_after is 60 minutes"
    );
    let task = fx.task();
    let standing = post_at(
        &fx,
        &orchestrator(),
        Posted {
            kind: NoticeKind::Warn,
            title: "Disk almost full",
            key: "standing-plain",
            scope: None,
            linked_task: None,
            opened_minutes_ago: 90,
        },
    );
    let linked = post_at(
        &fx,
        &orchestrator(),
        Posted {
            kind: NoticeKind::Warn,
            title: "Needs a credential",
            key: "standing-linked",
            scope: None,
            linked_task: Some(task.clone()),
            opened_minutes_ago: 90,
        },
    );
    let global = post_at(
        &fx,
        &orchestrator(),
        Posted {
            kind: NoticeKind::Warn,
            title: "Fleet credential",
            key: "standing-global",
            scope: Some(NoticeScope::Global),
            linked_task: None,
            opened_minutes_ago: 90,
        },
    );
    let young = post_at(
        &fx,
        &orchestrator(),
        Posted {
            kind: NoticeKind::Warn,
            title: "Just posted",
            key: "standing-young",
            scope: None,
            linked_task: None,
            opened_minutes_ago: 30,
        },
    );
    for (kind, title, key) in [
        (NoticeKind::Incident, "Build is red", "standing-incident"),
        (
            NoticeKind::Maintenance,
            "Window tonight",
            "standing-maintenance",
        ),
        (NoticeKind::Info, "Deploy finished", "standing-info"),
    ] {
        post_at(
            &fx,
            &orchestrator(),
            Posted {
                kind,
                title,
                key,
                scope: None,
                linked_task: None,
                opened_minutes_ago: 90,
            },
        );
    }
    let operator_warn = post_at(
        &fx,
        &operator(),
        Posted {
            kind: NoticeKind::Warn,
            title: "Operator already knows",
            key: "standing-operator",
            scope: None,
            linked_task: None,
            opened_minutes_ago: 90,
        },
    );
    let status_line = insert_status_line(&fx);

    let now = Utc::now();
    let runtime = fx.automation_runtime();
    let observed = evaluate_routine(&runtime, &notice_routine(), false, now).unwrap();
    assert_eq!(observed.reason, "debouncing", "{observed:?}");
    let members = fx.members();
    let keys = members.pending.keys().cloned().collect::<BTreeSet<_>>();
    assert_eq!(
        keys,
        BTreeSet::from([global.id.clone(), linked.id.clone(), standing.id.clone()]),
        "only standing warns: {members:?}"
    );
    let digest = fx.digest(&fx.runtime);
    let notices = digest["notices"].as_array().unwrap();
    let digest_ids = notices
        .iter()
        .map(|n| n["id"].as_str().unwrap().to_string())
        .collect::<BTreeSet<_>>();
    assert_eq!(digest_ids, keys);
    let item = notices.iter().find(|n| n["id"] == linked.id).unwrap();
    assert_eq!(item["title"], linked.title);
    assert_eq!(item["workspace"]["id"], linked.workspace.id);
    assert_eq!(item["workspace"]["name"], linked.workspace.name);
    assert_eq!(item["linked_task"]["id"], task);
    assert!(item["age_seconds"].as_u64().unwrap() >= 90 * 60);
    for notice in [&standing, &linked, &global] {
        let member = &members.pending[&notice.id];
        assert_eq!(member.key, notice.id);
        assert_eq!(member.fingerprint, notice.id);
        assert_eq!(member.evidence["notice_id"], notice.id);
        assert_eq!(member.evidence["revision"], notice.revision);
        assert_eq!(
            member.evidence["workspace_id"],
            fx.runtime.base().workspace_id().unwrap()
        );
    }
    assert!(members.pending[&standing.id].task_ids.is_empty());
    assert_eq!(members.pending[&linked.id].task_ids, vec![task.clone()]);
    assert_eq!(members.pending[&linked.id].evidence["linked_task"], task);
    assert!(
        members.pending[&linked.id].evidence["linked_task_status"].is_string(),
        "{:?}",
        members.pending[&linked.id].evidence
    );
    assert!(members.pending[&global.id].task_ids.is_empty());
    for absent in [
        young.id.as_str(),
        operator_warn.id.as_str(),
        status_line.as_str(),
    ] {
        assert!(
            !members.pending.contains_key(absent),
            "{absent} must not be a member: {members:?}"
        );
    }

    let due = evaluate_routine(
        &runtime,
        &notice_routine(),
        true,
        now + Duration::minutes(2),
    )
    .unwrap();
    assert_eq!(due.reason, "would_fire", "{due:?}");
    assert_eq!(due.batch.len(), 3, "{due:?}");
}

fn digest_keeps_approvals_and_standing_notices_when_a_record_is_unreadable() {
    let fx = fixture_with("[decision_channel]\nenabled = true\n");
    fx.register_channel();
    let task = fx.task();
    let standing = post_at(
        &fx,
        &orchestrator(),
        Posted {
            kind: NoticeKind::Warn,
            title: "Standing warning",
            key: "healthy",
            scope: None,
            linked_task: None,
            opened_minutes_ago: 90,
        },
    );
    let damaged = post_at(
        &fx,
        &orchestrator(),
        Posted {
            kind: NoticeKind::Info,
            title: "Damaged notice",
            key: "damaged",
            scope: None,
            linked_task: None,
            opened_minutes_ago: 90,
        },
    );
    fx.runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .write(|tx| {
            assert!(
                tx.notice()
                    .close(&damaged.id, damaged.revision, Utc::now(), "{")?
            );
            Ok(())
        })
        .unwrap();

    let first = fx.digest(&fx.runtime);
    assert_eq!(first["notices"][0]["id"], standing.id);
    assert_eq!(first["notices"].as_array().unwrap().len(), 1);
    let request = first["requests"]
        .as_array()
        .unwrap()
        .iter()
        .find(|request| request["task_id"] == task)
        .unwrap();
    assert_eq!(first["raised"].as_array().unwrap().len(), 1);
    assert!(
        first["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|warning| warning.as_str().unwrap().contains(&damaged.id))
    );
    let second = fx.digest(&fx.runtime);
    assert_eq!(second["requests"][0]["id"], request["id"]);
    assert!(second["raised"].as_array().unwrap().is_empty());
    assert_eq!(second["notices"][0]["id"], standing.id);
    assert_eq!(
        task::get_task_decision_requests(&fx.runtime, &task)
            .unwrap()
            .len(),
        1
    );
}

fn digest_keeps_approvals_and_standing_notices_when_a_notice_row_fails_hydration() {
    let fx = fixture_with("[decision_channel]\nenabled = true\n");
    fx.register_channel();
    let task = fx.task();
    let post = |title, key| {
        post_at(
            &fx,
            &orchestrator(),
            Posted {
                kind: NoticeKind::Warn,
                title,
                key,
                scope: None,
                linked_task: None,
                opened_minutes_ago: 90,
            },
        )
    };
    let standing = post("Standing warning", "healthy");
    let damaged = post("Damaged notice", "damaged");
    // A malformed timestamp column fails SQLite row hydration, before any
    // `record_json` is parsed.
    rusqlite::Connection::open(fx.global.join("orbit.db"))
        .unwrap()
        .execute(
            "UPDATE notices SET opened_at = 'not-a-timestamp' WHERE id = ?1",
            [&damaged.id],
        )
        .unwrap();

    let first = fx.digest(&fx.runtime);
    assert_eq!(first["notices"].as_array().unwrap().len(), 1, "{first}");
    assert_eq!(first["notices"][0]["id"], standing.id);
    let request = first["requests"]
        .as_array()
        .unwrap()
        .iter()
        .find(|request| request["task_id"] == task)
        .expect("the eligible approval survives the damaged notice row");
    assert_eq!(first["raised"].as_array().unwrap().len(), 1);
    assert!(
        first["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|warning| warning.as_str().unwrap().contains(&damaged.id)),
        "{first}"
    );
    let second = fx.digest(&fx.runtime);
    assert_eq!(second["requests"][0]["id"], request["id"]);
    assert!(second["raised"].as_array().unwrap().is_empty());
    assert_eq!(second["notices"][0]["id"], standing.id);
    assert_eq!(
        task::get_task_decision_requests(&fx.runtime, &task)
            .unwrap()
            .len(),
        1
    );

    // The ordinary strict listing keeps its error contract.
    let strict = orbit_core::test_support::EngineHost::new(&fx.runtime).run_tool_with_context(
        "orbit.notice.list",
        json!({}),
        orbit_tools::ToolContext {
            session_context: ToolSessionContext {
                effective_capabilities: [McpCapability::Operator].into(),
                ..Default::default()
            },
            ..Default::default()
        },
    );
    assert!(strict.is_err(), "{strict:?}");
}

fn digest_keeps_approvals_and_standing_notices_when_an_id_is_unreadable() {
    let fx = fixture_with("[decision_channel]\nenabled = true\n");
    fx.register_channel();
    let task = fx.task();
    let post = |title, key| {
        post_at(
            &fx,
            &orchestrator(),
            Posted {
                kind: NoticeKind::Warn,
                title,
                key,
                scope: None,
                linked_task: None,
                opened_minutes_ago: 90,
            },
        )
    };
    let standing = post("Standing warning", "healthy");
    let damaged = post("Damaged notice", "damaged");
    // A BLOB cannot be decoded as a Rust String, even in a TEXT column.
    rusqlite::Connection::open(fx.global.join("orbit.db"))
        .unwrap()
        .execute("UPDATE notices SET id = x'ff' WHERE id = ?1", [&damaged.id])
        .unwrap();

    let rowid: i64 = rusqlite::Connection::open(fx.global.join("orbit.db"))
        .unwrap()
        .query_row("SELECT rowid FROM notices WHERE id = x'ff'", [], |row| {
            row.get(0)
        })
        .unwrap();
    let first = fx.digest(&fx.runtime);
    assert_eq!(first["notices"].as_array().unwrap().len(), 1, "{first}");
    assert_eq!(first["notices"][0]["id"], standing.id);
    let request = first["requests"]
        .as_array()
        .unwrap()
        .iter()
        .find(|request| request["task_id"] == task)
        .expect("the eligible approval survives the damaged notice row");
    assert_eq!(first["raised"].as_array().unwrap().len(), 1);
    assert!(
        first["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|warning| warning
                .as_str()
                .unwrap()
                .contains(&format!("rowid {rowid}"))),
        "{first}"
    );
    let second = fx.digest(&fx.runtime);
    assert_eq!(second["requests"][0]["id"], request["id"]);
    assert!(second["raised"].as_array().unwrap().is_empty());
    assert_eq!(second["notices"][0]["id"], standing.id);
    assert_eq!(
        task::get_task_decision_requests(&fx.runtime, &task)
            .unwrap()
            .len(),
        1
    );

    // The ordinary strict listing keeps its error contract.
    let strict = orbit_core::test_support::EngineHost::new(&fx.runtime).run_tool_with_context(
        "orbit.notice.list",
        json!({}),
        orbit_tools::ToolContext {
            session_context: ToolSessionContext {
                effective_capabilities: [McpCapability::Operator].into(),
                ..Default::default()
            },
            ..Default::default()
        },
    );
    assert!(strict.is_err(), "{strict:?}");
}

fn a_repost_or_corroboration_after_notify_does_not_mint_a_member() {
    let fx = fixture_with("[decision_channel]\nenabled = true\n");
    fx.register_channel();
    fx.install_job();
    let standing = post_at(
        &fx,
        &orchestrator(),
        Posted {
            kind: NoticeKind::Warn,
            title: "Disk almost full",
            key: "standing-plain",
            scope: None,
            linked_task: None,
            opened_minutes_ago: 90,
        },
    );
    let now = Utc::now();
    let run_id = fire(&fx, &standing.id, now);
    stop_run(&fx, &run_id, JobRunState::Success);
    let runtime = fx.automation_runtime();
    evaluate_routine(
        &runtime,
        &notice_routine(),
        false,
        now + Duration::minutes(3),
    )
    .unwrap();
    let members = fx.members();
    assert!(members.active.is_none(), "{members:?}");
    assert!(members.pending.is_empty(), "{members:?}");
    assert_eq!(
        members.assessed[&standing.id].resulting_fingerprint,
        standing.id
    );

    let digest = fx.digest(&fx.runtime);
    assert_eq!(digest["notices"][0]["id"], standing.id);

    let reposted = with_notice_post_time(Utc::now(), || {
        post_notice(
            &fx.runtime,
            &orchestrator(),
            NoticePostRequest {
                kind: NoticeKind::Warn,
                title: "Disk almost full".into(),
                body: Some("still full".into()),
                scope: None,
                dedupe_key: Some("standing-plain".into()),
                linked_task: None,
                close_on_linked_done: Some(false),
                evidence: Vec::new(),
                hosts: Vec::new(),
                expires_in_hours: None,
                expires_at: None,
            },
        )
        .unwrap()
    });
    assert_eq!(reposted.outcome, orbit_types::record::PostOutcome::Updated);
    assert_eq!(reposted.notice.id, standing.id);
    assert!(reposted.notice.revision > standing.revision);
    assert_eq!(reposted.notice.opened_at, standing.opened_at);

    // An operator may edit any notice, so a different body is an update,
    // not a corroboration. Either way the id and opened_at stay, which is
    // what keeps the assessed member from firing again.
    let edited = post_notice(
        &fx.runtime,
        &operator(),
        NoticePostRequest {
            kind: NoticeKind::Warn,
            title: "Disk almost full".into(),
            body: Some("operator saw it".into()),
            scope: None,
            dedupe_key: Some("standing-plain".into()),
            linked_task: None,
            close_on_linked_done: Some(false),
            evidence: Vec::new(),
            hosts: Vec::new(),
            expires_in_hours: None,
            expires_at: None,
        },
    )
    .unwrap();
    assert_eq!(edited.outcome, orbit_types::record::PostOutcome::Updated);
    assert_eq!(edited.notice.id, standing.id);
    assert_eq!(edited.notice.opened_at, standing.opened_at);
    assert!(edited.notice.revision >= reposted.notice.revision);

    let again = evaluate_routine(
        &runtime,
        &notice_routine(),
        false,
        now + Duration::minutes(4),
    )
    .unwrap();
    assert_eq!(again.reason, "fresh", "{again:?}");
    assert!(again.batch.is_empty(), "{again:?}");
    let members = fx.members();
    assert!(members.pending.is_empty(), "{members:?}");
    assert!(members.active.is_none(), "{members:?}");
    assert_eq!(
        members.assessed[&standing.id].resulting_fingerprint,
        standing.id
    );
}

fn a_member_settles_when_the_notice_closes() {
    let fx = fixture();
    let standing = post_at(
        &fx,
        &orchestrator(),
        Posted {
            kind: NoticeKind::Warn,
            title: "Disk almost full",
            key: "standing-plain",
            scope: None,
            linked_task: None,
            opened_minutes_ago: 90,
        },
    );
    let now = Utc::now();
    let runtime = fx.automation_runtime();
    evaluate_routine(&runtime, &notice_routine(), false, now).unwrap();
    assert!(fx.members().pending.contains_key(&standing.id));
    close_notice(
        &fx.runtime,
        &operator(),
        NoticeSelector::Id(standing.id.clone()),
        "cleared",
    )
    .unwrap();
    evaluate_routine(
        &runtime,
        &notice_routine(),
        false,
        now + Duration::minutes(2),
    )
    .unwrap();
    let members = fx.members();
    assert!(!members.pending.contains_key(&standing.id), "{members:?}");
    assert!(members.active.is_none(), "{members:?}");
    assert!(
        !members.assessed.contains_key(&standing.id),
        "closing does not count as notified: {members:?}"
    );
}

fn a_member_settles_when_the_notice_expires() {
    let fx = fixture();
    fx.install_job();
    let standing = post_at(
        &fx,
        &orchestrator(),
        Posted {
            kind: NoticeKind::Warn,
            title: "Disk almost full",
            key: "standing-plain",
            scope: None,
            linked_task: None,
            opened_minutes_ago: 90,
        },
    );
    let now = Utc::now();
    fire(&fx, &standing.id, now);
    expire_notice(&fx, &standing.id);
    evaluate_routine(
        &fx.automation_runtime(),
        &notice_routine(),
        false,
        now + Duration::minutes(3),
    )
    .unwrap();
    let members = fx.members();
    assert!(members.active.is_none(), "{members:?}");
    assert!(members.pending.is_empty(), "{members:?}");
    assert!(
        !members.assessed.contains_key(&standing.id),
        "expiry does not count as notified: {members:?}"
    );
}

fn notice_after_off_observes_nothing_and_retires_a_pending_member() {
    let fx = fixture_with("[decision_channel]\nenabled = true\n");
    fx.register_channel();
    let standing = post_at(
        &fx,
        &orchestrator(),
        Posted {
            kind: NoticeKind::Warn,
            title: "Disk almost full",
            key: "standing-plain",
            scope: None,
            linked_task: None,
            opened_minutes_ago: 90,
        },
    );
    let now = Utc::now();
    evaluate_routine(&fx.automation_runtime(), &notice_routine(), false, now).unwrap();
    assert!(fx.members().pending.contains_key(&standing.id));
    std::fs::write(
        fx.repo.join(".orbit/config.toml"),
        format!("{CONFIG}[decision_channel]\nenabled = true\nnotice_after = \"off\"\n"),
    )
    .unwrap();
    let runtime = fx.automation_runtime();
    assert_eq!(runtime.base().decision_channel_notice_after(), None);
    assert!(fx.digest(&runtime).get("notices").is_none());
    // The due member is refused at admission, so no batch fires: a dry run
    // reports `work_withheld` and leaves the store unchanged, and a real pass
    // reports the same and retires the pending member.
    let dry = evaluate_routine(
        &runtime,
        &notice_routine(),
        true,
        now + Duration::minutes(2),
    )
    .unwrap();
    assert_eq!(dry.reason, "work_withheld", "{dry:?}");
    assert!(fx.members().pending.contains_key(&standing.id));
    let due = evaluate_routine(
        &runtime,
        &notice_routine(),
        false,
        now + Duration::minutes(2),
    )
    .unwrap();
    assert_eq!(due.reason, "work_withheld", "{due:?}");
    assert!(due.batch.is_empty(), "{due:?}");
    assert!(
        !fx.members().pending.contains_key(&standing.id),
        "{:?}",
        fx.members()
    );
}

fn member_state_from_before_the_variant_still_loads_and_runs() {
    let fx = fixture();
    fx.install_job();
    let runtime = fx.automation_runtime();
    let now = Utc::now();
    evaluate_routine(&runtime, &notice_routine(), false, now).unwrap();
    let state = fx.routine_state();
    let source = serde_json::to_value(&state.baseline).unwrap();
    let old: MemberState = serde_json::from_value(json!({
        "pending": {
            "ORB-99999": {
                "key": "ORB-99999", "task_ids": ["ORB-99999"],
                "fingerprint": "old-episode", "source": source,
                "evidence": {"task_id": "ORB-99999"},
                "first_seen": "2020-01-01T00:00:00Z",
                "changed_at": "2020-01-01T00:00:00Z"
            }
        },
        "active": null,
        "failed": {
            "ORB-99999": {
                "consumer": state.consumer, "kind": "block_escalated",
                "id": "old-attempt",
                "member": {
                    "key": "ORB-99999", "task_ids": ["ORB-99999"],
                    "fingerprint": "older-episode", "source": source,
                    "evidence": {"task_id": "ORB-99999"},
                    "first_seen": "2020-01-01T00:00:00Z",
                    "changed_at": "2020-01-01T00:00:00Z"
                },
                "members": [], "attempt": 1, "max_attempts": 1,
                "deadline": "2020-01-02T00:00:00Z",
                "retry_after": "2020-01-01T00:00:00Z",
                "action_key": "automation:old-attempt:1",
                "action_id": null, "exhausted": true
            }
        },
        "assessed": {}, "withheld": {}, "scan_after": null
    }))
    .unwrap();
    assert_eq!(
        old.failed["ORB-99999"].kind,
        orbit_types::workflow::automation::members::StateTriggerKind::BlockEscalated,
        "a pre-variant failed attempt still deserializes"
    );
    let mut old = old;
    old.failed.clear();
    let mut next = state.clone();
    next.generation += 1;
    next.members = Some(old);
    let store = fx.runtime.stored().sqlite_store().unwrap();
    assert!(
        store
            .write(|tx| orbit_automation::checkpoint::commit_state(tx, &state, &next, None))
            .unwrap()
    );
    let evaluated = evaluate_routine(&runtime, &notice_routine(), false, now).unwrap();
    assert!(evaluated.state.is_some(), "{evaluated:?}");
    assert!(
        !fx.members().pending.contains_key("ORB-99999"),
        "{:?}",
        fx.members()
    );
    assert!(fx.members().active.is_none());
}

fn a_notification_run_that_does_not_complete_leaves_its_member_to_retry() {
    let fx = fixture();
    fx.install_job();
    let standing = post_at(
        &fx,
        &orchestrator(),
        Posted {
            kind: NoticeKind::Warn,
            title: "Disk almost full",
            key: "standing-plain",
            scope: None,
            linked_task: None,
            opened_minutes_ago: 90,
        },
    );
    let now = Utc::now();
    let runtime = fx.automation_runtime();
    let routine = notice_routine();
    let run_id = fire(&fx, &standing.id, now);
    stop_run(&fx, &run_id, JobRunState::Failed);

    // The failed run spends one retry: the attempt stays claimed for its
    // next try after the backoff, with no failure record.
    let failed_at = now + Duration::minutes(3);
    let backoff = evaluate_routine(&runtime, &routine, false, failed_at).unwrap();
    assert_eq!(backoff.reason, "retry_backoff", "{backoff:?}");
    let members = fx.members();
    assert!(
        !members.assessed.contains_key(&standing.id),
        "a failed notification is not recorded as sent: {members:?}"
    );
    assert!(!members.failed.contains_key(&standing.id), "{members:?}");
    let active = members.active.clone().expect("the attempt retries");
    assert_eq!(active.attempt, 2, "{active:?}");
    assert!(active.action_id.is_none(), "{active:?}");
    assert!(!active.exhausted, "{active:?}");
    assert!(active.retry_after > failed_at, "{active:?}");

    // Before retry_after the attempt waits; after it the member re-fires.
    // The detached worker is substituted, so the retry run is only admitted.
    orbit_core::test_support::install_substitute_pipeline_worker(["sh", "-c", "exit 0"]);
    let early = evaluate_routine(
        &runtime,
        &routine,
        false,
        active.retry_after - Duration::seconds(1),
    )
    .unwrap();
    assert_eq!(early.reason, "retry_backoff", "{early:?}");
    assert!(fx.members().active.unwrap().action_id.is_none());
    let refired = evaluate_routine(&runtime, &routine, false, active.retry_after).unwrap();
    assert_eq!(refired.reason, "fired", "{refired:?}");
    assert!(
        refired.batch.iter().any(|member| member.key == standing.id),
        "{refired:?}"
    );
    let retry_run = fx
        .members()
        .active
        .and_then(|active| active.action_id)
        .expect("the retry is bound to a new run");
    assert_ne!(retry_run, run_id);

    // The last allowed attempt failing exhausts the budget: only then is
    // the member recorded as failed at its fingerprint. The substitute
    // worker exits without claiming the retry run, and its startup observer
    // settles the run unsuccessfully; wait for that observer to finish.
    let repo_root = fx.runtime.base().paths().repo_root.clone();
    let worker = orbit_core::test_support::pipeline_workers_spawned(&repo_root)
        .into_iter()
        .find_map(|(run, pid)| (run == retry_run).then_some(pid))
        .expect("the retry run launched a worker");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !orbit_core::test_support::pipeline_worker_observer_completed(
        &repo_root, &retry_run, worker,
    ) {
        assert!(
            std::time::Instant::now() < deadline,
            "the retry worker's observer never finished"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let settled = fx.jobs.get_job_run(&retry_run).unwrap().unwrap();
    assert!(
        settled.state.is_terminal() && settled.state != JobRunState::Success,
        "{settled:?}"
    );
    evaluate_routine(
        &runtime,
        &routine,
        false,
        active.retry_after + Duration::minutes(1),
    )
    .unwrap();
    let members = fx.members();
    assert!(members.active.is_none(), "{members:?}");
    assert!(!members.assessed.contains_key(&standing.id), "{members:?}");
    assert!(members.failed.contains_key(&standing.id), "{members:?}");
}

fn notice_after_rejects_a_duration_outside_its_bounds() {
    let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("global");
    let orbit = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&orbit).unwrap();
    std::fs::write(
        orbit.join("config.toml"),
        format!("{CONFIG}[decision_channel]\nnotice_after = \"5s\"\n"),
    )
    .unwrap();
    let error = match orbit_core::composition::from_roots(&global, &orbit) {
        Ok(_) => panic!("a wait under one minute is refused"),
        Err(error) => error.to_string(),
    };
    assert!(error.contains("decision_channel.notice_after"), "{error}");
    std::fs::write(
        orbit.join("config.toml"),
        format!("{CONFIG}[decision_channel]\nnotice_after = \"OFF\"\n"),
    )
    .unwrap();
    let runtime = orbit_core::composition::from_roots(&global, &orbit).unwrap();
    assert_eq!(runtime.base().decision_channel_notice_after(), None);
}

crate::scenario_table!(
    mutable_scenarios,
    a_standing_warn_is_one_member_and_other_notices_are_not,
    digest_keeps_approvals_and_standing_notices_when_a_record_is_unreadable,
    digest_keeps_approvals_and_standing_notices_when_a_notice_row_fails_hydration,
    digest_keeps_approvals_and_standing_notices_when_an_id_is_unreadable,
    a_repost_or_corroboration_after_notify_does_not_mint_a_member,
    a_member_settles_when_the_notice_closes,
    a_member_settles_when_the_notice_expires,
    notice_after_off_observes_nothing_and_retires_a_pending_member,
    member_state_from_before_the_variant_still_loads_and_runs,
    a_notification_run_that_does_not_complete_leaves_its_member_to_retry,
    notice_after_rejects_a_duration_outside_its_bounds,
);
