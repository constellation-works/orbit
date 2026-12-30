//! Read-only presentation for an approval card. The stored call is still the
//! source of the digest and the only input to execution.

use orbit_types::task::{DecisionAct, OrbitAct, Task};
use serde_json::{Value, json};

use crate::app::task::{PipelineWaitPublication, TaskPublicationPort};
use crate::runtime::Host;

const UNKNOWN_EFFECT: &str = "Orbit can’t say what this call does. Read the exact call.";

const COMMAND_EFFECT: &str = "Orbit can’t say what this command does. Read the line.";

const WHY_CHARS: usize = 160;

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

pub(super) fn call(
    jobs: &impl TaskPublicationPort,
    rt: &Host,
    act: &DecisionAct,
    task: Option<&Task>,
    card: &Value,
) -> Value {
    let (words, effect, reason) = match act {
        DecisionAct::Orbit(act) => {
            let effect = if card["previewed"] == true {
                card["preview"].as_str().unwrap_or(UNKNOWN_EFFECT)
            } else {
                UNKNOWN_EFFECT
            };
            let (words, effect) = orbit_words(jobs, rt, act, task, effect);
            (words, effect, act.reason.as_str())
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
        "why": short_reason(reason),
        "command": command_details,
        "task": task.map(|task| json!({
            "id": task.id,
            "title": task.title,
            "status": task.status.cli_name(),
        })),
    })
}

fn orbit_words(
    jobs: &impl TaskPublicationPort,
    rt: &Host,
    act: &OrbitAct,
    task: Option<&Task>,
    effect: &str,
) -> (Words, String) {
    let Ok((operation, input)) = rt
        .tool_registry()
        .resolve_tool_call(&act.tool, act.input.clone())
    else {
        return (
            ("Allow this call?", "Allow", "Don’t allow").into(),
            effect.to_string(),
        );
    };
    let mut words: Words = match operation.as_str() {
        "orbit.task.update" if effect == UNKNOWN_EFFECT => {
            ("Update this task?", "Update task", "Don’t update")
        }
        _ if effect == UNKNOWN_EFFECT => ("Allow this call?", "Allow", "Don’t allow"),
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
        "orbit.workflow.land" => ("Merge this delivery?", "Merge delivery", "Don’t merge"),
        "orbit.workflow.run.resume" => ("Resume this run?", "Resume run", "Don’t resume"),
        "orbit.pipeline.cancel" => ("Cancel this run?", "Cancel run", "Keep run"),
        "orbit.config.set" => ("Change this setting?", "Change setting", "Leave it"),
        _ => ("Allow this call?", "Allow", "Don’t allow"),
    }
    .into();
    if operation == "orbit.task.resume_delivery"
        && let Some(task) = task
        && let Some(run_id) = input["run_id"].as_str()
        && task.job_run_id.as_deref() == Some(run_id)
        && let Ok(Some(PipelineWaitPublication::AuthenticatedPr {
            number: Some(number),
        })) = jobs.pipeline_wait_publication(task)
    {
        words.question = format!("Start a repair of pull request #{number}?");
        let id = &task.id;
        let effect = format!(
            "An agent works on {id} again and pushes to #{number}. Then it goes back to review."
        );
        return (words, effect);
    }
    (words, effect.to_string())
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

fn short_reason(text: &str) -> Option<String> {
    let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
    let line = lines.next()?;
    let mut chars = line.chars();
    let mut summary: String = chars
        .by_ref()
        .take(WHY_CHARS)
        .map(|ch| {
            if orbit_types::plugin::is_unsafe_terminal_char(ch) {
                '�'
            } else {
                ch
            }
        })
        .collect();
    if chars.next().is_some() || lines.next().is_some() {
        summary.push('…');
    }
    Some(summary)
}
