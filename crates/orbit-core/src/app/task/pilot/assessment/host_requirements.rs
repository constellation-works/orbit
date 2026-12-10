//! Native OS, machine and UI requirements from pilot assessments.

use orbit_engine::DispatchError;
use orbit_types::task::{ExecutionLocation, HostOs};
use orbit_types::tool::CLAIMED_OWNER_TOOLS;
use serde_json::Value;
use std::path::Path;

use crate::app::task::pilot::post_deploy::PostDeployRequirement;
use crate::app::task::pilot::source::SourceSnapshot;
use crate::app::task::pilot::{MachineRequirement, NativeOsRequirement};
use crate::app::task::validation_tool::{names_tool, positive_criteria_sentences};

/// OS and native-facility tokens a criterion must name before `required_os`
/// may cite it. Matched as ASCII case-insensitive tokens, so a portable
/// word such as "machine" is not read as "mac".
const NATIVE_FACILITY_TERMS: &[&str] = &[
    "mac",
    "macos",
    "darwin",
    "seatbelt",
    "sandbox-exec",
    "linux",
    "bwrap",
    "bubblewrap",
    "windows",
    "launchd",
    "systemd",
    "keychain",
    "cgroup",
];

const NON_HOST_OWNER_NOUNS: &[&str] = &[
    "tasks", "task", "records", "record", "sign-off", "signoff", "approval", "review", "decision",
    "external", "bridge",
];

const EXECUTION_OR_MEASUREMENT_CUES: &[&str] = &[
    "run",
    "runs",
    "running",
    "execute",
    "executes",
    "executing",
    "executed",
    "measure",
    "measures",
    "measuring",
    "measured",
    "measurement",
    "measurements",
    "benchmark",
    "benchmarks",
    "benchmarking",
    "benchmarked",
    "time",
    "times",
    "timing",
    "timings",
    "timed",
    "profile",
    "profiles",
    "profiling",
    "profiled",
    "capture",
    "captures",
    "capturing",
    "captured",
    "collect",
    "collects",
    "collecting",
    "collected",
    "scan",
    "scans",
    "scanning",
    "scanned",
    "reproduce",
    "reproduces",
    "reproducing",
    "reproduced",
    "probe",
    "probes",
    "probing",
    "probed",
    "verify",
    "verifies",
    "verifying",
    "verified",
    "validate",
    "validates",
    "validating",
    "validated",
    "check",
    "checks",
    "checking",
    "checked",
    "test",
    "tests",
    "testing",
    "tested",
    "owner-host",
    "owner-host-only",
    "owner-machine",
    "protocol",
    "paired",
    "latency",
    "p95",
    "p50",
    "throughput",
    "live",
];

const NON_BRIDGE_EXECUTION_NOUNS: &[&str] = &[
    "protocol",
    "paired",
    "timing",
    "timings",
    "latency",
    "p95",
    "p50",
    "throughput",
    "benchmark",
    "benchmarks",
    "benchmarking",
    "benchmarked",
    "profile",
    "profiles",
    "profiling",
    "profiled",
    "live",
];

const NEGATION_TOKENS: &[&str] = &[
    "not",
    "never",
    "without",
    "no",
    "neither",
    "nor",
    "except",
    "excluding",
    "outside",
    "instead",
];

/// Inputs for verifying that explicit owner-host criteria are recorded in
/// `required_machine` when an owner machine identity is known.
pub(in crate::app::task::pilot) struct OwnerMachineCheck<'a> {
    pub(in crate::app::task::pilot) action: &'a str,
    pub(in crate::app::task::pilot) task_id: &'a str,
    pub(in crate::app::task::pilot) assessment: &'a Value,
    pub(in crate::app::task::pilot) criteria: &'a [String],
    pub(in crate::app::task::pilot) machine: Option<&'a MachineRequirement>,
    pub(in crate::app::task::pilot) post_deploy: &'a [PostDeployRequirement],
    pub(in crate::app::task::pilot) owner: Option<&'a ExecutionLocation>,
}

/// The pilot's typed native-OS finding: each `required_os` entry names a
/// 1-based criterion of the task's acceptance criteria, the OS whose native
/// host alone can produce its evidence, and that evidence. Absent or empty
/// is no finding. Admission holds only this typed field, never warning prose.
///
/// A criterion that names none of [`NATIVE_FACILITY_TERMS`] cannot justify
/// the finding unless its evidence cites a `#[cfg(target_os = "<os>")]` gate
/// that the pinned source confirms, on an item the criterion names, with
/// `os` equal to that gate, or a repository guide rule the pinned source
/// confirms is triggered by a tag this task carries and only Linux can
/// satisfy (see `guide_gate`). Any other citation is rejected so the repair
/// pilot leaves `required_os` empty instead of holding a portable task on a
/// native host.
pub(in crate::app::task::pilot) fn required_os(
    action: &str,
    task_id: &str,
    assessment: &Value,
    criteria: &[String],
    tags: &[String],
    workspace_root: &Path,
    source: Option<&SourceSnapshot>,
) -> Result<Vec<NativeOsRequirement>, DispatchError> {
    let Some(entries) = assessment
        .get("required_os")
        .filter(|value| !value.is_null())
    else {
        return Ok(Vec::new());
    };
    let invalid = |detail: &str| {
        DispatchError::action_failed(action, format!("task {task_id} required_os {detail}"))
    };
    let mut requirements = Vec::new();
    for entry in entries
        .as_array()
        .ok_or_else(|| invalid("must be an array or null"))?
    {
        let criterion = entry
            .get("criterion")
            .and_then(Value::as_u64)
            .and_then(|criterion| usize::try_from(criterion).ok())
            .filter(|criterion| (1..=criteria.len()).contains(criterion))
            .ok_or_else(|| {
                invalid(&format!(
                    "criterion must be a 1-based index of the task's {} acceptance criteria",
                    criteria.len()
                ))
            })?;
        let os = entry
            .get("os")
            .and_then(Value::as_str)
            .and_then(HostOs::parse)
            .ok_or_else(|| invalid("os must be linux, macos, or windows"))?;
        let evidence = entry
            .get("evidence")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|evidence| !evidence.is_empty())
            .ok_or_else(|| invalid("evidence must be a non-empty string"))?;
        // `criterion` is a checked 1-based index of `criteria`.
        if !criterion_names_native_facility(&criteria[criterion - 1]) {
            match crate::app::task::pilot::cfg_gate::admit_cfg_gate(
                &crate::app::task::pilot::cfg_gate::CfgGateCheck {
                    action,
                    task_id,
                    criterion_index: criterion,
                    criterion: &criteria[criterion - 1],
                    evidence,
                    os,
                    workspace_root,
                    source,
                },
            )? {
                crate::app::task::pilot::cfg_gate::CfgGateDecision::NotCited => {
                    match crate::app::task::pilot::guide_gate::admit_guide_gate(
                        &crate::app::task::pilot::guide_gate::GuideGateCheck {
                            action,
                            task_id,
                            criterion_index: criterion,
                            evidence,
                            os,
                            tags,
                            workspace_root,
                            source,
                        },
                    )? {
                        crate::app::task::pilot::guide_gate::GuideGateDecision::Admit => {}
                        crate::app::task::pilot::guide_gate::GuideGateDecision::NotCited => {
                            return Err(invalid(&format!(
                                "criterion {criterion} names no OS or native facility ({}); leave required_os \
                                 empty for portable criteria",
                                NATIVE_FACILITY_TERMS.join(", ")
                            )));
                        }
                    }
                }
                crate::app::task::pilot::cfg_gate::CfgGateDecision::Admit => {}
            }
        }
        let requirement = NativeOsRequirement { criterion, os };
        if !requirements.contains(&requirement) {
            requirements.push(requirement);
        }
    }
    Ok(requirements)
}

/// Whether `text` names an OS or native facility as a whole token.
fn criterion_names_native_facility(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    NATIVE_FACILITY_TERMS
        .iter()
        .any(|term| contains_native_facility_term(&text, term))
}

fn contains_native_facility_term(text: &str, term: &str) -> bool {
    let mut rest = text;
    while let Some(index) = rest.find(term) {
        let end = index + term.len();
        let before = index == 0 || !is_facility_token_byte(rest.as_bytes()[index - 1]);
        let after = end == rest.len() || !is_facility_token_byte(rest.as_bytes()[end]);
        if before && after {
            return true;
        }
        rest = &rest[index + 1..];
    }
    false
}

/// Letters, digits and `_` continue a token. A hyphen separates one, so
/// `sandbox-exec` is its own term and does not match inside a longer word.
fn is_facility_token_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// The one OS a validated `required_os` finding routes the task to: every
/// requirement names it. Requirements on several OSes name no single host, so
/// they route nothing and stay a hold for an operator to split.
pub(in crate::app::task::pilot) fn routing_os(
    requirements: &[NativeOsRequirement],
) -> Option<HostOs> {
    let os = requirements.first()?.os;
    requirements
        .iter()
        .all(|requirement| requirement.os == os)
        .then_some(os)
}

/// The pilot's typed UI finding: `user_facing_ui` is true when the task's
/// criteria or context files are UI a user sees. Absent or null is false, so
/// an older pilot result still applies. A true finding adds the `ui` tag;
/// nothing removes it.
pub(in crate::app::task::pilot) fn user_facing_ui(
    action: &str,
    task_id: &str,
    assessment: &Value,
) -> Result<bool, DispatchError> {
    match assessment.get("user_facing_ui") {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(finding)) => Ok(*finding),
        Some(_) => Err(DispatchError::action_failed(
            action,
            format!("task {task_id} user_facing_ui must be a boolean or null"),
        )),
    }
}

/// The pilot's typed machine finding: each `required_machine` entry names a
/// 1-based criterion whose evidence only `owner`, the machine that owns this
/// workspace's task store, can produce, and that evidence. Absent or empty is
/// no finding. The entry must name the owner by machine id or name: a pilot
/// cannot route work to a machine this owner does not know.
pub(in crate::app::task::pilot) fn required_machine(
    action: &str,
    task_id: &str,
    assessment: &Value,
    criteria: usize,
    owner: Option<&ExecutionLocation>,
) -> Result<Option<MachineRequirement>, DispatchError> {
    let Some(entries) = assessment
        .get("required_machine")
        .filter(|value| !value.is_null())
    else {
        return Ok(None);
    };
    let invalid = |detail: &str| {
        DispatchError::action_failed(action, format!("task {task_id} required_machine {detail}"))
    };
    let entries = entries
        .as_array()
        .ok_or_else(|| invalid("must be an array or null"))?;
    if entries.is_empty() {
        return Ok(None);
    }
    let owner = owner.ok_or_else(|| {
        invalid(
            "needs this owner's machine identity, and it has none; no other machine can claim \
             its tasks, so leave required_machine empty",
        )
    })?;
    let mut requirement = MachineRequirement {
        criteria: Vec::new(),
        machine_id: owner.machine_id.clone(),
        machine_name: owner.machine_name.clone(),
    };
    for entry in entries {
        let criterion = entry
            .get("criterion")
            .and_then(Value::as_u64)
            .and_then(|criterion| usize::try_from(criterion).ok())
            .filter(|criterion| (1..=criteria).contains(criterion))
            .ok_or_else(|| {
                invalid(&format!(
                    "criterion must be a 1-based index of the task's {criteria} acceptance criteria"
                ))
            })?;
        let machine = entry
            .get("machine")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        let names_owner = machine.eq_ignore_ascii_case(&owner.machine_id)
            || owner
                .machine_name
                .as_deref()
                .is_some_and(|name| machine.eq_ignore_ascii_case(name.trim()));
        if !names_owner {
            let owner_name = owner.machine_name.as_deref().map_or_else(
                || owner.machine_id.clone(),
                |name| format!("{name} ({})", owner.machine_id),
            );
            return Err(invalid(&format!(
                "machine {machine:?} must name this owner, {owner_name}; report a requirement \
                 on another machine in utility_warnings instead"
            )));
        }
        entry
            .get("evidence")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|evidence| !evidence.is_empty())
            .ok_or_else(|| invalid("evidence must be a non-empty string"))?;
        requirement.criteria.push(criterion);
    }
    requirement.criteria.sort_unstable();
    requirement.criteria.dedup();
    Ok(Some(requirement))
}

/// Refuse an assessment whose `required_machine` omits a criterion that
/// explicitly requires execution or measurement on the workspace owner, unless
/// that criterion is typed `post_deploy` or the assessment itself routes away
/// from candidate execution (`host_operational` or `finding_invalid`). When
/// `owner` is absent (`None`), no machine can be named or guessed, so missing
/// owner identity remains governed by `required_machine` above.
pub(in crate::app::task::pilot) fn require_explicit_owner_machine(
    check: &OwnerMachineCheck<'_>,
) -> Result<(), DispatchError> {
    if check.assessment.get("disposition").and_then(Value::as_str) == Some("host_operational")
        || check
            .assessment
            .get("finding_invalid")
            .is_some_and(|value| !value.is_null())
    {
        return Ok(());
    }
    let Some(owner) = check.owner else {
        return Ok(());
    };
    let missing = explicit_owner_host_criteria(check.criteria)
        .into_iter()
        .filter(|criterion| {
            !check
                .machine
                .is_some_and(|requirement| requirement.criteria.contains(criterion))
                && !check
                    .post_deploy
                    .iter()
                    .any(|owed| owed.criterion == *criterion)
        })
        .collect::<Vec<_>>();
    if missing.is_empty() {
        return Ok(());
    }
    let owner_label = owner.machine_name.as_deref().map_or_else(
        || owner.machine_id.clone(),
        |name| format!("{name} ({})", owner.machine_id),
    );
    let label = criteria_label(&missing);
    Err(DispatchError::action_failed(
        check.action,
        format!(
            "task {} required_machine must include {label}, which explicitly requires \
             execution or measurement on the workspace owner; record an entry naming owner \
             {owner_label} with its evidence, or move it to post_deploy if only the deployed \
             build can produce it",
            check.task_id
        ),
    ))
}

/// Format 1-based criterion indices as `criterion N` or `criteria N, M`.
pub(crate) fn criteria_label(criteria: &[usize]) -> String {
    if criteria.len() == 1 {
        format!("criterion {}", criteria[0])
    } else {
        format!(
            "criteria {}",
            criteria
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        )
    }
}

/// 1-based indices of acceptance criteria that explicitly require execution or
/// measurement on the workspace owner host. Portable bridge-capable reads,
/// owner sign-offs, denials, simulated/optional hosts, and post-deploy or
/// post-handoff prose are excluded.
pub(crate) fn explicit_owner_host_criteria(acceptance_criteria: &[String]) -> Vec<usize> {
    positive_criteria_sentences(acceptance_criteria)
        .into_iter()
        .filter_map(|(criterion, _, sentences)| {
            sentences
                .iter()
                .any(|sentence| sentence_requires_owner_host(sentence))
                .then_some(criterion)
        })
        .collect()
}

fn sentence_requires_owner_host(sentence: &str) -> bool {
    let tokens = tokenize_owner_prose(sentence);
    if sentence_excludes_owner_host(&tokens) {
        return false;
    }
    split_and_clauses(sentence)
        .into_iter()
        .any(clause_requires_owner_host)
}

fn sentence_excludes_owner_host(tokens: &[String]) -> bool {
    if has_any_token(
        tokens,
        &[
            "mock",
            "mocked",
            "simulated",
            "fake",
            "stub",
            "stubbed",
            "not_run",
            "post-deploy",
        ],
    ) || mentions_deployed_build_as_subject(tokens)
    {
        return true;
    }
    const EXCLUDED_SEQUENCES: &[&[&str]] = &[
        &["after", "handoff"],
        &["external", "evidence"],
        &["after", "deploy"],
        &["after", "deployment"],
        &["post", "deploy"],
        &["owner", "or", "follower"],
        &["follower", "or", "owner"],
        &["owner", "and", "follower"],
        &["follower", "and", "owner"],
        &["owner", "or", "non-owner"],
        &["non-owner", "or", "owner"],
        &["either", "owner"],
        &["either", "the", "owner"],
        &["any", "host"],
        &["any", "machine"],
        &["any", "executor"],
        &["every", "host"],
        &["all", "hosts"],
    ];
    EXCLUDED_SEQUENCES
        .iter()
        .any(|sequence| contains_token_sequence(tokens, sequence))
}

/// True when a `deployed` token names the build being measured. A `deployed`
/// token that only names a comparison input (`against the deployed release`,
/// `the deployed release as the baseline`) is a reference, so the candidate
/// still runs on the owner before merge.
fn mentions_deployed_build_as_subject(tokens: &[String]) -> bool {
    const COMPARISON_MARKERS: &[&str] = &[
        "against",
        "versus",
        "vs",
        "compare",
        "compared",
        "comparing",
        "comparison",
        "baseline",
        "baselines",
    ];
    // Look four tokens either side of `deployed`: a trailing `baseline` as far out as
    // `with the deployed release as the baseline` counts like a leading `against`.
    const WINDOW: usize = 4;
    tokens
        .iter()
        .enumerate()
        .filter(|(_, token)| token.as_str() == "deployed")
        .any(|(index, _)| {
            let after = &tokens[index + 1..tokens.len().min(index + 1 + WINDOW)];
            let before = &tokens[index.saturating_sub(WINDOW)..index];
            let referenced = has_any_token(before, COMPARISON_MARKERS)
                || has_any_token(after, &["baseline", "baselines"]);
            !referenced
        })
}

fn clause_requires_owner_host(clause: &str) -> bool {
    let tokens = tokenize_owner_prose(clause);
    // The object of a test's assertion describes product behavior, not where
    // the test itself must execute. Retain any host named before that object.
    let assertion = tokens
        .iter()
        .position(|token| token == "that")
        .filter(|&index| {
            has_any_token(&tokens[..index], &["test", "tests"])
                && has_any_token(
                    &tokens[..index],
                    &["verify", "verifies", "check", "checks", "assert", "asserts"],
                )
        });
    let positions: Vec<_> = owner_host_positions(&tokens)
        .into_iter()
        .filter(|pos| assertion.is_none_or(|start| *pos < start))
        .collect();
    if positions.is_empty() {
        return false;
    }
    if positions
        .iter()
        .all(|pos| negated_before_position(&tokens, *pos, 6))
    {
        return false;
    }
    if clause_uses_bridge(clause, &tokens) && !has_any_token(&tokens, NON_BRIDGE_EXECUTION_NOUNS) {
        return false;
    }
    clause_has_execution_cue(&tokens, &positions)
}

fn owner_host_positions(tokens: &[String]) -> Vec<usize> {
    let mut positions = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        let next = tokens.get(index + 1).map(String::as_str);
        let after_second = tokens.get(index + 2).map(String::as_str);
        let matches = matches!(
            token.as_str(),
            "owner-host" | "owner-host-only" | "owner-machine"
        ) || (matches!(token.as_str(), "owner" | "owning")
            && matches!(next, Some("host" | "machine")))
            || (token == "workspace"
                && next == Some("owner")
                && !is_non_host_owner_noun(after_second)
                && !preceded_by_from(tokens, index))
            || (index > 0
                && token == "owner"
                && tokens[index.saturating_sub(3)..index]
                    .iter()
                    .any(|prior| prior == "on")
                && !is_non_host_owner_noun(next));
        if matches {
            positions.push(index);
        }
    }
    positions
}

fn is_non_host_owner_noun(token: Option<&str>) -> bool {
    token.is_some_and(|word| NON_HOST_OWNER_NOUNS.contains(&word))
}

fn preceded_by_from(tokens: &[String], index: usize) -> bool {
    tokens[index.saturating_sub(2)..index]
        .iter()
        .any(|prior| prior == "from")
}

fn clause_uses_bridge(clause: &str, tokens: &[String]) -> bool {
    let names_bridge = contains_token_sequence(tokens, &["through", "the", "bridge"])
        || contains_token_sequence(tokens, &["through", "bridge"])
        || contains_token_sequence(tokens, &["via", "the", "bridge"])
        || contains_token_sequence(tokens, &["via", "bridge"])
        || contains_token_sequence(tokens, &["the", "bridge"])
        || contains_token_sequence(tokens, &["owner", "bridge"])
        || has_any_token(tokens, &["claimed-workspace", "claimed-owner"]);
    let names_bridge_tool = CLAIMED_OWNER_TOOLS
        .iter()
        .any(|tool| names_tool(clause, tool))
        || names_tool(clause, "orbit.task.artifact")
        || names_tool(clause, "orbit.notice");
    names_bridge || names_bridge_tool
}

fn clause_has_execution_cue(tokens: &[String], owner_positions: &[usize]) -> bool {
    for (index, token) in tokens.iter().enumerate() {
        let is_cue = EXECUTION_OR_MEASUREMENT_CUES.contains(&token.as_str())
            || (token == "only" && owner_positions.iter().any(|pos| pos.abs_diff(index) <= 3))
            || (matches!(token.as_str(), "require" | "requires" | "requiring")
                && owner_positions
                    .iter()
                    .any(|pos| *pos > index && pos - index <= 4));
        if is_cue && !negated_before_position(tokens, index, 3) {
            return true;
        }
    }
    false
}

fn negated_before_position(tokens: &[String], index: usize, window: usize) -> bool {
    tokens[index.saturating_sub(window)..index]
        .iter()
        .any(|token| NEGATION_TOKENS.contains(&token.as_str()))
}

fn has_any_token(tokens: &[String], targets: &[&str]) -> bool {
    tokens.iter().any(|token| targets.contains(&token.as_str()))
}

fn contains_token_sequence(tokens: &[String], sequence: &[&str]) -> bool {
    !sequence.is_empty()
        && tokens.windows(sequence.len()).any(|window| {
            window
                .iter()
                .map(String::as_str)
                .eq(sequence.iter().copied())
        })
}

fn split_and_clauses(sentence: &str) -> Vec<&str> {
    let lower = sentence.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut clauses = Vec::new();
    let mut start = 0usize;
    let mut index = 0usize;
    while index + 5 <= bytes.len() {
        let is_sep = &bytes[index..index + 5] == b" and "
            || (index + 6 <= bytes.len() && &bytes[index..index + 6] == b", and ");
        if is_sep {
            let advance = if bytes[index] == b',' { 6 } else { 5 };
            clauses.push(&sentence[start..index]);
            start = index + advance;
            index = start;
            continue;
        }
        index += 1;
    }
    clauses.push(&sentence[start..]);
    clauses
}

fn tokenize_owner_prose(text: &str) -> Vec<String> {
    let lowered = text.to_ascii_lowercase().replace('’', "'");
    let mut cleaned = String::with_capacity(lowered.len());
    let chars: Vec<char> = lowered.chars().collect();
    let mut index = 0usize;
    while index < chars.len() {
        if chars[index] == '\''
            && chars.get(index + 1) == Some(&'s')
            && chars
                .get(index + 2)
                .is_none_or(|next| !next.is_ascii_alphanumeric())
        {
            cleaned.push(' ');
            index += 2;
            continue;
        }
        let ch = chars[index];
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            cleaned.push(ch);
        } else {
            cleaned.push(' ');
        }
        index += 1;
    }
    cleaned
        .split_whitespace()
        .map(|token| token.trim_matches(|ch| ch == '-' || ch == '_'))
        .filter(|token| !token.is_empty())
        .map(str::to_string)
        .collect()
}
