//! Every route that can change something, and the buttons it serves.
//!
//! A new write route needs an entry here. Without one its line says
//! `other_write`, and the test over the router's writes fails.

use axum::http::Method;

use super::action::Sign::{Flag, Has, Lacks, Says};
use super::action::{Action, WriteRoute, action, reading, shared, write};

const DELETE: Method = Method::DELETE;

const PATCH: Method = Method::PATCH;

const POST: Method = Method::POST;

const PUT: Method = Method::PUT;

/// A write no entry below names, such as one to a route that does not exist.
pub(super) const OTHER_WRITE: Action = Action {
    name: "other_write",
    words: "Other write",
};

/// By subject, in the order of the API router.
pub(super) static WRITE_ROUTES: &[WriteRoute] = &[
    // Tasks.
    write(POST, "/tasks", "create_task", "Create task"),
    write(POST, "/tasks/create", "propose_task", "Propose task"),
    shared(
        POST,
        "/tasks/answer",
        "answer_task_list",
        "Answer a list of tasks",
        &[(
            Says("answer", "start_proposal"),
            action("start_listed_proposals", "Start a list of proposals"),
        )],
    ),
    shared(
        PATCH,
        "/tasks/{id}",
        "edit_task",
        "Edit task",
        &[
            (
                Says("status", "proposed"),
                action("move_task_to_proposed", "Move task to proposed"),
            ),
            (
                Says("status", "backlog"),
                action("move_task_to_backlog", "Move task to backlog"),
            ),
            (
                Says("status", "in_progress"),
                action("move_task_to_in_progress", "Move task to in progress"),
            ),
            (
                Says("status", "in-progress"),
                action("move_task_to_in_progress", "Move task to in progress"),
            ),
            (
                Says("status", "review"),
                action("move_task_to_review", "Move task to review"),
            ),
            (
                Says("status", "done"),
                action("move_task_to_done", "Move task to done"),
            ),
            (
                Says("status", "blocked"),
                action("move_task_to_blocked", "Move task to blocked"),
            ),
            (
                Says("status", "archived"),
                action("move_task_to_archived", "Move task to archived"),
            ),
            (
                Says("status", "rejected"),
                action("move_task_to_rejected", "Move task to rejected"),
            ),
            (
                Has("status"),
                action("set_task_status", "Set the status of task"),
            ),
            (Has("crew"), action("set_task_crew", "Set the crew of task")),
            (
                Has("complexity"),
                action("set_task_complexity", "Set the complexity of task"),
            ),
            (Has("hold"), action("hold_task", "Hold task")),
            (Has("tags"), action("set_task_tags", "Set the tags of task")),
        ],
    ),
    write(
        POST,
        "/tasks/{id}/comments",
        "comment_task",
        "Comment on task",
    ),
    write(POST, "/tasks/{id}/approve", "approve_task", "Approve task"),
    write(POST, "/tasks/{id}/reject", "reject_task", "Reject task"),
    write(POST, "/tasks/{id}/archive", "archive_task", "Archive task"),
    // The first request of a close only asks what it would end.
    shared(
        POST,
        "/tasks/{id}/close",
        "close_task",
        "Close task",
        &[
            (
                Lacks("confirmed_runs"),
                action("check_task_close", "Check task before closing it"),
            ),
            (
                Says("status", "done"),
                action("close_task_as_done", "Close task as done"),
            ),
            (
                Says("status", "archived"),
                action("close_task_as_archived", "Close task as archived"),
            ),
            (
                Says("status", "rejected"),
                action("close_task_as_rejected", "Close task as rejected"),
            ),
        ],
    ),
    write(POST, "/tasks/{id}/reopen", "reopen_task", "Reopen task"),
    write(POST, "/tasks/{id}/pilot", "pilot_task", "Pilot task"),
    write(POST, "/tasks/{id}/triage", "triage_task", "Triage task"),
    shared(
        POST,
        "/tasks/{id}/requeue",
        "requeue_task",
        "Requeue task",
        &[(
            Flag("discard_candidate", true),
            action(
                "requeue_task_without_candidate",
                "Requeue task without its candidate",
            ),
        )],
    ),
    write(
        POST,
        "/tasks/{id}/next-steps/{step}/run",
        "run_task_next_step",
        "Run the next step of task",
    ),
    write(
        POST,
        "/tasks/{id}/settle-merged",
        "settle_merged_task",
        "Settle merged task",
    ),
    shared(
        POST,
        "/tasks/{id}/pilot-admission",
        "decide_pilot_admission",
        "Decide the pilot admission of task",
        &[
            (
                Says("verdict", "clear"),
                action("clear_pilot_admission", "Clear the pilot hold of task"),
            ),
            (
                Says("verdict", "approve-anyway"),
                action(
                    "approve_pilot_admission_anyway",
                    "Approve task despite its pilot hold",
                ),
            ),
        ],
    ),
    write(
        POST,
        "/tasks/{id}/post-deploy",
        "record_post_deploy",
        "Record a deployed result of task",
    ),
    write(
        POST,
        "/tasks/{id}/post-deploy/{criterion}/met",
        "mark_post_deploy_met",
        "Mark a deployed criterion met for task",
    ),
    write(
        POST,
        "/tasks/{id}/auto-fix",
        "fix_task_pull_request",
        "Fix the pull request of task",
    ),
    // Decisions and For you.
    shared(
        POST,
        "/decisions/{id}/answer",
        "answer_decision",
        "Answer a decision",
        &[
            (
                Says("answer", "approve"),
                action("approve_decision", "Approve a decision"),
            ),
            (
                Says("answer", "reject"),
                action("reject_decision", "Reject a decision"),
            ),
            (
                Says("answer", "decline"),
                action("decline_decision", "Decline a decision"),
            ),
            (
                Says("answer", "grant"),
                action("grant_decision", "Grant a decision"),
            ),
            (
                Says("answer", "land"),
                action("land_decision", "Land by a decision"),
            ),
            (
                Says("answer", "done"),
                action("close_by_decision", "Close by a decision"),
            ),
            (
                Says("answer", "dismiss"),
                action("dismiss_decision", "Dismiss a decision"),
            ),
            (
                Says("answer", "accept-findings"),
                action("accept_findings", "Accept the findings"),
            ),
            (
                Says("answer", "1"),
                action("choose_first_option", "Choose the first option"),
            ),
            (
                Says("answer", "2"),
                action("choose_second_option", "Choose the second option"),
            ),
            (
                Says("answer", "3"),
                action("choose_third_option", "Choose the third option"),
            ),
        ],
    ),
    write(
        POST,
        "/attention/items/{id}/next/run",
        "run_attention_step",
        "Run the step of an item in For you",
    ),
    write(POST, "/notices", "post_notice", "Post a notice"),
    write(
        POST,
        "/notices/{id}/close",
        "close_notice",
        "Close a notice",
    ),
    // Runs and the drain.
    write(POST, "/jobs/{id}/run", "run_job", "Run a job"),
    write(POST, "/job-runs/{id}/resume", "resume_run", "Resume run"),
    write(POST, "/runs/{id}/replay", "replay_run", "Replay run"),
    shared(
        POST,
        "/runs/{id}/cancel",
        "cancel_run",
        "Cancel run",
        &[
            (
                Flag("queued_only", true),
                action("cancel_queued_run", "Cancel queued run"),
            ),
            (
                Flag("force", true),
                action("stop_run_now", "Stop run at once"),
            ),
        ],
    ),
    write(POST, "/workflows/ship", "ship", "Ship"),
    shared(
        POST,
        "/workflows/auto",
        "start_drain",
        "Start the drain",
        &[
            (
                Has("pull"),
                action("start_pull_drain", "Start a drain that pulls"),
            ),
            (
                Flag("one_pass", true),
                action("run_drain_pass", "Run one pass of the drain"),
            ),
        ],
    ),
    write(POST, "/workflows/auto/stop", "stop_drain", "Stop the drain"),
    write(
        POST,
        "/distributed/handoffs/{id}/retry",
        "retry_landing",
        "Try a landing again",
    ),
    write(
        POST,
        "/distributed/handoffs/{id}/approve",
        "approve_landing",
        "Approve a landing",
    ),
    write(
        POST,
        "/distributed/handoffs/{id}/revoke",
        "revoke_landing",
        "Withdraw the approval of a landing",
    ),
    shared(
        POST,
        "/distributed/owner/{id}/approval",
        "approve_held_landing",
        "Approve a held landing",
        &[(
            Flag("withdraw", true),
            action(
                "withdraw_held_landing",
                "Withdraw the approval of a held landing",
            ),
        )],
    ),
    write(
        POST,
        "/distributed/claims/{id}/recover",
        "end_attempt",
        "End an attempt",
    ),
    // Residents and scripts.
    write(POST, "/residents", "create_resident", "Create a resident"),
    write(
        POST,
        "/residents/{id}/grant",
        "grant_resident",
        "Change the grant of a resident",
    ),
    write(
        POST,
        "/residents/{id}/relay",
        "relay_to_resident",
        "Relay to a resident",
    ),
    shared(
        POST,
        "/residents/{id}/control",
        "control_resident",
        "Control a resident",
        &[
            (
                Says("action", "pause"),
                action("pause_resident", "Pause a resident"),
            ),
            (
                Says("action", "resume"),
                action("resume_resident", "Resume a resident"),
            ),
            (
                Says("action", "stop"),
                action("stop_resident", "Stop a resident"),
            ),
            (
                Says("action", "wake"),
                action("wake_resident", "Wake a resident"),
            ),
            (
                Says("action", "takeover"),
                action("take_over_resident", "Take over from a resident"),
            ),
            (
                Says("action", "release"),
                action("release_resident", "Hand back to a resident"),
            ),
        ],
    ),
    write(
        POST,
        "/scripts/{name}/grant",
        "grant_script",
        "Grant a script",
    ),
    // Automation.
    shared(
        POST,
        "/routines/toggle",
        "toggle_routine",
        "Switch a routine",
        &[
            (
                Flag("enabled", true),
                action("enable_routine", "Turn on a routine"),
            ),
            (
                Flag("enabled", false),
                action("disable_routine", "Turn off a routine"),
            ),
        ],
    ),
    shared(
        POST,
        "/routines/breaker",
        "control_routine_breaker",
        "Control the breaker of a routine",
        &[
            (
                Says("action", "reset"),
                action("reset_routine_breaker", "Reset the breaker of a routine"),
            ),
            (
                Says("action", "bypass"),
                action("bypass_routine_breaker", "Bypass the breaker of a routine"),
            ),
        ],
    ),
    write(
        POST,
        "/routines/trigger",
        "set_routine_trigger",
        "Set the trigger of a routine",
    ),
    shared(
        POST,
        "/routines/clock",
        "control_clock",
        "Control the clock",
        &[
            (
                Says("action", "enable"),
                action("start_clock", "Start the clock"),
            ),
            (
                Says("action", "disable"),
                action("stop_clock", "Stop the clock"),
            ),
            (
                Says("action", "set_cadence"),
                action("set_clock_cadence", "Set the cadence of the clock"),
            ),
        ],
    ),
    write(
        POST,
        "/auto-tasks/create",
        "create_auto_task",
        "Create an auto-task",
    ),
    shared(
        POST,
        "/auto-tasks/toggle",
        "toggle_auto_task",
        "Switch an auto-task",
        &[
            (
                Flag("enabled", true),
                action("enable_auto_task", "Turn on an auto-task"),
            ),
            (
                Flag("enabled", false),
                action("disable_auto_task", "Turn off an auto-task"),
            ),
        ],
    ),
    write(
        POST,
        "/auto-tasks/delete",
        "delete_auto_task",
        "Delete an auto-task",
    ),
    write(
        POST,
        "/auto-tasks/schedule",
        "set_auto_task_schedule",
        "Set the schedule of an auto-task",
    ),
    write(
        POST,
        "/auto-tasks/mint",
        "mint_auto_task",
        "Create a task from an auto-task",
    ),
    // Frictions and experiments.
    write(POST, "/frictions", "report_friction", "Report a friction"),
    shared(
        PATCH,
        "/frictions/{id}",
        "edit_friction",
        "Edit a friction",
        &[(
            Has("status"),
            action("set_friction_status", "Set the status of a friction"),
        )],
    ),
    write(
        POST,
        "/frictions/{id}/resolve",
        "resolve_friction",
        "Resolve a friction",
    ),
    write(
        POST,
        "/diagnostics/experiments",
        "create_experiment",
        "Create an experiment",
    ),
    write(
        PATCH,
        "/diagnostics/experiments/{id}",
        "edit_experiment",
        "Edit an experiment",
    ),
    write(
        POST,
        "/diagnostics/experiments/{id}/start",
        "start_experiment",
        "Start an experiment",
    ),
    write(
        POST,
        "/diagnostics/experiments/{id}/pause",
        "pause_experiment",
        "Pause an experiment",
    ),
    write(
        POST,
        "/diagnostics/experiments/{id}/resume",
        "resume_experiment",
        "Resume an experiment",
    ),
    write(
        POST,
        "/diagnostics/experiments/{id}/conclude",
        "conclude_experiment",
        "Conclude an experiment",
    ),
    write(
        POST,
        "/metrics/invocations",
        "ingest_invocation",
        "Store an invocation",
    ),
    // Configuration, hosts and plugins.
    write(
        PUT,
        "/config/keys/{key}",
        "set_config_key",
        "Set a configuration key",
    ),
    write(
        DELETE,
        "/config/keys/{key}",
        "unset_config_key",
        "Unset a configuration key",
    ),
    write(PUT, "/config/crews/{name}", "save_crew", "Save a crew"),
    write(
        DELETE,
        "/config/crews/{name}",
        "delete_crew",
        "Delete a crew",
    ),
    write(POST, "/hosts", "add_host", "Add a host"),
    write(PATCH, "/hosts/{host}", "rename_host", "Rename a host"),
    write(DELETE, "/hosts/{host}", "remove_host", "Remove a host"),
    shared(
        POST,
        "/workspaces",
        "register_workspace",
        "Register a workspace",
        &[(
            Flag("dry_run", true),
            action(
                "check_workspace_registration",
                "Check the registration of a workspace",
            ),
        )],
    ),
    write(
        POST,
        "/doctor/remediations/{check}/run",
        "run_doctor_repair",
        "Run a repair of the doctor",
    ),
    write(
        POST,
        "/plugins/{namespace}/enable",
        "enable_plugin",
        "Turn on a plugin",
    ),
    write(
        POST,
        "/plugins/{namespace}/disable",
        "disable_plugin",
        "Turn off a plugin",
    ),
    reading(
        "/plugins/{namespace}/pages/{page}/call",
        "read_plugin_page_data",
        "Read data for a plugin page",
    ),
    write(
        POST,
        "/plugins/{namespace}/pages/{page}/actions/confirm",
        "ask_plugin_action",
        "Ask to confirm a plugin action",
    ),
    write(
        POST,
        "/plugins/{namespace}/pages/{page}/actions/run",
        "run_plugin_action",
        "Run a plugin action",
    ),
    write(
        POST,
        "/plugins/{namespace}/pages/{page}/actions/cancel",
        "cancel_plugin_action",
        "Cancel a plugin action",
    ),
    // Enrolment.
    write(POST, "/session", "enrol_browser", "Enrol a browser"),
    write(POST, "/session/ticket", "add_browser", "Add a browser"),
];
