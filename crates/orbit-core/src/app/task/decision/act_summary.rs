//! Read-only presentation for an approval card. The stored call is still the
//! source of the digest and the only input to execution.

use orbit_common::governance::task::task_id_alias_str;
use orbit_types::identity::AgentFamily;
use orbit_types::task::{
    DecisionAct, DecisionActBinding, DecisionAnswer, DecisionRequest, OrbitAct, Task,
};
use orbit_types::tool::McpIdRoute;
use serde_json::{Value, json};

use super::act::hides_or_reorders_text;
use crate::app::task;
use crate::runtime::Host;

const UNKNOWN_EFFECT: &str = "Orbit can’t say what this call does. Read the exact call.";

const COMMAND_EFFECT: &str = "Orbit can’t say what this command does. Read the line.";

const SUMMARY_LINE_CHARS: usize = 160;

const ASKER_MAX_CHARS: usize = 40;

struct Words {
    question: String,
    approve: &'static str,
    decline: &'static str,
}

impl From<(&str, &'static str, &'static str)> for Words {
    fn from((question, approve, decline): (&str, &'static str, &'static str)) -> Self {
        Self {
            question: question.to_string(),
            approve,
            decline,
        }
    }
}

pub(super) fn asker(request: &DecisionRequest) -> Option<String> {
    let claimed = request
        .filer
        .as_deref()
        .or_else(|| request.actor.as_deref().map(|actor| actor.label.as_str()))?;
    let cleaned = short_line_bounded(claimed, ASKER_MAX_CHARS, true)?;
    if cleaned.parse::<AgentFamily>().is_ok() {
        Some(cleaned)
    } else {
        Some(format!("“{cleaned}”"))
    }
}

/// Whether `answer` is Orbit's own core-added "Leave it" option rather than
/// words the asker supplied.
pub(super) fn is_core_leave_it(answer: &DecisionAnswer) -> bool {
    answer.acts.is_empty()
        && answer.option.is_none()
        && answer.label.trim() == "Leave it"
        && matches!(answer.consequence.trim(), "" | "Nothing changes.")
}

/// Clean full asker-written text without cutting it: every run of whitespace
/// becomes one space, double quotation marks, look-alike quote marks and
/// consecutive single quotes become one single quote, and hidden or
/// text-reordering characters become U+FFFD like task titles.
pub(super) fn clean_full_text(text: &str) -> String {
    clean_text(text, true)
}

pub(super) fn call(rt: &Host, act: &DecisionAct, task: Option<&Task>, card: &Value) -> Value {
    let (words, effect, reason) = match act {
        DecisionAct::Orbit(act) => {
            let effect = if card["previewed"] == true {
                card["preview"].as_str().unwrap_or(UNKNOWN_EFFECT)
            } else {
                UNKNOWN_EFFECT
            };
            let words = orbit_words(rt, act, card, effect);
            (words, effect.to_string(), act.reason.as_str())
        }
        DecisionAct::Script(act) => {
            let grants = card["grant_and_run"] == true;
            let words = if grants {
                ("Grant and run this script?", "Grant and run", "Don’t run")
            } else {
                ("Run this script?", "Run script", "Don’t run")
            };
            let effect = if grants {
                "Grants the script the permissions shown below, then runs it."
            } else {
                "Runs the saved script with the input shown below."
            };
            (words.into(), effect.to_string(), act.reason.as_str())
        }
        DecisionAct::FreeForm(act) => (
            ("Run this command?", "Run command", "Don’t run").into(),
            COMMAND_EFFECT.to_string(),
            act.reason.as_str(),
        ),
    };
    let command_details = if let DecisionAct::FreeForm(act) = act {
        Some(json!({
            "where": command_location(card),
            "time_limit": command_time_limit(act.timeout_seconds),
        }))
    } else {
        None
    };
    json!({
        "question": words.question,
        "label": words.approve,
        "decline": words.decline,
        "effect": effect,
        "why": short_quoted_line(reason),
        "repair_instructions": card["repair_pull_request"].is_u64(),
        "command": command_details,
        "task": task.map(|task| json!({
            "id": task.id,
            "title": short_line(&task.title),
            "status": task.status.cli_name(),
        })),
    })
}

/// Orbit's own question and target task for an open `act_open` attention item.
/// Never returns the asker's unverified `request.summary`.
pub(crate) fn attention_summary(
    rt: &Host,
    tasks: &[Task],
    request: &DecisionRequest,
) -> (String, Option<(String, Option<String>)>) {
    let acts: Vec<&DecisionAct> = request
        .answers
        .iter()
        .flat_map(|answer| answer.acts.iter())
        .collect();
    let entries = request
        .answers
        .iter()
        .filter(|answer| !answer.acts.is_empty())
        .count();
    let target_of = |act: &DecisionAct| -> Option<(String, Option<Task>)> {
        let DecisionAct::Orbit(orbit_act) = act else {
            return None;
        };
        let registry = rt.tool_registry();
        let (operation, call) = registry
            .resolve_tool_call(&orbit_act.tool, orbit_act.input.clone())
            .ok()?;
        let id = if registry.id_route(&operation) == McpIdRoute::Task
            || operation == "orbit.workflow.land"
        {
            task_id_alias_str(&call).map(str::to_string)
        } else {
            None
        }
        .or_else(|| {
            orbit_act.bindings.iter().find_map(|binding| match binding {
                DecisionActBinding::TaskRevision { task_id, .. } => Some(task_id.clone()),
                _ => None,
            })
        })?;
        let found = tasks
            .iter()
            .find(|task| task.id.as_str() == id)
            .cloned()
            .or_else(|| task::get_task(rt.stored(), &id).ok());
        Some((id, found))
    };
    if let [single] = acts.as_slice() {
        let resolved = target_of(single);
        let question = match single {
            DecisionAct::Orbit(orbit_act) => orbit_question(rt, orbit_act),
            DecisionAct::Script(_) => "Run this script?".to_string(),
            DecisionAct::FreeForm(_) => "Run this command?".to_string(),
        };
        let target = resolved.map(|(id, task)| (id, task.and_then(|t| short_line(&t.title))));
        return (question, target);
    }
    let question = if entries > 1 {
        "Which option should run?"
    } else {
        "Approve these calls?"
    }
    .to_string();
    let targets: Vec<Option<(String, Option<Task>)>> =
        acts.iter().map(|act| target_of(act)).collect();
    let shared = targets.first().and_then(|first| {
        let (first_id, first_task) = first.as_ref()?;
        targets
            .iter()
            .skip(1)
            .all(|other| other.as_ref().is_some_and(|(id, _)| id == first_id))
            .then(|| {
                (
                    first_id.clone(),
                    first_task.as_ref().and_then(|t| short_line(&t.title)),
                )
            })
    });
    (question, shared)
}

/// Orbit's own question for an `act_open` attention row.
///
/// For `orbit.task.resume_delivery`, resolving which pull request a call's
/// `run_id` published requires loading run records and publication proofs (as
/// the approval card does), so attention rows never guess from the task's
/// newest `github-pr` ref and fall back to `"Start a repair?"`.
fn orbit_question(rt: &Host, act: &OrbitAct) -> String {
    let Ok((operation, input)) = rt
        .tool_registry()
        .resolve_tool_call(&act.tool, act.input.clone())
    else {
        return "Allow this call?".to_string();
    };
    orbit_words_for_operation(&operation, &input, false).question
}

fn orbit_words(rt: &Host, act: &OrbitAct, card: &Value, effect: &str) -> Words {
    let Ok((operation, input)) = rt
        .tool_registry()
        .resolve_tool_call(&act.tool, act.input.clone())
    else {
        return ("Allow this call?", "Allow", "Don’t allow").into();
    };
    let mut words = orbit_words_for_operation(&operation, &input, effect == UNKNOWN_EFFECT);
    if let Some(number) = card["repair_pull_request"].as_u64() {
        words.question = format!("Start a repair of pull request #{number}?");
    }
    words
}

fn orbit_words_for_operation(operation: &str, input: &Value, unknown_effect: bool) -> Words {
    match operation {
        "orbit.task.update" if unknown_effect => {
            ("Update this task?", "Update task", "Don’t update")
        }
        _ if unknown_effect => ("Allow this call?", "Allow", "Don’t allow"),
        "orbit.task.resume_delivery" => ("Start a repair?", "Start repair", "Don’t start"),
        "orbit.task.requeue" if input["discard_candidate"] == true => (
            "Throw away the saved work and requeue this task?",
            "Requeue",
            "Keep the work",
        ),
        "orbit.task.requeue" => ("Return this task to the backlog?", "Requeue", "Leave it"),
        "orbit.task.repilot" => (
            "Request a new task assessment?",
            "Assess again",
            "Don’t assess",
        ),
        "orbit.task.reject" => ("Reject this task?", "Reject task", "Don’t reject"),
        "orbit.task.update" if input["status"] == "rejected" => {
            ("Reject this task?", "Reject task", "Don’t reject")
        }
        "orbit.task.update" if input["status"] == "archived" => {
            ("Archive this task?", "Archive task", "Don’t archive")
        }
        "orbit.task.update" => ("Update this task?", "Update task", "Don’t update"),
        "orbit.task.recover_claim" => ("End this claim?", "End claim", "Keep claim"),
        "orbit.workflow.run.resume" => ("Resume this run?", "Resume run", "Don’t resume"),
        "orbit.pipeline.cancel" => ("Cancel this run?", "Cancel run", "Keep run"),
        "orbit.config.set" => ("Change this setting?", "Change setting", "Leave it"),
        _ => ("Allow this call?", "Allow", "Don’t allow"),
    }
    .into()
}

fn command_location(card: &Value) -> String {
    let host = card["host"].as_str().unwrap_or("This host");
    let mut location = host.to_string();
    if let Some(user) = card["user"].as_str() {
        location.push_str(&format!(", as {user}"));
    }
    if let Some(workspace) = card["workspace"].as_str() {
        location.push_str(&format!("\nIn {workspace}"));
        if let Some(branch) = card["branch"].as_str() {
            location.push_str(&format!(", branch {branch}"));
        }
    }
    location
}

fn command_time_limit(seconds: u64) -> String {
    if seconds >= 60 && seconds.is_multiple_of(60) {
        format!("{} min", seconds / 60)
    } else {
        format!("{seconds} sec")
    }
}

fn is_double_quote(ch: char) -> bool {
    matches!(
        ch,
        '"' | '“'
            | '”'
            | '„'
            | '‟'
            | '«'
            | '»'
            | '＂'
            | '″'
            | '‶'
            | '‴'
            | '‷'
            | '⁗'
            | '〝'
            | '〞'
            | '〟'
            | '\u{00a8}'
            | '\u{02ba}'
            | '\u{02dd}'
            | '\u{02ee}'
            | '\u{02f5}'
            | '\u{02f6}'
            | '\u{05f4}'
            | '\u{275d}'
            | '\u{275e}'
            | '\u{2760}'
            | '\u{3003}'
            | '\u{1f676}'..='\u{1f678}'
    )
}

fn is_single_quote_like(ch: char) -> bool {
    matches!(
        ch,
        '\'' | '‘'
            | '’'
            | '‚'
            | '‛'
            | '`'
            | '´'
            | 'ʹ'
            | 'ʻ'
            | 'ʼ'
            | 'ʽ'
            | 'ʾ'
            | 'ʿ'
            | 'ˈ'
            | 'ˊ'
            | 'ˋ'
            | '′'
            | '‵'
            | '׳'
            | '❛'
            | '❜'
            | '＇'
            | '‹'
            | '›'
    )
}

fn clean_char(ch: char) -> char {
    if orbit_types::plugin::is_unsafe_terminal_char(ch) || hides_or_reorders_text(ch) {
        '\u{fffd}'
    } else {
        ch
    }
}

fn clean_text(text: &str, replace_double_quotes: bool) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev_space = true;
    let mut prev_quote = false;
    for ch in text.chars() {
        if ch.is_whitespace() || matches!(ch, '\u{2028}' | '\u{2029}') {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
            prev_quote = false;
            continue;
        }
        prev_space = false;
        if replace_double_quotes && is_double_quote(ch) {
            if !prev_quote {
                out.push('\'');
                prev_quote = true;
            }
            continue;
        }
        if replace_double_quotes && is_single_quote_like(ch) {
            if prev_quote {
                if out.ends_with(is_single_quote_like) {
                    out.pop();
                    out.push('\'');
                }
            } else {
                out.push(ch);
                prev_quote = true;
            }
            continue;
        }
        prev_quote = false;
        out.push(clean_char(ch));
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn short_line(text: &str) -> Option<String> {
    short_line_bounded(text, SUMMARY_LINE_CHARS, false)
}

fn short_quoted_line(text: &str) -> Option<String> {
    short_line_bounded(text, SUMMARY_LINE_CHARS, true)
}

fn short_line_bounded(text: &str, max_chars: usize, replace_double_quotes: bool) -> Option<String> {
    let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
    let line = lines.next()?;
    let cleaned = clean_text(line, replace_double_quotes);
    if cleaned.is_empty() {
        return None;
    }
    let mut chars = cleaned.chars();
    let mut summary: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() || lines.next().is_some() {
        summary.push('…');
    }
    Some(summary)
}
