//! The shipped feasibility rules an assessment must cover before reuse.

use orbit_common::security::release::sha256_hex;
use orbit_types::task::Task;
use orbit_types::tool::is_claimed_owner_tool;
use serde_json::{Value, json};
use std::sync::LazyLock;

use crate::app::task::validation_tool::{blank_quoted_regions, sentences};

pub(in crate::app::task::pilot) const FEASIBILITY_RULES: &str = "pilot_feasibility_rules";

/// Version of the deterministic feasibility classifiers in this module.
///
/// Bump this whenever a Rust-only classifier change alters whether an
/// unchanged task is held or cleared while `task_pilot.yaml` stays identical.
/// Version `"1"` was the pre-versioned prompt-only digest; `"2"` covers the
/// `claimed_decision_route` classifier fixes in `unrouted_decision_raise_action`;
/// `"3"` restores coordinated prose raises, negated verb checks on family-action
/// invocations, and direct-object tool cues; `"4"` clears opening an existing
/// decision and negated read verbs beside a non-raise decision tool; `"5"`
/// preserves identifiers and recognizes additional open decision noun phrases;
/// `"6"` clears descriptive task-pair symptoms where `decision` modifies a
/// task/pair object instead of naming the raised decision.
pub(in crate::app::task::pilot) const FEASIBILITY_CLASSIFIER_VERSION: &str = "6";

pub(in crate::app::task::pilot) const SANDBOXED_GIT_METADATA: &str = "sandboxed_git_metadata";

pub(in crate::app::task::pilot) const CLAIMED_DECISION_ROUTE: &str = "claimed_decision_route";

const DECISION_RAISE_TOOL: &str = "orbit.decision.raise";

const DECISION_RAISE_TOOL_MENTIONS: [&str; 3] = [
    "orbit.decision.raise",
    "orbit.decision:raise",
    "orbit.decision",
];

const NON_RAISE_DECISION_TOOLS: [&str; 10] = [
    "orbit.decision.submit",
    "orbit.decision.answer",
    "orbit.decision.digest",
    "orbit.decision.list",
    "orbit.decision.show",
    "orbit.decision:submit",
    "orbit.decision:answer",
    "orbit.decision:digest",
    "orbit.decision:list",
    "orbit.decision:show",
];

const NON_RAISE_DECISION_ACTIONS: [&str; 5] = ["submit", "answer", "digest", "list", "show"];

const CUE_DETERMINERS: &[&str] = &[
    "a", "an", "the", "this", "that", "these", "those", "its", "our", "your", "their", "existing",
    "new", "same",
];

const CUE_CLAUSE_BREAKERS: &[&str] = &[
    "that", "which", "who", "whose", "when", "where", "while", "whereas", "although", "because",
    "since", "before", "after", "until", "unless", "and", "or", "but", "then",
];

const ROUTE_PREPOSITIONS: &[&str] = &["with", "via", "through", "to", "by", "using"];

const INVOCATION_OBJECT_NOUNS: &[&str] = &[
    "tool",
    "action",
    "operation",
    "op",
    "command",
    "cmd",
    "method",
    "endpoint",
    "rpc",
    "api",
];

const TOOL_RAISE_CUES: &[&str] = &[
    "ask",
    "asks",
    "raise",
    "raises",
    "raising",
    "open",
    "opens",
    "opening",
    "request",
    "requests",
    "requesting",
    "file",
    "files",
    "filing",
    "escalate",
    "escalates",
    "escalating",
    "delegate",
    "delegates",
    "delegating",
    "use",
    "uses",
    "using",
    "call",
    "calls",
    "calling",
    "invoke",
    "invokes",
    "invoking",
    "run",
    "runs",
    "running",
    "send",
    "sends",
    "sending",
    "create",
    "creates",
    "creating",
];

const PROSE_RAISE_VERBS: &[&str] = &[
    "raise",
    "raises",
    "raising",
    "open",
    "opens",
    "opening",
    "request",
    "requests",
    "requesting",
    "file",
    "files",
    "filing",
    "escalate",
    "escalates",
    "escalating",
    "create",
    "creates",
    "creating",
];

/// Read verbs whose negation carries across `or`, like a negated raise cue.
/// `list` and `show` are left out: they are also tokens of the tool names.
const DECISION_READ_VERBS: &[&str] = &[
    "check",
    "checks",
    "checking",
    "consult",
    "consults",
    "consulting",
    "inspect",
    "inspects",
    "inspecting",
    "query",
    "queries",
    "querying",
    "read",
    "reads",
    "reading",
    "search",
    "searches",
    "searching",
    "view",
    "views",
    "viewing",
];

const DECISION_DENIAL_OR_PAST_PHRASES: &[&str] = &[
    "could not",
    "cannot",
    "can't",
    "unable to",
    "failed",
    "failure",
    "refused",
    "refuses",
    "denied",
    "denies",
    "denial",
    "unavailable",
    "not granted",
    "not in the allowlist",
    "not reachable",
    "unreachable",
    "without an owner route",
    "no claimed-owner",
    "previously",
    "earlier",
];

const DECISION_NEGATION_TOKENS: &[&str] = &["no", "not", "never", "without"];

const DECISION_RESOLVED_PHRASES: &[&str] = &[
    "already resolved",
    "already decided",
    "already answered",
    "already raised",
    "already opened",
    "already open",
    "has been resolved",
    "has been decided",
    "has been answered",
    "has been raised",
    "was resolved",
    "was decided",
    "was answered",
    "was raised",
    "is resolved",
    "is decided",
    "is answered",
    "no decision needed",
    "no decision is needed",
    "no decision required",
    "no decision is required",
    "no decision raise is required",
    "no decision raise is needed",
    "link the open decision",
    "link the resolved decision",
];

const DECISION_TASK_OBJECT_NOUNS: &[&str] = &["task", "tasks", "pair", "pairs"];

const DECISION_META_AFTER_NOUNS: &[&str] = &[
    "flow", "flows", "path", "paths", "route", "routes", "record", "records", "history", "doc",
    "docs", "fixture", "fixtures", "test", "tests", "warning", "warnings", "hold", "holds",
    "finding", "findings", "message", "messages", "text", "rule", "rules", "policy", "policies",
    "sign-off", "signoff",
];

const DECISION_SUBJECT_PHRASES: &[&str] = &[
    "docs describe",
    "doc describes",
    "documentation describes",
    "design doc",
    "help text",
    "tool description",
    "test verifies",
    "tests verify",
    "test checks",
    "tests check",
    "fixture checks",
    "golden output",
    "singles out",
];

/// This follows the installed binary's pilot rules, independently of the
/// source revision the pilot is inspecting.
pub(crate) fn feasibility_rules_digest() -> &'static str {
    static DIGEST: LazyLock<String> = LazyLock::new(|| {
        let activity = include_str!("../../../../assets/activities/task_pilot.yaml");
        instruction_digest(activity).unwrap_or_default()
    });
    &DIGEST
}

/// Hash the marked prompt rules and deterministic classifier version from
/// the embedded YAML or a loaded activity's scalar.
pub(super) fn instruction_digest(instruction: &str) -> Option<String> {
    let (_, after_begin) = instruction.split_once("<!-- pilot-feasibility-rules:begin -->")?;
    let (rules, _) = after_begin.split_once("<!-- pilot-feasibility-rules:end -->")?;
    let normalized = rules
        .lines()
        .map(str::trim_start)
        .collect::<Vec<_>>()
        .join("\n");
    let rules = normalized.trim();
    if rules.is_empty() {
        return None;
    }
    let mut material = Vec::with_capacity(FEASIBILITY_CLASSIFIER_VERSION.len() + 1 + rules.len());
    material.extend_from_slice(FEASIBILITY_CLASSIFIER_VERSION.as_bytes());
    material.push(0);
    material.extend_from_slice(rules.as_bytes());
    Some(sha256_hex(&material))
}

pub(in crate::app::task::pilot) fn feasibility_rules_current(record: &Value) -> bool {
    let current = feasibility_rules_digest();
    !current.is_empty() && record[FEASIBILITY_RULES].as_str() == Some(current)
}

/// An implementation instruction that requires an unavailable Git write.
pub(in crate::app::task::pilot) fn sandboxed_git_metadata_warning(
    assessment: &Value,
) -> Option<&str> {
    assessment["utility_warnings"]
        .as_array()?
        .iter()
        .find(|finding| finding["hold"] == SANDBOXED_GIT_METADATA)
        .and_then(super::promotion::warning_text)
}

/// A task requirement or conditional delegation to raise an owner decision
/// without a claimed-owner write route.
pub(in crate::app::task::pilot) fn claimed_decision_route_warning(
    assessment: &Value,
) -> Option<&str> {
    assessment["utility_warnings"]
        .as_array()?
        .iter()
        .find(|finding| finding["hold"] == CLAIMED_DECISION_ROUTE)
        .and_then(super::promotion::warning_text)
}

/// Attach a holding `claimed_decision_route` finding when the task's
/// description or acceptance criteria require or conditionally delegate raising
/// an owner decision and `orbit.decision.raise` has no claimed-owner write route.
///
/// An existing finding with the same marker is preserved; an advisory or
/// unmarked warning that already names `orbit.decision` is stamped so it holds
/// instead of being duplicated. Bump [`FEASIBILITY_CLASSIFIER_VERSION`] when
/// changing detection behavior so previously current receipts are reassessed.
pub(in crate::app::task::pilot) fn attach_claimed_decision_route_warnings(
    assessment: &mut Value,
    task: &Task,
) {
    if is_claimed_owner_tool(DECISION_RAISE_TOOL) {
        return;
    }
    let Some(action) = unrouted_decision_raise_action(task) else {
        return;
    };
    let Some(object) = assessment.as_object_mut() else {
        return;
    };
    if !object.get("utility_warnings").is_some_and(Value::is_array) {
        object.insert("utility_warnings".to_string(), json!([]));
    }
    let Some(warnings) = object
        .get_mut("utility_warnings")
        .and_then(Value::as_array_mut)
    else {
        return;
    };
    let canonical = json!({
        "text": format!(
            "Claimed-leaf decision routing gap: this task requires or conditionally delegates \
             raising an owner decision via `{action}`, which has no claimed-owner write route \
             (claimed coordination writes without an owner route are refused, and `{DECISION_RAISE_TOOL}` \
             is outside the closed claimed-owner bridge). Provide an authorized owner handoff or \
             rewrite the task to split the owner decision action from portable implementation. \
             Do not broaden grants or treat the decision as already made."
        ),
        "holds_promotion": true,
        "hold": CLAIMED_DECISION_ROUTE,
    });
    if let Some(existing) = warnings
        .iter_mut()
        .find(|finding| finding["hold"] == CLAIMED_DECISION_ROUTE)
    {
        stamp_decision_route_finding(existing, &canonical);
        return;
    }
    if let Some(existing) = warnings.iter_mut().find(|finding| {
        super::promotion::warning_text(finding).is_some_and(|text| {
            let lower = text.to_ascii_lowercase();
            lower.contains("orbit.decision") && !lower.contains("orbit.decision.submit")
        })
    }) {
        stamp_decision_route_finding(existing, &canonical);
        return;
    }
    warnings.push(canonical);
}

fn stamp_decision_route_finding(existing: &mut Value, canonical: &Value) {
    if let Some(object) = existing.as_object_mut() {
        object.insert("holds_promotion".to_string(), json!(true));
        object.insert("hold".to_string(), json!(CLAIMED_DECISION_ROUTE));
        let missing_text = object
            .get("text")
            .and_then(Value::as_str)
            .is_none_or(|text| text.trim().is_empty());
        if missing_text && let Some(text) = canonical.get("text") {
            object.insert("text".to_string(), text.clone());
        }
    } else {
        *existing = canonical.clone();
    }
}

fn unrouted_decision_raise_action(task: &Task) -> Option<&'static str> {
    let description = blank_quoted_regions(&task.description);
    for sentence in sentences(&description) {
        if let Some(action) = sentence_delegates_decision_raise(sentence) {
            return Some(action);
        }
    }
    let criteria = task.acceptance_criteria.join("\n");
    let blanked_criteria = blank_quoted_regions(&criteria);
    for sentence in sentences(&blanked_criteria) {
        if let Some(action) = sentence_delegates_decision_raise(sentence) {
            return Some(action);
        }
    }
    None
}

fn sentence_delegates_decision_raise(sentence: &str) -> Option<&'static str> {
    let lower = sentence.to_ascii_lowercase().replace('\u{2019}', "'");
    if DECISION_SUBJECT_PHRASES
        .iter()
        .any(|phrase| lower.contains(phrase))
    {
        return None;
    }
    for clause in lower.split(',') {
        let trimmed = clause.trim();
        if trimmed.is_empty()
            || is_denial_or_past_clause(trimmed)
            || has_affirmed_resolution(trimmed)
        {
            continue;
        }
        if let Some(tool) = clause_delegates_decision_tool(trimmed) {
            return Some(tool);
        }
        if clause_delegates_prose_in_clause(trimmed) {
            return Some(DECISION_RAISE_TOOL);
        }
    }
    // Check full sentence for conditional tool delegation split across a comma,
    // e.g. "If the owner should decide, ask with `orbit.decision`."
    if !is_denial_or_past_clause(&lower) && !has_affirmed_resolution(&lower) {
        if let Some(tool) = clause_delegates_decision_tool(&lower) {
            return Some(tool);
        }
        if clause_delegates_prose_in_clause(&lower) {
            return Some(DECISION_RAISE_TOOL);
        }
    }
    None
}

fn clause_delegates_prose_in_clause(clause: &str) -> bool {
    if !has_non_raise_decision_tool(clause) {
        return clause_delegates_prose_decision_raise(clause, false);
    }
    let mut prev_negated = false;
    for (coord, sub) in split_coordinated_subclauses(clause) {
        let sub_negated = clause_negates_invocation(&normalized_words(sub));
        let negated_by_or = coord == Some("or") && prev_negated;
        if !negated_by_or
            && !is_denial_or_past_clause(sub)
            && !has_affirmed_resolution(sub)
            && !has_non_raise_decision_tool(sub)
            && clause_delegates_prose_decision_raise(sub, true)
        {
            return true;
        }
        prev_negated = sub_negated || (coord == Some("or") && prev_negated);
    }
    false
}

fn split_coordinated_subclauses(clause: &str) -> Vec<(Option<&str>, &str)> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut prev_coord: Option<&str> = None;
    let mut chars = clause.char_indices().peekable();
    while let Some((idx, ch)) = chars.next() {
        if ch.is_whitespace() {
            continue;
        }
        let word_start = idx;
        let mut word_end = idx + ch.len_utf8();
        while let Some(&(next_idx, next_ch)) = chars.peek() {
            if next_ch.is_whitespace() {
                break;
            }
            word_end = next_idx + next_ch.len_utf8();
            chars.next();
        }
        let token = &clause[word_start..word_end];
        if matches!(token, "and" | "or" | "but" | "then") {
            let before = clause[start..word_start].trim();
            if !before.is_empty() {
                parts.push((prev_coord, before));
            }
            prev_coord = Some(token);
            start = word_end;
        }
    }
    let tail = clause[start..].trim();
    if !tail.is_empty() {
        parts.push((prev_coord, tail));
    }
    parts
}

fn clause_negates_invocation(words: &[String]) -> bool {
    if words
        .first()
        .is_some_and(|w| matches!(w.as_str(), "not" | "never" | "without"))
    {
        return true;
    }
    words.iter().enumerate().any(|(idx, word)| {
        let word = word.as_str();
        (TOOL_RAISE_CUES.contains(&word)
            || PROSE_RAISE_VERBS.contains(&word)
            || DECISION_READ_VERBS.contains(&word))
            && is_negated_before(words, idx)
    })
}

fn has_non_raise_decision_tool(text: &str) -> bool {
    NON_RAISE_DECISION_TOOLS
        .iter()
        .any(|tool| names_decision_tool(text, tool))
}

fn names_decision_tool(text: &str, tool: &str) -> bool {
    !decision_tool_mentions(text, tool).is_empty()
}

/// Byte spans of exact decision tool mentions in `text`.
///
/// Unlike `validation_tool::names_tool`, this treats `:<action>` as part of
/// the tool name so bare `orbit.decision` does not match inside colon-qualified
/// actions such as `orbit.decision:list` or `orbit.decision:raise`, while still
/// matching prose like `orbit.decision: list`.
fn decision_tool_mentions(text: &str, tool: &str) -> Vec<(usize, usize)> {
    text.match_indices(tool)
        .filter_map(|(index, _)| {
            let end = index + tool.len();
            let before_ok = !text[..index]
                .chars()
                .next_back()
                .is_some_and(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.'));
            let mut after = text[end..].chars();
            let after_ok = match after.next() {
                Some(ch) if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.') => false,
                Some(':') => !after
                    .next()
                    .is_some_and(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-')),
                _ => true,
            };
            (before_ok && after_ok).then_some((index, end))
        })
        .collect()
}

fn is_denial_or_past_clause(clause: &str) -> bool {
    DECISION_DENIAL_OR_PAST_PHRASES
        .iter()
        .any(|phrase| clause.contains(phrase))
}

fn has_affirmed_resolution(clause: &str) -> bool {
    DECISION_RESOLVED_PHRASES.iter().any(|phrase| {
        clause.match_indices(phrase).any(|(index, _)| {
            let prefix = clause[..index].trim_end();
            !prefix.split_whitespace().rev().take(3).any(|word| {
                matches!(
                    word.trim_matches(|c: char| !c.is_alphanumeric()),
                    "not" | "never" | "unless" | "until"
                )
            })
        })
    })
}

fn clause_delegates_decision_tool(clause: &str) -> Option<&'static str> {
    let clause_read_only = is_read_only_decision_action(clause);
    for tool in DECISION_RAISE_TOOL_MENTIONS {
        if tool == "orbit.decision" && clause_read_only {
            continue;
        }
        for (start, end) in decision_tool_mentions(clause, tool) {
            let before_words = normalized_words(&clause[..start]);
            let after_words = normalized_words(&clause[end..]);
            if tool == "orbit.decision" && is_non_raise_action_after(&after_words) {
                continue;
            }
            if mention_delegates_decision_tool(&before_words, &after_words) {
                return Some(tool);
            }
        }
    }
    None
}

fn is_non_raise_action_after(after_words: &[String]) -> bool {
    after_words.len() >= 2
        && after_words[0] == "action"
        && NON_RAISE_DECISION_ACTIONS.contains(&after_words[1].as_str())
}

fn mention_delegates_decision_tool(before_words: &[String], after_words: &[String]) -> bool {
    if let Some(action_idx) = after_words
        .windows(2)
        .enumerate()
        .take(3)
        .find(|(_, pair)| pair[0] == "action" && pair[1] == "raise")
        .map(|(idx, _)| idx)
    {
        if is_negated_before(before_words, before_words.len())
            || is_negated_before(after_words, action_idx)
        {
            return false;
        }
        return governing_cue_index(before_words)
            .is_none_or(|cue_idx| !is_negated_before(before_words, cue_idx));
    }
    let Some(cue_idx) = governing_cue_index(before_words) else {
        return false;
    };
    !is_negated_before(before_words, cue_idx)
}

fn governing_cue_index(before_words: &[String]) -> Option<usize> {
    let len = before_words.len();
    if before_words
        .last()
        .is_some_and(|word| DECISION_NEGATION_TOKENS.contains(&word.as_str()))
    {
        return None;
    }
    let has_route_prep = has_route_preposition_before(before_words);
    let mut coordinated_tool = false;
    for idx in (len.saturating_sub(6)..len).rev() {
        let word = before_words[idx].as_str();
        let distance = len - idx;
        if CUE_CLAUSE_BREAKERS.contains(&word) {
            if matches!(word, "and" | "or")
                && before_words[idx.saturating_sub(3)..idx]
                    .iter()
                    .any(|prev| prev == "decision")
            {
                coordinated_tool = true;
                continue;
            }
            break;
        }
        if !TOOL_RAISE_CUES.contains(&word)
            || is_open_adjective(before_words, idx)
            || is_preceded_by_determiner(before_words, idx)
        {
            continue;
        }
        let governs = match distance {
            1 => true,
            2 => {
                let between = before_words[idx + 1].as_str();
                ROUTE_PREPOSITIONS.contains(&between)
                    || matches!(between, "a" | "an" | "the" | "it" | "this")
                    || INVOCATION_OBJECT_NOUNS.contains(&between)
            }
            _ => {
                has_route_prep
                    || coordinated_tool
                    || is_direct_tool_object(&before_words[idx + 1..])
            }
        };
        if governs {
            return Some(idx);
        }
    }
    None
}

fn is_direct_tool_object(between: &[String]) -> bool {
    let Some((head, modifiers)) = between.split_last() else {
        return false;
    };
    if !INVOCATION_OBJECT_NOUNS.contains(&head.as_str()) {
        return false;
    }
    match modifiers {
        [] => true,
        [first] => !DECISION_NEGATION_TOKENS.contains(&first.as_str()),
        [det, modifier] => {
            (CUE_DETERMINERS.contains(&det.as_str()) || ROUTE_PREPOSITIONS.contains(&det.as_str()))
                && !DECISION_NEGATION_TOKENS.contains(&modifier.as_str())
        }
        _ => false,
    }
}

fn has_route_preposition_before(before_words: &[String]) -> bool {
    let mut tail = before_words;
    if tail
        .last()
        .is_some_and(|word| INVOCATION_OBJECT_NOUNS.contains(&word.as_str()))
    {
        tail = &tail[..tail.len() - 1];
    }
    let Some(last) = tail.last().map(String::as_str) else {
        return false;
    };
    if ROUTE_PREPOSITIONS.contains(&last) {
        return true;
    }
    matches!(last, "a" | "an" | "the")
        && tail
            .len()
            .checked_sub(2)
            .and_then(|idx| tail.get(idx))
            .is_some_and(|prev| ROUTE_PREPOSITIONS.contains(&prev.as_str()))
}

fn is_preceded_by_determiner(words: &[String], index: usize) -> bool {
    index
        .checked_sub(1)
        .and_then(|prev| words.get(prev))
        .is_some_and(|prev| CUE_DETERMINERS.contains(&prev.as_str()))
}

fn is_read_only_decision_action(clause: &str) -> bool {
    let words = normalized_words(clause);
    let has_read_action = words
        .windows(2)
        .any(|pair| pair[0] == "action" && matches!(pair[1].as_str(), "list" | "show"));
    let has_raise_action = words
        .windows(2)
        .any(|pair| pair[0] == "action" && pair[1] == "raise")
        || words
            .iter()
            .any(|word| matches!(word.as_str(), "raise" | "ask" | "request" | "open"));
    has_read_action && !has_raise_action
}

/// `beside_decision_read` marks a subclause coordinated with a non-raise
/// decision tool, where opening an existing decision reads it.
fn clause_delegates_prose_decision_raise(clause: &str, beside_decision_read: bool) -> bool {
    let words = normalized_words(clause);
    for (idx, word) in words.iter().enumerate() {
        if !PROSE_RAISE_VERBS.contains(&word.as_str())
            || is_negated_before(&words, idx)
            || is_open_adjective(&words, idx)
            || is_preceded_by_determiner(&words, idx)
        {
            continue;
        }
        let rest = &words[idx + 1..words.len().min(idx + 7)];
        let Some(decision_off) = rest.iter().position(|token| token == "decision") else {
            continue;
        };
        let decision_idx = idx + 1 + decision_off;
        if decision_idx
            .checked_sub(1)
            .and_then(|prev| words.get(prev))
            .is_some_and(|prev| prev == "orbit")
        {
            continue;
        }
        if let Some(after) = words.get(decision_idx + 1)
            && DECISION_META_AFTER_NOUNS.contains(&after.as_str())
        {
            continue;
        }
        // `decision` here modifies a task/pair head (`duplicate
        // decision/amend task pairs` filed via `task.add`), so the raised
        // object is the task pair, not a decision. A preposition before the
        // task noun (`raise a decision for the task`) keeps `decision` as
        // the raised object.
        let decision_window_end = words.len().min(decision_idx + 4);
        let modifies_task_pair = (decision_idx + 1..decision_window_end).any(|idx| {
            DECISION_TASK_OBJECT_NOUNS.contains(&words[idx].as_str())
                && !words[decision_idx + 1..idx].iter().any(|token| {
                    ROUTE_PREPOSITIONS.contains(&token.as_str())
                        || matches!(token.as_str(), "for" | "if" | "when" | "while")
                })
        });
        if modifies_task_pair {
            continue;
        }
        if rest[..decision_off]
            .iter()
            .any(|token| matches!(token.as_str(), "no" | "not" | "never"))
        {
            continue;
        }
        if beside_decision_read
            && matches!(word.as_str(), "open" | "opens" | "opening")
            && rest[..decision_off].iter().any(|token| token == "existing")
        {
            continue;
        }
        // Require a request/owner framing or direct object (`raise a decision`,
        // `request an owner decision`, `open a decision request`).
        let direct_or_owner = decision_off <= 3
            || rest[..decision_off]
                .iter()
                .any(|token| matches!(token.as_str(), "owner" | "operator"));
        if direct_or_owner {
            return true;
        }
    }
    false
}

fn is_open_adjective(words: &[String], index: usize) -> bool {
    if words[index] != "open" {
        return false;
    }
    // A coordinated noun phrase such as "hold or open decision request" is
    // distinct from the verb in "check or open a decision request".
    if index >= 2
        && words[index - 1] == "or"
        && words.get(index + 1).is_some_and(|word| word == "decision")
        && words.get(index + 2).is_some_and(|word| word == "request")
        && !TOOL_RAISE_CUES.contains(&words[index - 2].as_str())
        && !DECISION_READ_VERBS.contains(&words[index - 2].as_str())
    {
        return true;
    }
    index
        .checked_sub(1)
        .and_then(|prev| words.get(prev))
        .is_some_and(|prev| {
            matches!(
                prev.as_str(),
                "a" | "an"
                    | "the"
                    | "this"
                    | "that"
                    | "any"
                    | "other"
                    | "each"
                    | "every"
                    | "existing"
                    | "linked"
                    | "link"
                    | "links"
                    | "linking"
                    | "see"
                    | "view"
                    | "read"
                    | "check"
            )
        })
}

fn is_negated_before(words: &[String], index: usize) -> bool {
    words[index.saturating_sub(3)..index]
        .iter()
        .any(|word| DECISION_NEGATION_TOKENS.contains(&word.as_str()))
}

fn normalized_words(text: &str) -> Vec<String> {
    text.replace("n't", " not")
        .split(|ch: char| !ch.is_alphanumeric() && ch != '_' && ch != '-' && ch != '\'')
        .filter(|word| !word.is_empty())
        .map(|word| word.trim_matches('\'').to_string())
        .filter(|word| !word.is_empty())
        .collect()
}
