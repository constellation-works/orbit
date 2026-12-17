//! Contract checks for tool requirements in bundled auto-task definitions.
#![allow(clippy::unwrap_used)]

#[path = "support/git.rs"]
mod git_test_support;

orbit_common::isolate_test_process!();

use chrono::{Duration, Utc};
use orbit_core::app::auto_task::{SchedulerOptions, run_auto_task_scheduler_at};
use orbit_core::app::auto_task::{cursor_state_path, cursor_store};
use orbit_core::app::task;
use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
use orbit_core::runtime::Run;
use orbit_types::task::{TaskArtifact, TaskComplexity, TaskStatus, TaskType};
use orbit_types::workflow::{AutoTaskDefinition, AutoTaskSchedule, SWEEP_CURSOR_ARTIFACT};
use serde_json::Value;
use std::path::Path;

const BUNDLED_AUTO_TASKS: &[(&str, &str)] = &[
    (
        "architecture-audit",
        include_str!("../assets/auto_tasks/architecture-audit.yaml"),
    ),
    (
        "code-health-sweep",
        include_str!("../assets/auto_tasks/code-health-sweep.yaml"),
    ),
    (
        "code-review",
        include_str!("../assets/auto_tasks/code-review.yaml"),
    ),
    (
        "delivery-code-review",
        include_str!("../assets/auto_tasks/delivery-code-review.yaml"),
    ),
    (
        "doc-duties",
        include_str!("../assets/auto_tasks/doc-duties.yaml"),
    ),
    (
        "friction-curation",
        include_str!("../assets/auto_tasks/friction-curation.yaml"),
    ),
    (
        "full-code-review",
        include_str!("../assets/auto_tasks/full-code-review.yaml"),
    ),
    (
        "path-risk-review",
        include_str!("../assets/auto_tasks/path-risk-review.yaml"),
    ),
    (
        "qa-full-sweep",
        include_str!("../assets/auto_tasks/qa-full-sweep.yaml"),
    ),
    (
        "qa-sweep",
        include_str!("../assets/auto_tasks/qa-sweep.yaml"),
    ),
    (
        "run-failure-patterns",
        include_str!("../assets/auto_tasks/run-failure-patterns.yaml"),
    ),
    (
        "security-review",
        include_str!("../assets/auto_tasks/security-review.yaml"),
    ),
];

fn parse_template(name: &str, source: &str) -> AutoTaskDefinition {
    let definition: AutoTaskDefinition =
        serde_yaml::from_str(source).unwrap_or_else(|error| panic!("{name}: {error}"));
    assert_eq!(definition.name, name);
    definition
}

fn has_required_tool(definition: &AutoTaskDefinition, tool: &str) -> bool {
    definition
        .template
        .required_tools
        .iter()
        .any(|required| required == tool)
}

fn task_add_payloads(description: &str) -> Vec<Value> {
    tool_payloads(description, "orbit.task.add")
}

/// Every `--input` payload the template passes to `tool`, parsed as JSON.
fn tool_payloads(description: &str, tool: &str) -> Vec<Value> {
    let marker = format!("{tool} --input '");
    let mut remaining = description;
    let mut payloads = Vec::new();
    while let Some((_, input)) = remaining.split_once(marker.as_str()) {
        let (json, tail) = input
            .split_once('\'')
            .unwrap_or_else(|| panic!("{tool} input in template is not closed"));
        let payload = serde_json::from_str(json)
            .unwrap_or_else(|error| panic!("{tool} input in template is invalid JSON: {error}"));
        payloads.push(payload);
        remaining = tail;
    }
    payloads
}

fn tags_of(payload: &Value) -> Vec<&str> {
    payload["tags"]
        .as_array()
        .unwrap_or_else(|| panic!("filed task carries tags: {payload}"))
        .iter()
        .map(|tag| {
            tag.as_str()
                .unwrap_or_else(|| panic!("tag is a string: {tag}"))
        })
        .collect()
}

fn declares_tools(payload: &Value, tools: &[&str]) -> bool {
    payload["required_tools"]
        .as_array()
        .is_some_and(|required| {
            tools
                .iter()
                .all(|tool| required.iter().any(|candidate| candidate == tool))
        })
}

fn spawned_from_coordinator(payload: &Value) -> bool {
    payload["relations"].as_array().is_some_and(|relations| {
        relations
            .iter()
            .any(|relation| relation["type"] == "spawned_from")
    })
}

/// Parse the coordinator's tool contracts, then exercise roll-up dedupe and
/// cursor selection through the public runtime and scheduler.
#[test]
fn qa_full_sweep_tool_contracts_and_symbolic_cursor_mints_next_sweep() {
    if !isolated("qa_full_sweep_tool_contracts_and_symbolic_cursor_mints_next_sweep") {
        return;
    }
    let source = BUNDLED_AUTO_TASKS
        .iter()
        .find_map(|(name, source)| (*name == "qa-full-sweep").then_some(*source))
        .unwrap_or_else(|| panic!("qa-full-sweep is a bundled auto-task"));
    let definition = parse_template("qa-full-sweep", source);
    let area_criterion = definition
        .template
        .acceptance_criteria
        .iter()
        .find(|criterion| criterion.contains("each area has exactly one filed"))
        .unwrap_or_else(|| panic!("the coordinator requires its area tasks"));
    let runtime_assignment_allowed = area_criterion.contains(
        "a compatible crew assigned by normal runtime policy is permitted on the stored task",
    );
    assert!(
        area_criterion.contains("payload omits `crew`") && runtime_assignment_allowed,
        "area criterion allows compatible runtime assignment: {area_criterion}"
    );
    assert!(
        area_criterion.contains("source or documentation context selectors are present"),
        "the area criterion still requires source or documentation selectors: {area_criterion}"
    );
    for tool in [
        "orbit.task.add",
        "orbit.task.list",
        "orbit.task.update",
        "orbit.task.artifact:put",
    ] {
        assert!(
            has_required_tool(&definition, tool),
            "the coordinator calls {tool} but does not declare it"
        );
    }
    let description = &definition.template.description;
    let attachments = tool_payloads(description, "orbit.task.artifact")
        .into_iter()
        .filter(|payload| payload["action"] == "put")
        .collect::<Vec<_>>();
    assert!(
        !attachments.is_empty(),
        "the coordinator provides an artifact payload"
    );
    for payload in attachments {
        for field in ["id", "source_path", "path"] {
            assert!(
                payload[field]
                    .as_str()
                    .is_some_and(|value| !value.is_empty()),
                "artifact payload requires {field}: {payload}"
            );
        }
    }
    let filed = task_add_payloads(description);
    let areas = filed
        .iter()
        .filter(|payload| {
            payload["type"] == "chore" && !tags_of(payload).contains(&"qa-full-sweep-rollup")
        })
        .collect::<Vec<_>>();
    let [area] = areas.as_slice() else {
        panic!("the coordinator files one kind of area chore: {areas:?}");
    };
    assert!(
        area.get("crew").is_none(),
        "the coordinator leaves crew selection to task creation: {area}"
    );
    assert!(
        area["context_files"].as_array().is_some_and(|selectors| {
            selectors.iter().any(|selector| {
                selector
                    .as_str()
                    .is_some_and(|selector| selector.starts_with("dir:<source or documentation"))
            })
        }),
        "the area filing payload supplies a source or documentation selector: {area}"
    );
    assert!(spawned_from_coordinator(area), "{area}");
    assert!(
        declares_tools(
            area,
            &[
                "orbit.search",
                "orbit.task.add",
                "orbit.task.show",
                "orbit.task.artifact:get",
                "orbit.task.artifact:put",
            ]
        ),
        "area chores declare the tools their progress and findings use: {area}"
    );
    let rollup = filed
        .iter()
        .find(|payload| tags_of(payload).contains(&"qa-full-sweep-rollup"))
        .unwrap_or_else(|| panic!("the coordinator files a roll-up"));
    assert!(spawned_from_coordinator(rollup), "{rollup}");
    assert!(
        declares_tools(
            rollup,
            &[
                "orbit.task.show",
                "orbit.task.artifact:get",
                "orbit.task.artifact:put"
            ]
        ),
        "the roll-up declares the tools it reads areas and records its decision with: {rollup}"
    );
    let root = tempfile::tempdir().unwrap();
    let global = root.path().join("global");
    let repo = root.path().join("repo");
    let workspace = repo.join(".orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(workspace.join("auto_tasks")).unwrap();
    std::fs::write(
        workspace.join("config.toml"),
        r#"[workflow]
default_crew = "qa"
medium_complexity_crews = ["qa"]

[crews.qa]
provider = "codex"
model = "fixture"
"#,
    )
    .unwrap();
    git(&repo, &["init", "-b", "sweep-fixture"]);
    std::fs::write(repo.join("README.md"), "# Sweep fixture\n").unwrap();
    git(&repo, &["add", "README.md"]);
    git(
        &repo,
        &[
            "-c",
            "user.name=Orbit Test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-m",
            "seed",
        ],
    );
    let head = git(&repo, &["rev-parse", "HEAD"]);
    let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    assert_eq!(
        runtime.base().paths().repo_root.canonicalize().unwrap(),
        repo.canonicalize().unwrap()
    );

    // Only the fixture's enablement, due interval and branch change. The
    // bundled cursor selector and task payload tags are used unchanged.
    let mut definition = definition;
    definition.enabled = true;
    definition.schedule = AutoTaskSchedule::every_minutes(1);
    definition.skip_if_unchanged.as_mut().unwrap().reference = "sweep-fixture".into();
    std::fs::write(
        workspace.join("auto_tasks/qa-full-sweep.yaml"),
        serde_yaml::to_string(&definition).unwrap(),
    )
    .unwrap();
    let now = Utc::now();
    let baseline = run_auto_task_scheduler_at(&runtime, now, SchedulerOptions::default()).unwrap();
    assert!(baseline.errors.is_empty(), "{baseline:?}");
    assert_eq!(baseline.reports.len(), 1);
    assert_eq!(baseline.reports[0].action, "baselined");
    let due = now + Duration::minutes(2);
    assert_eq!(
        scheduler_report(&runtime, due).action,
        "would_fire",
        "without a completed cursor the sweep must remain eligible"
    );

    let task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Full QA decision".into(),
            task_type: Some(TaskType::Chore),
            tags: tags_of(rollup).into_iter().map(str::to_string).collect(),
            ..Default::default()
        },
    )
    .unwrap_or_else(|error| panic!("file the roll-up: {error}"));
    assert_eq!(
        orbit_core::app::auto_task::open_auto_task_instance(runtime.stored(), &definition)
            .unwrap_or_else(|error| panic!("read open instances: {error}")),
        Some(task.id.to_string()),
        "an open roll-up is an open sweep, so skip_if_open mints no second set"
    );
    assert_eq!(
        scheduler_report(&runtime, due).blocking_task_id,
        Some(task.id.clone())
    );
    task::update_task_with_identity(
        &runtime,
        &task.id,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact::from_text(
                SWEEP_CURSOR_ARTIFACT,
                serde_json::json!({"schema_version": 1, "ref": "sweep-fixture", "cursor": head})
                    .to_string(),
            )],
            ..Default::default()
        },
        None,
        None,
    )
    .unwrap();
    complete(&runtime, &task.id);

    // Later completed coordinator and area chores have no cursor. If either
    // shadows the roll-up, the probe becomes unknown and would mint again.
    let coordinator =
        orbit_core::app::auto_task::auto_task_mint(&runtime, &definition.name).unwrap();
    complete(&runtime, &coordinator.id);
    let area = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Synthetic QA area".into(),
            task_type: Some(TaskType::Chore),
            tags: tags_of(area).into_iter().map(str::to_string).collect(),
            complexity: TaskComplexity::Medium,
            context_files: vec!["file:README.md".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        area.crew_source
            .as_ref()
            .and_then(|source| source.pool_tier()),
        Some(TaskComplexity::Medium),
        "the normal policy stores its compatible automatically assigned crew"
    );
    assert!(area.crew.is_some());
    complete(&runtime, &area.id);
    assert!(
        area.created_at > task.created_at,
        "the shadowing control must be newer"
    );
    let outcome = run_auto_task_scheduler_at(&runtime, due, SchedulerOptions::default()).unwrap();
    assert!(outcome.errors.is_empty(), "{outcome:?}");
    assert_eq!(outcome.reports.len(), 1);
    assert_eq!(outcome.reports[0].action, "skipped", "{outcome:?}");
    let state = cursor_store(&cursor_state_path(&runtime.base().paths().state_dir))
        .read()
        .auto_task()
        .get()
        .unwrap();
    let skip = state.definitions[&definition.name]
        .last_skip
        .as_ref()
        .unwrap();
    assert_eq!(skip.reason, "unchanged_since_last_sweep");
    assert_eq!(skip.cursor_task_id.as_deref(), Some(task.id.as_str()));

    git(
        &repo,
        &[
            "-c",
            "user.name=Orbit Test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-m",
            "new landing",
        ],
    );
    assert_eq!(
        scheduler_report(&runtime, due + Duration::minutes(1)).action,
        "would_fire",
        "a commit beyond the completed roll-up cursor permits the next sweep"
    );

    // A symbolic cursor can resolve to the current tip just like the valid
    // SHA above. It must be treated as inconclusive so the next tick mints.
    let symbolic_cursor = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Sweep with a symbolic cursor".into(),
            task_type: Some(TaskType::Chore),
            tags: tags_of(rollup).into_iter().map(str::to_string).collect(),
            ..Default::default()
        },
    )
    .unwrap();
    task::update_task_with_identity(
        &runtime,
        &symbolic_cursor.id,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact::from_text(
                SWEEP_CURSOR_ARTIFACT,
                serde_json::json!({
                    "schema_version": 1,
                    "ref": "sweep-fixture",
                    "cursor": "sweep-fixture"
                })
                .to_string(),
            )],
            ..Default::default()
        },
        None,
        None,
    )
    .unwrap();
    complete(&runtime, &symbolic_cursor.id);

    let next_tick = run_auto_task_scheduler_at(
        &runtime,
        due + Duration::minutes(1),
        SchedulerOptions::default(),
    )
    .unwrap();
    assert!(next_tick.errors.is_empty(), "{next_tick:?}");
    assert_eq!(next_tick.reports.len(), 1, "{next_tick:?}");
    assert_eq!(next_tick.reports[0].action, "fired", "{next_tick:?}");
    assert!(
        orbit_core::app::auto_task::open_auto_task_instance(runtime.stored(), &definition)
            .unwrap()
            .is_some(),
        "an inconclusive symbolic cursor leaves the next sweep eligible to mint"
    );
}

fn isolated(test: &str) -> bool {
    const MARKER: &str = "ORBIT_TEST_QA_CONTRACT_CHILD";
    if std::env::var_os(MARKER).is_some() {
        return true;
    }
    let home = tempfile::tempdir().unwrap();
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    orbit_common::test_env::clear_inherited_authority(|key| {
        command.env_remove(key);
    });
    command
        .args(["--exact", test, "--nocapture", "--test-threads=1"])
        .env(MARKER, "1")
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .current_dir(home.path());
    let output = orbit_common::test_env::run_child_test(&mut command, test, home.path());
    orbit_common::test_env::assert_child_test_passed(
        test,
        output.status,
        output.stdout,
        output.stderr,
    );
    false
}

fn git(repo: &Path, args: &[&str]) -> String {
    let mut command = crate::git_test_support::command();
    let output = command.current_dir(repo).args(args).output().unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

fn complete(runtime: &Run, id: &str) {
    task::force_update_task_with_identity(
        runtime,
        id,
        TaskUpdateParams {
            status: Some(TaskStatus::Done),
            ..Default::default()
        },
        None,
        None,
    )
    .unwrap();
}

fn scheduler_report(
    runtime: &Run,
    now: chrono::DateTime<Utc>,
) -> orbit_core::app::auto_task::AutoTaskFireReport {
    let mut outcome =
        run_auto_task_scheduler_at(runtime, now, SchedulerOptions { dry_run: true }).unwrap();
    assert!(outcome.errors.is_empty(), "{outcome:?}");
    assert_eq!(outcome.reports.len(), 1, "{outcome:?}");
    outcome.reports.remove(0)
}

/// Lint the criteria as a task minted from them would carry them, and return
/// the `ac_specificity` findings. Going through `lint_task` keeps the check on
/// the public surface the operator sees.
fn ac_specificity_messages(criteria: &[String]) -> Vec<String> {
    let runtime = orbit_core::composition::in_memory()
        .unwrap_or_else(|error| panic!("build in-memory runtime: {error}"));
    let task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Lint a shipped auto-task template".into(),
            acceptance_criteria: criteria.to_vec(),
            ..Default::default()
        },
    )
    .unwrap_or_else(|error| panic!("mint a task from the template criteria: {error}"));
    task::lint_task(runtime.stored(), task.id.as_str())
        .unwrap_or_else(|error| panic!("lint the minted task: {error}"))
        .findings
        .into_iter()
        .filter(|finding| finding.check == "ac_specificity")
        .map(|finding| finding.message)
        .collect()
}

/// A shipped template whose criterion the lint flags makes every task minted
/// from it look broken to the operator approving it (ORB-14893). Iterating the
/// directory keeps a template added later under the same guard.
#[test]
fn shipped_template_criteria_pass_the_ac_specificity_lint() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/auto_tasks");
    let mut templates = std::fs::read_dir(&dir)
        .unwrap_or_else(|error| panic!("read {}: {error}", dir.display()))
        .map(|entry| {
            entry
                .unwrap_or_else(|error| panic!("read auto-task directory entry: {error}"))
                .path()
        })
        .filter(|path| path.extension().is_some_and(|ext| ext == "yaml"))
        .collect::<Vec<_>>();
    templates.sort();
    assert!(
        !templates.is_empty(),
        "no shipped auto-task templates under {}",
        dir.display()
    );

    let mut flagged = Vec::new();
    for path in &templates {
        let name = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or_else(|| panic!("template file name is not UTF-8: {}", path.display()));
        let source = std::fs::read_to_string(path)
            .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
        let definition = parse_template(name, &source);
        flagged.extend(
            ac_specificity_messages(&definition.template.acceptance_criteria)
                .into_iter()
                .map(|message| format!("{name}: {message}")),
        );
    }
    assert!(
        flagged.is_empty(),
        "shipped auto-task templates have acceptance criteria the lint flags:\n{}",
        flagged.join("\n")
    );
}

/// Finding tasks filed without scope sit held in `proposed` because
/// `orbit task lint` warns they declare no usable context_files (ORB-14935).
/// Every finding-filing `orbit.task.add` payload in a shipped auto-task
/// template must carry a non-empty `context_files` array.
#[test]
fn shipped_templates_filing_findings_declare_context_files_in_task_add() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/auto_tasks");
    let mut templates = std::fs::read_dir(&dir)
        .unwrap_or_else(|error| panic!("read {}: {error}", dir.display()))
        .map(|entry| {
            entry
                .unwrap_or_else(|error| panic!("read auto-task directory entry: {error}"))
                .path()
        })
        .filter(|path| path.extension().is_some_and(|ext| ext == "yaml"))
        .collect::<Vec<_>>();
    templates.sort();
    assert!(
        !templates.is_empty(),
        "no shipped auto-task templates under {}",
        dir.display()
    );

    let mut checked_finding_templates = Vec::new();
    let mut missing_context_files = Vec::new();

    for path in &templates {
        let name = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or_else(|| panic!("template file name is not UTF-8: {}", path.display()));
        let source = std::fs::read_to_string(path)
            .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
        let definition = parse_template(name, &source);
        let desc = &definition.template.description;

        let calls_task_add_for_findings =
            desc.contains("orbit.task.add") && desc.to_lowercase().contains("finding");

        if calls_task_add_for_findings {
            checked_finding_templates.push(name.to_string());
            let payloads = task_add_payloads(desc);
            let finding_payloads = payloads
                .into_iter()
                .filter(|payload| payload["type"] == "bug")
                .collect::<Vec<_>>();

            if finding_payloads.is_empty() {
                missing_context_files.push(format!(
                    "{name}: instructions call orbit.task.add for findings but no valid task-add payload was found"
                ));
            } else {
                for payload in &finding_payloads {
                    let has_context_files = payload
                        .get("context_files")
                        .and_then(|v| v.as_array())
                        .is_some_and(|arr| !arr.is_empty());
                    if !has_context_files {
                        missing_context_files.push(format!(
                            "{name}: finding task-add payload omits context_files: {payload}"
                        ));
                    }
                }
            }
        }
    }

    for expected in [
        "code-review",
        "delivery-code-review",
        "full-code-review",
        "qa-full-sweep",
        "qa-sweep",
        "security-review",
    ] {
        assert!(
            checked_finding_templates.iter().any(|t| t == expected),
            "expected template {expected} to be checked for context_files in finding filing command"
        );
    }

    assert!(
        missing_context_files.is_empty(),
        "shipped auto-task templates call orbit.task.add for findings without context_files:\n{}",
        missing_context_files.join("\n")
    );
}

/// `orbit.task.add` refuses retired and undeclared keys before any task is
/// filed, and a template tells the agent to run its payload verbatim. A
/// payload carrying a retired key therefore files nothing (ORB-18588: the
/// design-sync divergence payload carried `status`). Every payload in a
/// shipped template may use only keys the public ADD operation declares.
#[test]
fn shipped_template_task_add_payloads_use_only_declared_keys() {
    let add = orbit_common::governance::task::TASK_OPERATIONS
        .iter()
        .find(|spec| spec.tool_name == "orbit.task.add")
        .unwrap_or_else(|| panic!("orbit.task.add is a declared task operation"));
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/auto_tasks");
    let mut templates = std::fs::read_dir(&dir)
        .unwrap_or_else(|error| panic!("read {}: {error}", dir.display()))
        .map(|entry| {
            entry
                .unwrap_or_else(|error| panic!("read auto-task directory entry: {error}"))
                .path()
        })
        .filter(|path| path.extension().is_some_and(|ext| ext == "yaml"))
        .collect::<Vec<_>>();
    templates.sort();

    let mut checked_payloads = 0;
    let mut refused_keys = Vec::new();
    for path in &templates {
        let name = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or_else(|| panic!("template file name is not UTF-8: {}", path.display()));
        let source = std::fs::read_to_string(path)
            .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
        let definition = parse_template(name, &source);
        for payload in task_add_payloads(&definition.template.description) {
            checked_payloads += 1;
            let object = payload
                .as_object()
                .unwrap_or_else(|| panic!("{name}: task-add payload is a JSON object: {payload}"));
            for key in object.keys() {
                let retired = add.retired_fields.iter().any(|retired| retired.name == key);
                if retired || add.is_undeclared_field(key.as_str()) {
                    refused_keys.push(format!("{name}: `{key}`"));
                }
            }
        }
    }
    assert!(
        checked_payloads > 0,
        "no shipped auto-task template files a task through orbit.task.add"
    );
    assert!(
        refused_keys.is_empty(),
        "shipped auto-task templates pass orbit.task.add keys it refuses, so the filing is refused verbatim (ORB-18588):\n{}",
        refused_keys.join("\n")
    );
}

/// The escalation triage lane records pilot-warning dispositions only through
/// `orbit.task.block_triage`, whose shared refusals it cannot bypass: its
/// activity withholds every agent tool that would edit, requeue or resume a
/// task another way, and lets it file the friction an Orbit-defect finding
/// needs.
#[test]
fn escalation_triage_holds_no_operator_only_tool() {
    let activity: serde_yaml::Value =
        serde_yaml::from_str(include_str!("../assets/activities/triage_escalation.yaml")).unwrap();
    let disallowed: Vec<&str> = activity["spec"]["tool_disallow_list"]
        .as_sequence()
        .unwrap()
        .iter()
        .map(|tool| tool.as_str().unwrap())
        .collect();
    for forbidden in [
        "orbit.task.update",
        "orbit.task.recover:requeue",
        "orbit.run:resume",
    ] {
        assert!(
            disallowed.contains(&forbidden),
            "the triager writes other tasks only through orbit.task.block_triage, not {forbidden}"
        );
    }
    assert!(
        !disallowed.contains(&"orbit.task.block_triage")
            && !disallowed.contains(&"orbit.friction:add")
            && !disallowed.contains(&"orbit.friction"),
        "the triager records pilot-warning dispositions and Orbit-defect frictions: {disallowed:?}"
    );
}

/// The weekly `security-review` default keeps its weekly disabled cadence,
/// declares artifact and task tools, requires a pinned commit and evidence or
/// explicit gaps with follow-up owners across all five calibrated trust
/// boundaries plus prior confirmed misses from private owner records, and
/// distinguishes clean zero-finding coverage from incomplete coverage.
#[test]
fn security_review_template_requires_boundary_evidence_and_prior_miss_guards() {
    let source = BUNDLED_AUTO_TASKS
        .iter()
        .find_map(|(name, source)| (*name == "security-review").then_some(*source))
        .unwrap_or_else(|| panic!("security-review is a bundled auto-task"));
    let definition = parse_template("security-review", source);
    assert!(!definition.enabled, "security-review ships disabled");
    assert!(
        matches!(
            &definition.schedule,
            AutoTaskSchedule::Cron { cron, .. } if cron == "0 8 * * 1"
        ),
        "security-review keeps the weekly Monday 08:00 cadence: {:?}",
        definition.schedule
    );
    for tag in ["security-review", "no-diff-expected"] {
        assert!(
            definition
                .template
                .tags
                .iter()
                .any(|existing| existing == tag),
            "security-review must carry tag {tag}"
        );
    }
    for tool in [
        "orbit.search",
        "orbit.task.add",
        "orbit.task.artifact:get",
        "orbit.task.artifact:put",
        "orbit.task.list",
        "orbit.task.show",
    ] {
        assert!(
            has_required_tool(&definition, tool),
            "security-review calls {tool} and must declare it in required_tools"
        );
    }

    let description = &definition.template.description;
    for required_clause in [
        "source_revision",
        "role-and-room-authorization",
        "secret-handling-in-shipped-procedures",
        "update-provenance",
        "command-rendering",
        "generated-context-trust",
        "follow_up_owner",
        "prior_misses",
        "checklist_updated",
        "guard_status",
        "security-review-evidence.json",
        "\"clean\"",
        "\"incomplete\"",
        "private",
    ] {
        assert!(
            description.contains(required_clause),
            "security-review template description must specify {required_clause}"
        );
    }

    let criteria = definition.template.acceptance_criteria.join("\n");
    for required_criterion in [
        "role-and-room-authorization",
        "secret-handling-in-shipped-procedures",
        "update-provenance",
        "command-rendering",
        "generated-context-trust",
        "private owner records",
        "checklist change",
        "surviving regression guard",
        "security-review-evidence.json",
        "incomplete",
        "clean",
    ] {
        assert!(
            criteria.contains(required_criterion),
            "security-review acceptance criteria must require {required_criterion}"
        );
    }

    let attachments = tool_payloads(description, "orbit.task.artifact");
    assert!(
        attachments.iter().any(|payload| {
            payload["action"] == "get" && payload["path"] == "security-review-evidence.json"
        }),
        "security-review must carry a valid artifact get payload: {attachments:?}"
    );
    assert!(
        attachments.iter().any(|payload| {
            payload["action"] == "put"
                && payload["path"] == "security-review-evidence.json"
                && payload["source_path"] == ".orbit/tmp/security-review-evidence.json"
        }),
        "security-review must carry a valid artifact put payload: {attachments:?}"
    );
}
