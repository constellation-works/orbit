//! Task-pilot handling for manual UI QA feasibility.

use orbit_types::task::Task;
use serde_json::{Value, json};

use super::post_deploy::PostDeployRequirement;

const ANOTHER_HOST_PHRASES: [&str; 7] = [
    "another host",
    "second host",
    "second registered host",
    "remote host",
    "non-serving host",
    "two hosts",
    "two-host",
];

/// Drop browser-tool availability warnings for manual UI QA on a UI task.
///
/// Implementers use the host's verified browser kit, which is not a registered
/// tool in the lane allowlist. Preserve warnings about an unavailable kit or
/// capture/rendering, and preserve tasks that require a person's judgment.
pub(super) fn drop_false_manual_ui_qa_warnings(assessment: &mut Value, task: &Task) {
    if !task.tags.iter().any(|tag| tag == super::UI_TAG) {
        return;
    }
    let Some(warnings) = assessment
        .get_mut("utility_warnings")
        .and_then(Value::as_array_mut)
    else {
        return;
    };
    warnings.retain(|warning| match super::promotion::warning_text(warning) {
        Some(text) => !false_manual_ui_qa_tool_warning(text, task),
        None => true,
    });
}

/// Drop the agent's multi-host QA warning for criteria it typed
/// `post_deploy`. Those criteria are owed after deployment and hold no
/// admission, so the warning must not hold promotion before they can deploy.
/// A warning stays unless every criterion number it names is post-deploy: one
/// that also names another criterion, or names none, may describe a
/// pre-delivery criterion too, and must keep holding.
pub(super) fn drop_post_deploy_multi_host_qa_warnings(
    assessment: &mut Value,
    post_deploy: &[PostDeployRequirement],
) {
    if post_deploy.is_empty() {
        return;
    }
    let Some(warnings) = assessment
        .get_mut("utility_warnings")
        .and_then(Value::as_array_mut)
    else {
        return;
    };
    warnings.retain(|warning| {
        let Some(text) = super::promotion::warning_text(warning) else {
            return true;
        };
        let numbers = named_criterion_numbers(text);
        let owed_only = !numbers.is_empty()
            && numbers.iter().all(|number| {
                post_deploy
                    .iter()
                    .any(|requirement| requirement.criterion == *number)
            });
        !(owed_only && names_multi_host_qa(text))
    });
}

/// The 1-based criterion numbers `text` names: each `criterion` or `criteria`
/// word and the numbers of the list after it ("criterion 1 and 2", "criteria
/// 1, 2 or 3", "criteria 1, 2, and 3"). A digit outside such a list, such as
/// the 2 in the host name `dk-server-2`, names no criterion.
fn named_criterion_numbers(text: &str) -> Vec<usize> {
    let words: Vec<&str> = text.split_whitespace().collect();
    let mut numbers = Vec::new();
    for (keyword, word) in words.iter().enumerate() {
        if !is_criterion_keyword(word) {
            continue;
        }
        let mut next = keyword + 1;
        while let Some(number) = words.get(next).and_then(|word| parse_word_number(word)) {
            numbers.push(number);
            let mut after = next + 1;
            if words[next].ends_with(',') || words[next].ends_with(';') {
                if words.get(after).is_some_and(|word| is_list_joiner(word)) {
                    after += 1;
                }
            } else if !words.get(after).is_some_and(|word| is_list_joiner(word)) {
                break;
            } else {
                after += 1;
            }
            next = after;
        }
    }
    numbers
}

fn is_criterion_keyword(word: &str) -> bool {
    let word = trimmed_word(word).to_ascii_lowercase();
    word == "criterion" || word == "criteria"
}

fn is_list_joiner(word: &str) -> bool {
    let word = word.trim_matches(|character: char| character == ',' || character == ';');
    matches!(word.to_ascii_lowercase().as_str(), "and" | "or" | "&")
}

fn parse_word_number(word: &str) -> Option<usize> {
    trimmed_word(word).parse::<usize>().ok()
}

fn trimmed_word(word: &str) -> &str {
    word.trim_matches(|character: char| !character.is_ascii_alphanumeric())
}

fn names_multi_host_qa(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("fleet pull")
        || lower.contains("multi-host")
        || ANOTHER_HOST_PHRASES
            .iter()
            .any(|phrase| lower.contains(phrase))
}

/// Hold explicit manual QA that needs another host or a real Fleet pull.
/// The pilot prompt handles less literal formulations; this catches common
/// wording even when the agent omitted the finding. A criterion typed
/// `post_deploy` is owed after deployment and holds no admission, so it is
/// skipped.
pub(super) fn attach_multi_host_qa_warnings(
    assessment: &mut Value,
    task: &Task,
    post_deploy: &[PostDeployRequirement],
) {
    let Some(warnings) = assessment
        .get_mut("utility_warnings")
        .and_then(Value::as_array_mut)
    else {
        return;
    };
    for (index, criterion) in task.acceptance_criteria.iter().enumerate() {
        if post_deploy
            .iter()
            .any(|requirement| requirement.criterion == index + 1)
        {
            continue;
        }
        let text = criterion.to_ascii_lowercase();
        let manual =
            text.contains("manual") && (text.contains("qa") || text.contains("quality assurance"));
        let another_host = ANOTHER_HOST_PHRASES
            .iter()
            .any(|phrase| text.contains(phrase));
        let accepted_pull = text.contains("fleet pull") && text.contains("accepted");
        let simulated = [
            "mock host",
            "mocked host",
            "simulated host",
            "simulated remote host",
            "fake host",
            "mock fleet pull",
            "mocked fleet pull",
            "simulated fleet pull",
            "fake fleet pull",
        ]
        .iter()
        .any(|phrase| text.contains(phrase));
        if manual && !simulated && (another_host || accepted_pull) {
            warnings.push(json!({
                "text": format!(concat!(
                    "Criterion {} requires manual QA with another host or an accepted Fleet pull, ",
                    "which a single-host implementation lane cannot supply. ",
                    "Replace it with a criterion requiring harness evidence."
                ), index + 1),
                "holds_promotion": true,
            }));
        }
    }
}

fn false_manual_ui_qa_tool_warning(text: &str, task: &Task) -> bool {
    let lower = text.to_ascii_lowercase();
    if [
        "another host",
        "second host",
        "second registered host",
        "remote host",
        "non-serving host",
        "two-host",
        "two hosts",
        "fleet pull",
    ]
    .iter()
    .any(|phrase| lower.contains(phrase))
    {
        return false;
    }
    if !claims_missing_browser_tool(text) {
        return false;
    }

    let qa_criteria = task
        .acceptance_criteria
        .iter()
        .enumerate()
        .filter_map(|(index, criterion)| manual_ui_qa_criterion(criterion).then_some(index))
        .collect::<Vec<_>>();
    if qa_criteria.is_empty() {
        return false;
    }

    match criterion_index(text) {
        Some(index) => {
            qa_criteria.contains(&index)
                && !requires_human_judgment(&task.acceptance_criteria[index])
        }
        None if !text.to_ascii_lowercase().contains("criterion ") => {
            qa_criteria.len() == 1
                && !task
                    .acceptance_criteria
                    .iter()
                    .any(|criterion| requires_human_judgment(criterion))
        }
        None => false,
    }
}

fn manual_ui_qa_criterion(criterion: &str) -> bool {
    let lowered = criterion.to_ascii_lowercase();
    lowered.contains("manual")
        && (lowered.contains("qa") || lowered.contains("quality assurance"))
        && (lowered.contains("dashboard")
            || lowered.contains("user interface")
            || lowered
                .split(|character: char| !character.is_ascii_alphanumeric())
                .any(|word| word == "ui"))
}

fn requires_human_judgment(criterion: &str) -> bool {
    let lowered = criterion.to_ascii_lowercase();
    let names_person = ["human", "person", "operator", "owner", "reviewer"]
        .iter()
        .any(|word| lowered.contains(word));
    let requires_judgment = [
        "judge",
        "judgment",
        "judgement",
        "review",
        "inspect",
        "approve",
        "sign off",
        "sign-off",
        "assess",
        "evaluate",
        "by eye",
    ]
    .iter()
    .any(|word| lowered.contains(word));
    names_person && requires_judgment || lowered.contains("by eye")
}

fn claims_missing_browser_tool(text: &str) -> bool {
    let lowered = text.to_ascii_lowercase();
    if lowered.contains("browser kit")
        || lowered.contains("browser-kit")
        || lowered.contains("captur")
        || lowered.contains("render")
    {
        return false;
    }

    let names_browser_capability = lowered.contains("browser")
        || lowered.contains("ui interaction")
        || lowered.contains("user interface interaction");
    let says_unavailable = [
        "no browser",
        "without a browser",
        "missing browser",
        "lacks a browser",
        "lack a browser",
        "does not include a browser",
        "doesn't include a browser",
        "no ui interaction",
        "unavailable browser",
    ]
    .iter()
    .any(|phrase| lowered.contains(phrase));
    names_browser_capability && says_unavailable
}

fn criterion_index(text: &str) -> Option<usize> {
    let lowered = text.to_ascii_lowercase();
    let marker = lowered.find("criterion ")? + "criterion ".len();
    let number = lowered[marker..]
        .chars()
        .take_while(|character| character.is_ascii_digit())
        .collect::<String>()
        .parse::<usize>()
        .ok()?;
    number.checked_sub(1)
}
