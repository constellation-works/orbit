//! The dashboard's task writes and read models. Each calls the runtime
//! method the dashboard's handler called before.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_common::governance::authorization::{
    DASHBOARD_ACT_APPROVE, DASHBOARD_DECISION_ANSWER, DASHBOARD_PLUGIN_PAGE_ACTION,
    DASHBOARD_RESIDENT_WRITE, DASHBOARD_SCRIPT_GRANT, GovernedOperation,
};
use orbit_types::identity::{RecordActor, RecordActorKind};
use orbit_types::task::{
    DecisionGate, DecisionRequest, TaskWriteProvenance, TaskWriteSurface,
    is_human_attributed_task_actor,
};
use serde_json::{Value, json};
use std::sync::Arc;

use super::projection::{TaskListProjection, task_detail_json};
use super::{
    DashboardAction, DashboardWrite, Outcome, PageRead, PageSelection, Read, RowRead, RowsRead,
    ScreenedWrite, TaskPageRunReads, TaskPages, TaskRunReadPort,
};
use crate::app::exec::{Caller, Session};
use crate::app::port::TaskJob;
use crate::app::task;
use crate::app::task::ProposalCaptureCaller;
use crate::app::task::TaskRiskinessEstimator;
use crate::app::task::pilot::record_pilot_admission_as_human;
use crate::app::task::{
    DashboardPageReads, ScreenedTaskWrite, TaskUpdateIdentity, TaskWriteResponsePolicy,
    TaskWriteScreen, screened_task_write_response_json, with_task_write_provenance,
};
use crate::runtime::Run;
use crate::runtime::record_actor::actor_for_label;

/// What one dashboard write produced, before its answer is rendered.
enum Applied {
    Screened(Box<ScreenedTaskWrite>),
    Outcome(Outcome),
}

/// How one read's pages are rendered.
struct PageRender<'a> {
    /// The task whose detail the page holding it answers.
    detail: Option<&'a str>,
    riskiness: Option<Arc<dyn TaskRiskinessEstimator>>,
    detail_candidate: bool,
}

/// One press that answers a decision request.
struct DecisionPress<'a> {
    request: &'a str,
    answer: &'a str,
    note: Option<String>,
    author: String,
}

/// The operator action a dashboard answer to a `gate` request is. Every gate
/// needs the operator session; a gate whose answer performs an action the
/// dashboard also offers elsewhere is judged and audited as that action.
pub fn dashboard_answer_operation(gate: DecisionGate) -> &'static GovernedOperation {
    match gate {
        DecisionGate::ScriptGrant => &DASHBOARD_SCRIPT_GRANT,
        DecisionGate::ResidentAuthority
        | DecisionGate::ConsensusCall
        | DecisionGate::ConsensusDecision => &DASHBOARD_RESIDENT_WRITE,
        DecisionGate::PluginRequest => &DASHBOARD_PLUGIN_PAGE_ACTION,
        DecisionGate::ActRequest => &DASHBOARD_ACT_APPROVE,
        DecisionGate::BlockTriage
        | DecisionGate::PilotAdmission
        | DecisionGate::ProposedApproval
        | DecisionGate::ReviewApproval
        | DecisionGate::AgentRequest
        | DecisionGate::ModelAnswerReview => &DASHBOARD_DECISION_ANSWER,
    }
}

/// Answer a decision request from the dashboard. Every press comes through
/// here: whoever may not answer the request is refused, and `admit` may refuse
/// more. Both judge the request before the task lock and again under it.
fn press_decision(
    runtime: &Run,
    operator_session: bool,
    press: DecisionPress<'_>,
    admit: &dyn Fn(&DecisionRequest) -> Result<(), OrbitError>,
) -> Result<DecisionRequest, OrbitError> {
    super::decision::as_dashboard_press(operator_session, || {
        super::decision::answer_decision_request_as_human_admitted(
            runtime,
            press.request,
            press.answer,
            press.note,
            press.author,
            Some("dashboard".to_string()),
            (
                |request| {
                    super::audit::note_target_id(&request.task_id);
                    crate::app::dashboard_access(
                        dashboard_answer_operation(request.gate),
                        operator_session,
                    )
                    .map_err(|denial| OrbitError::AuthorizationDenied(Box::new(denial)))?;
                    admit(request)
                },
                || {},
            ),
        )
    })
}

/// Apply one dashboard write as the dashboard's own, attributed to the
/// forwarding caller when there is one. `caller` carries the `Core`'s session
/// grants, which guarded proposal capture and act-request approval read.
pub(super) fn write(
    runtime: &Run,
    write: DashboardWrite,
    caller: Caller,
) -> Result<Outcome, OrbitError> {
    let DashboardWrite {
        caller: forwarded_caller,
        model,
        action,
        ..
    } = write;
    let mut provenance = TaskWriteProvenance::new(Some(TaskWriteSurface::Web), forwarded_caller);
    if !matches!(&action, DashboardAction::Propose(_)) {
        let mut actor = runtime.host().local_record_actor();
        if let DashboardAction::Comment { author, .. } = &action {
            // The dashboard server may inherit an agent or managed-run
            // environment, so comment attribution follows the sanitized
            // comment author rather than the ambient process actor.
            let author = author.trim();
            if is_human_attributed_task_actor(author) {
                actor = RecordActor::new(RecordActorKind::Human, author);
            } else if actor.actor_kind == RecordActorKind::Human {
                actor = actor_for_label(author);
            }
        } else if let Some(model) = model.as_deref()
            && actor.actor_kind == RecordActorKind::Human
        {
            // A write that names its model is an agent's, whoever serves the
            // dashboard. It must not count as a person's.
            actor = actor_for_label(model);
        }
        provenance.actor = Some(Box::new(actor));
    }
    let actor = provenance
        .caller
        .clone()
        .unwrap_or_else(|| "dashboard".into());
    let applied =
        with_task_write_provenance(provenance, || apply(runtime, action, model, caller, &actor))?;
    Ok(match applied {
        Applied::Outcome(outcome) => outcome,
        Applied::Screened(written) => {
            let document = screened_task_write_response_json(
                runtime,
                &written,
                &TaskWriteResponsePolicy::DashboardFullRecord,
            );
            // The client reads human-crew identity off the task itself.
            let human_crew = document
                .as_ref()
                .ok()
                .and_then(Value::as_object)
                .and_then(|task| {
                    runtime
                        .host()
                        .human_crew(task.get("crew").and_then(Value::as_str))
                });
            Outcome::Screened(Box::new(ScreenedWrite {
                written: *written,
                document,
                human_crew,
            }))
        }
    })
}

fn apply(
    runtime: &Run,
    action: DashboardAction,
    model: Option<String>,
    caller: Caller,
    actor: &str,
) -> Result<Applied, OrbitError> {
    let operator_session = caller.is_dashboard_operator();
    let operator = operator_session && !runtime.base().decision_process_confined();
    let unnamed = || TaskUpdateIdentity {
        operator,
        ..TaskUpdateIdentity::default()
    };
    let screened = |written: Result<ScreenedTaskWrite, OrbitError>| {
        written.map(|written| Applied::Screened(Box::new(written)))
    };
    let outcome = |outcome: Outcome| Applied::Outcome(outcome);
    match action {
        DashboardAction::Close { id, request } => {
            super::transition::close_from_dashboard(runtime, &id, request, actor)
                .map(|answer| outcome(Outcome::Answer(answer)))
        }
        DashboardAction::Reopen { id } => {
            super::transition::reopen_from_dashboard(runtime, &id, actor)
                .map(|answer| outcome(Outcome::Answer(answer)))
        }
        DashboardAction::AnswerListed {
            entry,
            answer,
            author,
        } => {
            let press = DecisionPress {
                request: &entry.request,
                answer: answer.answer_id(),
                note: None,
                author,
            };
            press_decision(runtime, operator_session, press, &|request| {
                super::transition::admit_listed(runtime, &entry, answer, request)
            })?;
            let task = task::get_task(runtime.stored(), &entry.id)?;
            Ok(outcome(Outcome::Answer(json!({ "status": task.status }))))
        }
        DashboardAction::Add {
            input,
            ignored_legacy_comment,
            allow_missing_context,
        } => screened(
            task::assemble_task_add_params(
                *input,
                task::TaskCreateCaller::Web {
                    ignored_legacy_comment,
                },
            )
            .and_then(|params| {
                task::add_task_screened(
                    runtime,
                    params,
                    &TaskWriteScreen::unbound(allow_missing_context),
                    None,
                    model,
                )
            }),
        ),
        DashboardAction::Update {
            id,
            input,
            allow_missing_context,
            status_note,
        } => screened(
            task::assemble_task_update_params(*input, task::TaskUpdateCaller::Web).and_then(
                |assembled| {
                    task::update_task_screened_with_note(
                        runtime,
                        &id,
                        assembled.params,
                        &TaskWriteScreen::unbound(allow_missing_context),
                        assembled.authority,
                        TaskUpdateIdentity {
                            agent: None,
                            model,
                            operator,
                        },
                        status_note,
                    )
                },
            ),
        ),
        DashboardAction::Comment {
            id,
            message,
            author,
        } => screened(
            super::update::comment_from_dashboard(runtime, &id, message, author, operator)
                .map(ScreenedTaskWrite::from),
        ),
        DashboardAction::Approve {
            id,
            note,
            comment,
            lands_nothing,
        } => screened(task::approve_task_dashboard_screened(
            runtime,
            &id,
            note,
            comment,
            lands_nothing,
            unnamed(),
        )),
        DashboardAction::Reject { id, note, comment } => screened(
            task::reject_task_with_identity(runtime.host(), &id, note, comment, unnamed())
                .map(ScreenedTaskWrite::from),
        ),
        DashboardAction::Requeue {
            id,
            reason,
            discard_candidate,
            actor,
        } => task::requeue_task_as_operator(
            runtime,
            &id,
            &reason,
            task::OperatorRequeueDisposition::from_discard_candidate(discard_candidate),
            Some(actor),
        )
        .map(|answer| outcome(Outcome::Answer(answer))),
        DashboardAction::AnswerDecision {
            id,
            answer,
            note,
            author,
        } => {
            let press = DecisionPress {
                request: &id,
                answer: &answer,
                note,
                author,
            };
            press_decision(runtime, operator_session, press, &|_| Ok(()))
                .map(|request| outcome(Outcome::DecisionRequest(Box::new(request))))
        }
        DashboardAction::Archive { id, force } => {
            task::transition::archive_task_with_identity(runtime, &id, force, unnamed())
                .map(|()| outcome(Outcome::Done))
        }
        DashboardAction::SettleMerged { id, actor } => {
            super::settle_externally_merged_task_as(runtime, &id, Some(actor), None)
                .map(|settlement| outcome(Outcome::Settled(vec![settlement])))
        }
        DashboardAction::PilotAdmission { id, record, actor } => {
            record_pilot_admission_as_human(runtime, &id, &record, actor.to_string())
                .map(|task| outcome(Outcome::Task(Box::new(task))))
        }
        DashboardAction::PostDeploy { id, record, actor } => {
            task::record_post_deploy_as_human(runtime, &id, &record, actor.to_string())
                .map(|task| outcome(Outcome::Task(Box::new(task))))
        }
        DashboardAction::Propose(input) => {
            let session = match caller {
                Caller::Session(session) => session,
                Caller::CommandLine | Caller::Tool => Session::new(false),
            };
            task::create_proposed_task(runtime, ProposalCaptureCaller::Dashboard(session), *input)
                .map(|id| outcome(Outcome::Created(id)))
        }
        DashboardAction::RunNextStep {
            id,
            step,
            tool,
            input,
            values,
        } => {
            let row = task::get_task_row(runtime.stored(), &id)?;
            let next = task::blocked_next_step(runtime, &row.task, &row.history);
            let press = task::NextStepPress {
                step: &step,
                tool: &tool,
                input: &input,
                values,
            };
            task::run_next_step(runtime.host(), runtime, &row.task, next, press)
                .map(|answer| outcome(Outcome::Answer(answer)))
        }
    }
}

/// One read model of the dashboard.
pub(super) fn read(runtime: &Run, read: Read) -> Result<Outcome, OrbitError> {
    match read {
        Read::Pages {
            select,
            detail,
            riskiness,
            detail_candidate,
        } => {
            let workspace_id = runtime.base().workspace_id()?;
            let selection = (select.0)(&workspace_id)?;
            let render = PageRender {
                detail: detail.as_deref(),
                riskiness,
                detail_candidate,
            };
            Ok(Outcome::Pages(TaskPages {
                workspace_id,
                pages: pages(runtime, selection, &render),
            }))
        }
        Read::Row { id } => {
            // Display reads answer from the settled snapshot, outside the
            // task-commit boundary, so a held task writer never stalls them.
            let row = task::observe_task_row(runtime.stored(), &id)?;
            // The coordination registry's global status index, not a
            // workspace-scoped list: a dependency on another registered
            // workspace's task labels with its real status. Archived
            // dependencies that reached `done` first label as `done`.
            let dependency_statuses =
                task::observe_dependency_status_index(runtime.stored(), [&row.task]);
            Ok(Outcome::Row(Box::new(RowRead {
                row,
                dependency_statuses,
            })))
        }
        Read::Detail {
            read,
            riskiness,
            include_candidate,
            defer_decision_options,
        } => {
            let RowRead {
                row,
                dependency_statuses,
            } = *read;
            task_detail_json(
                runtime,
                &row,
                &dependency_statuses?,
                riskiness.as_deref(),
                &DashboardPageReads {
                    defer_decision_options,
                    ..Default::default()
                },
                include_candidate,
            )
            .map(Outcome::Answer)
        }
        Read::Rows(read) => {
            let RowsRead { rows, riskiness } = *read;
            let tasks = rows.iter().map(|row| &row.task);
            let targets = super::query::task_reference_targets(tasks.clone());
            let mut dependency_statuses =
                if targets.is_empty() || !runtime.stored().task().reads_visible() {
                    Default::default()
                } else {
                    runtime
                        .stored()
                        .stores()
                        .tasks()
                        .observe_task_status_index_for(&runtime.base().workspace_id()?, &targets)?
                };
            task::satisfy_completed_archived_dependencies(
                runtime.stored(),
                &mut dependency_statuses,
                tasks,
            );
            let TaskPageRunReads {
                delivery_attention,
                run_branches,
            } = TaskJob(runtime).task_page_run_reads(&rows)?;
            let awaiting_approval = task::awaiting_approval_state_map(runtime, &rows);
            let projection = TaskListProjection::new(runtime.host())
                .with_delivery_attention(delivery_attention)
                .with_awaiting_approval(awaiting_approval)
                .with_run_branches(run_branches)
                .with_riskiness(riskiness);
            rows.iter()
                .map(|row| projection.row_to_json(runtime, row, &dependency_statuses))
                .collect::<Result<Vec<_>, _>>()
                .map(Outcome::Rows)
        }
        Read::Locks => runtime.stored().task_locks_snapshot().map(Outcome::Answer),
        Read::CompletionByComplexity => {
            task::task_completion_by_complexity(runtime.stored()).map(Outcome::Completion)
        }
        Read::NextStep { id, step } => {
            let row = task::get_task_row(runtime.stored(), &id)?;
            let next = task::blocked_next_step(runtime, &row.task, &row.history);
            task::next_step_card(runtime.host(), runtime, &row.task, next, &step)
                .map(Outcome::Answer)
        }
        Read::AwaitedApproval { id } => {
            let task = task::get_task(runtime.stored(), &id)?;
            let awaited = task::awaited_approval(runtime, &task)?;
            Ok(Outcome::Answer(json!({
                "awaited": awaited.map(|awaited| json!({
                    "pull_request": awaited.pull_request,
                    "head": awaited.head,
                })),
                "checked_at": Utc::now().to_rfc3339(),
            })))
        }
    }
}

/// The selected pages, each rendered with what its rows show beside the task.
fn pages(
    runtime: &Run,
    selection: PageSelection,
    render: &PageRender<'_>,
) -> Result<Vec<PageRead>, OrbitError> {
    // Display pages answer from the settled snapshot, outside the
    // task-commit boundary (see `observe_task_rows`).
    let pages = match selection {
        PageSelection::One(query) => vec![task::observe_task_rows(runtime.host(), &query)?],
        PageSelection::Sections { query, sections } => {
            task::observe_task_row_pages(runtime.host(), &query, &sections)?
        }
    };
    pages
        .into_iter()
        .map(|page| {
            let TaskPageRunReads {
                delivery_attention,
                run_branches,
            } = TaskJob(runtime).task_page_run_reads(&page.items)?;
            let awaiting_approval = task::awaiting_approval_state_map(runtime, &page.items);
            let detail_row = render
                .detail
                .and_then(|id| page.items.iter().find(|row| row.task.id == id));
            let detail_statuses = detail_row
                .map(|row| task::observe_dependency_status_index(runtime.stored(), [&row.task]));
            let projection = TaskListProjection::new(runtime.host())
                .with_delivery_attention(delivery_attention)
                .with_awaiting_approval(awaiting_approval)
                .with_run_branches(run_branches)
                .with_riskiness(render.riskiness.clone());
            let items = page
                .items
                .iter()
                .map(|row| projection.row_to_json(runtime, row, &page.status_by_id))
                .collect::<Result<Vec<_>, _>>()?;
            // The page's rows already read the workspace-wide triage, pilot
            // preparation, pull-request links and delivery attention this
            // detail shows; it borrows them rather than reading each again
            // [ORB-21825].
            let detail = detail_row.zip(detail_statuses).map(|(row, statuses)| {
                task_detail_json(
                    runtime,
                    row,
                    &statuses?,
                    render.riskiness.as_deref(),
                    &projection.detail_page_reads(),
                    render.detail_candidate,
                )
            });
            drop(projection);
            Ok(PageRead {
                page,
                items,
                detail,
            })
        })
        .collect()
}
