//! Pass 1: classify a failed row as denied, expected, diagnostic, deferred
//! or unexpected, and derive the surface it failed on.

use super::types::{
    DOCTOR_FINDINGS_MESSAGE_PREFIX, FAILURE_ONLY_DIAGNOSTIC_SURFACES, FailureClass,
    RUN_DEFERRED_SURFACE,
};
use crate::telemetry::{AuditEvent, AuditEventStatus};
use crate::workflow::{BASELINE_RED_MARKER, PROVIDER_LIMIT_MARKER};

/// Message fragments that mark a documented negative path. Most mirror an
/// `OrbitError` variant's `Display` rendering in `orbit-common`; the
/// auto-fix marker identifies a held stop recorded by the pipeline worker,
/// as does the stale-base marker for a `delivery_stale_branch` worktree
/// setup refusal whose audit row carries no typed code. Matching is lowercase
/// substring, so a wrapped/prefixed message still classifies.
const EXPECTED_FAILURE_MARKERS: &[&str] = &[
    "invalid input",
    "not found",
    "already exists",
    "validation failed",
    "sensitive input rejected",
    "invalid status transition",
    "has a verified-live owner",
    "unsupported",
    "not local to the current worktree",
    "artifact unavailable",
    "companion not installed",
    "auto_fix_stopped:",
    "worktree setup refusing stale base:",
];

/// Wire names of `TaskPilotRefusalCode` in `orbit-common`, which renders a
/// refusal as the message prefix `{code}: {message}`; that crate's test pins
/// every variant here. Unlike the markers above these match only at the start
/// of the message: a code quoted inside another failure's text, such as a
/// plugin's stderr, does not make that failure a documented refusal.
const TASK_PILOT_REFUSAL_CODES: &[&str] = &[
    "task_pilot_unsupported_status",
    "task_pilot_human_crew",
    "task_pilot_already_running",
    "task_pilot_delivery_running",
    "task_pilot_replica_checkout",
    "task_pilot_no_diff_task",
];

/// Wire names of decision-lookup refusals in `orbit-common`, which render a
/// refusal as the message prefix `{code}: {message}`. Unlike the markers above
/// these match only at the start of the failure text (past the dispatch and
/// execution wrappers the job dispatcher adds): a code quoted inside another
/// failure's text, such as a plugin's stderr, does not make that failure a
/// documented lookup miss.
const DECISION_LOOKUP_NOT_FOUND_CODES: &[&str] = &["request_not_found"];

/// Wire name of `DecisionRefusalCode::RequestSuperseded` in `orbit-common`,
/// which renders a refusal as the message prefix `{code}: {message}` when a
/// decision request was already answered or superseded. Like the
/// decision-lookup codes it matches only at the start of the failure text
/// (past the dispatch wrappers): a code quoted inside another failure's
/// text, such as a plugin's stderr, does not make that failure a documented
/// superseded-answer refusal.
const DECISION_SUPERSEDED_CODES: &[&str] = &["request_superseded"];

/// Wire name of `DecisionRefusalCode::AnswerNotApplicable` in `orbit-common`
/// with the separator its refusal renders: the request cannot accept this
/// answer as things stand. It matches only at the start of the failure text
/// (past the dispatch wrappers), so a quoted code is not a refusal.
const ANSWER_NOT_APPLICABLE_PREFIX: &str = "answer_not_applicable:";

/// Lead of the one `answer_not_applicable` message that also carries real
/// faults: a handoff landing renders `the handoff cannot land (<cause>)` around
/// forge-read, merge and store errors as well as its own preconditions.
const HANDOFF_CANNOT_LAND_PREFIX: &str = "the handoff cannot land (";

/// Wire prefix of `OrbitError::PolicyDenied`, the typed refusal the landing
/// preflight raises and a handoff-landing message can wrap.
const POLICY_DENIED_PREFIX: &str = "policy denied:";

/// Wire name of `NoticeRefusalCode::InvalidField` in `orbit-common`, which
/// renders a refusal as the message prefix `{code}: {message}`. Like the
/// decision-lookup codes it matches only at the start of the failure text
/// (past the dispatch wrappers): a code quoted inside another failure's
/// text, such as a plugin's stderr, does not make that failure a documented
/// notice-validation refusal.
const NOTICE_INVALID_FIELD_CODES: &[&str] = &["notice_invalid_field"];

/// Wire name of `NoticeRefusalCode::NotFound` in `orbit-common`, which renders
/// a refusal as the message prefix `{code}: {message}`. Like
/// `DECISION_LOOKUP_NOT_FOUND_CODES` it matches only at the start of the
/// failure text (past the dispatch wrappers): a code quoted inside another
/// failure's text, such as a plugin's stderr, does not make that failure a
/// documented notice-lookup miss.
const NOTICE_LOOKUP_NOT_FOUND_CODES: &[&str] = &["notice_not_found"];

/// Prefix and suffixes of the owner and replica no-publication-binding refusals
/// rendered by `OrbitError::WorkspaceError` in `orbit-core`
/// (`no_publication_binding_error`) and `orbit-registry`
/// (`rebind_publication_by_id`). Match only at the start of the failure text
/// (past dispatch wrappers): other `workspace error:` messages and refusals
/// quoted inside another failure's text stay unexpected.
const NO_PUBLICATION_BINDING_PREFIX: &str = "workspace error: workspace '";

const NO_PUBLICATION_BINDING_OWNER_SUFFIX: &str =
    "has no publication binding; run `orbit workspace publication bind` first";

const NO_PUBLICATION_BINDING_REPLICA_MIDDLE: &str = concat!(
    "has no publication binding on this replica checkout; publication bindings are ",
    "owner-local: run `orbit task publication status` or `orbit workspace publication bind` ",
    "on the owner checkout (owner machine '",
);

/// Reporting surface of a bare `orbit doctor` audit row (no tool name).
const DOCTOR_SURFACE: &str = "doctor";

/// Message fragments that mark a refusal rather than a failure. A refusal
/// recorded with `status = failure` (some surfaces translate late) still
/// classifies as a denial so the two populations do not blur.
const DENIAL_MARKERS: &[&str] = &["policy denied", "capability denied", "permission denied"];

/// Wire prefix of `OrbitError::CapabilityRefused` in `orbit-common`, which
/// renders as `destination capability refused: {message}`. Unlike
/// `DENIAL_MARKERS`, match only at the start of the failure text (past the
/// dispatch and refusal wrappers): the phrase quoted inside a validation
/// diagnostic or another failure's text does not make that failure a denial.
const DESTINATION_CAPABILITY_REFUSED_PREFIX: &str = "destination capability refused:";

/// Wire prefixes of the documented `orbit.attention` authority and scope
/// refusals in `orbit-common` (`attention_candidate_read_refusal`,
/// `attention_scope_refusal`, and `attention_wait_grant_refusal`), which render
/// via `OrbitError::RemoteTool` as `remote tool failed (<code>): {message}`.
/// Match only at the start of the failure text (past dispatch wrappers): a
/// refusal quoted inside another failure's message or `stderr tail:` does not
/// make that failure a denial.
const ATTENTION_WIRE_REFUSAL_PREFIXES: &[&str] = &[
    "remote tool failed (candidate_read_not_permitted):",
    "remote tool failed (scope_not_permitted):",
    "remote tool failed (wait_grant_not_permitted):",
];

/// Reason the engine renders when a read runs past the completion deadline: the
/// typed `CompletionBudgetExpired` hold, whose text the audit row keeps.
const COMPLETION_DEADLINE_REASON: &str =
    "workflow prerequisite evidence is unavailable (completion deadline expired)";

/// Message prefix of a bounded source-inspection fetch that ran past its
/// deadline. The engine's `fetch_within` wraps the process timeout as
/// `source inspection: {error}`, and the typed `SourceInspectionFetchTimeout`
/// displays that text bare, so the audit row keeps this prefix rather than a
/// typed code. `orbit-types` cannot depend on the engine, so the classifier
/// test pins the rendered message.
const SOURCE_INSPECTION_FETCH_TIMEOUT_PREFIX: &str = "source inspection: process timed out after ";

/// Classifies one failed audit row. A deferral wins outright, then a
/// failure-only diagnostic surface, then denial status; otherwise the
/// `OrbitError`-derived markers decide whether this was a documented negative
/// path. Anything unmatched is treated as unexpected — the conservative
/// direction, since under-reporting a real failure is the costlier mistake.
pub fn classify(event: &AuditEvent) -> FailureClass {
    classify_failure(
        &surface_of(event),
        event.status,
        event.error_message.as_deref(),
    )
}

/// The same classifier over the columns used by SQL aggregates, without
/// hydrating unrelated audit metadata or truncating to the incident scan cap.
pub fn classify_failure(
    surface: &str,
    status: AuditEventStatus,
    error_message: Option<&str>,
) -> FailureClass {
    let error_message = error_message.map(crate::workflow::failure_classification_text);
    // A completed conformance suite's message includes arbitrary case names,
    // not an error to classify. Recognize its existing audit shape before
    // scanning for markers, including provider-limit markers in those names.
    if surface == "plugin test"
        && status == AuditEventStatus::Failure
        && error_message.is_some_and(is_conformance_failure_summary)
    {
        return FailureClass::Unexpected;
    }
    if is_deferral(surface, error_message) {
        return FailureClass::Deferred;
    }
    if is_failure_only_diagnostic_surface(surface) {
        return FailureClass::Diagnostic;
    }
    if matches!(status, AuditEventStatus::Denied) {
        return FailureClass::Denied;
    }
    if surface == DOCTOR_SURFACE
        && error_message.is_some_and(|message| message.starts_with(DOCTOR_FINDINGS_MESSAGE_PREFIX))
    {
        // A doctor that finished its checks and reported findings is a health
        // verdict, not a fault; a crash records an `OrbitError` message instead.
        return FailureClass::Expected;
    }
    let message = error_message.unwrap_or_default().to_lowercase();
    if message.is_empty() {
        return FailureClass::Unexpected;
    }
    // These recognized delivery holds can carry arbitrary diagnostic text,
    // such as conflicting paths or CI excerpts, so classify the hold before
    // scanning those details for denial fragments.
    if is_delivery_outcome(&message) {
        return FailureClass::Expected;
    }
    if is_footprint_unavailable_hold(&message) {
        return FailureClass::Expected;
    }
    if is_baseline_red_hold(&message) {
        return FailureClass::Expected;
    }
    if is_source_inspection_fetch_timeout_hold(&message) {
        return FailureClass::Expected;
    }
    let not_applicable = answer_not_applicable_reason(&message);
    // Decided before the marker scans: a wrapped forge, merge or store error
    // often says "not found" or "permission denied" and is still a fault.
    if not_applicable.is_some_and(is_untyped_handoff_landing_cause) {
        return FailureClass::Unexpected;
    }
    if DENIAL_MARKERS.iter().any(|marker| message.contains(marker))
        || is_destination_capability_refusal(&message)
        || is_attention_wire_refusal(&message)
    {
        return FailureClass::Denied;
    }
    if EXPECTED_FAILURE_MARKERS
        .iter()
        .any(|marker| message.contains(marker))
        || is_task_pilot_refusal(&message)
        || is_decision_lookup_miss(&message)
        || is_decision_superseded_refusal(&message)
        || is_notice_invalid_field_refusal(&message)
        || is_notice_lookup_miss(&message)
        || is_no_publication_binding_refusal(&message)
        || not_applicable.is_some()
    {
        return FailureClass::Expected;
    }
    FailureClass::Unexpected
}

/// True when the failure is a typed `OrbitError::CapabilityRefused` as the
/// primary error: it begins with `destination capability refused:` after
/// stripping dispatch and action-refusal wrappers (`execution failed: `,
/// `v2 job dispatch: `, `deterministic action <name> failed: `, and
/// `deterministic action <name> refused: `), so the phrase quoted inside a
/// path or another failure's text does not match.
fn is_destination_capability_refusal(message: &str) -> bool {
    let mut rest = message.trim_start();
    loop {
        if rest.starts_with(DESTINATION_CAPABILITY_REFUSED_PREFIX) {
            return true;
        }
        let Some(tail) =
            strip_dispatch_wrapper(rest).or_else(|| strip_action_refusal_wrapper(rest))
        else {
            return false;
        };
        rest = tail.trim_start();
    }
}

/// True when the failure is a documented `orbit.attention` authority or scope
/// refusal as the primary error: it begins with
/// `remote tool failed (<code>):` for one of the three `*_not_permitted` wire
/// codes after stripping dispatch wrappers (`execution failed: `,
/// `v2 job dispatch: `, and `deterministic action <name> failed: `), so a
/// refusal quoted inside another failure's text does not match.
fn is_attention_wire_refusal(message: &str) -> bool {
    let mut rest = message.trim_start();
    loop {
        if ATTENTION_WIRE_REFUSAL_PREFIXES
            .iter()
            .any(|prefix| rest.starts_with(prefix))
        {
            return true;
        }
        let Some(tail) = strip_dispatch_wrapper(rest) else {
            return false;
        };
        rest = tail.trim_start();
    }
}

/// The text after a `deterministic action <name> refused: ` wrapper (with or
/// without backticks around `<name>`), or `None` when the text does not lead
/// with one.
fn strip_action_refusal_wrapper(message: &str) -> Option<&str> {
    let rest = message.strip_prefix("deterministic action ")?;
    let (action, after_action) = rest.split_once(' ')?;
    is_action_name(action.trim_matches('`'))
        .then(|| after_action.strip_prefix("refused: "))
        .flatten()
}

/// True when the message is a typed task-pilot refusal as the primary error:
/// it begins with a refusal code and the `: ` separator the error renders.
fn is_task_pilot_refusal(message: &str) -> bool {
    let message = message.trim_start();
    TASK_PILOT_REFUSAL_CODES.iter().any(|code| {
        message
            .strip_prefix(code)
            .is_some_and(|rest| rest.starts_with(':'))
    })
}

/// True when the failure is a documented decision-lookup miss as the primary
/// error: it begins with a lookup-miss refusal code and the `:` separator the
/// error renders. The match is anchored at the refusal's start (past the
/// `execution failed: `, `v2 job dispatch: ` and `deterministic action <name>
/// failed: ` wrappers the dispatcher adds around an action's error), so a code
/// quoted inside another failure's text does not match.
fn is_decision_lookup_miss(message: &str) -> bool {
    let mut rest = message.trim_start();
    loop {
        if DECISION_LOOKUP_NOT_FOUND_CODES.iter().any(|code| {
            rest.strip_prefix(code)
                .is_some_and(|tail| tail.starts_with(':'))
        }) {
            return true;
        }
        let Some(tail) = strip_dispatch_wrapper(rest) else {
            return false;
        };
        rest = tail.trim_start();
    }
}

/// True when the failure is a documented superseded-answer refusal as the
/// primary error: it begins with the `request_superseded` code and the `:`
/// separator the error renders. The match is anchored at the refusal's start
/// (past the dispatch wrappers the dispatcher adds around an action's error),
/// so a code quoted inside another failure's text does not match.
fn is_decision_superseded_refusal(message: &str) -> bool {
    let mut rest = message.trim_start();
    loop {
        if DECISION_SUPERSEDED_CODES.iter().any(|code| {
            rest.strip_prefix(code)
                .is_some_and(|tail| tail.starts_with(':'))
        }) {
            return true;
        }
        let Some(tail) = strip_dispatch_wrapper(rest) else {
            return false;
        };
        rest = tail.trim_start();
    }
}

/// The reason of an `answer_not_applicable` refusal that is the primary error,
/// past the dispatch wrappers the dispatcher adds around an action's error, or
/// `None` when the failure does not lead with the code.
fn answer_not_applicable_reason(message: &str) -> Option<&str> {
    let mut rest = message.trim_start();
    loop {
        if let Some(reason) = rest.strip_prefix(ANSWER_NOT_APPLICABLE_PREFIX) {
            return Some(reason.trim_start());
        }
        rest = strip_dispatch_wrapper(rest)?.trim_start();
    }
}

/// True when an `answer_not_applicable` reason is a handoff landing around a
/// cause that is not itself a typed refusal. The message does not tell a
/// forge, merge or store error from a plain-text precondition, so both stay
/// unexpected.
fn is_untyped_handoff_landing_cause(reason: &str) -> bool {
    reason
        .strip_prefix(HANDOFF_CANNOT_LAND_PREFIX)
        .is_some_and(|cause| !cause.starts_with(POLICY_DENIED_PREFIX))
}

/// True when the failure is a documented notice-validation refusal as the
/// primary error: it begins with the `notice_invalid_field` code and the `:`
/// separator the error renders. The match is anchored at the refusal's start
/// (past the dispatch wrappers the dispatcher adds around an action's error),
/// so a code quoted inside another failure's text does not match.
fn is_notice_invalid_field_refusal(message: &str) -> bool {
    let mut rest = message.trim_start();
    loop {
        if NOTICE_INVALID_FIELD_CODES.iter().any(|code| {
            rest.strip_prefix(code)
                .is_some_and(|tail| tail.starts_with(':'))
        }) {
            return true;
        }
        let Some(tail) = strip_dispatch_wrapper(rest) else {
            return false;
        };
        rest = tail.trim_start();
    }
}

/// True when the failure is a documented notice-lookup miss as the primary
/// error: it begins with the `notice_not_found` code and the `:` separator
/// the error renders. The match is anchored at the refusal's start (past the
/// dispatch wrappers the dispatcher adds around an action's error), so a code
/// quoted inside another failure's text does not match.
fn is_notice_lookup_miss(message: &str) -> bool {
    let mut rest = message.trim_start();
    loop {
        if NOTICE_LOOKUP_NOT_FOUND_CODES.iter().any(|code| {
            rest.strip_prefix(code)
                .is_some_and(|tail| tail.starts_with(':'))
        }) {
            return true;
        }
        let Some(tail) = strip_dispatch_wrapper(rest) else {
            return false;
        };
        rest = tail.trim_start();
    }
}

/// True when the failure is the owner or replica no-publication-binding refusal
/// as the primary error: it begins with `workspace error: workspace '<id>' `
/// followed by the exact owner or replica sentence (past dispatch wrappers
/// only), so other `workspace error:` failures and quoted copies stay
/// unexpected.
fn is_no_publication_binding_refusal(message: &str) -> bool {
    let mut rest = message.trim_start();
    loop {
        if let Some(after_prefix) = rest.strip_prefix(NO_PUBLICATION_BINDING_PREFIX)
            && let Some((workspace_id, tail)) = after_prefix.split_once("' ")
            && is_single_token(workspace_id)
        {
            let tail = tail.trim_end();
            if tail == NO_PUBLICATION_BINDING_OWNER_SUFFIX {
                return true;
            }
            if let Some(owner) = tail
                .strip_prefix(NO_PUBLICATION_BINDING_REPLICA_MIDDLE)
                .and_then(|rest| rest.strip_suffix("')"))
                && is_single_token(owner)
            {
                return true;
            }
        }
        let Some(tail) = strip_dispatch_wrapper(rest) else {
            return false;
        };
        rest = tail.trim_start();
    }
}

/// True when `value` is non-empty and contains neither single quotes nor
/// whitespace, preventing a multi-clause message from bridging into a suffix.
fn is_single_token(value: &str) -> bool {
    !value.is_empty() && !value.chars().any(|ch| ch == '\'' || ch.is_whitespace())
}

// Audit rows retain the action and message, but not the typed refusal. Match
// known decision shapes within that action; a generic "stays in review" also
// occurs on forge and executor faults and is not sufficient evidence.
fn is_delivery_outcome(message: &str) -> bool {
    if is_completion_deadline_hold(message) {
        return true;
    }
    // The reason after an `action` refusal wrapper that leads the failure
    // text, past dispatch wrappers only (`execution failed: `,
    // `v2 job dispatch: `, `deterministic action <name> failed: `): a
    // wrapper quoted after another failure's own prefix, such as captured
    // stderr in a plugin tool's diagnostic, does not lead and never matches.
    fn anchored_refusal<'a>(message: &'a str, action: &str) -> Option<&'a str> {
        let mut rest = message.trim_start();
        loop {
            if let Some(reason) = [
                format!("deterministic action `{action}` refused: "),
                format!("deterministic action {action} refused: "),
            ]
            .iter()
            .find_map(|prefix| rest.strip_prefix(prefix.as_str()))
            {
                return Some(reason);
            }
            rest = strip_dispatch_wrapper(rest)?.trim_start();
        }
    }

    // [ORB-44686] When a handed-off PR is still a draft because required
    // sections or fields are missing, `handoff_land` (`refuse_draft`) stops
    // on purpose to send the claim to a repair round. The first round calls
    // `self.stop(true, &reason)` (`OrbitError::Execution`, wrapped as
    // `failed: execution failed: handoff_land: ...`), while a spent automatic
    // repair calls `refuse_pr(.., StopForRequeue, &reason)`
    // (`OrbitError::DeliveryRefused`, wrapped as `refused: handoff_land: ...`).
    // Anchor both past dispatch wrappers and pair each wrapper with its own
    // next-action sentence so a forge or transport error that merely quotes
    // the text stays unexpected.
    const SECTION_GAP_DRAFT_FIRST_ROUND_SUFFIX: &str = concat!(
        "; next action: return the claim for one automatic repair round. ",
        "fill the named sections or required fields, then resume pr_open to ",
        "refresh the body and mark the pr ready before a new validated handoff",
    );
    const SECTION_GAP_DRAFT_REQUEUE_SUFFIX: &str = concat!(
        "; next action: return the preserved candidate to the backlog for a ",
        "repair round. fill the named sections or required fields, then resume ",
        "pr_open to refresh the body and mark the pr ready before a new ",
        "validated handoff",
    );
    fn is_section_gap_draft_reason(reason: &str, suffix: &str) -> bool {
        const SECTIONS_PREFIX: &str = "missing required sections: ";
        const FIELDS_PREFIX: &str = "missing required fields: ";
        let reason = reason.trim_end();
        let Some(rest) = reason.strip_prefix("handoff_land: pull request #") else {
            return false;
        };
        let Some((pr_number, tail)) = rest.split_once(" is still a section-gap draft; ") else {
            return false;
        };
        if pr_number.is_empty() || !pr_number.bytes().all(|byte| byte.is_ascii_digit()) {
            return false;
        }
        let Some(summary) = tail.strip_suffix(suffix) else {
            return false;
        };
        let list = if let Some(sections) = summary.strip_prefix(SECTIONS_PREFIX) {
            if let Some((section_list, fields)) = sections.split_once("; ") {
                if section_list.trim().is_empty() {
                    return false;
                }
                let Some(field_list) = fields.strip_prefix(FIELDS_PREFIX) else {
                    return false;
                };
                field_list
            } else {
                sections
            }
        } else if let Some(fields) = summary.strip_prefix(FIELDS_PREFIX) {
            fields
        } else {
            return false;
        };
        !list.trim().is_empty()
    }
    fn anchored_handoff_land_failure(message: &str) -> Option<&str> {
        let mut rest = message.trim_start();
        while let Some(tail) = rest
            .strip_prefix("execution failed: ")
            .or_else(|| rest.strip_prefix("v2 job dispatch: "))
        {
            rest = tail.trim_start();
        }
        let failure = rest.strip_prefix("deterministic action ")?;
        let (action, tail) = failure.split_once(" failed: ")?;
        if !matches!(action, "handoff_land" | "`handoff_land`") {
            return None;
        }
        let tail = tail.trim_start();
        Some(
            tail.strip_prefix("execution failed: ")
                .map_or(tail, str::trim_start),
        )
    }
    if anchored_handoff_land_failure(message).is_some_and(|reason| {
        is_section_gap_draft_reason(reason, SECTION_GAP_DRAFT_FIRST_ROUND_SUFFIX)
    }) {
        return true;
    }

    // [ORB-39884] The review-gate wrapper must lead like the landing one
    // below: a failed check's log excerpt inside a recorded `handoff_land`
    // requeue can quote a non-verdict review refusal, and an unanchored
    // lookup would return false before the anchored requeue is considered;
    // a quoted verdict inside an unrelated failure is not primary evidence
    // either.
    if let Some(reason) = anchored_refusal(message, "review_gate_settle") {
        return ["reject", "incomplete"].iter().any(|verdict| {
            reason
                .strip_prefix(&format!("review_gate_blocked: verdict {verdict}"))
                .is_some_and(|tail| tail.is_empty() || tail.starts_with([' ', ';', '(']))
        });
    }
    // [ORB-39661] `handoff_land` refuses a pull request whose status check
    // failed and, having classified the failure as the candidate's own (or
    // the automatic repair as already spent), ends the claim so the task
    // requeues for repair. The audit row keeps this refusal text, not a
    // typed code. The outcome must follow the anchored refusal reason: a
    // forge/transport fault that merely quotes the outcome stays unexpected.
    // [ORB-39800] The refusal wrapper itself must also lead (past dispatch
    // wrappers), so a complete refusal quoted after another failure's own
    // prefix — a plugin tool replaying captured landing output — stays
    // unexpected.
    // [ORB-39801] When an owed hosted check fails before branch protection
    // refuses the merge, `handoff_land` renders `pull request #<N>: hosted
    // check '<name>' (failed|reports an unreadable state); the review owed it
    // to that check` and still routes a candidate failure through
    // `StopForRequeue`. Accept that branch only when the refusal ends with a
    // requeue outcome so non-requeue stops and quoted outcomes in log excerpts
    // keep their existing classification.
    if let Some(reason) = anchored_refusal(message, "handoff_land") {
        const CANDIDATE_OUTCOME: &str = "the owner ends the claim and returns the task to \
             the backlog, where its next run repairs this candidate";
        const REQUEUE_OUTCOME: &str = "the automatic repair is already spent, so the owner \
             ends the claim and returns the task to the backlog, where its next run repairs \
             this candidate";
        fn is_owed_hosted_check_requeue(
            reason: &str,
            candidate_outcome: &str,
            requeue_outcome: &str,
        ) -> bool {
            let reason = reason.trim_end();
            let ends_with_requeue_outcome =
                [requeue_outcome, candidate_outcome].iter().any(|outcome| {
                    reason
                        .strip_suffix(outcome)
                        .is_some_and(|prefix| prefix.ends_with("; "))
                });
            if !ends_with_requeue_outcome {
                return false;
            }
            let Some(rest) = reason.strip_prefix("handoff_land: pull request #") else {
                return false;
            };
            let Some((pr_number, tail)) = rest.split_once(": hosted check '") else {
                return false;
            };
            if pr_number.is_empty() || !pr_number.bytes().all(|byte| byte.is_ascii_digit()) {
                return false;
            }
            [
                "' failed; the review owed it to that check; ",
                "' reports an unreadable state; the review owed it to that check; ",
            ]
            .iter()
            .any(|marker| tail.contains(marker))
        }
        // [ORB-41750] A completion.hold rule stopped the owner landing
        // (`delivery_completion_held`, ORB-40893): the task stays in review
        // for a person instead of failing. The hold was first rendered as
        // `handoff_land: held for review: <hold>; the owner's landing
        // stopped before merging anything, so the candidate stays in
        // review for a person`; ORB-41828 shortened the reason to
        // `handoff_land: the owner's landing stopped before merging, held
        // for review by rule <rule>`. Accept either complete rendering
        // (past the anchored refusal only), so a suffixless held-for-review
        // mention, or a copy quoted inside another failure, stays
        // unexpected.
        fn is_completion_held(reason: &str) -> bool {
            const HELD_FOR_REVIEW_PREFIX: &str = "handoff_land: held for review: ";
            const OWNER_LANDING_HOLD_SUFFIX: &str = "; the owner's landing stopped before \
                 merging anything, so the candidate stays in review for a person";
            const SHORTENED_HELD_PREFIX: &str = concat!(
                "handoff_land: the owner's landing stopped before merging, held for review ",
                "by rule ",
            );
            let reason = reason.trim_end();
            if let Some(hold) = reason.strip_prefix(HELD_FOR_REVIEW_PREFIX) {
                return hold
                    .strip_suffix(OWNER_LANDING_HOLD_SUFFIX)
                    .is_some_and(|detail| !detail.trim().is_empty());
            }
            reason
                .strip_prefix(SHORTENED_HELD_PREFIX)
                .is_some_and(|rule| !rule.trim().is_empty())
        }
        let is_required_check = reason.starts_with("handoff_land: pull request #")
            && reason.contains("cannot be merged (status check")
            && (reason.contains(CANDIDATE_OUTCOME) || reason.contains(REQUEUE_OUTCOME));
        return is_completion_held(reason)
            || is_required_check
            || is_owed_hosted_check_requeue(reason, CANDIDATE_OUTCOME, REQUEUE_OUTCOME)
            || is_section_gap_draft_reason(reason, SECTION_GAP_DRAFT_REQUEUE_SUFFIX);
    }
    // [ORB-42892] A source repair whose retained local branch moved is an
    // operator decision: `candidate_resume` holds the run
    // (`DeliveryRefused` with `SourceRepairDecision`) and the audit row keeps
    // only this refusal text. Match the whole reason, not a prefix, so other
    // `source repair refused:` integrity or authority failures, and this text
    // with extra detail, stay unexpected.
    const RETAINED_BRANCH_MOVED_REASON: &str = "source repair refused: retained local branch moved";
    if anchored_refusal(message, "candidate_resume")
        .is_some_and(|reason| reason.trim_end() == RETAINED_BRANCH_MOVED_REASON)
    {
        return true;
    }
    // The refusal must lead, past dispatch wrappers only. A `pr_complete`
    // hold quoted after another failure's prefix, such as a plugin tool
    // error, is not this row's outcome.
    let Some(reason) = anchored_refusal(message, "pr_complete") else {
        return false;
    };
    // [ORB-33592] An admitted check repair ran recovery without repairing the
    // head, so the run holds (`delivery_repair_dispatched`). The audit row
    // keeps this refusal text, not the typed code. [ORB-34034] The hold must
    // lead the refusal: a forge-read gap whose transport cause quotes it is
    // still a forge-read gap.
    if reason.starts_with(
        "admitted check repair ran step_failure_recovery and it did not repair the head; \
         the run holds",
    ) {
        return true;
    }
    if reason.starts_with("delivery_evidence_stale:") {
        // This code also covers forge-read gaps and contradictory merge
        // states. Only a reported head that moved away from this run's
        // published candidate is an expected delivery outcome, and only
        // while the task remains in review.
        return reason.contains(" reports headrefoid '")
            && reason.contains(" but this run published '")
            && reason.contains("the task stays in review");
    }
    if !reason.contains("the task stays in review") || !reason.starts_with("pr_complete: ") {
        return false;
    }
    (reason.starts_with("pr_complete: timed out after ")
        && reason.contains(" waiting for pull request ")
        && reason.contains(" to merge"))
        || (reason.starts_with("pr_complete: pull request #")
            && (reason.contains("no authorized conflict repair is admitted")
                || reason.contains("was closed without being merged")
                || reason.contains("has no workflow run and no run of any required check")
                || reason.contains("cannot be merged (the pull request is still a draft)")))
}

/// True when a deterministic action's refusal is the completion-deadline hold.
/// [ORB-34075] Any action making a deadline-bounded read raises this refusal, so
/// the action name is read from the message rather than listed. The match is
/// anchored at the refusal's start, past every leading dispatch wrapper
/// (`execution failed: `, `v2 job dispatch: `, `deterministic action <name>
/// failed: `), so the sentence quoted inside another failure's text does not
/// match. Recovery may append the original error, or a CI retry diagnostic,
/// after the sentence; the hold stands either way. Also matches the wrapped
/// `handoff_land` `failed:` shape emitted before `CompletionBudgetExpired`
/// propagated past `stop_on`.
fn is_completion_deadline_hold(message: &str) -> bool {
    if is_handoff_land_completion_deadline_failure(message) {
        return true;
    }
    let mut rest = message.trim_start();
    loop {
        if is_completion_deadline_refusal(rest) {
            return true;
        }
        let Some(tail) = strip_dispatch_wrapper(rest) else {
            return false;
        };
        rest = tail.trim_start();
    }
}

/// True when `message` itself, with no further wrapper stripped, is the
/// completion-deadline refusal.
fn is_completion_deadline_refusal(message: &str) -> bool {
    let Some(refusal) = message.strip_prefix("deterministic action ") else {
        return false;
    };
    let Some((action, reason)) = refusal.split_once(" refused: ") else {
        return false;
    };
    let action = action.trim_matches('`');
    is_action_name(action)
        && reason
            .strip_prefix(COMPLETION_DEADLINE_REASON)
            .is_some_and(|tail| {
                tail.is_empty()
                    || tail.starts_with("; original error before recovery: ")
                    || tail.starts_with("; ci retry diagnostic: ")
            })
}

/// True when `message` is the anchored `handoff_land` `failed:` wrapper over
/// `CompletionBudgetExpired` (past leading `execution failed: ` /
/// `v2 job dispatch: ` wrappers only), with or without backticks around
/// `handoff_land`. Quoted copies after another failure's prefix or inside
/// `stderr tail:` stay unexpected.
fn is_handoff_land_completion_deadline_failure(message: &str) -> bool {
    let mut rest = message.trim_start();
    while let Some(tail) = rest
        .strip_prefix("execution failed: ")
        .or_else(|| rest.strip_prefix("v2 job dispatch: "))
    {
        rest = tail.trim_start();
    }
    let Some(failure) = rest.strip_prefix("deterministic action ") else {
        return false;
    };
    let Some((action, reason)) = failure.split_once(" failed: ") else {
        return false;
    };
    if !matches!(action, "handoff_land" | "`handoff_land`") {
        return false;
    }
    reason
        .trim_start()
        .strip_prefix("execution failed: handoff_land: execution failed: ")
        .is_some_and(|tail| tail.trim() == COMPLETION_DEADLINE_REASON)
}

/// True when the message is the deferred-footprint hold: a resumed published
/// delivery whose context locks stayed held past its wait, so the run holds
/// (`footprint_unavailable`) for a later admission instead of failing.
/// [ORB-33592] The audit row keeps the message, not the typed code, so match
/// the `footprint_unavailable:` prefix anchored at the start of the failure
/// once every leading dispatch wrapper is stripped (`execution failed: `,
/// `v2 job dispatch: `, `deterministic action <name> failed: `): a mid-text
/// quote inside another failure's text is not the hold.
fn is_footprint_unavailable_hold(message: &str) -> bool {
    let mut rest = message.trim_start();
    loop {
        if rest.starts_with("footprint_unavailable:") {
            return true;
        }
        let Some(tail) = strip_dispatch_wrapper(rest) else {
            return false;
        };
        rest = tail.trim_start();
    }
}

/// True when the `[baseline_red]` hold leads the failure: a required command
/// red on the candidate and on its pinned base alike. The marker must lead once
/// the wrappers the dispatcher adds around the validation action's error are
/// stripped (`execution failed: v2 job dispatch: deterministic action <name>
/// failed: execution failed: [baseline_red] {...}`), so a marker quoted after
/// any other text, such as a plugin's stderr, is not the hold. The shared
/// `is_baseline_red_failure` predicate matches anywhere in the text, so the
/// anchor lives here.
fn is_baseline_red_hold(message: &str) -> bool {
    let mut rest = message.trim_start();
    while !rest.starts_with(BASELINE_RED_MARKER) {
        let Some(tail) = strip_dispatch_wrapper(rest) else {
            return false;
        };
        rest = tail.trim_start();
    }
    true
}

/// True when the held source-inspection fetch timeout leads the failure: the
/// bounded full-ancestry fetch ran past its deadline before the provider
/// started, so the run holds (`source_inspection_fetch_timeout`) for a later
/// admission instead of failing. [ORB-40576] The prefix must lead once the
/// dispatch wrappers are stripped, so a copy quoted after another failure's
/// own text, such as a plugin's stderr, is not the hold.
fn is_source_inspection_fetch_timeout_hold(message: &str) -> bool {
    let mut rest = message.trim_start();
    loop {
        if rest.starts_with(SOURCE_INSPECTION_FETCH_TIMEOUT_PREFIX) {
            return true;
        }
        let Some(tail) = strip_dispatch_wrapper(rest) else {
            return false;
        };
        rest = tail.trim_start();
    }
}

/// The text after one wrapper the job dispatcher adds around an action's error,
/// or `None` when the text leads with no such wrapper.
fn strip_dispatch_wrapper(message: &str) -> Option<&str> {
    if let Some(tail) = message
        .strip_prefix("execution failed: ")
        .or_else(|| message.strip_prefix("v2 job dispatch: "))
    {
        return Some(tail);
    }
    let refusal = message.strip_prefix("deterministic action ")?;
    let (action, tail) = refusal.split_once(" failed: ")?;
    is_action_name(action.trim_matches('`')).then_some(tail)
}

/// True for a deterministic action's name: lowercase letters, digits and `_`.
fn is_action_name(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

fn is_conformance_failure_summary(message: &str) -> bool {
    let Some((counts, _)) = message.split_once(" conformance test(s) failed against Orbit ") else {
        return false;
    };
    let Some((failed, total)) = counts.split_once(" of ") else {
        return false;
    };
    !failed.is_empty()
        && !total.is_empty()
        && failed.bytes().all(|byte| byte.is_ascii_digit())
        && total.bytes().all(|byte| byte.is_ascii_digit())
}

/// [ORB-15517] A deferral, not a failure: the row a run records when it
/// stopped because its work was deferred, or any row carrying a provider's
/// typed usage-limit failure, whose provider named when to try again.
fn is_deferral(surface: &str, error_message: Option<&str>) -> bool {
    surface.trim() == RUN_DEFERRED_SURFACE
        || error_message.is_some_and(|message| message.contains(PROVIDER_LIMIT_MARKER))
}

/// True for a failure-only diagnostic surface. Callers use the same predicate
/// when excluding named rows from callable-tool rate rankings.
pub fn is_failure_only_diagnostic_surface(name: &str) -> bool {
    let name = name.trim();
    FAILURE_ONLY_DIAGNOSTIC_SURFACES.contains(&name)
}

/// True when the row names a real tool. Direct CLI and legacy job-run
/// lifecycle rows have empty/`NULL` tool names; neither is a tool called
/// `unknown`.
pub fn has_tool_identity(event: &AuditEvent) -> bool {
    event
        .tool_name
        .as_deref()
        .is_some_and(|name| !name.trim().is_empty())
}

/// The reporting surface of an audit row: its tool name when it has one,
/// otherwise its `command`/`subcommand` pair. Never empty.
pub(super) fn surface_of(event: &AuditEvent) -> String {
    if let Some(tool) = event.tool_name.as_deref().filter(|name| !name.is_empty()) {
        return tool.to_string();
    }
    match event.subcommand.as_deref().filter(|sub| !sub.is_empty()) {
        Some(sub) if !event.command.is_empty() => format!("{} {sub}", event.command),
        Some(sub) => sub.to_string(),
        None if !event.command.is_empty() => event.command.clone(),
        None => "unknown".to_string(),
    }
}
