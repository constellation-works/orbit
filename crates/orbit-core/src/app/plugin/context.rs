//! Plugin context blocks at managed task admission (plugins design §4.10).
//!
//! An enabled plugin that declares `spec.context` names one of its
//! `read_only` tools and a byte cap. When the workspace owner admits a
//! managed task it calls that tool, through the same audited dispatch as
//! `orbit tool run`, with the task, role, crew and resolved model, and
//! captures what each plugin returns with the admission: in the run input
//! for an owner run, and in the admission receipt for a claimed leaf. Every
//! worker envelope built for that admission carries the captured blocks in
//! its `plugin_context` field; nothing re-asks a plugin at dispatch, and a
//! claimed leaf never calls one. A disabled, slow, failing or invalid plugin
//! contributes no block and admission continues. A live experiment arm can
//! select the plugins its tasks receive (`app::experiment`).

use orbit_common::OrbitError;
use orbit_types::task::Task;
use orbit_types::tool::{McpCapability, ToolSessionContext};
use orbit_types::workflow::{
    CapturedExperiments, CapturedPluginContext, PLUGIN_CONTEXT_ADMISSION_ROLE, PLUGIN_CONTEXT_KEY,
    PluginContextBlock, admit_plugin_context_output, plugin_context_activity,
};
use serde_json::{Value, json};
use std::sync::mpsc;
use std::time::Duration;

use crate::OrbitRuntime;
use crate::app::experiment::PluginContextArms;
use crate::application::contracts::ToolInvocationPort;
use crate::runtime::run_input::singular_task_id_from_input;
use crate::unit::crew_pool::CrewPoolPluginContextPort;
use crate::unit::distributed::DistributedPluginContextPort;

/// Orbit's own bound on one context call, whatever the plugin's backend
/// timeout. A call still running then is abandoned and contributes nothing.
const PLUGIN_CONTEXT_DEADLINE: Duration = Duration::from_secs(5);

/// The run-input key of the experiment capture the arm selection reads.
const EXPERIMENT_CAPTURE_KEY: &str = "experiment_capture";

/// Plugin context capture and delivery over one runtime. Crew admission and
/// the owner's claim admission reach it through their ports; the engine
/// host asks it what a dispatch delivers.
pub(crate) struct PluginContext<'a>(pub(crate) &'a OrbitRuntime);

impl PluginContext<'_> {
    /// Ask every enabled context plugin about `task`, for the admitted
    /// `crew`, as the task's experiment arms in `experiments` select them.
    /// Never fails: a plugin that cannot answer in time or answers outside
    /// its contract is logged and skipped, and arms that cannot be read ask
    /// no plugin.
    pub(crate) fn capture(
        &self,
        task: &Task,
        crew: Option<&str>,
        experiments: Option<&CapturedExperiments>,
    ) -> CapturedPluginContext {
        let rt = self.0;
        let mut capture = CapturedPluginContext {
            task_id: task.id.to_string(),
            blocks: Vec::new(),
        };
        let load = rt.plugin_load();
        let mut plugins = load
            .active()
            .filter(|plugin| plugin.manifest.spec.context.is_some())
            .collect::<Vec<_>>();
        if plugins.is_empty() {
            return capture;
        }
        let Some(selection) = PluginContextArms(rt).selection(experiments) else {
            return capture;
        };
        plugins.sort_by(|left, right| left.namespace().cmp(right.namespace()));
        let model = crew
            .and_then(|crew| orbit_types::identity::resolve_crew(crew, rt.settings().crews()).ok())
            .map(|crew| crew.assignment.model);
        let request = json!({
            "workspace": rt.workspace_id().ok(),
            "task": {
                "id": task.id.to_string(),
                "title": task.title,
                "tags": task.tags,
                "complexity": task.complexity,
                "context_files": task.context_files,
            },
            "role": PLUGIN_CONTEXT_ADMISSION_ROLE.as_str(),
            "crew": crew,
            "model": model,
        });
        for plugin in plugins {
            let Some(spec) = plugin.manifest.spec.context.as_ref() else {
                continue;
            };
            let namespace = plugin.namespace();
            if selection.get(namespace) == Some(&false) {
                continue;
            }
            let tool = plugin.tool_name(&spec.tool, plugin.manifest.claims_first_party_namespace());
            let deadline = plugin
                .manifest
                .spec
                .backend
                .timeout_ms
                .map(Duration::from_millis)
                .map_or(PLUGIN_CONTEXT_DEADLINE, |timeout| {
                    timeout.min(PLUGIN_CONTEXT_DEADLINE)
                });
            let mut input = request.clone();
            input["max_bytes"] = json!(spec.max_bytes);
            let admitted = self
                .call_with_deadline(&tool, input, deadline)
                .and_then(|output| admit_plugin_context_output(&output, spec.max_bytes));
            match admitted {
                Ok(Some(text)) => capture.blocks.push(PluginContextBlock::new(
                    namespace,
                    &tool,
                    crew,
                    model.as_deref(),
                    text,
                )),
                Ok(None) => {}
                Err(reason) => tracing::warn!(
                    plugin = namespace,
                    tool = %tool,
                    task = %task.id,
                    reason = %reason,
                    "plugin context omitted"
                ),
            }
        }
        capture
    }

    /// The blocks a dispatch of `activity_name` in `run_id` delivers for the
    /// task `input` names: the admission's capture, from the claim receipt
    /// on a claimed leaf and from the run's input otherwise. A run admitted
    /// before this capture existed, a reviewer, and an activity no task role
    /// addresses deliver none. A capture that fails verification delivers
    /// none.
    pub(crate) fn for_activity(
        &self,
        run_id: &str,
        activity_name: &str,
        input: &Value,
    ) -> Vec<PluginContextBlock> {
        let rt = self.0;
        if !plugin_context_activity(activity_name) {
            return Vec::new();
        }
        let Some(task_id) = singular_task_id_from_input(input) else {
            return Vec::new();
        };
        let capture = if rt.role().is_worker() {
            crate::app::run::current_claimed_leaf(rt)
                .map(|leaf| {
                    leaf.admission
                        .receipt
                        .and_then(|receipt| receipt.plugin_context)
                })
                .map_err(|error| error.to_string())
        } else {
            crate::app::run::get_job_run_backend(rt, run_id)
                .map_err(|error| error.to_string())
                .and_then(|run| {
                    run.and_then(|run| run.input)
                        .and_then(|input| input.get(PLUGIN_CONTEXT_KEY).cloned())
                        .map(serde_json::from_value::<CapturedPluginContext>)
                        .transpose()
                        .map_err(|error| error.to_string())
                })
        };
        let capture = match capture {
            Ok(Some(capture)) => capture,
            Ok(None) => return Vec::new(),
            Err(reason) => {
                tracing::warn!(
                    run_id,
                    reason = %reason,
                    "plugin context unreadable; none delivered"
                );
                return Vec::new();
            }
        };
        if let Err(reason) = capture.verify(task_id) {
            tracing::warn!(run_id, reason = %reason, "plugin context refused; none delivered");
            return Vec::new();
        }
        capture.blocks
    }

    /// Run `tool` on a thread of its own and wait at most `deadline`. A call
    /// still running is left to its backend's own timeout; its answer is
    /// dropped.
    fn call_with_deadline(
        &self,
        tool: &str,
        input: Value,
        deadline: Duration,
    ) -> Result<Value, String> {
        let (sender, receiver) = mpsc::sync_channel(1);
        let runtime = self.0.clone();
        let name = tool.to_string();
        std::thread::Builder::new()
            .name("orbit-plugin-context".into())
            .spawn(move || {
                let result = runtime.run_tool_command_with_session(
                    &name,
                    input,
                    None,
                    None,
                    ToolSessionContext {
                        effective_capabilities: [McpCapability::Agent].into_iter().collect(),
                        ..ToolSessionContext::default()
                    },
                );
                let _ = sender.send(result);
            })
            .map_err(|error| format!("start the context call: {error}"))?;
        match receiver.recv_timeout(deadline) {
            Ok(result) => result.map_err(|error| error.to_string()),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                Err(format!("no answer within {} ms", deadline.as_millis()))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err("the context call ended without an answer".into())
            }
        }
    }
}

impl CrewPoolPluginContextPort for PluginContext<'_> {
    fn install_job_plugin_context(&self, input: &mut Value) -> Result<(), OrbitError> {
        let rt = self.0;
        if rt.role().is_worker() {
            return Ok(());
        }
        let Some(task_id) = singular_task_id_from_input(input).map(str::to_owned) else {
            return Ok(());
        };
        if input
            .get(PLUGIN_CONTEXT_KEY)
            .and_then(|capture| capture.get("task_id"))
            .and_then(Value::as_str)
            == Some(task_id.as_str())
        {
            return Ok(());
        }
        let task = crate::app::task::get_task(rt, &task_id)?;
        let crew = input
            .get("crew")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|crew| !crew.is_empty())
            .map(str::to_owned);
        let experiments = input
            .get(EXPERIMENT_CAPTURE_KEY)
            .cloned()
            .and_then(|capture| serde_json::from_value::<CapturedExperiments>(capture).ok());
        let capture = self.capture(&task, crew.as_deref(), experiments.as_ref());
        input[PLUGIN_CONTEXT_KEY] = serde_json::to_value(capture).map_err(|error| {
            OrbitError::Execution(format!("serialize plugin context capture: {error}"))
        })?;
        Ok(())
    }
}

impl DistributedPluginContextPort for PluginContext<'_> {
    fn capture_pull_plugin_context(
        &self,
        task: &Task,
        experiments: &CapturedExperiments,
    ) -> CapturedPluginContext {
        // The crew the claim runs as, resolved on the owner as its
        // experiment capture resolves crew memory.
        let crew = self
            .0
            .resolve_crew_for_task(None, task.crew.as_deref())
            .ok()
            .map(|crew| crew.name);
        self.capture(task, crew.as_deref(), Some(experiments))
    }
}
