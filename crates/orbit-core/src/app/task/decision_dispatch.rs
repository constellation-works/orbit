use orbit_common::OrbitError;
use orbit_common::governance::decision::DecisionVerb;
use orbit_common::governance::operation::OperationVerb;
use orbit_types::task::{AgentDecisionOptionInput, DecisionGate};
use orbit_types::tool::{McpCapability, ToolSessionContext};
use serde_json::{Value, json};

use super::{
    AgentDecisionRaise, DecisionListProfile, DecisionListQuery, DecisionSubmitCaller,
    DecisionSubmitParams,
};
use super::{TaskPluginApplyPort, TaskResidentPort, ToolCall};
use super::{decision_request_json, raise_plugin_decision};
use crate::OrbitRuntime;
use crate::runtime::Base;
use crate::runtime::authorization::resolved_caller_capabilities;

pub(super) fn dispatch(
    runtime: &OrbitRuntime,
    call: ToolCall<'_>,
    verb: DecisionVerb,
    input: Value,
) -> Result<Value, OrbitError> {
    let session_context = call.caller.session_context;
    let agent = call.caller.agent.as_deref();
    let model = call.caller.model.as_deref();
    let resident_action_key = call.resident_action_key;
    // Only a brokered cycle's call has a key; its ticket names the mandate
    // when that mandate lives in this workspace.
    let resident_mandate = resident_action_key
        .and(call.resident_ticket)
        .and_then(|ticket| ticket.home_mandate());
    let input = verb.spec().parse_input(input)?;
    match verb {
        DecisionVerb::List => {
            let query = DecisionListQuery {
                states: input.optional_string_list("state")?.unwrap_or_default(),
                gates: input.optional_string_list("gate")?.unwrap_or_default(),
                task_id: input.optional_string("task_id")?,
                topic: input.optional_string("topic")?,
                q: input.optional_string("q")?,
                projection: input.optional_string("projection")?,
                limit: input.optional_count("limit")?,
                offset: input.optional_count("offset")?,
                include_closed: input.optional_bool("include_closed")?.unwrap_or(false),
            };
            super::list_decision_requests_projected(runtime, &query, DecisionListProfile::Tool)
        }
        DecisionVerb::Show => {
            super::decision_request_shown(runtime, &input.required_string("id")?, None)
        }
        DecisionVerb::Raise => {
            let options = input
                .as_value()
                .get("options")
                .cloned()
                .ok_or_else(|| OrbitError::InvalidInput("`options` is required".into()))?;
            let options: Vec<AgentDecisionOptionInput> =
                serde_json::from_value(options).map_err(|error| {
                    OrbitError::InvalidInput(format!(
                        "`options` must be an array of {{label, consequence, recommended}} objects: {error}"
                    ))
                })?;
            let filer = super::effective_actor_label(runtime.actor_label(), agent, model)?;
            let task_id = input.optional_string("task_id")?;
            let host = input.optional_string("host")?;
            let question = input.required_string("question")?;
            let topic = input.optional_string("topic")?;
            let tags = input.optional_string_list("tags")?;
            let gates = input.optional_string_list("gate")?;
            let gate = match gates.as_deref() {
                None => "agent_request",
                Some([gate]) => gate,
                _ => {
                    return Err(OrbitError::InvalidInput(
                        "choose one gate when raising a decision".into(),
                    ));
                }
            };
            let raised = match gate {
                "consensus_decision" => {
                    if options.iter().any(|option| !option.acts.is_empty()) {
                        return Err(OrbitError::InvalidInput(
                            "a consensus_decision option cannot carry `acts`: an act is approved \
                             by the operator, so raise it without `gate`"
                                .into(),
                        ));
                    }
                    if host.is_some() {
                        return Err(OrbitError::InvalidInput(
                            "a consensus_decision runs on its seated resident cycle's workspace \
                             and does not take `host`"
                                .into(),
                        ));
                    }
                    let task_id = task_id
                        .map(|id| id.trim().to_string())
                        .filter(|id| !id.is_empty())
                        .ok_or_else(|| {
                            OrbitError::InvalidInput(
                                "`task_id` is required when raising a consensus_decision".into(),
                            )
                        })?;
                    let key = resident_action_key.ok_or_else(|| {
                        OrbitError::PolicyDenied(
                            "a consensus_decision requires a seated resident cycle".into(),
                        )
                    })?;
                    let params = AgentDecisionRaise {
                        task_id,
                        question,
                        options,
                        topic,
                        filer,
                    };
                    crate::app::port::TaskResident(runtime)
                        .raise_consensus_as_resident(key, params, tags.unwrap_or_default())?
                }
                "agent_request" if tags.is_none() => super::DecisionRaiseInput {
                    runtime,
                    task_id,
                    host,
                    question,
                    options,
                    topic,
                    filer,
                    mcp_session: session_context.origin_session_id.clone(),
                    raiser: super::ActRaiser { resident_mandate },
                }
                .raise()?,
                "agent_request" => return Err(OrbitError::InvalidInput(format!(
                    "decision tags require gate={}", DecisionGate::ConsensusDecision.as_str()
                ))),
                _ => return Err(OrbitError::InvalidInput(
                    "raise accepts the agent_request or consensus_decision gate".into(),
                )),
            };
            let mut value = decision_request_json(&raised.request);
            value["deduplicated"] = json!(raised.deduplicated);
            Ok(value)
        }
        DecisionVerb::PluginRaise => raise_plugin_decision(runtime, input.as_value(), |plugin| {
            crate::app::port::TaskPluginApply(runtime).plugin_enabled_in_workspace(plugin)
        }),
        DecisionVerb::Digest => {
            let caller = submit_caller(runtime.base(), session_context, agent, model)?;
            let digest =
                super::decision_digest(runtime, &input.required_string("channel")?, caller)?;
            let mut value = json!({
                "requests": digest.requests.iter().map(decision_request_json).collect::<Vec<_>>(),
                "raised": digest.raised.iter().map(decision_request_json).collect::<Vec<_>>(),
                "expiring": digest.expiring.iter().map(decision_request_json).collect::<Vec<_>>(),
                "count": digest.requests.len(),
            });
            if !digest.notices.is_empty() {
                value["notices"] = json!(digest.notices);
            }
            if !digest.warnings.is_empty() {
                value["warnings"] = json!(digest.warnings);
            }
            Ok(value)
        }
        DecisionVerb::Submit => {
            let caller = submit_caller(runtime.base(), session_context, agent, model)?;
            let request = super::submit_decision_via_channel(runtime, DecisionSubmitParams {
                channel: input.required_string("channel")?,
                request_id: input.required_string("id")?,
                answer_id: input.required_string("answer")?,
                note: input.optional_string("note")?,
                token: input.required_string("token")?,
                sender: input.optional_string("sender")?,
                auth_results: input.optional_string("auth_results")?,
                raw_message: input.optional_raw_string("raw_message")?,
                caller,
            })?;
            Ok(decision_request_json(&request))
        }
        // The authenticated resident broker supplies a ledger key for both
        // peer answers and qualifying final-recovery triage answers.
        DecisionVerb::Answer => {
            let key = resident_action_key.ok_or_else(|| {
                OrbitError::PolicyDenied(
                    "answering a decision request is the operator's: \
                     use `orbit decision answer` or the dashboard"
                        .into(),
                )
            })?;
            if let Some(value) = crate::app::port::TaskResident(runtime)
                .answer_consensus_as_resident(key, input.as_value())?
            {
                return Ok(value);
            }
            let actor = orbit_types::identity::require_canonical_agent_family(agent, model)?
                .ok_or_else(|| {
                    OrbitError::CapabilityDenied(
                        "a resident triage answer needs the cycle run's agent identity".into(),
                    )
                })?;
            let request = super::answer_final_recovery_triage_as_resident(
                runtime,
                &input.required_string("id")?,
                &input.required_string("answer")?,
                input.optional_string("note")?,
                &actor,
                key,
            )?;
            Ok(decision_request_json(&request))
        }
        DecisionVerb::Reverse => Err(OrbitError::PolicyDenied(
            "reversing a decision answer requires the operator: \
                    use `orbit decision reverse`".into(),
        )),
        DecisionVerb::RuleAuto => Err(OrbitError::PolicyDenied(
            "setting auto on a decision rule is the operator's: use `orbit decision rule-auto`".into(),
        )),
        DecisionVerb::CouncilReport => Err(OrbitError::PolicyDenied(
            "the act council report is the operator's: use `orbit decision council-report`".into(),
        )),
        DecisionVerb::ChannelRegister
        | DecisionVerb::ChannelList
        | DecisionVerb::ChannelRevoke
        | DecisionVerb::ChannelRotateKey => Err(OrbitError::PolicyDenied(
            "decision channels are registered from the operator CLI: use `orbit decision channel register|list|revoke|rotate-key`".into(),
        )),
        DecisionVerb::ApplyToolAllow
        | DecisionVerb::ApplyToolRevoke
        | DecisionVerb::ApplyToolList => Err(OrbitError::PolicyDenied(
            concat!(
                "decision apply tools are allowed from the operator CLI: ",
                "use `orbit decision apply-tool allow|revoke|list`"
            )
            .into(),
        )),
    }
}

/// Who is submitting, from trusted seams only: the host-issued plugin
/// callback session this process inherited, or the caller's resolved
/// capability. Tool input never names its own caller. A caller carrying
/// an agent identity is an agent even on an operator-capable session —
/// the governed row already refused plain agent sessions, and this
/// derivation is the handler's own statement of the same rule.
fn submit_caller(
    runtime: &Base,
    session_context: &ToolSessionContext,
    agent: Option<&str>,
    model: Option<&str>,
) -> Result<DecisionSubmitCaller, OrbitError> {
    use orbit_tools::plugin::{CallbackResolution, resolve_plugin_callback_session};

    // A claimed or remote run never submits a decision (design §1): a
    // worker-bound session is an agent for this derivation whatever else
    // this process inherited.
    if session_context.worker_invocation.is_some() {
        return Ok(DecisionSubmitCaller::Agent);
    }
    if let CallbackResolution::Identified(identity) =
        resolve_plugin_callback_session(runtime.env(), &runtime.global_root())?
    {
        return Ok(DecisionSubmitCaller::PluginCallback {
            plugin: identity.provenance.name,
        });
    }
    if agent.is_some() || model.is_some() {
        return Ok(DecisionSubmitCaller::Agent);
    }
    let capabilities = resolved_caller_capabilities(runtime.env(), session_context);
    if capabilities.contains(&McpCapability::Operator) {
        return Ok(DecisionSubmitCaller::Operator);
    }
    if capabilities.contains(&McpCapability::Agent) {
        return Ok(DecisionSubmitCaller::Agent);
    }
    Ok(DecisionSubmitCaller::Unknown)
}
