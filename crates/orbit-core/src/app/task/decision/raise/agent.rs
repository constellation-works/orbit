//! Agent-raised decision requests on human-crew tasks and the holders their acts create.

use orbit_common::OrbitError;
use orbit_types::identity::{is_redacted_session, is_same_session};
use orbit_types::task::{
    AgentDecisionOptionInput, DECISION_SUPERSEDED_EVENT, DecisionBinding, DecisionGate,
    DecisionRequest, DecisionRequestState, ORBIT_REQUEST_MECHANISM, Task, TaskComplexity,
    TaskHistoryEntry, TaskOrigin, TaskPriority, TaskRelation, TaskRelationType, TaskStatus,
    TaskType, agent_decision_answers, agent_decision_options_in_answer_order, decision_answer_line,
    decision_requests_from_history, normalize_agent_decision_topic,
};

use super::plugin::question_key;
use crate::app::port::TaskJob;
use crate::app::task;
use crate::app::task::SYSTEM_ACTOR_LABEL;
use crate::app::task::decision::ActAllows;
use crate::app::task::decision::ActRaiser;
use crate::app::task::decision::act;
use crate::app::task::decision::listing::list_open_agent_decision_requests;
use crate::app::task::decision::precedent::auto_answer_from_precedent;
use crate::app::task::decision::query::{get_task_decision_requests, local_task_decision_requests};
use crate::app::task::{TaskAddParams, TaskRecordUpdateParams, TaskRecords};
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::engine::ConfiguredCrewRegistryProjection;

/// Tag on the human-crew task Orbit files to hold a task-less act request.
pub(crate) const ACT_REQUEST_DECISION_TAG: &str = "act-request";

/// Longest title for an auto-filed act-request holder task, in characters.
const MAX_ACT_HOLDER_TITLE_CHARS: usize = 120;

/// Most open agent-raised decision requests one workspace holds.
const MAX_OPEN_AGENT_DECISIONS_PER_WORKSPACE: usize = 20;

/// Most open agent-raised decision requests one filer or MCP session holds.
const MAX_OPEN_AGENT_DECISIONS_PER_FILER: usize = 5;

/// Longest question, in characters.
pub(in crate::app::task::decision) const MAX_QUESTION_CHARS: usize = 600;

/// The `raised_by` mechanism name an agent-raised request carries.
const AGENT_REQUEST_MECHANISM: &str = "agent_request";

/// One agent's request to raise a decision on a human-crew task.
#[derive(Debug, Clone)]
pub struct AgentDecisionRaise {
    /// The human-crew task the decision is for.
    pub task_id: String,
    /// The decision needed, in one or two plain-language sentences.
    pub question: String,
    /// Two to four options, exactly one recommended.
    pub options: Vec<AgentDecisionOptionInput>,
    /// Optional structured topic or corpus rule id.
    pub topic: Option<String>,
    /// Writer label of the raising agent; the per-filer cap counts by it.
    pub filer: String,
}

/// The request an agent's raise resolved to.
#[derive(Debug, Clone)]
pub struct AgentDecisionRaised {
    /// The open request, newly raised or the one already holding the question.
    pub request: DecisionRequest,
    /// Whether the request already existed, so nothing was written.
    pub deduplicated: bool,
}

/// Full input for raising a decision request or task-less act request,
/// including optional host and MCP session provenance.
pub(crate) struct DecisionRaiseInput<'a> {
    /// Target workspace runtime.
    pub(crate) runtime: &'a Run,
    /// Human-crew holder task, or `None` when raising acts that file their own holder.
    pub(crate) task_id: Option<String>,
    /// Optional host requested on the raise.
    pub(crate) host: Option<String>,
    /// The decision needed, in one or two plain-language sentences.
    pub(crate) question: String,
    /// Two to four options (or a single act-carrying option).
    pub(crate) options: Vec<AgentDecisionOptionInput>,
    /// Optional structured topic or corpus rule id.
    pub(crate) topic: Option<String>,
    /// Writer label of the raising caller; the per-filer cap counts by it.
    pub(crate) filer: String,
    /// MCP session id (`origin_session_id`), when raised over an MCP session.
    pub(crate) mcp_session: Option<String>,
    /// Who raised it, as a pre-approved line's `by` reads it.
    pub(crate) raiser: ActRaiser<'a>,
    /// Whether Orbit's own code wrote the question and its options. Never
    /// taken from a caller's input.
    pub(crate) by_orbit: bool,
}

impl DecisionRaiseInput<'_> {
    /// Raise a multiple-choice decision request or operator act request, filing
    /// an `act-request` holder task when `task_id` is omitted on an act request.
    pub(crate) fn raise(self) -> Result<AgentDecisionRaised, OrbitError> {
        let rt = self.runtime;
        let raiser = self.raiser;
        let prepared = self.prepare()?;

        #[cfg(feature = "test-support")]
        super::raise_checkpoint::notify();
        // Lock order for the whole raise: the workspace raise lock first,
        // then a single task's write lock. The workspace scan runs under
        // the raise lock before any task lock is taken, so two concurrent
        // raises never form a bundle-lock cycle.
        let raise_lock_target = rt.base().paths().orbit_dir.join("tasks/decision-raise");
        let mut raised = orbit_common::fs::io::with_exclusive_file_lock(
            &raise_lock_target,
            "decision raise",
            || -> Result<AgentDecisionRaised, OrbitError> {
                retire_ended_act_request_holders_in_workspace(rt.stored());
                if let Some(ref tid) = prepared.task_id {
                    check_target(rt, tid, &task::get_task(rt.stored(), tid)?)?;
                }
                let scanned = list_open_agent_decision_requests(rt)?;
                for warning in &scanned.warnings {
                    tracing::warn!(%warning, "decision raise skipped unreadable unrelated task");
                }
                let mut open: Vec<DecisionRequest> = scanned
                    .requests
                    .into_iter()
                    .filter(|request| {
                        is_agent_raised(request) && request.state == DecisionRequestState::Open
                    })
                    .collect();

                if let Some(deduplicated) = try_deduplicate_open_act_request(rt, &open, &prepared)?
                {
                    return Ok(deduplicated);
                }

                retire_stale_auto_act_holders(rt, &mut open, &prepared)?;

                let target_task_id = resolve_or_create_target_holder(rt, &open, &prepared)?;
                record_decision_on_target_task(rt, &target_task_id, &open, &prepared)
            },
        )?;
        // Checking the acts can read Git and the forge, so the request is
        // read with its checked recommendation once every lock is released.
        if let Some(checked) = get_task_decision_requests(rt, &raised.request.task_id)?
            .into_iter()
            .find(|request| request.id == raised.request.id)
        {
            raised.request = checked;
        }
        // With every lock released, a line a live standing act
        // releases settles in this call.
        if prepared.gate == DecisionGate::ActRequest {
            raised.request = ActAllows(rt).settle_raise(raised.request, raiser);
        }
        Ok(raised)
    }

    fn prepare(self) -> Result<PreparedDecisionRaise, OrbitError> {
        let rt = self.runtime;
        if let Some(requested_host) = self
            .host
            .as_deref()
            .map(str::trim)
            .filter(|host| !host.is_empty())
        {
            let registry = orbit_registry::hosts::load_host_registry(&rt.base().global_root())?;
            if let orbit_registry::hosts::ResolvedHost::Entry(holder) =
                registry.resolve(requested_host)?
            {
                return Err(OrbitError::host_registry(
                    orbit_common::HostRegistryCode::TaskPrefixRemote,
                    format!(
                        "host '{}' ({}) is another registered host. This server does not relay: \
                     use the federated server (`orbit mcp serve --mode federated`), or run \
                     `orbit decision raise --host {}`",
                        holder.name, holder.machine_id, holder.name
                    ),
                ));
            }
        }
        let task_id = self
            .task_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(ToOwned::to_owned);
        let mut options = self.options;
        // A single option carrying acts gains the core-written "Leave it" option.
        if options.len() == 1 && !options[0].acts.is_empty() {
            options[0].recommended = true;
            options.push(AgentDecisionOptionInput {
                label: "Leave it".to_string(),
                consequence: "Nothing changes.".to_string(),
                risk_tier: Some("routine".to_string()),
                recommended: false,
                acts: Vec::new(),
            });
        }
        let has_proposed_acts = options.iter().any(|option| !option.acts.is_empty());
        if !has_proposed_acts && task_id.is_none() {
            return Err(OrbitError::InvalidInput(
                "`task_id` is required when raising a decision without `acts`".into(),
            ));
        }
        if rt.base().role().is_replica()
            && has_proposed_acts
            && task_id.is_none()
            && orbit_config::ResolvedConfig::load(
                rt.base().env(),
                &orbit_config::ConfigRoots::global_only(rt.base().global_root()),
            )?
            .snapshot
            .decision_host_workspace
            .is_none()
        {
            return Err(missing_decision_host_workspace_error());
        }
        rt.stored().ensure_coordination_task_write_permitted()?;
        let invalid = |error: &dyn std::fmt::Display| OrbitError::InvalidInput(error.to_string());
        let question = normalize_decision_question(&self.question)?.to_string();
        let (mut answers, recommended) =
            agent_decision_answers(&options).map_err(|e| invalid(&e))?;
        // Each option's acts are checked and bound before anything is locked or
        // written: an act that cannot run as written refuses the raise.
        let bound = act::bind_option_acts(
            rt,
            &TaskJob(rt),
            &agent_decision_options_in_answer_order(&options),
        )?;
        for (answer, acts) in answers.iter_mut().zip(bound) {
            answer.acts = acts;
        }
        // Core sets the gate from the options: one act makes an act request.
        let gate = if answers.iter().any(|answer| !answer.acts.is_empty()) {
            DecisionGate::ActRequest
        } else {
            DecisionGate::AgentRequest
        };
        let asked_acts = act::act_digests(&answers);
        let topic = self
            .topic
            .as_deref()
            .map(normalize_agent_decision_topic)
            .transpose()
            .map_err(|e| invalid(&e))?;
        let filer = self.filer.trim().to_string();
        if filer.is_empty() || filer.eq_ignore_ascii_case("unknown") {
            return Err(OrbitError::InvalidInput(
                "a decision request needs an identified filer: set `ORBIT_AGENT_NAME` (or `ORBIT_AGENT_MODEL`) to your agent family for the CLI, or connect with an identified MCP session (`_meta.orbit.actor` or `clientInfo.name` on initialize)"
                    .into(),
            ));
        }
        let filer = decision_answer_line(&self.filer, "filer").map_err(|e| invalid(&e))?;
        let mcp_session = self
            .mcp_session
            .as_deref()
            .map(str::trim)
            .filter(|session| !session.is_empty())
            .map(ToOwned::to_owned);
        let key = question_key(&question);
        Ok(PreparedDecisionRaise {
            task_id,
            answers,
            recommended,
            gate,
            asked_acts,
            topic,
            filer,
            mcp_session,
            question,
            key,
            by_orbit: self.by_orbit,
        })
    }
}

struct PreparedDecisionRaise {
    task_id: Option<String>,
    answers: Vec<orbit_types::task::DecisionAnswer>,
    recommended: String,
    gate: DecisionGate,
    asked_acts: Vec<Vec<String>>,
    topic: Option<String>,
    filer: String,
    mcp_session: Option<String>,
    question: String,
    key: String,
    by_orbit: bool,
}

fn check_target(rt: &Run, id: &str, task: &Task) -> Result<(), OrbitError> {
    if !rt.host().is_human_crew(task.crew.as_deref()) {
        return Err(OrbitError::PolicyDenied(format!(
            "task {id} is not assigned to a human crew, so it cannot hold a decision request; assign it to a human crew or file a human-crew task for the decision"
        )));
    }
    if matches!(
        task.status,
        TaskStatus::Done | TaskStatus::Archived | TaskStatus::Rejected
    ) {
        return Err(OrbitError::InvalidInput(format!(
            "task {id} is {}, so nobody can answer a decision on it",
            task.status
        )));
    }
    Ok(())
}

fn enforce_caps(
    active: &[&DecisionRequest],
    prepared: &PreparedDecisionRaise,
) -> Result<(), OrbitError> {
    let total = active.len();
    if total >= MAX_OPEN_AGENT_DECISIONS_PER_WORKSPACE {
        return Err(OrbitError::PolicyDenied(format!(
            "this workspace already holds {total} open agent-raised decision requests (cap {MAX_OPEN_AGENT_DECISIONS_PER_WORKSPACE}); nothing was raised. Wait for the operator to answer some, or fold the question into an existing request"
        )));
    }
    let by_filer = active
        .iter()
        .filter(|request| request.filer.as_deref() == Some(prepared.filer.as_str()))
        .count();
    if by_filer >= MAX_OPEN_AGENT_DECISIONS_PER_FILER {
        return Err(OrbitError::PolicyDenied(format!(
            "`{}` already holds {by_filer} open agent-raised decision requests (cap {MAX_OPEN_AGENT_DECISIONS_PER_FILER}); nothing was raised. Wait for answers before raising more",
            prepared.filer
        )));
    }
    if let Some(session_id) = prepared.mcp_session.as_deref() {
        let by_session = active
            .iter()
            .filter(|request| {
                // Sessions nobody can tell apart share one cap.
                request.filer_session.as_deref().is_some_and(|filer| {
                    is_same_session(filer, session_id)
                        || is_redacted_session(filer) && is_redacted_session(session_id)
                })
            })
            .count();
        if by_session >= MAX_OPEN_AGENT_DECISIONS_PER_FILER {
            return Err(OrbitError::PolicyDenied(format!(
                "this MCP session already holds {by_session} open agent-raised decision requests (cap {MAX_OPEN_AGENT_DECISIONS_PER_FILER}); nothing was raised. Wait for answers before raising more"
            )));
        }
    }
    Ok(())
}

/// Same acts and unchanged live bindings from the same filer return the open
/// request, even when raised with no `task_id` (each non-deduplicated raise
/// files its own holder). Re-read that holder under its write lock before
/// returning.
fn try_deduplicate_open_act_request(
    rt: &Run,
    open: &[DecisionRequest],
    prepared: &PreparedDecisionRaise,
) -> Result<Option<AgentDecisionRaised>, OrbitError> {
    if prepared.gate != DecisionGate::ActRequest {
        return Ok(None);
    }
    let Some(candidate) = open.iter().find(|request| {
        request.gate == DecisionGate::ActRequest
            && act::acts_match_with_bindings(&request.answers, &prepared.answers)
            && request.filer.as_deref() == Some(prepared.filer.as_str())
            && prepared
                .task_id
                .as_deref()
                .is_none_or(|tid| request.task_id == tid)
    }) else {
        return Ok(None);
    };
    let existing_task_id = candidate.task_id.clone();
    let existing_id = candidate.id.clone();
    task::with_task_write_locked(rt.stored(), &existing_task_id, || {
        Ok(local_task_decision_requests(rt, &existing_task_id)?
            .requests
            .into_iter()
            .find(|request| {
                request.id == existing_id
                    && request.state == DecisionRequestState::Open
                    && act::acts_match_with_bindings(&request.answers, &prepared.answers)
            })
            .map(|request| AgentDecisionRaised {
                request,
                deduplicated: true,
            }))
    })
}

/// When raising a task-less act request again after its target bindings moved,
/// retire any stale matching request on an auto-filed holder so the fresh raise
/// replaces it cleanly without leaving an unapprovable holder open.
fn retire_stale_auto_act_holders(
    rt: &Run,
    open: &mut Vec<DecisionRequest>,
    prepared: &PreparedDecisionRaise,
) -> Result<(), OrbitError> {
    if prepared.gate != DecisionGate::ActRequest || prepared.task_id.is_some() {
        return Ok(());
    }
    let stale_ids: Vec<(String, String)> = open
        .iter()
        .filter(|request| {
            request.gate == DecisionGate::ActRequest
                && act::act_digests(&request.answers) == prepared.asked_acts
                && !act::acts_match_with_bindings(&request.answers, &prepared.answers)
                && request.filer.as_deref() == Some(prepared.filer.as_str())
        })
        .map(|request| (request.task_id.clone(), request.id.clone()))
        .collect();
    let mut retired = Vec::new();
    for (stale_task_id, stale_request_id) in stale_ids {
        let Ok(holder) = task::get_task(rt.stored(), &stale_task_id) else {
            continue;
        };
        if !is_auto_act_request_holder(&holder) {
            continue;
        }
        let superseded = task::with_task_write_locked(rt.stored(), &stale_task_id, || {
            if local_task_decision_requests(rt, &stale_task_id)?
                .requests
                .into_iter()
                .any(|request| {
                    request.id == stale_request_id
                        && request.state == DecisionRequestState::Open
                        && !act::acts_match_with_bindings(&request.answers, &prepared.answers)
                })
            {
                let entry = TaskHistoryEntry::new(
                    chrono::Utc::now(),
                    SYSTEM_ACTOR_LABEL,
                    DECISION_SUPERSEDED_EVENT,
                )
                .with_note(Some(stale_request_id.clone()))
                .with_operation_id(Some(stale_request_id.clone()));
                rt.stored().stores().task_records().update(
                    &stale_task_id,
                    TaskRecordUpdateParams {
                        actor: SYSTEM_ACTOR_LABEL.to_string(),
                        append_history: vec![entry],
                        ..Default::default()
                    },
                )?;
                return Ok(true);
            }
            Ok(false)
        })?;
        if superseded {
            if let Err(error) = archive_ended_act_request_holder(rt.stored(), &stale_task_id) {
                tracing::warn!(
                    task_id = %stale_task_id,
                    %error,
                    "could not archive superseded act-request holder"
                );
            }
            retired.push(stale_request_id);
        }
    }
    if !retired.is_empty() {
        open.retain(|request| !retired.iter().any(|id| id == &request.id));
    }
    Ok(())
}

fn resolve_or_create_target_holder(
    rt: &Run,
    open: &[DecisionRequest],
    prepared: &PreparedDecisionRaise,
) -> Result<String, OrbitError> {
    if let Some(tid) = &prepared.task_id {
        return Ok(tid.clone());
    }
    let active: Vec<&DecisionRequest> = open.iter().collect();
    enforce_caps(&active, prepared)?;
    let crew =
        decision_human_crew(rt.base().configured_crew_registry_projection()).ok_or_else(|| {
            OrbitError::InvalidInput(
                "raising an act with no `task_id` requires a configured human crew \
                 (`[crews.<name>] kind = \"human\"`) so Orbit can file the holder task"
                    .into(),
            )
        })?;
    let related = act_target_task_ids(&prepared.answers);
    let related_refs: Vec<&str> = related.iter().map(String::as_str).collect();
    let holder = task::add_task(
        rt,
        decision_holder_params(
            act_holder_title(&prepared.question),
            act_holder_description(&prepared.filer, &prepared.question),
            ACT_REQUEST_DECISION_TAG,
            &related_refs,
            &crew,
        ),
    )?;
    Ok(holder.id)
}

fn record_decision_on_target_task(
    rt: &Run,
    target_task_id: &str,
    open: &[DecisionRequest],
    prepared: &PreparedDecisionRaise,
) -> Result<AgentDecisionRaised, OrbitError> {
    task::with_task_write_locked(rt.stored(), target_task_id, || {
        let task = task::get_task(rt.stored(), target_task_id)?;
        check_target(rt, target_task_id, &task)?;
        let fresh: Vec<DecisionRequest> = local_task_decision_requests(rt, target_task_id)?
            .requests
            .into_iter()
            .filter(|request| {
                is_agent_raised(request) && request.state == DecisionRequestState::Open
            })
            .collect();
        if let Some(existing) = fresh.iter().find(|request| match prepared.gate {
            DecisionGate::ActRequest => {
                request.gate == DecisionGate::ActRequest
                    && act::acts_match_with_bindings(&request.answers, &prepared.answers)
                    && request.filer.as_deref() == Some(prepared.filer.as_str())
            }
            _ => {
                request.gate == DecisionGate::AgentRequest
                    && request.topic == prepared.topic
                    && request.summary.as_deref().map(question_key).as_deref()
                        == Some(&prepared.key)
                    && act::act_digests(&request.answers) == prepared.asked_acts
            }
        }) {
            return Ok(AgentDecisionRaised {
                request: existing.clone(),
                deduplicated: true,
            });
        }
        // Raising the same acts again on this holder after their
        // bindings moved supersedes that stale request instead of
        // refusing the raise until expiry.
        let replacing_stale_acts = prepared.gate == DecisionGate::ActRequest
            && !fresh.is_empty()
            && fresh.iter().all(|request| {
                request.gate == DecisionGate::ActRequest
                    && act::act_digests(&request.answers) == prepared.asked_acts
                    && !act::acts_match_with_bindings(&request.answers, &prepared.answers)
                    && request.filer.as_deref() == Some(prepared.filer.as_str())
            });
        if !replacing_stale_acts && let Some(held) = fresh.first() {
            return Err(OrbitError::InvalidInput(format!(
                "task {target_task_id} already holds open decision request {}; wait for its answer before raising another",
                held.id
            )));
        }
        let mut active: Vec<&DecisionRequest> = open
            .iter()
            .filter(|request| request.task_id != target_task_id)
            .collect();
        if !replacing_stale_acts {
            active.extend(fresh.iter());
        }
        enforce_caps(&active, prepared)?;
        let request = DecisionRequest::new(
            target_task_id.to_string(),
            prepared.gate,
            prepared.answers.clone(),
            DecisionBinding::for_task(&task, None),
            if prepared.by_orbit {
                ORBIT_REQUEST_MECHANISM
            } else {
                AGENT_REQUEST_MECHANISM
            }
            .to_string(),
            chrono::Utc::now(),
        )
        .with_summary(
            prepared.question.clone(),
            Some(prepared.recommended.clone()),
        )
        .with_topic_and_filer(prepared.topic.clone(), prepared.filer.clone())
        .with_filer_session(prepared.mcp_session.clone())
        .with_category(&rt.base().workspace_id()?);
        let mut append_history = Vec::new();
        if replacing_stale_acts {
            let superseded_at = chrono::Utc::now();
            for stale in &fresh {
                append_history.push(
                    TaskHistoryEntry::new(
                        superseded_at,
                        SYSTEM_ACTOR_LABEL,
                        DECISION_SUPERSEDED_EVENT,
                    )
                    .with_note(Some(stale.id.clone()))
                    .with_operation_id(Some(stale.id.clone())),
                );
            }
        }
        append_history.push(request.history_entry(&prepared.filer));
        rt.stored().stores().task_records().update(
            target_task_id,
            TaskRecordUpdateParams {
                actor: prepared.filer.clone(),
                append_history,
                ..Default::default()
            },
        )?;
        let stored = local_task_decision_requests(rt, target_task_id)?
            .requests
            .into_iter()
            .find(|candidate| candidate.id == request.id)
            .unwrap_or(request);
        let stored = auto_answer_from_precedent(rt, task.status, &stored)?;
        Ok(AgentDecisionRaised {
            request: stored,
            deduplicated: false,
        })
    })
}

/// Raise an agent's multiple-choice decision request on a human-crew
/// task, or return the open request that already holds the same question.
///
/// Refuses, before anything is written, a task that is not assigned to a
/// human crew or is already closed, a task that already holds a different
/// open request, malformed options, and a raise past the per-workspace or
/// per-filer cap of open agent-raised requests.
#[cfg(feature = "test-support")]
pub fn raise_agent_decision_request(
    rt: &Run,
    params: AgentDecisionRaise,
) -> Result<AgentDecisionRaised, OrbitError> {
    raise_on_task(rt, params, false)
}

/// [`raise_agent_decision_request`] for a question and options that Orbit's
/// own code wrote.
pub(crate) fn raise_orbit_decision_request(
    rt: &Run,
    params: AgentDecisionRaise,
) -> Result<AgentDecisionRaised, OrbitError> {
    raise_on_task(rt, params, true)
}

fn raise_on_task(
    rt: &Run,
    params: AgentDecisionRaise,
    by_orbit: bool,
) -> Result<AgentDecisionRaised, OrbitError> {
    let task_id = {
        let trimmed = params.task_id.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    };
    DecisionRaiseInput {
        runtime: rt,
        task_id,
        host: None,
        question: params.question,
        options: params.options,
        topic: params.topic,
        filer: params.filer,
        mcp_session: None,
        raiser: ActRaiser::default(),
        by_orbit,
    }
    .raise()
}

/// The human crew in `registry` a system-raised decision is assigned to: the
/// operator's own, or else the first by name. `None` when no human crew is
/// configured, so no task can hold the request.
pub(crate) fn decision_human_crew(registry: ConfiguredCrewRegistryProjection) -> Option<String> {
    registry.viewer_human_crew.or_else(|| {
        registry
            .human_crews
            .iter()
            .map(|crew| crew.name.clone())
            .min()
    })
}

/// The task that holds a system-raised decision for `crew`: a high-priority
/// automation chore in backlog, tagged `tag` and related to each of `related`.
pub(crate) fn decision_holder_params(
    title: String,
    description: String,
    tag: &str,
    related: &[&str],
    crew: &str,
) -> TaskAddParams {
    TaskAddParams {
        title,
        description,
        relations: related
            .iter()
            .map(|target| TaskRelation {
                relation_type: TaskRelationType::RelatedTo,
                target: (*target).to_string(),
                regression: None,
            })
            .collect(),
        tags: vec![tag.to_string()],
        priority: TaskPriority::High,
        complexity: TaskComplexity::Low,
        task_type: Some(TaskType::Chore),
        status: Some(TaskStatus::Backlog),
        system_created: true,
        crew: Some(crew.to_string()),
        origin: Some(TaskOrigin::Automation),
        ..TaskAddParams::default()
    }
}

/// Whether an agent raised `request` through the decision raise: a plain
/// question or one whose options carry acts. Both count toward the raise caps
/// and the one open request a task holds.
fn is_agent_raised(request: &DecisionRequest) -> bool {
    matches!(
        request.gate,
        DecisionGate::AgentRequest | DecisionGate::ActRequest
    )
}

pub(crate) fn normalize_decision_question(question: &str) -> Result<&str, OrbitError> {
    let question = question.trim();
    if question.is_empty() {
        return Err(OrbitError::InvalidInput(
            "`question` must not be empty".into(),
        ));
    }
    if question.chars().count() > MAX_QUESTION_CHARS {
        return Err(OrbitError::InvalidInput(format!(
            "`question` must be at most {MAX_QUESTION_CHARS} characters: name the decision, not its whole history"
        )));
    }
    Ok(question)
}

/// Refusal returned when a raise needs `decision.host_workspace` and the host has
/// not configured it.
pub(crate) fn missing_decision_host_workspace_error() -> OrbitError {
    OrbitError::InvalidInput(
        "this act request needs `decision.host_workspace` in the host's global config.toml \
         (`orbit config set --global decision.host_workspace <workspace>`), naming a workspace \
         this machine owns"
            .into(),
    )
}

fn act_target_task_ids(answers: &[orbit_types::task::DecisionAnswer]) -> Vec<String> {
    let mut ids = Vec::new();
    for binding in answers
        .iter()
        .flat_map(|answer| &answer.acts)
        .flat_map(orbit_types::task::DecisionAct::bindings)
    {
        if let orbit_types::task::DecisionActBinding::TaskRevision { task_id, .. } = binding
            && !ids.contains(task_id)
        {
            ids.push(task_id.clone());
        }
    }
    ids
}

fn act_holder_title(question: &str) -> String {
    let collapsed = question.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= MAX_ACT_HOLDER_TITLE_CHARS {
        return collapsed;
    }
    let mut truncated: String = collapsed
        .chars()
        .take(MAX_ACT_HOLDER_TITLE_CHARS.saturating_sub(1))
        .collect();
    truncated.push('…');
    truncated
}

fn act_holder_description(filer: &str, question: &str) -> String {
    format!("Holds an operator act request raised by `{filer}`.\n\n{question}")
}

fn is_auto_act_request_holder(task: &Task) -> bool {
    task.created_by.as_deref() == Some(SYSTEM_ACTOR_LABEL)
        && task.origin == Some(TaskOrigin::Automation)
        && task.tags.iter().any(|tag| tag == ACT_REQUEST_DECISION_TAG)
}

pub(in crate::app::task::decision) fn can_archive_act_request_holder(
    task: &Task,
    requests: &[DecisionRequest],
) -> bool {
    !task.status.is_terminal()
        && is_auto_act_request_holder(task)
        && !requests.is_empty()
        && requests.iter().all(|request| {
            matches!(
                request.state,
                DecisionRequestState::Expired | DecisionRequestState::Superseded
            )
        })
}

/// Archive auto-filed `act-request` holder tasks whose requests have all ended
/// without an applied answer (`Expired` or `Superseded`).
pub(crate) fn archive_ended_act_request_holders<'a>(
    rt: &Stored,
    tasks: impl Iterator<Item = &'a mut Task>,
) {
    for holder in
        tasks.filter(|task| !task.status.is_terminal() && is_auto_act_request_holder(task))
    {
        match archive_ended_act_request_holder(rt, &holder.id) {
            Ok(Some(archived)) => *holder = archived,
            Ok(None) => {}
            Err(error) => tracing::warn!(
                task_id = %holder.id,
                %error,
                "could not archive ended act-request holder"
            ),
        }
    }
}

fn archive_ended_act_request_holder(rt: &Stored, id: &str) -> Result<Option<Task>, OrbitError> {
    rt.ensure_coordination_task_write_permitted()?;
    let mut archived = None;
    rt.stores()
        .tasks()
        .with_unclaimed_task_write_lock(id, &mut || {
            let holder = task::get_task(rt, id)?;
            if holder.status.is_terminal() || !is_auto_act_request_holder(&holder) {
                return Ok(());
            }
            let history = task::get_task_history(rt, id)?;
            let requests =
                decision_requests_from_history(&holder, &history, None, chrono::Utc::now());
            if !can_archive_act_request_holder(&holder, &requests) {
                return Ok(());
            }
            archived = Some(rt.stores().task_records().update(
                id,
                TaskRecordUpdateParams {
                    actor: SYSTEM_ACTOR_LABEL.to_string(),
                    status: Some(TaskStatus::Archived),
                    expected_status: Some(vec![holder.status]),
                    ..Default::default()
                },
            )?);
            Ok(())
        })?;
    Ok(archived)
}

fn retire_ended_act_request_holders_in_workspace(rt: &Stored) {
    let Ok(tasks) = task::list_task_metadata(rt) else {
        return;
    };
    for holder in tasks
        .into_iter()
        .filter(|task| !task.status.is_terminal() && is_auto_act_request_holder(task))
    {
        if let Err(error) = archive_ended_act_request_holder(rt, &holder.id) {
            tracing::warn!(
                task_id = %holder.id,
                %error,
                "could not archive ended act-request holder"
            );
        }
    }
}
