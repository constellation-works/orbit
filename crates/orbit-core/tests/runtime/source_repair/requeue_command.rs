//! The requeue commands printed in recovery guidance, checked against the
//! command's own CLI contract.

use orbit_common::governance::operation::{CliArgKind, OperationVerb, ParamType};
use orbit_common::governance::task::TaskVerb;
use orbit_config::read_plain_words;
use serde_json::{Map, Value};

/// Every concrete `orbit task requeue` command in `text` is copy-pasteable and
/// satisfies the requeue CLI contract: the task id is present, every required
/// argument is present, and each required value is a quoted placeholder.
///
/// An unquoted `<` is shell redirection, so a reason written as `<why>` cannot
/// be pasted. The contract is [`TaskVerb::Requeue`], the same declaration the
/// CLI parser is built from.
#[track_caller]
pub(crate) fn assert_displayed_requeue_commands(text: &str, task_id: &str) {
    let spec = TaskVerb::Requeue.spec();
    let prefix = command_prefix();
    let commands: Vec<&str> = backtick_spans(text)
        .into_iter()
        .filter(|span| span.starts_with(&prefix) && span[prefix.len()..].starts_with(' '))
        .collect();
    assert!(
        !commands.is_empty(),
        "guidance names no concrete `{prefix}` command: {text}"
    );
    let mut uncovered = text.to_string();
    for command in &commands {
        let marked = format!("`{command}`");
        let Some(at) = uncovered.find(&marked) else {
            panic!("requeue command is not a single backticked example: {command}");
        };
        uncovered.replace_range(at..at + marked.len(), "");
    }
    assert!(
        !uncovered.contains(&prefix),
        "a `{prefix}` command is not a complete backticked example: {text}"
    );
    for command in commands {
        assert_one_requeue_command(spec, &prefix, command, task_id);
    }
}

fn command_prefix() -> String {
    let mut parts = vec!["orbit".to_string(), TaskVerb::noun().cli_name.to_string()];
    parts.extend(
        TaskVerb::Requeue
            .spec()
            .cli_path
            .iter()
            .map(|part| (*part).to_string()),
    );
    parts.join(" ")
}

fn backtick_spans(text: &str) -> Vec<&str> {
    let mut spans = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find('`') {
        rest = &rest[start + 1..];
        let Some(end) = rest.find('`') else {
            panic!("guidance leaves a backtick unclosed: {text}");
        };
        spans.push(&rest[..end]);
        rest = &rest[end + 1..];
    }
    spans
}

fn assert_one_requeue_command(
    spec: &orbit_common::governance::operation::OperationSpec<TaskVerb>,
    prefix: &str,
    command: &str,
    task_id: &str,
) {
    let words = read_plain_words(command).unwrap_or_else(|error| {
        panic!("requeue example is not a copy-pasteable command ({error}): {command}")
    });
    let prefix_words: Vec<&str> = prefix.split(' ').collect();
    assert!(
        words.len() > prefix_words.len()
            && words
                .iter()
                .zip(prefix_words.iter())
                .all(|(word, expected)| word == expected),
        "requeue example does not start with `{prefix}`: {command}"
    );
    let input = wire_input(spec, &words[prefix_words.len()..], command);
    let positional = spec
        .cli_params()
        .find(|(_, binding)| matches!(binding.kind, CliArgKind::Positional))
        .map(|(param, _)| param.name)
        .unwrap_or_else(|| panic!("requeue CLI contract has no positional argument"));
    assert_eq!(
        input.get(positional).and_then(Value::as_str),
        Some(task_id),
        "requeue example must name task {task_id}: {command}"
    );
    for (param, binding) in spec.cli_params() {
        let required = (param.required && param.default.is_none()) || binding.required;
        let CliArgKind::Flag { .. } = binding.kind else {
            continue;
        };
        if !required || matches!(param.param_type, ParamType::Switch) {
            continue;
        }
        let Some(value) = input.get(param.name).and_then(Value::as_str) else {
            panic!("requeue example omits required {}: {command}", param.name);
        };
        assert!(
            value.starts_with('<') && value.ends_with('>') && value.len() > 2,
            "required {} must be a placeholder, not {value:?}: {command}",
            param.name
        );
        let quoted = [format!("'{value}'"), format!("\"{value}\"")];
        assert!(
            quoted.iter().any(|form| command.contains(form)),
            "required {} must be quoted so `<` is not shell redirection: {command}",
            param.name
        );
    }
    spec.parse_input(Value::Object(input))
        .unwrap_or_else(|error| {
            panic!("requeue example fails the CLI argument contract ({error}): {command}")
        });
}

fn wire_input(
    spec: &orbit_common::governance::operation::OperationSpec<TaskVerb>,
    args: &[String],
    command: &str,
) -> Map<String, Value> {
    let params: Vec<_> = spec.cli_params().collect();
    let positionals: Vec<_> = params
        .iter()
        .copied()
        .filter(|(_, binding)| matches!(binding.kind, CliArgKind::Positional))
        .collect();
    let mut input = Map::new();
    let mut seen = Vec::new();
    let mut positional_at = 0;
    let mut index = 0;
    while index < args.len() {
        let word = &args[index];
        if let Some(body) = word.strip_prefix("--") {
            if body.is_empty() {
                panic!("requeue example has a bare `--`: {command}");
            }
            let (name, inline) = body
                .split_once('=')
                .map(|(name, value)| (name, Some(value.to_string())))
                .unwrap_or((body, None));
            let Some((param, binding)) = params
                .iter()
                .copied()
                .find(|(_, binding)| flag_names(*binding).contains(&name))
            else {
                panic!("requeue example has unknown flag --{name}: {command}");
            };
            if seen.contains(&param.name) {
                panic!("requeue example repeats {name}: {command}");
            }
            seen.push(param.name);
            let CliArgKind::Flag { .. } = binding.kind else {
                panic!("--{name} is not a flag on the requeue contract");
            };
            let value = if param.param_type == ParamType::Switch {
                if inline.is_some() {
                    panic!("requeue switch --{name} takes no value: {command}");
                }
                index += 1;
                Value::Bool(true)
            } else if let Some(value) = inline {
                index += 1;
                Value::String(value)
            } else {
                index += 1;
                let Some(value) = args.get(index) else {
                    panic!("requeue flag --{name} needs a value: {command}");
                };
                index += 1;
                Value::String(value.clone())
            };
            if !param.is_cli_only() {
                input.insert(param.name.to_string(), value);
            }
        } else if word.starts_with('-') {
            panic!("requeue example has a short flag {word}: {command}");
        } else {
            let Some((param, _)) = positionals.get(positional_at).copied() else {
                panic!("requeue example has an extra argument {word}: {command}");
            };
            positional_at += 1;
            if seen.contains(&param.name) {
                panic!("requeue example repeats {}: {command}", param.name);
            }
            seen.push(param.name);
            if !param.is_cli_only() {
                input.insert(param.name.to_string(), Value::String(word.clone()));
            }
            index += 1;
        }
    }
    for (param, binding) in &params {
        let required = (param.required && param.default.is_none()) || binding.required;
        if required && !seen.contains(&param.name) {
            panic!("requeue example omits required {}: {command}", param.name);
        }
    }
    input
}

fn flag_names(binding: orbit_common::governance::operation::CliBinding) -> Vec<&'static str> {
    match binding.kind {
        CliArgKind::Flag {
            long,
            aliases,
            visible_aliases,
            ..
        } => {
            let mut names = vec![long];
            names.extend(aliases.iter().copied());
            names.extend(visible_aliases.iter().copied());
            names
        }
        CliArgKind::Positional | CliArgKind::Actions(_) => Vec::new(),
    }
}
