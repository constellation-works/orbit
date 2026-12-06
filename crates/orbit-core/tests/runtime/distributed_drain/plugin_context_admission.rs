//! Plugin context blocks: captured once on the owner at admission, carried
//! by every envelope of that admission on the owner and on a claimed leaf,
//! and selected per arm by an experiment.

use orbit_core::app::experiment::{
    self, ExperimentActor, ExperimentChange, ExperimentDefinitionInput,
};
use orbit_core::app::plugin::{PluginAddOptions, install_plugin};
use orbit_engine::{V2AuditWriter, V2DispatchInput, dispatch_v2_activity};
use orbit_types::workflow::activity_job::{ActivityV2Spec, AgentLoopSpec, Provider};
use orbit_types::workflow::{CapturedPluginContext, PLUGIN_CONTEXT_PRECEDENCE_SENTENCE};
use std::sync::Arc;
use std::time::Instant;

use super::claimed_review::ToOwner;
use super::experiment_admission::{bind_leaf, install_fake_codex, point_codex_at};
use super::*;

const SOL_MODEL: &str = orbit_common::model_defaults::CODEX_SOL_MODEL;

const CONFIG: &str = concat!(
    "[workflow]\ndefault_crew = \"sol\"\nlow_complexity_crews = [\"sol\"]\n",
    "[experiments]\nenabled = true\n",
);

/// Answers with the task, role, crew and model it was asked about, read from
/// its own `input` with shell builtins only.
const INDEX_BACKEND: &str = r#"#!/bin/sh
envelope=$(cat)
args=${envelope#*\"input\":}
args=${args%,\"context\":*}
pick() { v=${args#*\"$1\":\"}; printf '%s' "${v%%\"*}"; }
printf '{"ok":true,"output":{"text":"index task=%s role=%s crew=%s model=%s\\n"}}\n' \
  "$(pick id)" "$(pick role)" "$(pick crew)" "$(pick model)"
"#;

/// Never answers within Orbit's deadline; its own backend timeout is longer.
const SLOW_BACKEND: &str = "#!/bin/sh\ncat >/dev/null\nexec sleep 20\n";

/// Answers with text over its 1 KiB cap.
const OVERSIZED_BACKEND: &str =
    "#!/bin/sh\ncat >/dev/null\nprintf '{\"ok\":true,\"output\":{\"text\":\"%01100d\"}}\\n' 0\n";

/// Fails outright.
const FAILING_BACKEND: &str = concat!(
    "#!/bin/sh\ncat >/dev/null\n",
    "printf '{\"ok\":false,\"error\":{\"code\":\"down\",\"message\":\"store offline\"}}\\n'\n",
    "exit 1\n",
);

fn write_context_plugin(root: &Path, name: &str, backend: &str, timeout_ms: u64) -> PathBuf {
    let source = root.join("plugin-sources").join(name);
    let plugin = orbit_types::plugin::plugin_root_in(&source);
    std::fs::create_dir_all(plugin.join("bin")).unwrap();
    let script = plugin.join("bin/backend.sh");
    std::fs::write(&script, backend).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::fs::write(
        plugin.join("plugin.yaml"),
        format!(
            "schemaVersion: 2\nkind: Plugin\nmetadata:\n  name: {name}\n  version: 1.0.0\nspec:\n  backend:\n    type: exec\n    command: bin/backend.sh\n    timeout_ms: {timeout_ms}\n    sandbox: none\n  tools:\n    - name: index\n      execution_kind: read_only\n      mcp_scope: none\n  context:\n    tool: index\n    max_bytes: 1024\n"
        ),
    )
    .unwrap();
    source
}

/// The owner, reopened with `plugins` installed: `(name, backend, enabled)`.
fn owner_with_plugins(owner: OrbitRuntime, plugins: &[(&str, &str, bool)]) -> OrbitRuntime {
    let scratch = owner.global_root().join("fixture");
    for (name, backend, enable) in plugins {
        let timeout = if *backend == SLOW_BACKEND {
            60_000
        } else {
            10_000
        };
        let source = write_context_plugin(&scratch, name, backend, timeout);
        install_plugin(
            &owner,
            source.to_str().unwrap(),
            &PluginAddOptions {
                enable: *enable,
                // The backend runs unconfined so the scenario does not
                // depend on a nestable OS sandbox on the test host.
                grants: if *enable {
                    vec!["unsandboxed".into()]
                } else {
                    Vec::new()
                },
                ..PluginAddOptions::default()
            },
        )
        .unwrap_or_else(|error| panic!("install {name}: {error}"));
    }
    let reopened = OrbitRuntime::from_roots(
        &owner.global_root(),
        &owner.paths().repo_root.join(".orbit"),
    )
    .unwrap()
    .with_automation_machine_identity(Some(OWNER.to_string()));
    super::calm_host(reopened)
}

fn admit_on_owner(pair: &Pair, task: &str) -> (String, Value) {
    let owner = &pair.wire.owner;
    let job = pair.owner_repo.join("capture.yaml");
    std::fs::write(
        &job,
        "schemaVersion: 2\nkind: Job\nmetadata:\n  name: task_local_pipeline\nspec:\n  state: enabled\n  steps: []\n",
    )
    .unwrap();
    orbit_core::test_support::install_substitute_pipeline_worker([
        std::env::current_exe()
            .unwrap()
            .to_string_lossy()
            .into_owned(),
        "--list".into(),
    ]);
    let run = orbit_core::app::run::submit_job_run(
        owner,
        job.to_str().unwrap(),
        json!({"task_id": task}),
        Some("fixture"),
    )
    .unwrap();
    orbit_core::app::run::wait_pipeline_runs(
        owner,
        std::slice::from_ref(&run.run_id),
        10,
        1,
        Some("fixture"),
    )
    .unwrap();
    let input = orbit_core::app::run::show_job_run(owner, &run.run_id)
        .unwrap()
        .input
        .unwrap();
    (run.run_id, input)
}

fn dispatch(host: &OrbitRuntime, run_id: &str, activity: &str, task: &str, stdin: &Path) -> Value {
    let audit_dir = tempfile::tempdir().unwrap();
    let audit = V2AuditWriter::with_disk_sinks(
        audit_dir.path(),
        orbit_store::Store::open_in_memory().unwrap(),
        "ws_plugin_context",
        run_id,
        "codex:test".to_string(),
        None,
    )
    .unwrap();
    let spec = ActivityV2Spec::AgentLoop(AgentLoopSpec {
        model: Some(SOL_MODEL.to_string()),
        require_response_envelope: true,
        ..AgentLoopSpec::for_provider(
            "Return the requested response envelope.",
            Provider::Codex,
            30,
        )
    });
    let outcome = dispatch_v2_activity(V2DispatchInput {
        activity_name: activity,
        spec: &spec,
        fs_profile: None,
        input: json!({"task_id": task, "prompt": "Implement the task."}),
        audit,
        run_id,
        host: Some(&orbit_core::test_support::EngineHost::new(host)),
    })
    .unwrap_or_else(|error| panic!("dispatch {activity} of {run_id} failed: {error}"));
    assert!(outcome.success, "dispatch {run_id}: {:?}", outcome.message);
    let stdin = std::fs::read_to_string(stdin).unwrap();
    let json = stdin
        .rsplit_once("\nExecution envelope:\n")
        .unwrap_or_else(|| panic!("provider stdin has no execution envelope:\n{stdin}"))
        .1
        .trim();
    serde_json::from_str(json).unwrap_or_else(|error| panic!("envelope JSON: {error}: {json}"))
}

fn index_text(task: &str) -> String {
    format!("index task={task} role=implement crew=sol model={SOL_MODEL}\n")
}

fn assert_delivers(envelope: &Value, task: &str) {
    assert_eq!(
        envelope["plugin_context"],
        json!([{"plugin": "boson", "text": index_text(task)}]),
        "{envelope}"
    );
    let instruction = envelope["instruction"].as_str().unwrap();
    assert!(
        instruction.ends_with(PLUGIN_CONTEXT_PRECEDENCE_SENTENCE),
        "the precedence sentence closes the instruction: {instruction}"
    );
    assert!(
        !instruction.contains("index task="),
        "plugin text never enters the instruction"
    );
}

/// Owner admission asks only the enabled context plugins, once, and keeps
/// going past a slow, oversized or failing one within Orbit's own deadline.
/// Every owner dispatch of that admission carries the same block, a reviewer
/// none, and a run saved without the field still dispatches. A claimed
/// leaf's receipt carries the owner's capture (the follower has no plugin
/// installed), and its attempt, repair round and resumed dispatches all
/// deliver that block.
fn owner_captures_and_every_envelope_of_the_admission_carries_it() {
    let codex_dir = tempfile::tempdir().unwrap();
    let (program, stdin_path) = install_fake_codex(codex_dir.path());
    // SAFETY: this scenario row owns the process environment; RowHome
    // restores it before the next row.
    unsafe { std::env::set_var("ORBIT_V2_CLI_CODEX", &program) };
    let pair = Pair::with_owner_host(CONFIG, CONFIG, &[None, None], |owner| {
        owner_with_plugins(
            owner,
            &[
                ("boson", INDEX_BACKEND, true),
                ("broken", FAILING_BACKEND, true),
                ("dormant", INDEX_BACKEND, false),
                ("oversized", OVERSIZED_BACKEND, true),
                ("slow", SLOW_BACKEND, true),
            ],
        )
    });
    *pair.wire.refuse_settle.lock().unwrap() =
        Some("fixture holds settlement until the envelopes are checked".into());
    let owner = &pair.wire.owner;
    let owner_task = &pair.tasks[0];

    let started = Instant::now();
    let (owner_run, input) = admit_on_owner(&pair, owner_task);
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "a slow plugin is abandoned at Orbit's deadline: {:?}",
        started.elapsed()
    );
    let capture: CapturedPluginContext =
        serde_json::from_value(input["plugin_context"].clone()).unwrap();
    assert_eq!(capture.task_id, *owner_task);
    assert_eq!(capture.blocks.len(), 1, "{capture:?}");
    let block = &capture.blocks[0];
    assert_eq!(
        (block.plugin.as_str(), block.tool.as_str()),
        ("boson", "boson.index")
    );
    assert_eq!(block.crew.as_deref(), Some("sol"));
    assert_eq!(block.model.as_deref(), Some(SOL_MODEL));
    assert_eq!(block.text, index_text(owner_task));

    point_codex_at(owner, &program);
    for activity in ["agent_implement", "agent_review_repair", "final_recovery"] {
        assert_delivers(
            &dispatch(owner, &owner_run, activity, owner_task, &stdin_path),
            owner_task,
        );
    }
    let reviewer = dispatch(
        owner,
        &owner_run,
        "review_reconciliation_review",
        owner_task,
        &stdin_path,
    );
    assert!(reviewer.get("plugin_context").is_none(), "{reviewer}");

    // A run admitted before this capture existed dispatches without one.
    let mut legacy = orbit_core::app::run::show_job_run(owner, &owner_run).unwrap();
    legacy
        .input
        .as_mut()
        .unwrap()
        .as_object_mut()
        .unwrap()
        .remove("plugin_context");
    owner
        .sqlite_store()
        .unwrap()
        .write(|tx| {
            tx.job_run()
                .put(&owner.workspace_id().unwrap(), &legacy, None)
        })
        .unwrap();
    let envelope = dispatch(
        owner,
        &owner_run,
        "agent_implement",
        owner_task,
        &stdin_path,
    );
    assert!(envelope.get("plugin_context").is_none(), "{envelope}");
    assert!(
        !envelope["instruction"]
            .as_str()
            .unwrap()
            .contains(PLUGIN_CONTEXT_PRECEDENCE_SENTENCE)
    );

    // The claimed leaf: the owner captures into the receipt.
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let receipt = pair.admission(&leaf).receipt.unwrap();
    let claimed_task = receipt.claim.as_ref().unwrap().task_id.clone();
    let claimed = receipt.plugin_context.clone().expect("receipt capture");
    assert_eq!(claimed.task_id, claimed_task);
    assert_eq!(
        claimed
            .blocks
            .iter()
            .map(|block| block.text.as_str())
            .collect::<Vec<_>>(),
        [index_text(&claimed_task).as_str()]
    );
    assert!(
        pair.follower
            .plugin_load()
            .active()
            .all(|plugin| plugin.namespace() != "boson"),
        "the follower has no context plugin of its own"
    );
    point_codex_at(&pair.follower, &program);
    let bound = bind_leaf(&pair, &leaf, Arc::new(ToOwner(owner.clone())));
    for activity in [
        "agent_implement",
        "agent_implement",
        "agent_review_repair",
        "step_failure_recovery",
    ] {
        assert_delivers(
            &dispatch(&bound, &leaf, activity, &claimed_task, &stdin_path),
            &claimed_task,
        );
    }
    assert_eq!(
        pair.admission(&leaf).receipt.unwrap().plugin_context,
        Some(claimed),
        "dispatch leaves the admitted capture unchanged"
    );
}

/// A live experiment arm naming the plugin delivers its block; the control
/// arm of the same experiment omits it and never calls the plugin. An arm
/// naming a plugin that declares no context cannot start.
fn an_experiment_arm_selects_the_plugin_context() {
    let pair = Pair::with_owner_host(CONFIG, CONFIG, &[None, None], |owner| {
        owner_with_plugins(owner, &[("boson", INDEX_BACKEND, true)])
    });
    let owner = &pair.wire.owner;
    let actor = ExperimentActor {
        actor: "fixture operator".into(),
        reason: None,
    };
    let refused = experiment::create_experiment(
        owner,
        "unknown-plugin",
        ExperimentDefinitionInput {
            mode: Some("live".into()),
            primary_metric: Some("total_tokens".into()),
            arms: Some(json!([
                {"name":"control","control":true},
                {"name":"treatment","overlay":{"plugin_context":{"plugins":["nebula"]}}}
            ])),
            ..Default::default()
        },
        actor.clone(),
    )
    .and_then(|created| {
        experiment::change_experiment(owner, &created.id, ExperimentChange::Start, actor.clone())
    });
    assert!(
        refused
            .as_ref()
            .is_err_and(|error| error.to_string().contains("spec.context")),
        "{refused:?}"
    );

    let created = experiment::create_experiment(
        owner,
        "boson-index",
        ExperimentDefinitionInput {
            mode: Some("live".into()),
            primary_metric: Some("total_tokens".into()),
            arms: Some(json!([
                {"name":"control","control":true},
                {"name":"treatment","overlay":{"plugin_context":{"plugins":["boson"]}}}
            ])),
            ..Default::default()
        },
        actor.clone(),
    )
    .unwrap();
    experiment::change_experiment(owner, &created.id, ExperimentChange::Start, actor).unwrap();
    let (control_task, treatment_task) = (&pair.tasks[0], &pair.tasks[1]);
    for (task, arm) in [(control_task, "control"), (treatment_task, "treatment")] {
        owner
            .sqlite_store()
            .unwrap()
            .write(|tx| {
                experiment::assign_experiments(
                    tx,
                    &owner.workspace_id().unwrap(),
                    task,
                    experiment::AssignmentMode::AdmitEnabled,
                    &|records, _, _| {
                        let record = records
                            .iter()
                            .find(|record| record.experiment.id == created.id)
                            .unwrap();
                        let arm = record.arms.iter().find(|row| row.name == arm).unwrap();
                        Ok(vec![orbit_store::contract::ExperimentAssignment {
                            experiment: created.id.clone(),
                            task_id: task.clone(),
                            arm: Some(arm.name.clone()),
                            segment: Some(record.experiment.segment),
                            digest: Some(arm.overlay_digest.clone()),
                            assigned_at: Utc::now(),
                            forced: false,
                            exclusion_reason: None,
                        }])
                    },
                )
            })
            .unwrap();
    }
    let (_, control) = admit_on_owner(&pair, control_task);
    let control: CapturedPluginContext =
        serde_json::from_value(control["plugin_context"].clone()).unwrap();
    assert!(
        control.blocks.is_empty(),
        "the control omits it: {control:?}"
    );
    let (_, treatment) = admit_on_owner(&pair, treatment_task);
    let treatment: CapturedPluginContext =
        serde_json::from_value(treatment["plugin_context"].clone()).unwrap();
    assert_eq!(
        treatment
            .blocks
            .iter()
            .map(|block| block.text.as_str())
            .collect::<Vec<_>>(),
        [index_text(treatment_task).as_str()]
    );
}

crate::scenario_table!(
    plugin_context_scenarios,
    owner_captures_and_every_envelope_of_the_admission_carries_it,
    an_experiment_arm_selects_the_plugin_context
);
