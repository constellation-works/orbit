//! Owner sign-off detection and the warnings an operator-reserved finding drops.

use orbit_types::task::Task;
use serde_json::Value;
use std::collections::BTreeSet;

use super::lane::{ARTIFACT_ATTACHMENT_TOOL, ImplementationLane, operator_reserved_finding};
use super::prose::{ClauseToken, normalize_prose, prose_clause_tokens};
use crate::app::task::pilot::VALIDATION_TOOL_WARNINGS;
use crate::app::task::pilot::admission::invoked_operator_requirements;
use crate::app::task::pilot::promotion::warning_text;
use crate::app::task::validation_tool::names_tool;

/// Wording that asks for a sign-off or approval only a person can give.
const SIGN_OFF_TERMS: &[&str] = &[
    "sign-off",
    "sign off",
    "signs off",
    "signoff",
    "signed off",
    "signed-off",
    "approval",
];

/// Authority words that, with a [`SIGN_OFF_TERMS`] entry, name an owner or
/// operator as the one who must give the sign-off.
const SIGN_OFF_AUTHORITIES: &[&str] = &["owner", "operator"];

const SIGN_OFF_NEGATIONS: &[&str] = &["no", "not", "never", "without", "neither", "nor"];

const CLAUSE_SCOPE_BREAKS: &[&str] =
    &["until", "unless", "before", "after", "when", "while", "but"];

const SIGN_OFF_META_NOUNS: &[&str] = &[
    "warning", "warnings", "finding", "findings", "hold", "holds", "route", "routes", "flow",
    "flows", "path", "paths", "step", "steps", "message", "messages", "text", "wording", "rule",
    "rules", "policy", "policies",
];

const DOC_OR_TEST_SUBJECTS: &[&str] = &[
    "doc",
    "docs",
    "documentation",
    "guide",
    "runbook",
    "manual",
    "readme",
    "reference",
    "changelog",
    "comment",
    "summary",
    "description",
    "test",
    "tests",
    "fixture",
    "fixtures",
    "spec",
    "criterion",
    "criteria",
    "pilot",
    "repilot",
    "warning",
    "warnings",
];

const SIGN_OFF_BEFORE_CUES: &[&str] = &[
    "record",
    "records",
    "recording",
    "obtain",
    "obtains",
    "obtaining",
    "submit",
    "submits",
    "submitting",
    "require",
    "requires",
    "requiring",
    "need",
    "needs",
    "needing",
    "await",
    "awaits",
    "awaiting",
    "wait",
    "waits",
    "waiting",
    "request",
    "requests",
    "requesting",
    "get",
    "gets",
    "getting",
    "secure",
    "secures",
    "securing",
    "collect",
    "collects",
    "collecting",
    "ensure",
    "ensures",
    "ensuring",
    "attach",
    "attaches",
    "attaching",
    "include",
    "includes",
    "including",
    "grant",
    "grants",
    "give",
    "gives",
    "provide",
    "provides",
];

const SIGN_OFF_PASSIVE_AUXILIARIES: &[&str] = &[
    "is", "are", "be", "been", "must", "shall", "should", "need", "needs", "has", "have",
];

const SIGN_OFF_AFTER_PARTICIPLES: &[&str] = &[
    "required",
    "needed",
    "recorded",
    "obtained",
    "submitted",
    "granted",
    "given",
    "provided",
    "awaited",
    "mandatory",
    "attached",
    "included",
];

/// Whether `sentence` requires an owner or operator sign-off to be recorded or
/// obtained. Each [`SIGN_OFF_TERMS`] match must be unnegated, bound to a nearby
/// [`SIGN_OFF_AUTHORITIES`] word, outside doc/test/meta reporting clauses, and
/// governed by a requirement or active sign-off cue — so a rewritten criterion
/// or a mention of an operator's past approval stays unflagged.
pub(super) fn requires_owner_sign_off(sentence: &str) -> bool {
    let tokens = prose_clause_tokens(sentence);
    let terms: Vec<Vec<String>> = SIGN_OFF_TERMS
        .iter()
        .map(|term| {
            normalize_prose(term)
                .split_whitespace()
                .map(str::to_string)
                .collect()
        })
        .collect();
    (0..tokens.len()).any(|start| {
        terms.iter().any(|term| {
            let end = start + term.len();
            !term.is_empty()
                && end <= tokens.len()
                && tokens[start..end].iter().enumerate().all(|(offset, tok)| {
                    tok.clause == tokens[start].clause && tok.word == term[offset]
                })
                && sign_off_match_requires_operator(&tokens, start, end, term)
        })
    })
}

fn sign_off_match_requires_operator(
    tokens: &[ClauseToken],
    start: usize,
    end: usize,
    term: &[String],
) -> bool {
    let clause = tokens[start].clause;
    let clause_start = tokens[..start]
        .iter()
        .rposition(|token| token.clause != clause)
        .map_or(0, |index| index + 1);
    let clause_end = tokens[end..]
        .iter()
        .position(|token| token.clause != clause)
        .map_or(tokens.len(), |off| end + off);
    let words: Vec<&str> = term.iter().map(String::as_str).collect();
    let is_active_verb = words == ["signs", "off"];
    let is_participle = words == ["signed", "off"];
    if !is_active_verb
        && !is_participle
        && end < clause_end
        && SIGN_OFF_META_NOUNS.contains(&tokens[end].word.as_str())
    {
        return false;
    }
    // Ignore doc, test, or meta-criterion `that`/`how`/`whether` reporting clauses.
    let in_doc_or_test_report = tokens[..start].iter().enumerate().any(|(idx, tok)| {
        matches!(tok.word.as_str(), "that" | "how" | "whether")
            && tokens[..idx]
                .iter()
                .rev()
                .take_while(|prev| prev.clause == tok.clause)
                .any(|prev| DOC_OR_TEST_SUBJECTS.contains(&prev.word.as_str()))
    });
    if in_doc_or_test_report {
        return false;
    }
    let window_start = clause_start.max(start.saturating_sub(5));
    let neg_start = tokens[window_start..start]
        .iter()
        .rposition(|token| CLAUSE_SCOPE_BREAKS.contains(&token.word.as_str()))
        .map_or(window_start, |off| window_start + off + 1);
    if tokens[neg_start..start]
        .iter()
        .any(|token| SIGN_OFF_NEGATIONS.contains(&token.word.as_str()))
    {
        return false;
    }
    let has_auth = |slice: &[ClauseToken]| {
        slice
            .iter()
            .any(|token| SIGN_OFF_AUTHORITIES.contains(&token.word.as_str()))
    };
    let authority_before = has_auth(&tokens[window_start..start])
        || (start == clause_start
            && start > 0
            && SIGN_OFF_AUTHORITIES.contains(&tokens[start - 1].word.as_str()));
    let authority_after = has_auth(&tokens[end..clause_end.min(end + 4)]);
    if !(authority_before || authority_after) {
        return false;
    }
    if is_active_verb {
        return authority_before
            && !tokens[clause_start..start]
                .iter()
                .any(|token| matches!(token.word.as_str(), "when" | "if" | "once" | "after"));
    }
    let before_start = clause_start.max(start.saturating_sub(6));
    let before = &tokens[before_start..start];
    let after = &tokens[end..clause_end.min(end + 6)];
    if is_participle {
        return participle_requires_sign_off(before, after);
    }
    if words == ["sign", "off"] && infinitive_sign_off_cued(tokens, clause_start, start, before) {
        return true;
    }
    before_cue_requires_sign_off(tokens, clause_start, before_start, before)
        || after_cue_requires_sign_off(after)
}

fn participle_requires_sign_off(before: &[ClauseToken], after: &[ClauseToken]) -> bool {
    let modal_or_mandate = before.iter().enumerate().any(|(idx, token)| {
        matches!(
            token.word.as_str(),
            "must"
                | "shall"
                | "should"
                | "need"
                | "needs"
                | "require"
                | "requires"
                | "ensure"
                | "ensures"
                | "get"
                | "gets"
        ) && !negated_in_slice(&before[..idx])
    });
    if modal_or_mandate {
        return true;
    }
    let present_be = before
        .iter()
        .any(|token| matches!(token.word.as_str(), "is" | "are" | "be" | "been"))
        && !before
            .iter()
            .any(|token| matches!(token.word.as_str(), "was" | "were"));
    present_be
        && after
            .iter()
            .any(|token| matches!(token.word.as_str(), "before" | "until"))
}

fn infinitive_sign_off_cued(
    tokens: &[ClauseToken],
    clause_start: usize,
    start: usize,
    before: &[ClauseToken],
) -> bool {
    let modal = before.iter().enumerate().any(|(idx, token)| {
        matches!(token.word.as_str(), "must" | "shall" | "should")
            && !negated_in_slice(&before[..idx])
    });
    modal
        || (before.last().is_some_and(|token| token.word == "to")
            && tokens[clause_start..start].iter().any(|token| {
                matches!(
                    token.word.as_str(),
                    "need"
                        | "needs"
                        | "has"
                        | "have"
                        | "require"
                        | "requires"
                        | "ask"
                        | "asks"
                        | "wait"
                        | "waits"
                        | "for"
                )
            }))
}

fn before_cue_requires_sign_off(
    tokens: &[ClauseToken],
    clause_start: usize,
    before_start: usize,
    before: &[ClauseToken],
) -> bool {
    before.iter().enumerate().any(|(idx, tok)| {
        if !SIGN_OFF_BEFORE_CUES.contains(&tok.word.as_str()) || negated_in_slice(&before[..idx]) {
            return false;
        }
        let abs_idx = before_start + idx;
        if matches!(tok.word.as_str(), "record" | "records")
            && tokens[clause_start..abs_idx]
                .iter()
                .rev()
                .take(2)
                .any(|prev| {
                    DOC_OR_TEST_SUBJECTS.contains(&prev.word.as_str())
                        || matches!(prev.word.as_str(), "history" | "audit" | "log")
                })
        {
            return false;
        }
        !(matches!(
            tok.word.as_str(),
            "grant" | "grants" | "give" | "gives" | "provide" | "provides"
        ) && tokens[clause_start..abs_idx]
            .iter()
            .any(|prev| matches!(prev.word.as_str(), "when" | "if" | "once" | "after")))
    })
}

fn after_cue_requires_sign_off(after: &[ClauseToken]) -> bool {
    let Some(aux_idx) = after
        .iter()
        .position(|token| SIGN_OFF_PASSIVE_AUXILIARIES.contains(&token.word.as_str()))
    else {
        return false;
    };
    let denied = |token: &ClauseToken| {
        matches!(token.word.as_str(), "was" | "were" | "not" | "never" | "no")
    };
    if after[..aux_idx].iter().any(denied) {
        return false;
    }
    let rest = &after[aux_idx + 1..];
    rest.iter()
        .position(|token| SIGN_OFF_AFTER_PARTICIPLES.contains(&token.word.as_str()))
        .is_some_and(|part_idx| !rest[..part_idx].iter().any(denied))
}

fn negated_in_slice(tokens: &[ClauseToken]) -> bool {
    tokens
        .iter()
        .rev()
        .take(3)
        .any(|token| matches!(token.word.as_str(), "no" | "not" | "never"))
}

/// Drop the operator-reserved finding for each tool whose every detected
/// criterion mention the pilot classified as the change's subject
/// [ORB-21291]. Such a criterion edits or tests the tool; nobody has to run
/// it, so neither a hold nor this warning applies. A tool with any mention
/// left unclassified, malformed or classified `invoke` keeps its finding.
pub(in crate::app::task::pilot) fn drop_subject_operator_warnings(
    assessment: &mut Value,
    lane: &ImplementationLane,
    task: &Task,
) {
    let detected = lane.operator_requirements(task);
    if detected.is_empty() {
        return;
    }
    let invoked = invoked_operator_requirements(assessment, detected.clone());
    let subject_only = detected
        .iter()
        .map(|requirement| requirement.tool.as_str())
        .filter(|tool| !invoked.iter().any(|requirement| requirement.tool == *tool))
        .filter_map(operator_reserved_finding)
        .collect::<BTreeSet<_>>();
    if subject_only.is_empty() {
        return;
    }
    if let Some(warnings) = assessment
        .get_mut(VALIDATION_TOOL_WARNINGS)
        .and_then(Value::as_array_mut)
    {
        warnings.retain(|warning| {
            warning
                .as_str()
                .is_none_or(|text| !subject_only.contains(text))
        });
    }
}

/// Drop `utility_warnings` that say screenshot or task-artifact attachment is
/// infeasible because of the implement allowlist or an empty `required_tools`.
///
/// The drop runs only when the lane can attach (the owner tool, the claimed
/// `task_artifacts` handoff, or both). A warning that also names a tool the
/// lane does not grant is kept, as is a warning that says the screenshot
/// cannot be captured or rendered, and every warning that is not about
/// artifact attachment. Other warning fields are untouched.
pub(in crate::app::task::pilot) fn drop_false_artifact_warnings(
    assessment: &mut Value,
    lane: &ImplementationLane,
    required_tools: &[String],
) {
    if !lane.artifacts_attachable() {
        return;
    }
    let Some(granted) = lane.granted_names(required_tools) else {
        return;
    };
    let Some(warnings) = assessment
        .get_mut("utility_warnings")
        .and_then(Value::as_array_mut)
    else {
        return;
    };
    warnings.retain(|warning| match warning_text(warning) {
        Some(text) => !false_artifact_attachment_warning(text, lane, &granted),
        None => true,
    });
}

fn false_artifact_attachment_warning(
    text: &str,
    lane: &ImplementationLane,
    granted: &BTreeSet<String>,
) -> bool {
    if !claims_artifact_attachment_unavailable(text) {
        return false;
    }
    !lane.registered.iter().any(|tool| {
        tool != ARTIFACT_ATTACHMENT_TOOL && names_tool(text, tool) && !granted.contains(tool)
    })
}

fn claims_artifact_attachment_unavailable(text: &str) -> bool {
    let lowered = text.to_ascii_lowercase();
    if !mentions_artifact_attachment(&lowered) {
        return false;
    }
    // A capture or rendering gap is about the view, not the attachment. The
    // host cannot see whether a browser kit exists, so the warning stays for
    // the operator rather than being dropped as a false attachment claim.
    const CAPTURE_GAP: &[&str] = &["captur", "browser", "headless", "render"];
    if CAPTURE_GAP.iter().any(|term| lowered.contains(term)) {
        return false;
    }
    const UNAVAILABLE: &[&str] = &[
        "allowlist",
        "required_tools",
        "infeasible",
        "does not grant",
        "doesn't grant",
        "not grant",
        "cannot attach",
        "can't attach",
        "unable to attach",
        "unattachable",
        "not attach",
    ];
    UNAVAILABLE.iter().any(|phrase| lowered.contains(phrase))
}

fn mentions_artifact_attachment(lowered: &str) -> bool {
    // The family name covers `orbit.task.artifact` action `put` however a
    // warning spells it.
    lowered.contains("orbit.task.artifact")
        || lowered.contains("task artifact")
        || (lowered.contains("screenshot") && lowered.contains("artifact"))
}
