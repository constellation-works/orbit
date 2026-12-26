//! Reusing the release-readiness example's canonical task keeps its crew.
//!
//! The reuse step is followed by an agent, so this reads the rule it ships
//! (`adding_is_safe_when`) and runs the real task update the way the rule
//! says. An instruction with no rule adds unconditionally.

use orbit_core::app::config::{self, Command, ConfigGetResult, ConfigReadScope, Outcome};
use orbit_core::app::task;
use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
use orbit_engine::{RunLifecycle, TaskAutomationUpdate};
use orbit_types::task::{Task, TaskComplexity, TaskStatus};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;

use super::{Workspace, redraws, runtime_at, workspace_with_low_pool};
use crate::dispatch_admission::isolated;

const TYPE_POOLS_KEY: &str = "workflow.type_complexity_crews";

const RELEASE_PREP: &str = include_str!(
    "../../../../../../docs/development/examples/release-readiness/auto_tasks/release-prep.yaml"
);

/// The footprint a canonical task carried before the runbook grew, plus one
/// selector of its own.
const EARLIER_SELECTORS: [&str; 5] = [
    "file:CHANGELOG.md",
    "file:Cargo.toml",
    "file:Cargo.lock",
    "file:npm/package.json",
    "file:README.md",
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    status: Option<Vec<String>>,
    crew: Option<String>,
    crew_source: Option<Vec<String>>,
    type_pools: Option<String>,
}

impl Rule {
    fn matches(&self, task: &Task, type_pools_empty: bool) -> bool {
        let status = self
            .status
            .as_ref()
            .is_none_or(|statuses| statuses.contains(&task.status.to_string()));
        let crew = self.crew.as_deref().is_none_or(|crew| {
            assert_eq!(crew, "unset");
            task.crew.is_none()
        });
        let source = self.crew_source.as_ref().is_none_or(|patterns| {
            let Some(source) = task.crew_source.as_ref().map(ToString::to_string) else {
                return false;
            };
            let complexity = task.complexity.map_or("", TaskComplexity::as_str);
            patterns.iter().any(|pattern| {
                let pattern = pattern.replace("<complexity>", complexity);
                match pattern.strip_suffix('*') {
                    Some(prefix) => source.starts_with(prefix),
                    None => source == pattern,
                }
            })
        });
        let pools = self.type_pools.as_deref().is_none_or(|pools| {
            assert_eq!(pools, "empty");
            type_pools_empty
        });
        status && crew && source && pools
    }
}

struct Instruction {
    selectors: BTreeSet<String>,
    rules: Option<Vec<Rule>>,
    description: String,
}

fn instruction() -> Instruction {
    #[derive(Deserialize)]
    struct Guard {
        adding_is_safe_when: Vec<Rule>,
    }
    let definition: serde_yaml::Value = serde_yaml::from_str(RELEASE_PREP).unwrap();
    let text = definition["template"]["description"].as_str().unwrap();
    let selectors = text
        .split('`')
        .skip(1)
        .step_by(2)
        .filter(|token| token.starts_with("file:"))
        .map(str::to_string)
        .collect::<BTreeSet<_>>();
    assert!(selectors.len() > EARLIER_SELECTORS.len(), "{selectors:?}");
    let rules = text.split_once("```yaml").map(|(_, rest)| {
        let (block, _) = rest.split_once("```").unwrap();
        serde_yaml::from_str::<Guard>(block)
            .unwrap()
            .adding_is_safe_when
    });
    Instruction {
        selectors,
        rules,
        description: text.to_string(),
    }
}

/// Run the effective `config get` read and wrap its value in the JSON envelope
/// emitted by `orbit config get <key> --json`.
fn config_get_json_envelope(workspace: &Workspace, key: &str) -> Value {
    let core = orbit_core::composition::core_for_command(workspace.runtime.clone());
    let Outcome::Got(ConfigGetResult::Effective { value }) = config::exec(
        &core,
        Command::Get {
            key: key.into(),
            scope: ConfigReadScope::Effective,
        },
    )
    .unwrap() else {
        panic!("expected effective config get result for {key}");
    };
    json!({
        "key": key,
        "scope": "effective",
        "value": value,
    })
}

/// Evaluate the documented `type_pools: empty` condition against the
/// `orbit config get workflow.type_complexity_crews --json` envelope shape.
fn type_pools_empty_from_doc(description: &str, envelope: &Value) -> bool {
    let prose = description.split_whitespace().collect::<Vec<_>>().join(" ");
    let command = format!("`orbit config get {TYPE_POOLS_KEY} --json`");
    assert!(
        prose.contains(&command),
        "expected {command} in release-prep.yaml description"
    );
    assert!(
        prose.contains("`empty` means the returned JSON object's `value` field is `{}`"),
        "expected envelope `value` empty condition in release-prep.yaml description"
    );
    assert_eq!(envelope["key"], TYPE_POOLS_KEY);
    assert_eq!(envelope["scope"], "effective");
    // `--json` wraps the value in an envelope object, so it is never bare `{}`.
    assert_ne!(envelope, &json!({}));
    envelope
        .get("value")
        .and_then(Value::as_object)
        .is_some_and(Map::is_empty)
}

fn words(values: impl IntoIterator<Item = impl ToString>) -> BTreeSet<String> {
    values.into_iter().map(|value| value.to_string()).collect()
}

/// A workspace where the runbook's plugin selectors would classify a task into
/// a `release` type pool, when `type_pools` is set.
fn release_workspace(type_pools: bool, low_pool: bool) -> Workspace {
    let mut workspace = workspace_with_low_pool(low_pool);
    for selector in instruction()
        .selectors
        .iter()
        .map(String::as_str)
        .chain(EARLIER_SELECTORS)
    {
        let path = workspace.repo.join(selector.trim_start_matches("file:"));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        if !path.exists() {
            std::fs::write(path, "fixture\n").unwrap();
        }
    }
    if type_pools {
        let config = workspace.repo.join(".orbit/config.toml");
        let text = std::fs::read_to_string(&config).unwrap();
        std::fs::write(
            config,
            format!(
                "{text}\n[[workflow.task_types]]\nname = \"release\"\npaths = [\"plugin/**\"]\n[workflow.type_complexity_crews.release]\nlow = [\"hard_lane\"]\n"
            ),
        )
        .unwrap();
        workspace.runtime = runtime_at(
            &workspace.runtime.base().global_root(),
            &workspace.repo.join(".orbit"),
        );
    }
    workspace
}

fn canonical_task(workspace: &Workspace, crew: Option<&str>) -> Task {
    task::add_task(
        &workspace.runtime,
        TaskAddParams {
            title: "Prepare v0.1.0 release".into(),
            description: "Earlier survey.".into(),
            acceptance_criteria: vec!["The release is prepared.".into()],
            plan: "Follow RELEASING.md.".into(),
            status: Some(TaskStatus::Backlog),
            complexity: TaskComplexity::Low,
            tags: vec!["release".into(), "kept-tag".into()],
            context_files: EARLIER_SELECTORS.map(String::from).to_vec(),
            crew: crew.map(String::from),
            ..Default::default()
        },
    )
    .unwrap()
}

fn update(workspace: &Workspace, task: &Task, params: TaskUpdateParams) -> Task {
    task::update_task_with_identity(&workspace.runtime, &task.id, params, None, None).unwrap()
}

/// The complete replacement lists: what the task has plus what it lacks.
fn complete_lists(task: &Task) -> TaskUpdateParams {
    let mut tags = task.tags.clone();
    if !tags.iter().any(|tag| tag == "no-diff-expected") {
        tags.push("no-diff-expected".into());
    }
    let mut context_files = task.context_files.clone();
    context_files.extend(
        instruction()
            .selectors
            .into_iter()
            .filter(|selector| !task.context_files.contains(selector)),
    );
    TaskUpdateParams {
        tags: Some(tags),
        context_files: Some(context_files),
        ..Default::default()
    }
}

fn assert_identity_kept(before: &Task, after: &Task) {
    assert_eq!(after.id, before.id);
    assert_eq!(after.status, before.status);
    assert_eq!(after.crew, before.crew);
    assert_eq!(after.crew_source, before.crew_source);
    assert!(words(&after.tags).is_superset(&words(&before.tags)));
    assert!(words(&after.context_files).is_superset(&words(&before.context_files)));
}

fn assert_footprint_complete(task: &Task) {
    assert!(words(&task.context_files).is_superset(&instruction().selectors));
    assert!(words(&task.tags).contains("no-diff-expected"));
}

#[test]
fn release_prep_reuse_keeps_the_canonical_task_assignment() {
    if !isolated(
        "task_pilot::crew_selection::release_prep_reuse::release_prep_reuse_keeps_the_canonical_task_assignment",
    ) {
        return;
    }
    // (type pools, low pool, named crew, status, crew source, adds)
    for (type_pools, low_pool, crew, status, source, adds) in [
        (false, true, None, TaskStatus::Backlog, "pool:low", true),
        (false, false, None, TaskStatus::Backlog, "default", true),
        (
            true,
            true,
            Some("low_lane"),
            TaskStatus::Backlog,
            "explicit",
            true,
        ),
        (true, true, None, TaskStatus::InProgress, "pool:low", true),
        (true, true, None, TaskStatus::Backlog, "pool:low", false),
    ] {
        let case = format!("type pools {type_pools}, {status}, {source}");
        let workspace = release_workspace(type_pools, low_pool);
        let mut before = canonical_task(&workspace, crew);
        if status != before.status {
            orbit_core::test_support::EngineHost::new(&workspace.runtime)
                .apply_task_automation_update(
                    &before.id,
                    TaskAutomationUpdate {
                        status: Some(status),
                        ..Default::default()
                    },
                )
                .unwrap();
            before = task::get_task(workspace.runtime.stored(), &before.id).unwrap();
        }
        assert_eq!(
            before.crew_source.as_ref().unwrap().to_string(),
            source,
            "{case}"
        );

        let instruction = instruction();
        let envelope = config_get_json_envelope(&workspace, TYPE_POOLS_KEY);
        let type_pools_empty = type_pools_empty_from_doc(&instruction.description, &envelope);
        assert_eq!(type_pools_empty, !type_pools, "{case}: {envelope}");
        let safe = instruction.rules.is_none_or(|rules| {
            rules
                .iter()
                .any(|rule| rule.matches(&before, type_pools_empty))
        });
        let mut params = if safe {
            complete_lists(&before)
        } else {
            TaskUpdateParams::default()
        };
        params.description = Some("Fresh survey.".into());
        let after = update(&workspace, &before, params);

        assert_identity_kept(&before, &after);
        assert_eq!(after.description, "Fresh survey.", "{case}");
        assert_eq!(redraws(&workspace, &before), 0, "{case}");
        assert_eq!(safe, adds, "{case}");
        if adds {
            assert_footprint_complete(&after);
            continue;
        }
        assert_eq!(after.tags, before.tags, "{case}");
        assert_eq!(after.context_files, before.context_files, "{case}");

        // The operator's next step: name the current crew with both lists.
        let mut params = complete_lists(&after);
        params.crew = Some(after.crew.clone());
        let repaired = update(&workspace, &after, params);
        assert_eq!(repaired.crew, before.crew);
        assert_eq!(
            repaired.crew_source.as_ref().unwrap().to_string(),
            "explicit"
        );
        assert_eq!(repaired.status, before.status);
        assert!(words(&repaired.context_files).is_superset(&words(&before.context_files)));
        assert!(words(&repaired.tags).is_superset(&words(&before.tags)));
        assert_footprint_complete(&repaired);

        // The hazard the rule avoids: the same lists without the crew redraw it.
        let other = canonical_task(&workspace, None);
        let redrawn = update(&workspace, &other, complete_lists(&other));
        assert_eq!(redrawn.crew.as_deref(), Some("hard_lane"));
        assert_eq!(
            redrawn.crew_source.as_ref().unwrap().to_string(),
            "type:release/low"
        );
    }
}
