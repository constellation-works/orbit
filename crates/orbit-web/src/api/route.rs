use axum::Router;
use axum::middleware;
use axum::routing::{get, post, put};

use super::*;

/// Tell long-lived streaming handlers (`/api/log/stream` and
/// `/api/events/stream`) to close cooperatively, so the bounded
/// graceful-drain deadline in `crate::serve::run_server` rarely has to be relied
/// on (ORB-11246).
///
/// The dashboard server's shutdown sequence in `run_server` calls this once. Its
/// graceful-shutdown future first waits for either the shutdown signal from
/// [`crate::shutdown::shutdown_signal`] or a lifecycle boundary such as an
/// Orbit upgrade, and records any handover target for the lifecycle case. It
/// then calls this function, and only then notifies the grace-period timer.
pub(crate) fn request_shutdown() {
    log::request_shutdown();
    events::request_shutdown();
}

pub(crate) fn router(state: crate::state::DashboardState) -> Router<crate::state::DashboardState> {
    let remote_access = state.remote_access();
    let press_state = state.clone();
    let load_state = state.clone();
    Router::new()
        .route("/host/resources", get(host::resources))
        // "Add a browser": an enrolled browser mints a ticket for another,
        // so it sits inside the press gate below.
        .route("/session/ticket", post(press_gate::mint_ticket))
        // Observe › Fleet › Remote access: trusted hosts, the Tailscale Serve
        // check, and what came through them since start. Read-only.
        .route("/remote-access", get(remote_access::remote_access))
        .route("/dashboard/chrome", get(dashboard_chrome::dashboard_chrome))
        // Observe › Fleet [ORB-14451]: the serving host's host file, through
        // the same operations as `orbit host`.
        .route("/hosts", get(host::list_hosts).post(host::add_host))
        .route(
            "/hosts/{host}",
            get(host::show_host)
                .patch(host::rename_host)
                .delete(host::remove_host),
        )
        // Another registered host's dashboard API through this one, over an
        // on-demand SSH forward [ORB-14679]. Methods are listed, not `any`,
        // so OPTIONS and the rest stay a local 405.
        .route("/hosts/{host}/connection", get(forward::connection))
        .route(
            "/on/{host}/{*rest}",
            get(forward::forward)
                .post(forward::forward)
                .put(forward::forward)
                .patch(forward::forward)
                .delete(forward::forward),
        )
        .route(
            "/on-id/{host}/{*rest}",
            get(forward::forward)
                .post(forward::forward)
                .put(forward::forward)
                .patch(forward::forward)
                .delete(forward::forward),
        )
        .route("/search", get(search::search))
        .route(
            "/tasks",
            get(tasks::list_tasks).post(tasks::create_task_action),
        )
        .route("/tasks/locks", get(tasks::list_task_locks))
        .route(
            "/tasks/completion-by-complexity",
            get(tasks::completion_by_complexity),
        )
        .route("/tasks/answer", post(tasks::answer_task_list))
        .route("/tasks/create", post(tasks::create::create_proposal))
        .route("/tasks/all", get(workspaces::list_all_tasks))
        .route("/tasks/search", get(task_search::search_dashboard_tasks))
        .route("/job-runs/all", get(workspaces::list_all_job_runs))
        // Host onboarding [ORB-30351]: register a replica checkout here.
        .route(
            "/workspaces",
            get(workspaces::list_workspaces).post(workspaces::register_workspace),
        )
        .route(
            "/workspaces/{id}/replica-readiness",
            get(workspaces::replica_readiness),
        )
        .route("/fleet/drains", get(workspaces::list_fleet_drains))
        .route(
            "/tasks/{id}",
            get(tasks::get_task).patch(tasks::update_task_action),
        )
        .route(
            "/notices",
            get(notices::list_notices).post(notices::post_notice),
        )
        .route("/notices/{id}/close", post(notices::close_notice))
        .route("/crews", get(crews::list_crews))
        .route("/crews/all", get(crews::list_all_crews))
        // Config inspection and editing [ORB-12724]. Workspace-scoped like the
        // rest of the API: `?workspace=` selects which `.orbit/config.toml`
        // layers over the global file.
        .route("/config/effective", get(config::get_effective_config))
        .route("/config/file", get(config::get_config_file))
        .route("/config/keys", get(config::get_config_keys))
        .route(
            "/config/keys/{key}",
            put(config::put_config_key).delete(config::delete_config_key),
        )
        .route(
            "/config/crews/{name}",
            put(config::put_config_crew).delete(config::delete_config_crew),
        )
        .route(
            "/tasks/{id}/artifacts/{*path}",
            get(tasks::get_task_artifact),
        )
        .route(
            "/automation/{kind}/{name}/state",
            get(automation::full_state),
        )
        .route(
            "/automation/{kind}/{name}/coverage/{batch}/evidence",
            get(automation::accepted_evidence),
        )
        .route("/tasks/{id}/comments", post(tasks::add_task_comment_action))
        .route("/tasks/{id}/approve", post(tasks::approve_task_action))
        .route("/tasks/{id}/reject", post(tasks::reject_task_action))
        .route("/tasks/{id}/archive", post(tasks::archive_task_action))
        .route("/tasks/{id}/close", post(tasks::close_task_action))
        .route("/tasks/{id}/reopen", post(tasks::reopen_task_action))
        .route("/tasks/{id}/awaited-approval", get(tasks::awaited_approval))
        .route("/decisions", get(decisions::list_decisions))
        .route("/decisions/{id}", get(decisions::show_decision))
        .route("/decisions/{id}/answer", post(decisions::answer_decision))
        .route(
            "/residents",
            get(residents::list_residents).post(residents::create_resident),
        )
        .route("/residents/{id}", get(residents::show_resident))
        .route("/residents/{id}/grant", post(residents::grant_resident))
        .route("/residents/{id}/control", post(residents::control_resident))
        .route("/residents/{id}/relay", post(residents::relay_resident))
        .route("/scripts", get(scripts::list_scripts))
        .route("/scripts/{name}/grant", post(scripts::grant_script))
        .route("/tasks/{id}/pilot", post(tasks::pilot::pilot_task_action))
        .route(
            "/tasks/{id}/triage",
            post(tasks::triage::triage_task_action),
        )
        .route("/tasks/{id}/requeue", post(tasks::requeue_task_action))
        // A blocked task's next step from the "why stuck" panel: the card a
        // press shows, and the run its confirm makes as the operator.
        .route("/tasks/{id}/next-steps/{step}", get(tasks::next_step_card))
        .route(
            "/tasks/{id}/next-steps/{step}/run",
            post(tasks::run_next_step),
        )
        .route(
            "/tasks/{id}/settle-merged",
            post(tasks::settle_merged_task_action),
        )
        .route(
            "/tasks/{id}/pilot-admission",
            post(tasks::pilot_admission_task_action),
        )
        .route(
            "/tasks/{id}/post-deploy",
            post(tasks::post_deploy_task_action),
        )
        .route(
            "/tasks/{id}/post-deploy/{criterion}/met",
            post(tasks::post_deploy_met_task_action),
        )
        // Fix PR: one task's out-of-run auto-fix, as an `--auto-fix` drain
        // would start it; GET answers whether it would start now.
        .route(
            "/tasks/{id}/auto-fix",
            get(tasks::auto_fix::task_auto_fix_readiness)
                .post(tasks::auto_fix::start_task_auto_fix),
        )
        .route(
            "/frictions",
            get(frictions::list_frictions).post(frictions::create_friction_action),
        )
        .route("/frictions/stats", get(frictions::friction_stats))
        .route(
            "/frictions/{id}",
            get(frictions::get_friction).patch(frictions::update_friction_action),
        )
        .route(
            "/frictions/{id}/resolve",
            post(frictions::resolve_friction_action),
        )
        .route("/jobs", get(jobs::list_jobs))
        .route("/jobs/failure-streaks", get(jobs::list_job_failure_streaks))
        .route("/jobs/{id}/run", post(jobs::run_job_action))
        .route("/job-runs", get(jobs::list_job_runs))
        .route("/job-runs/{id}/resume", post(jobs::resume_job_run_action))
        .route("/workflows/ship", post(runs::ship_workflow_action))
        .route("/workflows/auto", post(runs::auto_drain_workflow_action))
        .route("/workflows/auto/stop", post(runs::auto_drain_stop_action))
        .route("/workflows/auto/readiness", get(runs::auto_drain_readiness))
        // Distributed-drain claim provenance and the owner's handoff actions
        // [ORB-12516]. There is no dedicated distributed tab: these feed the
        // existing task and run views, so the incomplete feature gains no
        // public navigation entry of its own.
        .route("/distributed/claims", get(distributed::list_claims))
        .route(
            "/distributed/handoffs/{id}/retry",
            post(distributed::retry_handoff_action),
        )
        .route(
            "/distributed/owner/{id}/approval",
            post(distributed::owner_approval),
        )
        .route(
            "/distributed/handoffs/{id}/approve",
            post(distributed::approve_handoff_action),
        )
        .route(
            "/distributed/handoffs/{id}/revoke",
            post(distributed::revoke_handoff_action),
        )
        .route(
            "/distributed/claims/{id}/recover",
            post(distributed::recover_claim_action),
        )
        .route("/runs/{id}", get(runs::get_run))
        .route("/runs/{id}/cancel", post(runs::cancel_run_action))
        .route("/runs/{id}/replay", post(runs::replay_run_action))
        .route("/runs/{id}/events", get(runs::list_run_events))
        .route("/runs/{id}/logs", get(runs::list_run_logs))
        .route("/audit", get(audit::list_audit))
        .route("/log", get(log::get_log))
        .route("/log/stream", get(log::stream_log))
        // Workspace change notices over SSE, so the dashboard refetches only
        // what changed instead of polling every panel.
        .route("/events/stream", get(events::stream_events))
        .route("/audit/summary", get(audit::audit_summary))
        .route("/audit/incidents", get(incidents::list_failure_incidents))
        .route(
            "/audit/events/{id}/message",
            get(incidents::incident_event_message),
        )
        .route("/routines", get(routines::list_routine_health))
        .route("/routines/toggle", post(routines::toggle_routine))
        .route(
            "/routines/breaker",
            post(routine_breaker::control_routine_breaker),
        )
        .route(
            "/routines/trigger",
            post(schedule_edits::set_routine_trigger),
        )
        .route("/routines/clock", post(routines::control_clock))
        .route("/auto-tasks", get(auto_tasks::list_auto_tasks))
        .route("/auto-tasks/create", post(auto_tasks::create_auto_task))
        .route("/auto-tasks/toggle", post(auto_tasks::toggle_auto_task))
        .route("/auto-tasks/delete", post(auto_tasks::delete_auto_task))
        .route(
            "/auto-tasks/schedule",
            post(schedule_edits::set_auto_task_schedule),
        )
        .route("/auto-tasks/mint", post(auto_tasks::mint_auto_task))
        .route("/cost", get(cost::cost))
        .route("/metrics/knowledge", get(metrics::knowledge_metrics))
        .route("/metrics/activity", get(metrics::activity_metrics))
        .route("/metrics/tools", get(metrics::tool_metrics))
        .route("/metrics/task/{id}", get(metrics::task_metrics))
        .route("/metrics/orchestrators", get(metrics::orchestrator_metrics))
        .route(
            "/metrics/reliability",
            get(reliability::pipeline_reliability),
        )
        .route(
            "/metrics/invocations",
            get(metrics::invocation_metrics).post(metrics::ingest_invocation),
        )
        // Analytics › Resources: this host's delivery resource profiles for
        // the selected workspace, as admission prices candidates with them.
        .route(
            "/resource-profiles",
            get(resource_profiles::resource_profiles),
        )
        .route(
            "/diagnostics/metrics",
            get(diagnostics::list_diagnostics_metrics),
        )
        .route(
            "/diagnostics/errors",
            get(diagnostics::list_diagnostics_errors),
        )
        .route(
            "/diagnostics/friction",
            get(diagnostics::list_diagnostics_friction),
        )
        .route(
            "/diagnostics/implement_one",
            get(diagnostics::diagnostics_implement_one),
        )
        .route(
            "/diagnostics/completions",
            get(diagnostics::diagnostics_completions),
        )
        .route(
            "/diagnostics/defects",
            get(diagnostics::diagnostics_defects),
        )
        .route(
            "/diagnostics/task_tokens",
            get(diagnostics::diagnostics_task_tokens),
        )
        .route(
            "/diagnostics/turns_to_edit",
            get(diagnostics::diagnostics_turns_to_edit),
        )
        .route(
            "/diagnostics/diff_stats",
            get(diagnostics::diagnostics_diff_stats),
        )
        .route(
            "/diagnostics/delivery_friction",
            get(diagnostics::diagnostics_delivery_friction),
        )
        .route(
            "/diagnostics/backlog_forecast",
            get(diagnostics::diagnostics_backlog_forecast),
        )
        .route(
            "/diagnostics/resource_forecast",
            get(diagnostics::diagnostics_resource_forecast),
        )
        // Analytics › Experiments: the list with each arm's enrollment, one
        // experiment with its events, and its per-arm readout (the JSON of
        // `orbit.experiment.readout` plus the primary metric's cumulative
        // series).
        // Operator authoring: create a draft, edit a draft, start one, and
        // pause or resume a running or paused one. Each handler extracts its
        // body first, then the experiment app authorizes the `experiment.*`
        // dashboard operation before the malformed response; a valid write
        // declares the same requirement and audit row in the experiment app
        // and calls the same core lifecycle function as the CLI.
        .route(
            "/diagnostics/experiments",
            get(diagnostics::diagnostics_experiments)
                .post(diagnostics::diagnostics_experiment_create),
        )
        .route(
            "/diagnostics/experiments/{id}",
            get(diagnostics::diagnostics_experiment)
                .patch(diagnostics::diagnostics_experiment_update),
        )
        .route(
            "/diagnostics/experiments/{id}/start",
            post(diagnostics::diagnostics_experiment_start),
        )
        .route(
            "/diagnostics/experiments/{id}/pause",
            post(diagnostics::diagnostics_experiment_pause),
        )
        .route(
            "/diagnostics/experiments/{id}/resume",
            post(diagnostics::diagnostics_experiment_resume),
        )
        .route(
            "/diagnostics/experiments/{id}/readout",
            get(diagnostics::diagnostics_experiment_readout),
        )
        // Operator conclusion. The experiment app authorizes and audits
        // `experiment.conclude` around the same `change_experiment` path as the CLI.
        .route(
            "/diagnostics/experiments/{id}/conclude",
            post(diagnostics::diagnostics_experiment_conclude),
        )
        .route("/diagnostics/denials", get(denials::list_denials))
        // Analytics › Codebase: per-path regression, contention, footprint-miss,
        // coupling, blocked and rejected rates from one cached scan.
        .route("/codebase/analytics", get(codebase::codebase_analytics))
        .route("/codebase/show", get(codebase::codebase_show))
        .route("/codebase/related", get(codebase::codebase_related))
        // Observe › Agents: one scorecard per agent role ranked by crew and
        // model, and who each problem counts against, from one cached scan.
        .route("/agents/implementers/by-type", get(agents::agent_by_type))
        .route(
            "/agents/implementers/size-curves",
            get(agents::agent_size_curves),
        )
        .route("/agents/attribution", get(agents::agent_attribution))
        // The implementer model ranking with tie bands [model-ranking §6].
        .route("/agents/rank", get(agents::agent_rank))
        // Required-check failures on candidate heads by cause, read live
        // (model ranking §5.1).
        .route("/agents/ci-failures", get(agents::agent_ci_failures))
        .route("/agents/{role}/scorecard", get(agents::agent_scorecard))
        .route("/agents/{role}/detail", get(agents::agent_detail))
        // `orbit attention` for the selected host and workspace scope,
        // including other registered hosts, plus the direct operator press
        // for any item whose `next` is a registered write (operator acts §9,
        // stage 6).
        .route("/attention", get(attention::list_attention))
        .route("/attention/items/{id}/next", get(attention::next_card))
        .route("/attention/items/{id}/next/run", post(attention::run_next))
        // `orbit doctor` for the selected workspace: read-only, on demand and
        // cached [ORB-14830]. GET only; repairs stay on the CLI.
        .route("/doctor", get(doctor::doctor))
        // A doctor remediation that is one Orbit call: the card a press
        // shows, and the run its confirm makes as the operator.
        .route(
            "/doctor/remediations/{check}",
            get(doctor::remediation_card),
        )
        .route(
            "/doctor/remediations/{check}/run",
            post(doctor::run_remediation),
        )
        // Installed plugins and their declared panels [§4.7]. Panel reads
        // remain safe for every session; operator-only enable/disable writes
        // preserve recorded consent. Install and grant decisions stay on CLI.
        .route("/plugins", get(plugins::list_plugins))
        .route("/plugins/{namespace}/enable", post(plugins::enable_plugin))
        .route(
            "/plugins/{namespace}/disable",
            post(plugins::disable_plugin),
        )
        .route(
            "/plugins/{namespace}/panels/{panel}",
            get(plugins::read_panel),
        )
        // A plugin page as one document under its frame policy, and the
        // declared read-only tool calls it makes [plugin-pages §2–§3]. No
        // route serves a single page file or the kit.
        .route(
            "/plugins/{namespace}/pages/{page}/",
            get(plugins::read_page),
        )
        // The same page's parts as data, so another host's dashboard can
        // write the document under its own policy [plugin-pages §5].
        .route(
            "/plugins/{namespace}/pages/{page}/parts",
            get(plugins::read_page_parts),
        )
        .route(
            "/plugins/{namespace}/pages/{page}/call",
            post(plugins::call_page),
        )
        // An action: a mutating tool the page names under `actions`. The
        // dashboard obtains a one-time confirmation, draws its own dialog
        // outside the frame and runs the action only on the operator's
        // confirm [plugin-pages §3]. Both need the operator session.
        .route(
            "/plugins/{namespace}/pages/{page}/actions/confirm",
            post(plugins::confirm_page_action),
        )
        .route(
            "/plugins/{namespace}/pages/{page}/actions/run",
            post(plugins::run_page_action),
        )
        // The dashboard releases a confirmation its operator did not use.
        .route(
            "/plugins/{namespace}/pages/{page}/actions/cancel",
            post(plugins::cancel_page_action),
        )
        // Innermost, so a request the guards below refuse takes no place.
        .layer(middleware::from_fn_with_state(
            load_state,
            crate::request_load::admit,
        ))
        .layer(middleware::map_response(json_client_error))
        // The press gate: every route above, and none below. It runs inside
        // the origin guard, so a cross-origin write is refused as one first.
        .layer(middleware::from_fn_with_state(
            press_state,
            press_gate::require_press_token,
        ))
        // A browser trades its ticket for a press token here, before it holds
        // one: behind the origin guard, outside the press gate.
        .route(
            "/session",
            post(press_gate::trade_ticket).layer(middleware::map_response(json_client_error)),
        )
        .layer(middleware::from_fn_with_state(
            remote_access,
            require_localhost_origin,
        ))
        // Outer so Host/Origin 403s and handler JSON both carry nosniff.
        .layer(middleware::map_response(nosniff_json_responses))
}
