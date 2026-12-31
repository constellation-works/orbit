//! The approver's card for a request whose options carry acts.
//!
//! The approval summary followed by the exact calls and the raiser's words.
//! Commands are printed whole, and every exact input and digest remains in
//! the account below the summary.

use serde_json::Value;
use std::fmt::Write as _;

use super::support::{safe_json, safe_str, text};

/// Whether any option of `request` carries an act.
pub(super) fn has_acts(request: &Value) -> bool {
    options(request).any(|answer| !acts(answer).is_empty())
}

/// The same leading account as the dashboard. Returns whether the whole
/// command was already printed above the rows.
pub(super) fn summary_section(out: &mut String, request: &Value) -> bool {
    let mut all = options(request).flat_map(|answer| acts(answer).iter());
    let single = all.next().filter(|_| all.next().is_none());
    let question = single
        .and_then(|act| act["summary"]["question"].as_str())
        .unwrap_or("Approve these calls?");
    let asker = act_asker(request);
    let _ = write!(
        out,
        "{}\nAsked by {}, as claimed · {}",
        safe_str(question),
        safe_str(asker),
        text(&request["raised_at"]),
    );
    if request["state"] == "open" {
        let _ = write!(out, " · expires {}", text(&request["expires_at"]));
    }
    let command = single
        .filter(|act| act["kind"] == "free_form")
        .and_then(|act| act["command"].as_str());
    if let Some(command) = command {
        let _ = write!(out, "\nline: {}", safe_str(command));
    }
    let recorded_question = request["recorded_question"].as_str().unwrap_or("");
    let recorded = recorded_options(request);
    let has_recorded = !recorded_question.is_empty() || !recorded.is_empty();
    let show_why_attribution = !has_recorded;
    for (index, answer) in options(request).enumerate() {
        for (position, act) in acts(answer).iter().enumerate() {
            if single.is_none() {
                let _ = write!(out, "\n\nOption {}, call {}", index + 1, position + 1);
            }
            summary_rows(out, act, answer, asker, show_why_attribution);
        }
    }
    if has_recorded {
        out.push_str("\nRecorded as:");
        if !recorded_question.is_empty() {
            let _ = write!(out, "\n  Question: “{}”", safe_str(recorded_question));
        }
        for (button, label, consequence) in &recorded {
            let _ = write!(out, "\n  {}: ", safe_str(button));
            if !label.is_empty() {
                let _ = write!(out, "“{}”", safe_str(label));
            }
            if !label.is_empty() && !consequence.is_empty() {
                out.push(' ');
            }
            if !consequence.is_empty() {
                let _ = write!(out, "“{}”", safe_str(consequence));
            }
        }
        let _ = write!(out, "\n  {}", quoted_words_line(asker));
    }
    out.push_str("\n\n");
    command.is_some()
}

fn quoted_words_line(asker: &str) -> String {
    if asker.is_empty() || asker == "an unnamed raiser" || asker.starts_with('“') {
        "Quoted words are the asker’s, as claimed, not checked by Orbit".to_string()
    } else {
        format!(
            "Quoted words are {}’s, as claimed, not checked by Orbit",
            safe_str(asker)
        )
    }
}

fn act_answer_label(request: &Value, answer: &Value, index: usize) -> String {
    let all_options: Vec<&Value> = options(request).collect();
    let mut all_acts = all_options.iter().flat_map(|opt| acts(opt).iter());
    let single = all_acts.next().filter(|_| all_acts.next().is_none());
    let answer_acts = acts(answer);
    if let Some(single) = single {
        if !answer_acts.is_empty() {
            if let Some(label) = single["summary"]["label"].as_str() {
                return label.to_string();
            }
            if single["kind"] == "free_form" {
                return "Run command".to_string();
            }
        }
        if answer_acts.is_empty() && all_options.len() == 2 && answer["option"].is_null() {
            if let Some(decline) = single["summary"]["decline"].as_str() {
                return decline.to_string();
            }
            return if single["kind"] == "free_form" {
                "Don’t run".to_string()
            } else {
                "Don’t allow".to_string()
            };
        }
    }
    let name = format!("option {}", index + 1);
    if answer_acts
        .iter()
        .any(|act| act["kind"] == "script" && act["card"]["grant_and_run"] == true)
    {
        return format!("Grant and run {name}");
    }
    if answer_acts.is_empty() {
        format!("Choose {name}")
    } else {
        format!("Approve {name}")
    }
}

fn recorded_options(request: &Value) -> Vec<(String, String, String)> {
    let mut rows = Vec::new();
    for (index, answer) in options(request).enumerate() {
        let Some(recorded) = answer["recorded_as"].as_object() else {
            continue;
        };
        let label = recorded
            .get("label")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let consequence = recorded
            .get("consequence")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if label.is_empty() && consequence.is_empty() {
            continue;
        }
        rows.push((act_answer_label(request, answer, index), label, consequence));
    }
    rows
}

fn summary_rows(
    out: &mut String,
    act: &Value,
    answer: &Value,
    asker: &str,
    show_why_attribution: bool,
) {
    let summary = &act["summary"];
    let effect = summary["effect"].as_str().unwrap_or_else(|| {
        if act["kind"] == "free_form" {
            "Orbit can’t say what this command does. Read the line."
        } else {
            "Orbit can’t say what this call does. Read the exact call."
        }
    });
    let _ = write!(out, "\nWhat happens: {}", safe_str(effect));
    if let Some(id) = summary["task"]["id"].as_str() {
        let task = &summary["task"];
        let _ = write!(
            out,
            "\nTask: {} ({}) {}",
            safe_str(id),
            text(&task["status"]),
            text(&task["title"]),
        );
    }
    if let Some(location) = summary["command"]["where"].as_str() {
        // The summary carries its own line break between the host/user and
        // workspace/branch lines. Escape each line on its own so that break
        // renders as a break instead of a literal `\n`, while untrusted
        // characters inside a line stay visibly escaped.
        let mut lines = location.split('\n');
        let _ = write!(
            out,
            "\nWhere: {}",
            safe_str(lines.next().unwrap_or_default())
        );
        for line in lines {
            let _ = write!(out, "\n  {}", safe_str(line));
        }
    }
    if let Some(limit) = summary["command"]["time_limit"].as_str() {
        let _ = write!(out, "\nTime limit: {}", safe_str(limit));
    }
    let undo = answer["undo"]["sentence"]
        .as_str()
        .unwrap_or("Orbit can’t tell.");
    let _ = write!(out, "\nUndo: {}", safe_str(undo));
    let instructions = summary["repair_instructions"] == true;
    if let Some(why) = summary["why"].as_str() {
        if show_why_attribution {
            let _ = write!(
                out,
                "\nWhy: “{}” ({})",
                safe_str(why),
                quoted_words_line(asker)
            );
        } else {
            let _ = write!(out, "\nWhy: “{}”", safe_str(why));
        }
        if instructions {
            out.push_str(". Includes repair instructions.");
        }
    } else if instructions {
        out.push_str("\nWhy: Includes repair instructions.");
    }
}

/// Orbit's account of every act of `request`, option by option.
pub(super) fn calls_section(out: &mut String, request: &Value, command_above: bool) {
    let instructions = options(request)
        .flat_map(acts)
        .any(|act| act["summary"]["repair_instructions"] == true);
    out.push_str(if instructions {
        "\n\nExact call and repair instructions"
    } else {
        "\n\nExact call and instructions"
    });
    for (index, answer) in options(request).enumerate() {
        let acts = acts(answer);
        let _ = write!(
            out,
            "\n\nOption {} (`{}`; {}): {}",
            index + 1,
            text(&answer["id"]),
            text(&answer["risk_tier"]),
            match acts.len() {
                0 => "no calls. Approving it runs nothing.".to_string(),
                1 => "1 call, as Orbit reads it.".to_string(),
                count => format!("{count} calls, made in this order, as Orbit reads them."),
            },
        );
        for (position, act) in acts.iter().enumerate() {
            let _ = write!(out, "\n  Call {} of {}", position + 1, acts.len());
            call_lines(out, act, command_above);
            let approval = &act["card"]["approval"];
            if let Some(who) = approval["approval"].as_str() {
                let _ = write!(
                    out,
                    "\n    approval: {} — {}",
                    safe_str(who),
                    text(&approval["reason"])
                );
            }
        }
    }
}

/// The act council on `request`, when one was seated: who sits, by name, how
/// many ballots are in and where the council stands. The record is read as
/// the decision surfaces serve it: while the request is open it carries a
/// ballot count and no ballot, and a tally only where the sealing rule
/// allows one. This section prints the tally only when the record has it and
/// never prints a ballot.
pub(super) fn council_section(out: &mut String, request: &Value) {
    let council = &request["act_council"];
    if !council.is_object() {
        return;
    }
    let panel = &council["panel"];
    let members: Vec<_> = council["members"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|member| member["member"].as_str())
        .map(safe_str)
        .collect();
    let cast = panel["votes_cast"]
        .as_u64()
        .or_else(|| {
            panel["ballots"]
                .as_array()
                .map(|ballots| ballots.len() as u64)
        })
        .unwrap_or(0);
    let _ = write!(
        out,
        "\ncouncil: {} · approval {}{}",
        text(&council["state"]),
        text(&council["approval"]),
        if council["shadow"].as_bool() == Some(true) {
            " · shadow: ballots are recorded and the operator decides"
        } else {
            ""
        },
    );
    let _ = write!(
        out,
        "\n  members, by role: {} ({} seated, {} approval(s) needed)",
        if members.is_empty() {
            "none".to_string()
        } else {
            members.join(", ")
        },
        members.len(),
        panel["required"].as_u64().unwrap_or_default(),
    );
    let _ = write!(out, "\n  ballots cast: {cast} of {}", members.len());
    if let Some(reason) = council["to_operator"].as_str() {
        let _ = write!(out, "\n  handed to the operator: {}", safe_str(reason));
    }
    if let Some(tally) = panel["tally"].as_object() {
        let counts: Vec<String> = tally
            .iter()
            .map(|(verdict, count)| format!("{} {}", safe_str(verdict), safe_json(count)))
            .collect();
        let _ = write!(
            out,
            "\n  tally: {}",
            if counts.is_empty() {
                "no ballots".to_string()
            } else {
                counts.join(" · ")
            }
        );
    } else {
        out.push_str(if council["shadow"].as_bool() == Some(true) {
            "\n  tally: sealed until the operator answers"
        } else {
            "\n  tally: sealed until the council hands the request to you or you answer"
        });
    }
}

/// The raiser's own words for every option of `request`, marked as theirs.
pub(super) fn raiser_section(out: &mut String, request: &Value) {
    let raiser = act_asker(request);
    let _ = write!(
        out,
        "\n\nThe raiser's words (raised by {}, as claimed). Orbit did not write or check these:",
        safe_str(raiser)
    );
    if let Some(question) = request["summary"].as_str() {
        let _ = write!(out, "\n  question: {}", safe_str(question));
    }
    if let Some(topic) = request["topic"].as_str() {
        let _ = write!(out, "\n  topic: {}", safe_str(topic));
    }
    for (index, answer) in options(request).enumerate() {
        let _ = write!(
            out,
            "\n  Option {} (`{}`)\n    label: {}\n    consequence: {}",
            index + 1,
            text(&answer["id"]),
            text(&answer["label"]),
            text(&answer["consequence"]),
        );
        for (position, act) in acts(answer).iter().enumerate() {
            let _ = write!(
                out,
                "\n    reason for call {}: {}",
                position + 1,
                text(&act["reason"])
            );
        }
    }
}

/// One line for each act of an answered request, saying how its call ended.
pub(super) fn rows_section(out: &mut String, request: &Value) {
    let Some(rows) = request["resolution"]["act_apply"]["rows"].as_array() else {
        return;
    };
    for (index, row) in rows.iter().enumerate() {
        let _ = write!(
            out,
            "\ncall {} `{}`: {}",
            index + 1,
            text(&row["tool"]),
            text(&row["state"]),
        );
        if let Some(code) = row["code"].as_str() {
            let _ = write!(out, " ({})", safe_str(code));
        }
        if let Some(message) = row["message"].as_str() {
            let _ = write!(out, " — {}", safe_str(message));
        }
        if let Some(run_id) = row["run_id"].as_str() {
            let _ = write!(out, "\n  run: {}", safe_str(run_id));
        }
        if !row["output"].is_null() {
            let _ = write!(out, "\n  output: {}", safe_json(&row["output"]));
        }
    }
}

fn act_asker(request: &Value) -> &str {
    [
        &request["act_asker"],
        &request["filer"],
        &request["actor"]["label"],
    ]
    .into_iter()
    .filter_map(Value::as_str)
    .find(|name| !name.is_empty())
    .unwrap_or("an unnamed raiser")
}

fn options(request: &Value) -> impl Iterator<Item = &Value> {
    request["answers"].as_array().into_iter().flatten()
}

fn acts(answer: &Value) -> &[Value] {
    answer["acts"].as_array().map_or(&[], Vec::as_slice)
}

/// One call, in the order the approver reads it. An open request's act
/// carries `card`; any other shows the call alone.
fn call_lines(out: &mut String, act: &Value, command_above: bool) {
    let card = &act["card"];
    if act["kind"].as_str() == Some("script") {
        let _ = write!(out, "\n    script: {}", text(&act["script"]));
        input_lines(out, act);
        let _ = write!(out, "\n    digest: {}", text(&act["digest"]));
        if card.is_object() {
            script_card_lines(out, card);
        }
        return;
    }
    if act["kind"].as_str() == Some("free_form") {
        line_lines(out, act, command_above);
        return;
    }
    let _ = write!(out, "\n    tool: {}", text(&act["tool"]));
    if let Some(command) = card["command"].as_str() {
        let _ = write!(out, "\n    command: {}", safe_str(command));
    }
    input_lines(out, act);
    if act["bindings"]
        .as_array()
        .is_some_and(|bindings| !bindings.is_empty())
    {
        let _ = write!(out, "\n    bindings: {}", safe_json(&act["bindings"]));
    }
    let _ = write!(out, "\n    digest: {}", text(&act["digest"]));
    if !card.is_object() {
        return;
    }
    let registry = &card["registry"];
    let hint = |name: &str| match registry[name].as_bool() {
        Some(true) => "yes",
        Some(false) => "no",
        None => "not declared",
    };
    let _ = write!(
        out,
        "\n    the tool: {} · destructive: {} · idempotent: {} · open world: {} · operator-only: {} · plugin: {}",
        if registry["writes"].as_bool() == Some(false) {
            "reads"
        } else {
            "writes"
        },
        hint("destructive"),
        hint("idempotent"),
        hint("open_world"),
        hint("operator_only"),
        safe_str(registry["plugin"].as_str().unwrap_or("no")),
    );
    if let Some(rationale) = registry["rationale"].as_str() {
        let _ = write!(out, "\n    operator-only because: {}", safe_str(rationale));
    }
    match card["targets"]
        .as_array()
        .filter(|targets| !targets.is_empty())
    {
        Some(targets) => {
            out.push_str("\n    targets, read now:");
            for target in targets {
                let _ = write!(out, "\n      {}", text(target));
            }
        }
        None => out.push_str("\n    targets, read now: none the tool routes by id"),
    }
    let _ = write!(out, "\n    preview: {}", text(&card["preview"]));
    let admission = &card["admission"];
    if admission["allowed"].as_bool() == Some(true) {
        out.push_str("\n    dry run: would be admitted");
    } else {
        out.push_str("\n    dry run: would be refused");
        if let Some(denial) = admission["denial"].as_str() {
            let _ = write!(out, " — {}", safe_str(denial));
        }
        let missing: Vec<_> = admission["missing"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(safe_str)
            .collect();
        if !missing.is_empty() {
            let _ = write!(out, " — missing input: {}", missing.join(", "));
        }
    }
}

/// A `free_form` act: the line whole, then what it asks for and, on an open
/// request, where and as whom it would run, read now.
fn line_lines(out: &mut String, act: &Value, command_above: bool) {
    let card = &act["card"];
    let names = |names: &Value| {
        let names: Vec<_> = names
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(safe_str)
            .collect();
        if names.is_empty() {
            "none".to_string()
        } else {
            names.join(", ")
        }
    };
    if !command_above {
        let _ = write!(out, "\n    line: {}", text(&act["command"]));
    }
    if card.is_object() {
        let _ = write!(
            out,
            "\n    host: {} · user: {}",
            safe_str(card["host"].as_str().unwrap_or("this host")),
            safe_str(card["user"].as_str().unwrap_or("not known")),
        );
    }
    let _ = write!(out, "\n    directory: {}", text(&act["cwd"]));
    if card.is_object() {
        if let Some(unavailable) = card["unavailable"].as_object() {
            let _ = write!(
                out,
                "\n    cannot run as raised: {} — {}",
                text(&unavailable["code"]),
                text(&unavailable["message"])
            );
        }
        if let Some(workspace) = card["workspace"].as_str() {
            let _ = write!(
                out,
                "\n    read now: workspace {} · branch {} · head {}",
                safe_str(workspace),
                safe_str(card["branch"].as_str().unwrap_or("none")),
                safe_str(card["head"].as_str().unwrap_or("no commit")),
            );
        }
    }
    if let Some(at_head) = act["at_head"].as_str() {
        let _ = write!(out, "\n    runs only at head: {}", safe_str(at_head));
        if card["at_head_matches"].as_bool() == Some(false) {
            out.push_str(
                " — The directory is not at that commit now. Approving is refused: nothing runs and the request stays open.",
            );
        }
    }
    let _ = write!(out, "\n    environment names: {}", names(&act["env"]));
    let _ = write!(
        out,
        "\n    timeout: {}s",
        safe_json(&act["timeout_seconds"])
    );
    out.push_str(concat!(
        "\n    runs with: the `host` capability, for this one run — `/bin/sh -c`, no sandbox ",
        "profile, a cleared environment, no stdin and no terminal"
    ));
    match card["approved_before"].as_u64() {
        Some(0) | None => {}
        Some(1) => {
            out.push_str("\n    approved before: once. A line run twice belongs in a script")
        }
        Some(times) => {
            let _ = write!(
                out,
                "\n    approved before: {times} times. A line run twice belongs in a script"
            );
        }
    }
    let _ = write!(out, "\n    digest: {}", text(&act["digest"]));
}

/// The act's input, field by field.
fn input_lines(out: &mut String, act: &Value) {
    out.push_str("\n    input:");
    match act["input"].as_object().filter(|input| !input.is_empty()) {
        Some(input) => {
            for (field, value) in input {
                let _ = write!(out, "\n      {}: {}", safe_str(field), safe_json(value));
            }
        }
        None => out.push_str(" (no fields)"),
    }
}

/// What Orbit reads now about a `script` act's script and its grant.
fn script_card_lines(out: &mut String, card: &Value) {
    if let Some(unavailable) = card["unavailable"].as_object() {
        let _ = write!(
            out,
            "\n    script unavailable: {} — {}",
            text(&unavailable["code"]),
            text(&unavailable["message"])
        );
        return;
    }
    if let Some(description) = card["description"].as_str() {
        let _ = write!(out, "\n    description: {}", safe_str(description));
    }
    let _ = write!(out, "\n    entry: {}", text(&card["entry"]));
    match card["args"].as_array() {
        Some(args) if args.is_empty() => out.push_str("\n    arguments: none"),
        Some(args) => {
            let args: Vec<String> = args.iter().map(text).collect();
            let _ = write!(out, "\n    arguments: {}", args.join(" "));
        }
        None => {
            let _ = write!(out, "\n    arguments: {}", text(&card["args"]["error"]));
        }
    }
    let grant = &card["grant"];
    let _ = write!(
        out,
        "\n    grant: {} — {}",
        text(&grant["state"]),
        text(&grant["detail"])
    );
    if let Some(grantor) = grant["grantor"].as_str() {
        let _ = write!(
            out,
            "\n    granted by {} at {} ({})",
            safe_str(grantor),
            text(&grant["granted_at"]),
            text(&grant["provenance"])
        );
    }
    if card["bytes_changed"].as_bool() == Some(true) {
        let _ = write!(
            out,
            "\n    Changed since the act was raised. Approving is refused: nothing runs and the request stays open."
        );
    }
    if card["grant_and_run"].as_bool() != Some(true) {
        let _ = write!(
            out,
            "\n    capabilities: {}",
            capabilities(&card["granted"])
        );
        return;
    }
    out.push_str(concat!(
        "\n    approving it grants the script first, with you as grantor, ",
        "then runs it once (grant and run)"
    ));
    let _ = write!(out, "\n    requested: {}", capabilities(&card["requested"]));
    let _ = write!(out, "\n    granted:   {}", capabilities(&card["granted"]));
    if let Some(diff) = card["diff"]
        .as_str()
        .map(|diff| diff.trim_end_matches('\n'))
        .filter(|diff| !diff.is_empty())
    {
        out.push_str("\n    diff against the granted bytes:");
        for line in diff.split('\n') {
            let _ = write!(out, "\n      {}", safe_str(line));
        }
        if card["diff_truncated"].as_bool() == Some(true) {
            out.push_str("\n      (truncated)");
        }
    }
}

/// One capability set on one line.
fn capabilities(set: &Value) -> String {
    let Some(set) = set.as_object() else {
        return "none".to_string();
    };
    let list = |name: &str| {
        set.get(name)
            .and_then(Value::as_array)
            .filter(|items| !items.is_empty())
            .map(|items| items.iter().map(text).collect::<Vec<_>>().join(", "))
    };
    let mut parts = vec![format!("network {}", text(&set["network"]))];
    if let Some(roots) = list("read_roots") {
        parts.push(format!("read {roots}"));
    }
    if let Some(roots) = list("write_roots") {
        parts.push(format!("write {roots}"));
    }
    if let Some(names) = list("env_pass") {
        parts.push(format!("env {names}"));
    }
    if let Some(seconds) = set.get("timeout_seconds").and_then(Value::as_u64) {
        parts.push(format!("timeout {seconds}s"));
    }
    if let Some(max_files) = set.get("output_max_files").and_then(Value::as_u64) {
        parts.push(format!("≤{max_files} outputs"));
    }
    if let Some(max_file_bytes) = set.get("output_max_file_bytes").and_then(Value::as_u64) {
        parts.push(format!("≤{max_file_bytes} B/output"));
    }
    parts.push(format!("host role {}", text(&set["host_role"])));
    parts.join(" · ")
}
