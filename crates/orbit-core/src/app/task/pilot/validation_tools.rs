//! Feasibility check for the tools a task's acceptance criteria name [ORB-11980].
//!
//! Acceptance criteria routinely name the exact tool and transport a
//! validation must use. Nothing compared that wording against the lane that
//! would run the work, so a criterion could demand an MCP call for a CLI-only
//! tool (F2026-09-065) or an operator-reserved tool the implementation
//! allowlist never grants (F2026-09-066). Both contradictions surfaced only
//! after an implementing agent had spent most of a run discovering them, and
//! `required_tools` — the one field that could have granted the tool — is
//! immutable after creation, so by then nothing could repair it in place.
//!
//! This check reads the same canonical data the runtime enforces with: the
//! registered tool surface, the MCP exposure set from
//! [`orbit_tools::canonical_builtin_mcp_tool_definitions`], the implementation
//! activity's tool allowlist, and the governed-operation registry.
//!
//! Preparation itself still completes. An unliftable `required_tools` entry
//! is reported as a `validation_tool_warnings` finding, and that field holds
//! promotion, so a task filed before the filing check is caught before
//! dispatch. Admission separately holds a current operator-reserved
//! requirement for an explicit operator decision:
//!
//! - Prose never grants. A tool named in a criterion stays ungranted;
//!   `required_tools` remains the only grant, and this check merely reports
//!   when the two disagree.
//! - A mention never rejects preparation. A criterion that
//!   quotes an expected denial, or a fixture that names a tool it expects to
//!   be refused, cannot fail preparation.
//!
//! Nothing here proposes widening the MCP surface, relaxing an allowlist, or
//! setting an authority environment variable. The actionable repair for an
//! operator-reserved validation is an operator handoff, not a wider lane.

use orbit_common::governance::authorization::governed_tool;
use orbit_types::task::Task;
use orbit_types::tool::{McpCapability, tool_family};
use orbit_types::workflow::activity_job::{
    ActivityV2Spec, tool_allowed, tools_allowed_by_disallow_list,
};
use serde_json::{Value, json};
use std::collections::BTreeSet;

use crate::app::task::TaskDispatchPort;
use crate::app::task::pilot::{OperatorValidationRequirement, operator_validation_requirements};
use crate::app::task::validation_tool::{
    names_tool, positive_sentences_with_raw, sentence_requires_tool_invocation,
};
use crate::runtime::Run;

/// Owner-mode attachment tool. Claimed mode does not need it: the implement
/// handoff attaches declared `task_artifacts` either way.
const ARTIFACT_ATTACHMENT_TOOL: &str = "orbit.task.artifact:put";

/// Cap on findings reported for one task. A criterion set that contradicts the
/// lane this many times needs rewriting, not a longer list.
const MAX_FINDINGS_PER_TASK: usize = 8;

/// Tool families whose execution depends on credentials Orbit neither holds
/// nor can grant, paired with the precondition to state.
const EXTERNAL_CREDENTIALS: &[(&str, &str)] = &[("github.", "GitHub authentication")];

/// MCP protocol operations. These stay substring matches: a criterion that
/// drives a tool through `tools/call` or `tools/list` is naming the transport.
const MCP_PROTOCOL_MARKERS: &[&str] = &["tools/call", "tools/list"];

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

/// Finding for a criterion that needs an owner or operator sign-off recorded.
/// No implementing lane can record it: `orbit.decision.submit` is operator-only
/// and governance refuses it to agent sessions.
const OWNER_SIGN_OFF_FINDING: &str = "acceptance criterion requires an owner or operator sign-off to be recorded, which no implementing agent can record: `orbit.decision.submit` is operator-only and governance refuses it to agent sessions, so route this validation to an explicit operator handoff instead of expecting the implementing agent to record the decision";

/// Connectors that open a clause about something other than the sentence's
/// subject, such as `and that its log output contains no credentials`. Wording
/// after one describes that other subject, not the call.
const SUBJECT_SHIFT_CONNECTORS: &[&str] = &[
    " and that ",
    " and its ",
    " and their ",
    " and the ",
    " whose ",
];

/// The execution lane a task's validation criteria have to be feasible in.
///
/// Each source is optional because none of them may fail preparation: when a
/// catalog or the registry cannot be read, the dimension it feeds reports
/// nothing rather than guessing.
pub(super) struct ImplementationLane {
    /// Active, agent-facing registered tool names, sorted so findings are
    /// reported in a stable order.
    registered: Vec<String>,
    /// Canonical MCP-advertised names, or `None` when the definition set is
    /// invalid.
    mcp_exposed: Option<BTreeSet<String>>,
    /// The implementation activity's declared allowlist — in deny mode, every
    /// registered tool its disallow list leaves callable — or `None` when the
    /// activity catalog is unavailable.
    baseline: Option<Vec<String>>,
    /// A deny-mode implementation activity's disallow list, which a task's
    /// `required_tools` cannot override.
    disallow_list: Vec<String>,
    /// The implementing activity these findings name, read from the job port
    /// so it stays the activity admission checks.
    activity: String,
    /// Feasibility rules in the resolved pilot activity, when present.
    pilot_rules: Option<String>,
}

impl ImplementationLane {
    pub(super) fn resolve(runtime: &Run) -> Self {
        let activity = crate::app::port::TaskJob(runtime)
            .implementer_activity_name()
            .to_string();
        let mut registered = runtime.host().allowlist_known_tool_names();
        registered.sort();

        let mcp_exposed = orbit_tools::canonical_builtin_mcp_tool_definitions()
            .ok()
            .map(|definitions| {
                definitions
                    .into_iter()
                    .map(|definition| definition.schema.name)
                    .collect()
            });

        let catalog = runtime.host().v2_activity_catalog().ok();
        let pilot_rules = match catalog
            .as_ref()
            .and_then(|catalog| catalog.get("task_pilot"))
        {
            Some(activity) => match &activity.spec {
                ActivityV2Spec::AgentLoop(spec) => {
                    super::feasibility::instruction_digest(&spec.instruction)
                }
                ActivityV2Spec::Deterministic(_) => None,
            },
            // Native prepare/apply callers may have no pilot activity in the
            // catalog. A managed pilot cannot dispatch in that case.
            None => Some(super::feasibility_rules_digest().to_string()),
        };
        let policy = catalog.and_then(|catalog| match &catalog.get(activity.as_str())?.spec {
            ActivityV2Spec::AgentLoop(spec) => Some(match &spec.tool_disallow_list {
                Some(disallow_list) => (
                    tools_allowed_by_disallow_list(
                        disallow_list,
                        registered.iter().map(String::as_str),
                    ),
                    disallow_list.clone(),
                ),
                None => (spec.tools.clone(), Vec::new()),
            }),
            ActivityV2Spec::Deterministic(_) => None,
        });
        let (baseline, disallow_list) = match policy {
            Some((baseline, disallow_list)) => (Some(baseline), disallow_list),
            None => (None, Vec::new()),
        };

        Self {
            registered,
            mcp_exposed,
            baseline,
            disallow_list,
            activity,
            pilot_rules,
        }
    }

    pub(super) fn pilot_rules(&self) -> Option<&str> {
        self.pilot_rules.as_deref()
    }

    /// The lane description the task-pilot prompt reads.
    ///
    /// `None` when the activity catalog could not be read, so the prompt does
    /// not invent an empty tool set. `artifact_attachment.claimed` is the
    /// handoff, which attaches screenshots and other task artifacts whether
    /// or not [`ARTIFACT_ATTACHMENT_TOOL`] is callable.
    pub(super) fn prompt_input(&self) -> Value {
        match &self.baseline {
            Some(tools) => json!({
                "activity": self.activity,
                "tools": tools,
                "artifact_attachment": {
                    "owner": ARTIFACT_ATTACHMENT_TOOL,
                    "owner_granted": tool_allowed(ARTIFACT_ATTACHMENT_TOOL, tools),
                    "claimed": "task_artifacts handoff",
                },
            }),
            None => Value::Null,
        }
    }

    /// Screenshot and task-artifact criteria are feasible when this lane is
    /// known. Owner mode calls [`ARTIFACT_ATTACHMENT_TOOL`] when that tool is
    /// granted. Claimed mode attaches declared files through the handoff even
    /// when the tool is absent, and that handoff is part of the activity, not
    /// a registered tool. An unreadable catalog is not treated as feasible.
    pub(super) fn artifacts_attachable(&self) -> bool {
        self.baseline.is_some()
    }

    /// Findings for an unliftable `required_tools` entry, then for every tool
    /// this task's acceptance criteria positively require.
    ///
    /// Stored requirements are checked with the same classification filing
    /// and dispatch admission use. An unread catalog or an allow-mode
    /// activity has an empty disallow list, so this reports nothing rather
    /// than inventing a refusal. Only acceptance criteria are read for the
    /// remaining findings. They are the task's validation contract; a tool
    /// named in the problem statement describes what broke, not what the
    /// implementing agent has to call.
    pub(super) fn validation_warnings(&self, runtime: &Run, task: &Task) -> Vec<String> {
        let granted = self.baseline.as_ref().map(|baseline| {
            baseline
                .iter()
                .chain(
                    task.required_tools
                        .iter()
                        .filter(|tool| !tool_allowed(tool, &self.disallow_list)),
                )
                .cloned()
                .collect::<Vec<_>>()
        });

        let mut findings = Findings::default();
        for tool in &task.required_tools {
            if let Some(message) = crate::app::port::TaskJob(runtime)
                .unliftable_implementer_requirement(&self.disallow_list, tool)
            {
                findings.push(message);
                if findings.is_full() {
                    return findings.ordered;
                }
            }
        }
        for (sentence, raw_sentence) in positive_sentences_with_raw(task) {
            if requires_owner_sign_off(&sentence) {
                findings.push(OWNER_SIGN_OFF_FINDING.into());
                if findings.is_full() {
                    return findings.ordered;
                }
            }
            for tool in self.tools_named_in(&sentence) {
                self.report(
                    tool,
                    &sentence,
                    &raw_sentence,
                    granted.as_deref(),
                    &mut findings,
                );
                if findings.is_full() {
                    return findings.ordered;
                }
            }
        }
        findings.ordered
    }

    /// Tools this task's implement activity can call: the deny-mode baseline
    /// plus `required_tools` entries the disallow list does not remove.
    fn granted_names(&self, required_tools: &[String]) -> Option<BTreeSet<String>> {
        let baseline = self.baseline.as_ref()?;
        let mut granted = baseline.iter().cloned().collect::<BTreeSet<_>>();
        for tool in required_tools {
            if !tool_allowed(tool, &self.disallow_list) {
                granted.insert(tool.clone());
            }
        }
        Some(granted)
    }

    /// Typed operator requirements use the same positive-mention parser as
    /// warning generation, so quoted denials never become admission holds.
    pub(super) fn operator_requirements(&self, task: &Task) -> Vec<OperatorValidationRequirement> {
        operator_validation_requirements(task, &self.registered)
    }

    /// Matching walks the registered surface rather than scanning for
    /// dotted-looking words, so a name this Orbit does not expose to agents is
    /// simply not a tool mention. That keeps prose from inventing a tool, at
    /// the cost of staying silent on a name only dispatch can resolve — where
    /// `required_tools` admission already rejects it.
    fn tools_named_in<'a>(&'a self, sentence: &str) -> Vec<&'a str> {
        self.registered
            .iter()
            .map(String::as_str)
            .filter(|tool| names_tool(sentence, tool))
            .collect()
    }

    /// Emit one finding per way the lane refuses this tool, so the author sees
    /// which repair applies: restate the transport, declare the tool, or hand
    /// the validation to an operator.
    fn report(
        &self,
        tool: &str,
        sentence: &str,
        raw_sentence: &str,
        granted: Option<&[String]>,
        findings: &mut Findings,
    ) {
        if names_mcp_transport(sentence)
            && self
                .mcp_exposed
                .as_ref()
                .is_some_and(|exposed| !exposed.contains(tool))
        {
            findings.push(format!(
                "acceptance criterion validates `{tool}` over MCP, but `{tool}` is registered CLI-only and is absent from Orbit's canonical MCP tool list; drive it through `orbit tool run {tool}` or restate the criterion — do not widen the MCP surface to match the wording"
            ));
        }

        // Only a criterion that asks the implementer to call the tool is an
        // allowlist requirement. A tool named as the subject whose
        // behaviour, schema or documentation the task changes is proven by
        // the task's own tests or doc check, not by granting the tool, so
        // it must not hold promotion [ORB-23615].
        if sentence_requires_tool_invocation(sentence, tool)
            && granted.is_some_and(|granted| {
                !criterion_tool_allowed(tool, sentence, raw_sentence, &self.registered, granted)
            })
        {
            findings.push(format!(
                "acceptance criterion requires `{tool}`, which the `{}` allowlist does not grant and this task's `required_tools` does not declare; declare it in `required_tools` at creation, because that field is immutable once the task exists",
                self.activity
            ));
        }

        if let Some(finding) = operator_reserved_finding(tool) {
            findings.push(finding);
        }

        // Only a sentence that asks the implementer to invoke the tool against
        // the live credentialed service needs external credentials. A
        // subject-only mention, or an invocation whose own clause states a
        // credential-free run (fake executable, fixture, no live API), stays
        // clear [ORB-25953]. Credential wording elsewhere does not clear it
        // [ORB-25975].
        if sentence_requires_tool_invocation(sentence, tool)
            && let Some((_, credential)) = EXTERNAL_CREDENTIALS
                .iter()
                .find(|(family, _)| tool.starts_with(family))
            && !invocation_states_credential_free_run(sentence, tool, credential)
        {
            findings.push(format!(
                "acceptance criterion requires `{tool}`, whose result depends on {credential} in the executing lane; `required_tools` cannot supply credentials, so state that precondition or hand the check to an operator"
            ));
        }
    }
}

/// Deduplicated, order-preserving, bounded findings for one task.
#[derive(Default)]
struct Findings {
    seen: BTreeSet<String>,
    ordered: Vec<String>,
}

impl Findings {
    fn push(&mut self, finding: String) {
        if !self.is_full() && self.seen.insert(finding.clone()) {
            self.ordered.push(finding);
        }
    }

    fn is_full(&self) -> bool {
        self.ordered.len() >= MAX_FINDINGS_PER_TASK
    }
}

struct ClauseToken {
    clause: usize,
    word: String,
}

/// Associate actions with the preceding tool mention, stopping at the next
/// registered tool. Every mention and every named action must be allowed.
fn criterion_tool_allowed(
    tool: &str,
    masked: &str,
    raw: &str,
    registered: &[String],
    granted: &[String],
) -> bool {
    if tool_family(tool).is_none() {
        return tool_allowed(tool, granted);
    }
    let mut mentions: Vec<_> = registered
        .iter()
        .flat_map(|name| {
            masked
                .match_indices(name.as_str())
                .filter_map(|(index, _)| {
                    let end = index + name.len();
                    let name_char =
                        |ch: char| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.');
                    if masked[..index].chars().next_back().is_some_and(name_char)
                        || masked[end..].chars().next().is_some_and(name_char)
                    {
                        None
                    } else {
                        Some((index, name.as_str()))
                    }
                })
        })
        .collect();
    mentions.sort_unstable_by_key(|(index, _)| *index);
    mentions
        .iter()
        .enumerate()
        .filter(|(_, (_, name))| *name == tool)
        .all(|(i, (start, _))| {
            let end = mentions
                .get(i + 1)
                .map_or(masked.len(), |(index, _)| *index);
            let start_chars = masked[..*start].chars().count();
            let len = masked[*start..end].chars().count();
            let segment: String = raw.chars().skip(start_chars).take(len).collect();
            family_actions_allowed(tool, &segment, granted)
        })
}

fn family_actions_allowed(tool: &str, sentence: &str, granted: &[String]) -> bool {
    let Some(family) = tool_family(tool) else {
        return tool_allowed(tool, granted);
    };
    let actions: Vec<_> = sentence
        .match_indices("action")
        .filter_map(|(index, _)| {
            let before = sentence[..index].chars().next_back();
            if before.is_some_and(|ch| ch.is_ascii_alphanumeric() || ch == '_') {
                return None;
            }
            let after = &sentence[index + "action".len()..];
            let value = if before == Some('"') {
                after
                    .strip_prefix('"')?
                    .trim_start()
                    .strip_prefix(':')?
                    .trim_start()
            } else {
                if !after.starts_with(char::is_whitespace) {
                    return None;
                }
                after.trim_start()
            };
            let quote = value.chars().next()?;
            if !matches!(quote, '"' | '`') || (before == Some('"') && quote != '"') {
                return None;
            }
            let name = value[quote.len_utf8()..].split_once(quote)?.0;
            Some(name)
        })
        .collect();
    if actions.is_empty() {
        tool_allowed(tool, granted)
    } else {
        actions.iter().all(|name| {
            family.action(name).is_some_and(|action| {
                tool_allowed(&family.qualified_action(action.action), granted)
            })
        })
    }
}

/// Whether the clause of `sentence` that names `tool` states that the run
/// needs no `credential`. Only that clause counts: credential wording in
/// another clause describes something else, and wording in another sentence
/// of the criterion is never read here [ORB-25975].
fn invocation_states_credential_free_run(sentence: &str, tool: &str, credential: &str) -> bool {
    invocation_clauses(sentence)
        .into_iter()
        .filter(|clause| names_tool(clause, tool))
        .any(|clause| states_credential_free_run(clause, credential))
}

/// Split `sentence` at subject-shifting connectors. Commas and parentheses do
/// not split, so a list of credential-free wordings still reads as one clause.
fn invocation_clauses(sentence: &str) -> Vec<&str> {
    let lowered = sentence.to_ascii_lowercase();
    let mut cuts: Vec<usize> = SUBJECT_SHIFT_CONNECTORS
        .iter()
        .flat_map(|connector| lowered.match_indices(connector).map(|(index, _)| index))
        .collect();
    cuts.sort_unstable();
    cuts.dedup();

    let mut clauses = Vec::with_capacity(cuts.len() + 1);
    let mut start = 0;
    for cut in cuts {
        clauses.push(&sentence[start..cut]);
        start = cut;
    }
    clauses.push(&sentence[start..]);
    clauses
}

/// Whether `clause` states that the run needs no `credential` — for example,
/// no authentication/credentials needed, no live API call, or an isolated
/// fake/stub/mock executable or fixture.
fn states_credential_free_run(clause: &str, credential: &str) -> bool {
    let padded = format!(" {} ", normalize_prose(clause));
    let credential = normalize_prose(credential);

    let no_credential_phrases = [
        format!(" no {credential} "),
        format!(" without {credential} "),
        format!(" not need {credential} "),
        format!(" not require {credential} "),
        format!(" {credential} is not needed "),
        format!(" {credential} is not required "),
    ];
    if no_credential_phrases
        .iter()
        .any(|phrase| affirmed_by(&padded, phrase))
    {
        return true;
    }

    const CREDENTIAL_FREE_PHRASES: &[&str] = &[
        " no github auth ",
        " without github auth ",
        " not need github auth ",
        " not require github auth ",
        " no authentication ",
        " without authentication ",
        " not need authentication ",
        " not require authentication ",
        " authentication is not needed ",
        " authentication is not required ",
        " no auth ",
        " without auth ",
        " no credentials ",
        " without credentials ",
        " not need credentials ",
        " not require credentials ",
        " credentials are not needed ",
        " credentials are not required ",
        " credential free ",
        " auth free ",
        " no live api ",
        " no live github ",
        " no live call ",
        " no live calls ",
        " no live network ",
        " no live service ",
        " without live api ",
        " without a live api ",
        " without live github ",
        " without calling live ",
        " without hitting live ",
        " without network ",
        " not call live ",
        " not hit live ",
        " not touch live ",
        " not make live ",
        " not make a live ",
        " never calls live ",
        " never hits live ",
        " never makes live ",
        " offline mode ",
        " offline test ",
        " offline fixture ",
        " offline harness ",
        " runs offline ",
        " run offline ",
        " canned response ",
        " canned fixture ",
        " recorded response ",
        " recorded fixture ",
        " golden fixture ",
    ];
    if CREDENTIAL_FREE_PHRASES
        .iter()
        .any(|phrase| affirmed_by(&padded, phrase))
    {
        return true;
    }

    const FAKE_EXECUTABLE_PHRASES: &[&str] = &[
        " fake gh ",
        " fake executable ",
        " fake binary ",
        " fake cli ",
        " fake tool ",
        " fake script ",
        " fake command ",
        " stub gh ",
        " stubbed gh ",
        " stub executable ",
        " stub binary ",
        " stub cli ",
        " mock gh ",
        " mocked gh ",
        " mock executable ",
        " mock binary ",
        " mock cli ",
        " mock server ",
        " mock github ",
        " mocked api ",
        " gh fixture ",
        " fixture gh ",
        " fixture binary ",
        " fixture executable ",
        " fixture script ",
        " fixture response ",
        " fixture data ",
    ];
    FAKE_EXECUTABLE_PHRASES
        .iter()
        .any(|phrase| affirmed_by(&padded, phrase))
}

/// Whether `phrase` occurs in the padded clause as a statement about the run,
/// not inside a negated or requiring predicate.
fn affirmed_by(padded: &str, phrase: &str) -> bool {
    padded
        .match_indices(phrase)
        .any(|(index, _)| !negated_before(&padded[..index]))
}

/// Whether `not` or `never` falls within the three words before a match, so
/// the match negates or requires its own predicate. `must not run without
/// authentication` asks for authentication; it does not state a credential-free
/// run.
fn negated_before(prefix: &str) -> bool {
    prefix
        .split_whitespace()
        .rev()
        .take(3)
        .any(|word| matches!(word, "not" | "never"))
}

/// Normalize prose to lowercase ASCII alphanumeric words separated by single
/// spaces, expanding `n't` contractions so negated requirements match cleanly.
fn normalize_prose(text: &str) -> String {
    let lowered = text.to_ascii_lowercase().replace("n't", " not");
    let mut normalized = String::with_capacity(lowered.len());
    let mut prev_space = true;
    for ch in lowered.chars() {
        if ch.is_ascii_alphanumeric() {
            normalized.push(ch);
            prev_space = false;
        } else if !prev_space {
            normalized.push(' ');
            prev_space = true;
        }
    }
    if normalized.ends_with(' ') {
        normalized.pop();
    }
    normalized
}

/// Split `sentence` into clause-tagged normalized words at `,`, `;`, `(`, `)`,
/// and `: ` (keeping `crate:symbol` or `path:line` intact).
fn prose_clause_tokens(sentence: &str) -> Vec<ClauseToken> {
    let mut tokens = Vec::new();
    let (mut clause, mut chunk_start, bytes) = (0usize, 0usize, sentence.as_bytes());
    let mut push = |chunk: &str, id: usize| {
        for word in normalize_prose(chunk).split_whitespace() {
            tokens.push(ClauseToken {
                clause: id,
                word: word.to_string(),
            });
        }
    };
    for (idx, ch) in sentence.char_indices() {
        let colon_sep = ch == ':'
            && bytes
                .get(idx + 1)
                .is_none_or(|byte| byte.is_ascii_whitespace());
        if matches!(ch, ',' | ';' | '(' | ')') || colon_sep {
            push(&sentence[chunk_start..idx], clause);
            clause += 1;
            chunk_start = idx + ch.len_utf8();
        }
    }
    push(&sentence[chunk_start..], clause);
    tokens
}

/// Whether `sentence` requires an owner or operator sign-off to be recorded or
/// obtained. Each [`SIGN_OFF_TERMS`] match must be unnegated, bound to a nearby
/// [`SIGN_OFF_AUTHORITIES`] word, outside doc/test/meta reporting clauses, and
/// governed by a requirement or active sign-off cue — so a rewritten criterion
/// or a mention of an operator's past approval stays unflagged.
fn requires_owner_sign_off(sentence: &str) -> bool {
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

/// The finding for a tool reserved for a non-agent capability, or `None` when
/// the implementing agent may call it.
fn operator_reserved_finding(tool: &str) -> Option<String> {
    let operation = governed_tool(tool)?;
    (!operation.allowed.contains(&McpCapability::Agent)).then(|| {
        format!(
            "acceptance criterion requires `{tool}`, a governed operation reserved for the {} capability; `required_tools` grants allowlist membership only, so route this validation to an explicit operator handoff instead of expecting the implementing agent to perform it",
            capability_label(operation.allowed)
        )
    })
}

/// Drop the operator-reserved finding for each tool whose every detected
/// criterion mention the pilot classified as the change's subject
/// [ORB-21291]. Such a criterion edits or tests the tool; nobody has to run
/// it, so neither a hold nor this warning applies. A tool with any mention
/// left unclassified, malformed or classified `invoke` keeps its finding.
pub(super) fn drop_subject_operator_warnings(
    assessment: &mut Value,
    lane: &ImplementationLane,
    task: &Task,
) {
    let detected = lane.operator_requirements(task);
    if detected.is_empty() {
        return;
    }
    let invoked = super::admission::invoked_operator_requirements(assessment, detected.clone());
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
        .get_mut(super::VALIDATION_TOOL_WARNINGS)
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
pub(super) fn drop_false_artifact_warnings(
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
    warnings.retain(|warning| match super::promotion::warning_text(warning) {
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

fn capability_label(allowed: &[McpCapability]) -> String {
    allowed
        .iter()
        .map(McpCapability::to_string)
        .collect::<Vec<_>>()
        .join(" or ")
}

fn names_mcp_transport(sentence: &str) -> bool {
    let lowered = sentence.to_ascii_lowercase();
    MCP_PROTOCOL_MARKERS
        .iter()
        .any(|marker| lowered.contains(marker))
        || mcp_transport_word(&lowered)
}

/// `mcp` is the transport only as its own word (`over MCP`, `via MCP`).
/// Inside a path or identifier (`orbit-mcp`, `orbit_mcp`,
/// `crates/orbit-mcp/...`) it names the crate.
fn mcp_transport_word(lowered: &str) -> bool {
    lowered.match_indices("mcp").any(|(index, matched)| {
        let before = lowered[..index].chars().next_back();
        let after = lowered[index + matched.len()..].chars().next();
        !before.is_some_and(is_path_or_identifier_char)
            && !after.is_some_and(is_path_or_identifier_char)
    })
}

fn is_path_or_identifier_char(character: char) -> bool {
    character.is_ascii_alphanumeric() || matches!(character, '_' | '-' | '.' | '/')
}

#[cfg(test)]
mod tests {
    use super::{Findings, ImplementationLane};

    /// The one-sentence criterion that named `orbit.drain.claim.effort` and
    /// `crates/orbit-mcp/src/internal_drain.rs` together. The path's `mcp`
    /// is the crate, not a transport.
    const PATH_AND_CLI_ONLY_TOOL: &str = concat!(
        "`crates/orbit-core/assets/skills/orbit/references/setup/distributed-drain-setup.md` ",
        "lists all six internal drain RPC operations (including `effort` / ",
        "`orbit.drain.claim.effort`) matching `crates/orbit-mcp/src/internal_drain.rs:10-24`, and ",
        "`scripts/plugins/sync-plugin-skills.sh` syncs ",
        "`plugin/skills/orbit/references/setup/distributed-drain-setup.md`.",
    );

    /// The criterion quoted in the task: the `run` parameter takes the
    /// `run_id` value returned by `github.run.list` or `github.run.view`.
    const RETURNED_BY_RUN_PARAMETER: &str = concat!(
        "The `run` parameter description of `github.run.view` and `github.run.logs` states that ",
        "it takes the `run_id` value returned by `github.run.list` or `github.run.view`, and that ",
        "it is passed as `run`.",
    );

    fn lane() -> ImplementationLane {
        let mut registered = vec![
            "github.run.list".to_string(),
            "github.run.logs".to_string(),
            "github.run.view".to_string(),
            "orbit.drain.claim.effort".to_string(),
            "orbit.x".to_string(),
        ];
        registered.sort();
        ImplementationLane {
            registered,
            mcp_exposed: Some(std::collections::BTreeSet::new()),
            baseline: Some(Vec::new()),
            disallow_list: Vec::new(),
            activity: "agent_implement".to_string(),
            pilot_rules: None,
        }
    }

    /// Report through the pilot check with an allowlist that grants nothing.
    fn findings_for(criterion: &str) -> Vec<String> {
        let lane = lane();
        let granted = Vec::<String>::new();
        let mut findings = Findings::default();
        let criteria = [criterion.to_string()];
        for (_, _, sentences) in
            crate::app::task::validation_tool::positive_criteria_sentences(&criteria)
        {
            for sentence in &sentences {
                for tool in lane.tools_named_in(sentence) {
                    lane.report(tool, sentence, sentence, Some(&granted), &mut findings);
                }
            }
        }
        findings.ordered
    }

    fn transport(findings: &[String]) -> bool {
        findings.iter().any(|warning| warning.contains("over MCP"))
    }

    fn missing_tool(findings: &[String]) -> bool {
        findings.iter().any(|warning| {
            warning.contains("allowlist does not grant")
                || warning.contains("GitHub authentication")
        })
    }

    #[test]
    fn path_and_provenance_criteria_do_not_warn_for_transport_or_a_missing_tool() {
        for criterion in [
            PATH_AND_CLI_ONLY_TOOL,
            RETURNED_BY_RUN_PARAMETER,
            "The `orbit-mcp` crate documents `orbit.drain.claim.effort` for operators.",
            "The `orbit_mcp` identifier documents `orbit.drain.claim.effort` for operators.",
            "The description takes the value from `github.run.list`'s output.",
        ] {
            let findings = findings_for(criterion);
            assert!(
                !transport(&findings),
                "transport warning for `{criterion}`: {findings:?}"
            );
            assert!(
                !missing_tool(&findings),
                "missing-tool warning for `{criterion}`: {findings:?}"
            );
        }
    }

    #[test]
    fn transport_protocol_and_invocation_literals_still_warn_when_ungranted() {
        // The four kinds named in the task, using its literal strings:
        // explicit transport (`over MCP`, `via MCP`), protocol calls
        // (`tools/call`, `tools/list`), imperative invocation
        // (`run \`github.run.list\` to …`, `call \`orbit.x\``), and passive
        // invocation (`` `orbit.x` must be invoked to … ``).
        for (criterion, wants_transport, wants_missing) in [
            ("Call `orbit.x` over MCP.", true, true),
            ("Call `orbit.x` via MCP.", true, true),
            ("Call `orbit.x` through tools/call.", true, true),
            ("Call `orbit.x` through tools/list.", true, true),
            (
                "run `github.run.list` to verify the latest workflow run.",
                false,
                true,
            ),
            ("call `orbit.x`.", false, true),
            (
                "`orbit.x` must be invoked to verify the result.",
                false,
                true,
            ),
            ("Read the failing log from `github.run.logs`.", false, true),
            // Exact offline examples kept beside the description variants.
            // `Validate` is not an invocation cue, so only the transport warns.
            ("Validate orbit.drain.claim.effort over MCP.", true, false),
            ("Run github.run.list to fetch the run.", false, true),
            ("`orbit.x` must be invoked to validate.", false, true),
        ] {
            let findings = findings_for(criterion);
            assert_eq!(
                transport(&findings),
                wants_transport,
                "transport for `{criterion}`: {findings:?}"
            );
            assert_eq!(
                missing_tool(&findings),
                wants_missing,
                "missing tool for `{criterion}`: {findings:?}"
            );
        }
    }
}
