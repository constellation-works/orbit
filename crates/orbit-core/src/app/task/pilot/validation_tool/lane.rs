//! The implementation lane a task-pilot assessment is validated against, and its findings.

use orbit_common::governance::authorization::governed_tool;
use orbit_types::task::Task;
use orbit_types::tool::{McpCapability, tool_family};
use orbit_types::workflow::activity_job::{
    ActivityV2Spec, tool_allowed, tools_allowed_by_disallow_list,
};
use serde_json::{Value, json};
use std::collections::BTreeSet;

use super::prose::{invocation_states_credential_free_run, names_mcp_transport};
use super::sign_off::requires_owner_sign_off;
use crate::app::task::TaskDispatchPort;
use crate::app::task::pilot::{OperatorValidationRequirement, operator_validation_requirements};
use crate::app::task::validation_tool::{
    names_tool, positive_sentences_with_raw, sentence_requires_tool_invocation,
};
use crate::runtime::Run;

/// Owner-mode attachment tool. Claimed mode does not need it: the implement
/// handoff attaches declared `task_artifacts` either way.
pub(super) const ARTIFACT_ATTACHMENT_TOOL: &str = "orbit.task.artifact:put";

/// Cap on findings reported for one task. A criterion set that contradicts the
/// lane this many times needs rewriting, not a longer list.
const MAX_FINDINGS_PER_TASK: usize = 8;

/// Tool families whose execution depends on credentials Orbit neither holds
/// nor can grant, paired with the precondition to state.
const EXTERNAL_CREDENTIALS: &[(&str, &str)] = &[("github.", "GitHub authentication")];

/// Finding for a criterion that needs an owner or operator sign-off recorded.
/// No implementing lane can record it: `orbit.decision.submit` is operator-only
/// and governance refuses it to agent sessions.
const OWNER_SIGN_OFF_FINDING: &str = "acceptance criterion requires an owner or operator \
    sign-off to be recorded, which no implementing agent can record: \
    `orbit.decision.submit` is operator-only and governance refuses it to agent \
    sessions, so route this validation to an explicit operator handoff instead of \
    expecting the implementing agent to record the decision";

/// The execution lane a task's validation criteria have to be feasible in.
///
/// Each source is optional because none of them may fail preparation: when a
/// catalog or the registry cannot be read, the dimension it feeds reports
/// nothing rather than guessing.
pub(in crate::app::task::pilot) struct ImplementationLane {
    /// Active, agent-facing registered tool names, sorted so findings are
    /// reported in a stable order.
    pub(super) registered: Vec<String>,
    /// Canonical MCP-advertised names, or `None` when the definition set is
    /// invalid.
    mcp_exposed: Option<BTreeSet<String>>,
    /// The implementation activity's declared allowlist — in deny mode, every
    /// registered tool its disallow list leaves callable — or `None` when the
    /// activity catalog is unavailable.
    baseline: Option<Vec<String>>,
    /// A deny-mode implementation activity's disallow list, which a task's
    /// `required_tools` cannot override.
    disallow_list: Vec<String>,
    /// The implementing activity these findings name, read from the job port
    /// so it stays the activity admission checks.
    activity: String,
    /// Feasibility rules in the resolved pilot activity, when present.
    pilot_rules: Option<String>,
}

impl ImplementationLane {
    pub(in crate::app::task::pilot) fn resolve(runtime: &Run) -> Self {
        let activity = crate::app::port::TaskJob(runtime)
            .implementer_activity_name()
            .to_string();
        let mut registered = runtime.host().allowlist_known_tool_names();
        registered.sort();

        let mcp_exposed = orbit_tools::canonical_builtin_mcp_tool_definitions()
            .ok()
            .map(|definitions| {
                definitions
                    .into_iter()
                    .map(|definition| definition.schema.name)
                    .collect()
            });

        let catalog = runtime.host().v2_activity_catalog().ok();
        let pilot_rules = match catalog
            .as_ref()
            .and_then(|catalog| catalog.get("task_pilot"))
        {
            Some(activity) => match &activity.spec {
                ActivityV2Spec::AgentLoop(spec) => {
                    crate::app::task::pilot::feasibility::instruction_digest(&spec.instruction)
                }
                ActivityV2Spec::Deterministic(_) => None,
            },
            // Native prepare/apply callers may have no pilot activity in the
            // catalog. A managed pilot cannot dispatch in that case.
            None => Some(crate::app::task::pilot::feasibility_rules_digest().to_string()),
        };
        let policy = catalog.and_then(|catalog| match &catalog.get(activity.as_str())?.spec {
            ActivityV2Spec::AgentLoop(spec) => Some(match &spec.tool_disallow_list {
                Some(disallow_list) => (
                    tools_allowed_by_disallow_list(
                        disallow_list,
                        registered.iter().map(String::as_str),
                    ),
                    disallow_list.clone(),
                ),
                None => (spec.tools.clone(), Vec::new()),
            }),
            ActivityV2Spec::Deterministic(_) => None,
        });
        let (baseline, disallow_list) = match policy {
            Some((baseline, disallow_list)) => (Some(baseline), disallow_list),
            None => (None, Vec::new()),
        };

        Self {
            registered,
            mcp_exposed,
            baseline,
            disallow_list,
            activity,
            pilot_rules,
        }
    }

    pub(in crate::app::task::pilot) fn pilot_rules(&self) -> Option<&str> {
        self.pilot_rules.as_deref()
    }

    /// The lane description the task-pilot prompt reads.
    ///
    /// `None` when the activity catalog could not be read, so the prompt does
    /// not invent an empty tool set. `artifact_attachment.claimed` is the
    /// handoff, which attaches screenshots and other task artifacts whether
    /// or not [`ARTIFACT_ATTACHMENT_TOOL`] is callable.
    pub(in crate::app::task::pilot) fn prompt_input(&self) -> Value {
        match &self.baseline {
            Some(tools) => json!({
                "activity": self.activity,
                "tools": tools,
                "artifact_attachment": {
                    "owner": ARTIFACT_ATTACHMENT_TOOL,
                    "owner_granted": tool_allowed(ARTIFACT_ATTACHMENT_TOOL, tools),
                    "claimed": "task_artifacts handoff",
                },
            }),
            None => Value::Null,
        }
    }

    /// Screenshot and task-artifact criteria are feasible when this lane is
    /// known. Owner mode calls [`ARTIFACT_ATTACHMENT_TOOL`] when that tool is
    /// granted. Claimed mode attaches declared files through the handoff even
    /// when the tool is absent, and that handoff is part of the activity, not
    /// a registered tool. An unreadable catalog is not treated as feasible.
    pub(in crate::app::task::pilot) fn artifacts_attachable(&self) -> bool {
        self.baseline.is_some()
    }

    /// Findings for an unliftable `required_tools` entry, then for every tool
    /// this task's acceptance criteria positively require.
    ///
    /// Stored requirements are checked with the same classification filing
    /// and dispatch admission use. An unread catalog or an allow-mode
    /// activity has an empty disallow list, so this reports nothing rather
    /// than inventing a refusal. Only acceptance criteria are read for the
    /// remaining findings. They are the task's validation contract; a tool
    /// named in the problem statement describes what broke, not what the
    /// implementing agent has to call.
    pub(in crate::app::task::pilot) fn validation_warnings(
        &self,
        runtime: &Run,
        task: &Task,
    ) -> Vec<String> {
        let granted = self.baseline.as_ref().map(|baseline| {
            baseline
                .iter()
                .chain(
                    task.required_tools
                        .iter()
                        .filter(|tool| !tool_allowed(tool, &self.disallow_list)),
                )
                .cloned()
                .collect::<Vec<_>>()
        });

        let mut findings = Findings::default();
        for tool in &task.required_tools {
            if let Some(message) = crate::app::port::TaskJob(runtime)
                .unliftable_implementer_requirement(&self.disallow_list, tool)
            {
                findings.push(message);
                if findings.is_full() {
                    return findings.ordered;
                }
            }
        }
        for (sentence, raw_sentence) in positive_sentences_with_raw(task) {
            if requires_owner_sign_off(&sentence) {
                findings.push(OWNER_SIGN_OFF_FINDING.into());
                if findings.is_full() {
                    return findings.ordered;
                }
            }
            for tool in self.tools_named_in(&sentence) {
                self.report(
                    tool,
                    &sentence,
                    &raw_sentence,
                    granted.as_deref(),
                    &mut findings,
                );
                if findings.is_full() {
                    return findings.ordered;
                }
            }
        }
        findings.ordered
    }

    /// Tools this task's implement activity can call: the deny-mode baseline
    /// plus `required_tools` entries the disallow list does not remove.
    pub(super) fn granted_names(&self, required_tools: &[String]) -> Option<BTreeSet<String>> {
        let baseline = self.baseline.as_ref()?;
        let mut granted = baseline.iter().cloned().collect::<BTreeSet<_>>();
        for tool in required_tools {
            if !tool_allowed(tool, &self.disallow_list) {
                granted.insert(tool.clone());
            }
        }
        Some(granted)
    }

    /// Typed operator requirements use the same positive-mention parser as
    /// warning generation, so quoted denials never become admission holds.
    pub(in crate::app::task::pilot) fn operator_requirements(
        &self,
        task: &Task,
    ) -> Vec<OperatorValidationRequirement> {
        operator_validation_requirements(task, &self.registered)
    }

    /// Matching walks the registered surface rather than scanning for
    /// dotted-looking words, so a name this Orbit does not expose to agents is
    /// simply not a tool mention. That keeps prose from inventing a tool, at
    /// the cost of staying silent on a name only dispatch can resolve — where
    /// `required_tools` admission already rejects it.
    fn tools_named_in<'a>(&'a self, sentence: &str) -> Vec<&'a str> {
        self.registered
            .iter()
            .map(String::as_str)
            .filter(|tool| names_tool(sentence, tool))
            .collect()
    }

    /// Emit one finding per way the lane refuses this tool, so the author sees
    /// which repair applies: restate the transport, declare the tool, or hand
    /// the validation to an operator.
    fn report(
        &self,
        tool: &str,
        sentence: &str,
        raw_sentence: &str,
        granted: Option<&[String]>,
        findings: &mut Findings,
    ) {
        if names_mcp_transport(sentence)
            && self
                .mcp_exposed
                .as_ref()
                .is_some_and(|exposed| !exposed.contains(tool))
        {
            findings.push(format!(
                "acceptance criterion validates `{tool}` over MCP, but `{tool}` is registered CLI-only and is absent from Orbit's canonical MCP tool list; drive it through `orbit tool run {tool}` or restate the criterion — do not widen the MCP surface to match the wording"
            ));
        }

        // Only a criterion that asks the implementer to call the tool is an
        // allowlist requirement. A tool named as the subject whose
        // behaviour, schema or documentation the task changes is proven by
        // the task's own tests or doc check, not by granting the tool, so
        // it must not hold promotion [ORB-23615].
        if sentence_requires_tool_invocation(sentence, tool)
            && granted.is_some_and(|granted| {
                !criterion_tool_allowed(tool, sentence, raw_sentence, &self.registered, granted)
            })
        {
            findings.push(format!(
                "acceptance criterion requires `{tool}`, which the `{}` allowlist does not grant and this task's `required_tools` does not declare; declare it in `required_tools` at creation, because that field is immutable once the task exists",
                self.activity
            ));
        }

        if let Some(finding) = operator_reserved_finding(tool) {
            findings.push(finding);
        }

        // Only a sentence that asks the implementer to invoke the tool against
        // the live credentialed service needs external credentials. A
        // subject-only mention, or an invocation whose own clause states a
        // credential-free run (fake executable, fixture, no live API), stays
        // clear [ORB-25953]. Credential wording elsewhere does not clear it
        // [ORB-25975].
        if sentence_requires_tool_invocation(sentence, tool)
            && let Some((_, credential)) = EXTERNAL_CREDENTIALS
                .iter()
                .find(|(family, _)| tool.starts_with(family))
            && !invocation_states_credential_free_run(sentence, tool, credential)
        {
            findings.push(format!(
                "acceptance criterion requires `{tool}`, whose result depends on {credential} in the executing lane; `required_tools` cannot supply credentials, so state that precondition or hand the check to an operator"
            ));
        }
    }
}

/// Deduplicated, order-preserving, bounded findings for one task.
#[derive(Default)]
struct Findings {
    seen: BTreeSet<String>,
    ordered: Vec<String>,
}

impl Findings {
    fn is_full(&self) -> bool {
        self.ordered.len() >= MAX_FINDINGS_PER_TASK
    }

    fn push(&mut self, finding: String) {
        if !self.is_full() && self.seen.insert(finding.clone()) {
            self.ordered.push(finding);
        }
    }
}

/// Associate actions with the preceding tool mention, stopping at the next
/// registered tool. Every mention and every named action must be allowed.
fn criterion_tool_allowed(
    tool: &str,
    masked: &str,
    raw: &str,
    registered: &[String],
    granted: &[String],
) -> bool {
    if tool_family(tool).is_none() {
        return tool_allowed(tool, granted);
    }
    let mut mentions: Vec<_> = registered
        .iter()
        .flat_map(|name| {
            masked
                .match_indices(name.as_str())
                .filter_map(|(index, _)| {
                    let end = index + name.len();
                    let name_char =
                        |ch: char| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.');
                    if masked[..index].chars().next_back().is_some_and(name_char)
                        || masked[end..].chars().next().is_some_and(name_char)
                    {
                        None
                    } else {
                        Some((index, name.as_str()))
                    }
                })
        })
        .collect();
    mentions.sort_unstable_by_key(|(index, _)| *index);
    mentions
        .iter()
        .enumerate()
        .filter(|(_, (_, name))| *name == tool)
        .all(|(i, (start, _))| {
            let end = mentions
                .get(i + 1)
                .map_or(masked.len(), |(index, _)| *index);
            let start_chars = masked[..*start].chars().count();
            let len = masked[*start..end].chars().count();
            let segment: String = raw.chars().skip(start_chars).take(len).collect();
            family_actions_allowed(tool, &segment, granted)
        })
}

fn family_actions_allowed(tool: &str, sentence: &str, granted: &[String]) -> bool {
    let Some(family) = tool_family(tool) else {
        return tool_allowed(tool, granted);
    };
    let actions: Vec<_> = sentence
        .match_indices("action")
        .filter_map(|(index, _)| {
            let before = sentence[..index].chars().next_back();
            if before.is_some_and(|ch| ch.is_ascii_alphanumeric() || ch == '_') {
                return None;
            }
            let after = &sentence[index + "action".len()..];
            let value = if before == Some('"') {
                after
                    .strip_prefix('"')?
                    .trim_start()
                    .strip_prefix(':')?
                    .trim_start()
            } else {
                if !after.starts_with(char::is_whitespace) {
                    return None;
                }
                after.trim_start()
            };
            let quote = value.chars().next()?;
            if !matches!(quote, '"' | '`') || (before == Some('"') && quote != '"') {
                return None;
            }
            let name = value[quote.len_utf8()..].split_once(quote)?.0;
            Some(name)
        })
        .collect();
    if actions.is_empty() {
        tool_allowed(tool, granted)
    } else {
        actions.iter().all(|name| {
            family.action(name).is_some_and(|action| {
                tool_allowed(&family.qualified_action(action.action), granted)
            })
        })
    }
}

/// The finding for a tool reserved for a non-agent capability, or `None` when
/// the implementing agent may call it.
pub(super) fn operator_reserved_finding(tool: &str) -> Option<String> {
    let operation = governed_tool(tool)?;
    (!operation.allowed.contains(&McpCapability::Agent)).then(|| {
        format!(
            "acceptance criterion requires `{tool}`, a governed operation reserved for the {} capability; `required_tools` grants allowlist membership only, so route this validation to an explicit operator handoff instead of expecting the implementing agent to perform it",
            capability_label(operation.allowed)
        )
    })
}

fn capability_label(allowed: &[McpCapability]) -> String {
    allowed
        .iter()
        .map(McpCapability::to_string)
        .collect::<Vec<_>>()
        .join(" or ")
}
