//! Hold a task whose outcome relies on a rejected or archived task.
//!
//! The activity prompt asks the pilot to report this as `contract_conflicts`.
//! Apply still attaches the entry when the description or a criterion states
//! the reliance and the model did not. That is how a criterion saying a
//! rejected task alone enforces the outcome [ORB-29690] reached a claimed run
//! with no hold. A citation of that wording, and a named task that is open
//! or done, do not match.

use std::collections::BTreeMap;

use orbit_types::task::{Task, TaskHistoryEntry, TaskStatus};
use serde_json::{Value, json};

use super::CONTRACT_CONFLICTS;

const NEGATION_WINDOW: usize = 32;

const CITATION_CUES: [&str; 7] = [
    " said ",
    " says ",
    " for example ",
    " such as ",
    " similar to ",
    " regression from ",
    " regressed from ",
];

const NEGATION_CUES: [&str; 8] = [
    " not ",
    " no longer ",
    " never ",
    " without ",
    " do not ",
    " does not ",
    " don t ",
    " doesn t ",
];

/// Phrases that name the task as the step when they immediately precede its id.
const BEFORE_ID: [&str; 15] = [
    "relies on ",
    "relied on ",
    "relies upon ",
    "depends on ",
    "depend on ",
    "depended on ",
    "required step ",
    "required step is ",
    "blocked by ",
    "blocked on ",
    "blocks on ",
    "gated by ",
    "gated on ",
    "prerequisite ",
    "prerequisite is ",
];

/// Phrases that name the task as the step when they immediately follow its id.
const AFTER_ID: [&str; 9] = [
    "alone enforces",
    "enforces",
    "must land",
    "must be done",
    "must complete",
    "must be delivered",
    "is a required step",
    "as a required step",
    "is a prerequisite",
];

const SEQUENCE_LEADS: [&str; 4] = ["once ", "after ", "when ", "until "];

const SEQUENCE_TAILS: [&str; 2] = [" lands", " is done"];

/// Status and rejection note of a task named as a step.
///
/// `note` is the latest history note for that status. It is absent when the
/// history recorded none, or when the history could not be read. A missing
/// task is not a record: the caller returns `None` and apply does not fail.
pub(super) struct NamedStepTask {
    pub(super) status: TaskStatus,
    pub(super) note: Option<String>,
}

/// Attach one holding `contract_conflicts` entry per criterion that relies on
/// a rejected or archived task. Description-only reliance uses criterion 1.
/// An assessment that is not an object, or that already has a non-array
/// `contract_conflicts` value, is left for recommendation validation.
///
/// `lookup` reads the named task. It returns `None` when the id does not
/// resolve. A history read that fails still returns the task, with `note`
/// absent, so the hold cites that no note was recorded.
pub(super) fn attach_rejected_named_steps(
    assessment: &mut Value,
    task: &Task,
    lookup: &impl Fn(&str) -> Option<NamedStepTask>,
) {
    if task.acceptance_criteria.is_empty() {
        return;
    }
    let mut by_criterion: BTreeMap<u64, Vec<String>> = BTreeMap::new();
    for (index, criterion) in task.acceptance_criteria.iter().enumerate() {
        let Some(number) = u64::try_from(index)
            .ok()
            .and_then(|index| index.checked_add(1))
        else {
            continue;
        };
        push_lines(
            &mut by_criterion,
            number,
            &closure_lines(lookup, &relied_ids(criterion, &task.id)),
        );
    }
    let described = relied_ids(&task.description, &task.id);
    let already = by_criterion
        .values()
        .flat_map(|lines| lines.iter())
        .cloned()
        .collect::<Vec<_>>();
    let fresh = closure_lines(lookup, &described)
        .into_iter()
        .filter(|line| !already.iter().any(|existing| same_task(existing, line)))
        .collect::<Vec<_>>();
    push_lines(&mut by_criterion, 1, &fresh);
    if by_criterion.is_empty() {
        return;
    }
    let Some(entries) = conflicts_mut(assessment) else {
        return;
    };
    for (criterion, lines) in by_criterion {
        append_lines(entries, criterion, &lines);
    }
}

fn push_lines(found: &mut BTreeMap<u64, Vec<String>>, criterion: u64, lines: &[String]) {
    if lines.is_empty() {
        return;
    }
    let slot = found.entry(criterion).or_default();
    for line in lines {
        if !slot.iter().any(|existing| same_task(existing, line)) {
            slot.push(line.clone());
        }
    }
}

fn same_task(existing: &str, line: &str) -> bool {
    let Some(id) = line.split_whitespace().next() else {
        return false;
    };
    existing.starts_with(&format!("{id} is "))
}

fn closure_lines(lookup: &impl Fn(&str) -> Option<NamedStepTask>, ids: &[String]) -> Vec<String> {
    let mut lines = Vec::new();
    for id in ids {
        if let Some(line) = closure_line(lookup, id) {
            lines.push(line);
        }
    }
    lines
}

fn closure_line(lookup: &impl Fn(&str) -> Option<NamedStepTask>, id: &str) -> Option<String> {
    let task = lookup(id)?;
    if !matches!(task.status, TaskStatus::Rejected | TaskStatus::Archived) {
        return None;
    }
    Some(evidence_line(id, task.status, task.note.as_deref()))
}

pub(super) fn closure_note(history: &[TaskHistoryEntry], status: TaskStatus) -> Option<String> {
    history
        .iter()
        .filter(|entry| entry.to_status == Some(status))
        .max_by_key(|entry| entry.at)
        .and_then(|entry| entry.note.as_deref())
        .map(str::trim)
        .filter(|note| !note.is_empty())
        .map(str::to_string)
}

fn evidence_line(id: &str, status: TaskStatus, note: Option<&str>) -> String {
    format!(
        "{id} is {} and the outcome relies on it. Rejection note: {}",
        status.cli_name(),
        note.unwrap_or("(none recorded)")
    )
}

fn conflicts_mut(assessment: &mut Value) -> Option<&mut Vec<Value>> {
    let object = assessment.as_object_mut()?;
    match object.get(CONTRACT_CONFLICTS) {
        Some(Value::Array(_)) => {}
        None | Some(Value::Null) => {
            object.insert(CONTRACT_CONFLICTS.to_string(), json!([]));
        }
        Some(_) => return None,
    }
    object
        .get_mut(CONTRACT_CONFLICTS)
        .and_then(Value::as_array_mut)
}

fn append_lines(entries: &mut Vec<Value>, criterion: u64, lines: &[String]) {
    let Some(existing) = entries
        .iter_mut()
        .find(|entry| entry.get("criterion").and_then(Value::as_u64) == Some(criterion))
    else {
        entries.push(json!({
            "criterion": criterion,
            "evidence": lines.join(" "),
        }));
        return;
    };
    let current = existing
        .get("evidence")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let pending = lines
        .iter()
        .filter(|line| !current.contains(line.as_str()))
        .map(String::as_str)
        .collect::<Vec<_>>();
    if pending.is_empty() {
        return;
    }
    let addition = pending.join(" ");
    let merged = if current.trim().is_empty() {
        addition
    } else {
        format!("{current} {addition}")
    };
    if let Some(object) = existing.as_object_mut() {
        object.insert("evidence".to_string(), json!(merged));
    }
}

fn relied_ids(text: &str, self_id: &str) -> Vec<String> {
    let mut ids = Vec::new();
    for sentence in sentences(text) {
        let normalized = normalize(&sentence);
        if is_citation(&normalized) {
            continue;
        }
        for id in super::promotion::named_task_ids(&sentence) {
            if id == self_id || ids.iter().any(|seen| seen == &id) {
                continue;
            }
            if relies_on(&normalized, &id) {
                ids.push(id);
            }
        }
    }
    ids
}

fn relies_on(normalized: &str, id: &str) -> bool {
    let id = id.to_ascii_lowercase();
    AFTER_ID
        .iter()
        .any(|phrase| id_then(normalized, &id, phrase))
        || BEFORE_ID
            .iter()
            .any(|phrase| phrase_then_id(normalized, phrase, &id))
        || sequenced(normalized, &id)
}

fn id_then(normalized: &str, id: &str, phrase: &str) -> bool {
    let needle = format!("{id} {phrase}");
    let Some(at) = find_whole(normalized, &needle) else {
        return false;
    };
    if negated_before(normalized, at) {
        return false;
    }
    if phrase == "enforces" || phrase == "alone enforces" {
        let rest = normalized[at + needle.len()..].trim_start();
        if rest.starts_with("nothing") || rest.starts_with("no ") {
            return false;
        }
    }
    true
}

fn phrase_then_id(normalized: &str, phrase: &str, id: &str) -> bool {
    let needle = format!("{phrase}{id}");
    let Some(at) = find_whole(normalized, &needle) else {
        return false;
    };
    !negated_before(normalized, at)
}

fn sequenced(normalized: &str, id: &str) -> bool {
    SEQUENCE_LEADS.iter().any(|lead| {
        SEQUENCE_TAILS.iter().any(|tail| {
            let needle = format!("{lead}{id}{tail}");
            find_whole(normalized, &needle).is_some_and(|at| !negated_before(normalized, at))
        })
    })
}

fn find_whole(haystack: &str, needle: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(relative) = haystack[from..].find(needle) {
        let at = from + relative;
        let end = at + needle.len();
        let before_ok = at == 0 || !id_char(char_before(haystack, at));
        let after_ok = end == haystack.len() || !id_char(char_at(haystack, end));
        if before_ok && after_ok {
            return Some(at);
        }
        from = end;
    }
    None
}

fn char_before(text: &str, index: usize) -> char {
    text[..index].chars().next_back().unwrap_or(' ')
}

fn char_at(text: &str, index: usize) -> char {
    text[index..].chars().next().unwrap_or(' ')
}

fn id_char(character: char) -> bool {
    character.is_ascii_alphanumeric() || matches!(character, '-' | '_')
}

fn negated_before(text: &str, at: usize) -> bool {
    let start = at.saturating_sub(NEGATION_WINDOW);
    let window = text[start..at].replace("not only", "");
    let padded = format!(" {window} ");
    NEGATION_CUES.iter().any(|cue| padded.contains(cue))
}

fn is_citation(normalized: &str) -> bool {
    let padded = format!(" {normalized} ");
    CITATION_CUES.iter().any(|cue| padded.contains(cue))
}

fn sentences(text: &str) -> Vec<String> {
    let mut sentences = Vec::new();
    let mut current = String::new();
    for character in text.chars() {
        if matches!(character, '.' | '!' | '?' | '\n') {
            push_sentence(&mut current, &mut sentences);
        } else {
            current.push(character);
        }
    }
    push_sentence(&mut current, &mut sentences);
    sentences
}

fn push_sentence(current: &mut String, sentences: &mut Vec<String>) {
    let sentence = current.split_whitespace().collect::<Vec<_>>().join(" ");
    current.clear();
    if !sentence.is_empty() {
        sentences.push(sentence);
    }
}

fn normalize(sentence: &str) -> String {
    let mut raw = String::new();
    for character in sentence.chars() {
        if character.is_ascii_alphanumeric() || matches!(character, '-' | '_') {
            raw.push(character.to_ascii_lowercase());
        } else {
            raw.push(' ');
        }
    }
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}
