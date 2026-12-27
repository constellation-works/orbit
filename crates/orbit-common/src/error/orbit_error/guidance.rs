//! Shared CLI listing-command suffixes appended to not-found refusals, paired
//! with their MCP session-surface rewrites in
//! [`crate::OrbitError::mcp_error_message_for_surface`].

use super::McpErrorSurface;

/// Trailing guidance for a missing auto-task definition.
pub const AUTO_TASK_LIST: &str =
    "; run `orbit auto-task list` with the same workspace/root selection";

/// Trailing guidance for a missing notice on read (covers all effective states).
pub const NOTICE_LIST_ALL: &str = "; see `orbit notice list --status all` for valid notice IDs";

/// Trailing guidance for a missing notice on close by ID.
pub const NOTICE_LIST: &str = "; see `orbit notice list` for valid notice IDs";

/// Trailing guidance for a missing open notice on close by dedupe key.
pub const NOTICE_LIST_OPEN: &str = "; see `orbit notice list` for valid notices";

/// Trailing guidance for a missing experiment.
pub const EXPERIMENT_LIST: &str = "; see `orbit experiment list` for valid experiments";

/// Trailing guidance for a missing task in an invalid-input selection (such as readiness).
pub const TASK_LIST: &str = "; see `orbit task list` for valid task IDs";

/// Trailing guidance for a missing routine in automation explain or clear-stall.
pub const ROUTINE_LIST: &str = "; see `orbit routine list` for valid routines";

/// Trailing guidance for a missing auto-task in automation explain or clear-stall.
pub const EXPLAIN_AUTO_TASK_LIST: &str = "; see `orbit auto-task list` for valid auto-tasks";

/// Trailing guidance for a missing bare routine or auto-task in automation explain or clear-stall.
pub const ROUTINE_OR_AUTO_TASK_LIST: &str =
    "; see `orbit routine list` or `orbit auto-task list` for valid definitions";

/// Rewrite a trailing CLI listing suffix on a notice not-found message for an
/// MCP session, leaving any caller-supplied ID or dedupe key untouched.
pub(super) fn rewrite_notice_not_found_for_mcp(message: &str, surface: McpErrorSurface) -> String {
    if let Some(head) = message.strip_suffix(NOTICE_LIST_ALL) {
        let guidance = if surface.notice_list {
            "; see `orbit_notice_list {\"status\":\"all\"}` for valid notice IDs"
        } else {
            "; ask an operator to list valid notice IDs"
        };
        return format!("{head}{guidance}");
    }
    if let Some(head) = message.strip_suffix(NOTICE_LIST) {
        let guidance = if surface.notice_list {
            "; see `orbit_notice_list {}` for valid notice IDs"
        } else {
            "; ask an operator to list valid notice IDs"
        };
        return format!("{head}{guidance}");
    }
    if let Some(head) = message.strip_suffix(NOTICE_LIST_OPEN) {
        let guidance = if surface.notice_list {
            "; see `orbit_notice_list {}` for valid notices"
        } else {
            "; ask an operator to list valid notices"
        };
        return format!("{head}{guidance}");
    }
    message.to_owned()
}

/// Rewrite a trailing CLI listing suffix on an `InvalidInput` message for an
/// MCP session, matching only exact trailing suffixes so quoted caller input is
/// never altered.
pub(super) fn rewrite_invalid_input_for_mcp(
    message: &str,
    surface: McpErrorSurface,
) -> Option<String> {
    if let Some(head) = message.strip_suffix(AUTO_TASK_LIST) {
        let guidance = if surface.auto_task_list {
            "; call `orbit_auto_task {\"action\":\"list\"}` with the same workspace selection"
        } else {
            "; ask an operator to list auto-tasks"
        };
        return Some(format!("{head}{guidance}"));
    }
    if let Some(head) = message.strip_suffix(EXPERIMENT_LIST) {
        let guidance = if surface.experiment_list {
            "; see `orbit_experiment_list {}` for valid experiments"
        } else {
            "; ask an operator to list experiments"
        };
        return Some(format!("{head}{guidance}"));
    }
    if let Some(head) = message.strip_suffix(TASK_LIST) {
        let guidance = if surface.task_list {
            "; see `orbit_task_list {}` for valid task IDs"
        } else {
            "; ask an operator to list valid task IDs"
        };
        return Some(format!("{head}{guidance}"));
    }
    if let Some(head) = message.strip_suffix(ROUTINE_OR_AUTO_TASK_LIST) {
        let guidance = match (surface.routine_control, surface.auto_task_list) {
            (true, true) => {
                "; see `orbit_routine_control {\"action\":\"list\",\"workspace\":\"<workspace>\"}` \
                 or `orbit_auto_task {\"action\":\"list\"}` for valid definitions"
            }
            (false, true) => {
                "; see `orbit_auto_task {\"action\":\"list\"}` for valid auto-tasks, or ask an \
                 operator to list routines"
            }
            (true, false) => {
                "; see `orbit_routine_control {\"action\":\"list\",\"workspace\":\"<workspace>\"}` \
                 for valid routines, or ask an operator to list auto-tasks"
            }
            (false, false) => "; ask an operator to list valid routines or auto-tasks",
        };
        return Some(format!("{head}{guidance}"));
    }
    if let Some(head) = message.strip_suffix(ROUTINE_LIST) {
        let guidance = if surface.routine_control {
            "; see `orbit_routine_control {\"action\":\"list\",\"workspace\":\"<workspace>\"}` \
             for valid routines"
        } else {
            "; ask an operator to list valid routines"
        };
        return Some(format!("{head}{guidance}"));
    }
    if let Some(head) = message.strip_suffix(EXPLAIN_AUTO_TASK_LIST) {
        let guidance = if surface.auto_task_list {
            "; see `orbit_auto_task {\"action\":\"list\"}` for valid auto-tasks"
        } else {
            "; ask an operator to list valid auto-tasks"
        };
        return Some(format!("{head}{guidance}"));
    }
    None
}
