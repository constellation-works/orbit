//! Parse curated corpus decision rules and match operator-approved precedent.

use chrono::NaiveDate;
use orbit_types::task::DecisionAnswer;
use serde::Deserialize;

use crate::app::task::corpus_path;

pub use super::rendering::set_rule_auto_in_markdown;

const RULES_HEADING: &str = "## Rules";

pub(super) const OPERATOR_AUTO: &str = "operator";

/// Status of one curated rule. Document frontmatter status is a different field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CorpusRuleStatus {
    /// May be cited, and may auto-answer when the operator set `auto`.
    Current,
    /// A dependency changed or `review_by` has passed. Not authority.
    Stale,
    /// A later human answer chose a different option. Not authority.
    Superseded,
}

impl CorpusRuleStatus {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "current" => Some(Self::Current),
            "stale" => Some(Self::Stale),
            "superseded" => Some(Self::Superseded),
            _ => None,
        }
    }
}

/// One human answer a rule cites.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorpusRuleCitation {
    /// Task that recorded the human answer.
    pub task: String,
    /// `YYYY-MM-DD`.
    pub date: String,
    /// Option id the human chose.
    pub option: String,
}

/// A path or config key the rule stops being current without, plus the digest
/// last confirmed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorpusRuleDependency {
    /// `path` or `config`.
    pub kind: String,
    /// Repo-relative path, or a dotted config key.
    pub name: String,
    /// SHA-256 hex of the bytes last confirmed.
    pub digest: String,
}

/// One curated rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorpusDecisionRule {
    /// Stable id inside its topic file.
    pub id: String,
    /// Question pattern this rule answers.
    pub question: String,
    /// Option label the rule chooses.
    pub answer: String,
    /// Why that option is the rule.
    pub why: String,
    /// Human answers the rule was built from.
    pub citations: Vec<CorpusRuleCitation>,
    /// Dependencies last confirmed with this rule.
    pub depends_on: Vec<CorpusRuleDependency>,
    /// Whether the rule may be cited.
    pub status: CorpusRuleStatus,
    /// `YYYY-MM-DD`. Past this date the rule is stale.
    pub review_by: String,
    /// Operator opt-in.
    pub auto: bool,
    /// `operator` when the operator set [`Self::auto`]. Absent otherwise.
    pub auto_set_by: Option<String>,
}

/// A curated decision document. `path` is relative to
/// `docs/agents/corpus/`, such as `decisions/pricing.md`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorpusDecisionDocument {
    /// Path relative to the corpus root.
    pub path: String,
    /// Full markdown, including frontmatter.
    pub markdown: String,
}

/// Current digest of one dependency, supplied by the caller so a test is
/// deterministic and this function writes nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorpusDigest {
    /// `path` or `config`.
    pub kind: String,
    /// Repo-relative path, or a dotted config key.
    pub name: String,
    /// SHA-256 hex.
    pub digest: String,
}

#[derive(Debug, Deserialize)]
struct RuleYaml {
    id: String,
    question: String,
    answer: String,
    why: String,
    #[serde(default)]
    citations: Vec<CitationYaml>,
    #[serde(default)]
    depends_on: Vec<DependencyYaml>,
    status: String,
    review_by: String,
    #[serde(default)]
    auto: bool,
    #[serde(default)]
    auto_set_by: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CitationYaml {
    task: String,
    date: String,
    option: String,
}

#[derive(Debug, Deserialize)]
struct DependencyYaml {
    kind: String,
    name: String,
    digest: String,
}

/// SHA-256 hex of `bytes`.
pub fn corpus_content_digest(bytes: &[u8]) -> String {
    orbit_types::identity::sha256_hex(bytes)
}

/// SHA-256 hex of the config binding `key=value`, or `key=absent`.
pub fn corpus_config_digest(key: &str, value: Option<&str>) -> String {
    let rendered = match value {
        Some(value) => format!("{key}={value}"),
        None => format!("{key}=absent"),
    };
    corpus_content_digest(rendered.as_bytes())
}

/// Rules in `markdown` that may serve as precedent on `today` (`YYYY-MM-DD`).
///
/// A rule qualifies only when its status is `current`, `review_by` is a date
/// that has not passed, and every `depends_on` digest equals the matching
/// entry in `digests`. A missing digest is a change.
pub fn citable_decision_rules(
    markdown: &str,
    today: &str,
    digests: &[CorpusDigest],
) -> Vec<CorpusDecisionRule> {
    parse_decision_rules(markdown)
        .into_iter()
        .filter(|rule| rule_is_citable(rule, today, digests))
        .collect()
}

/// The unique current operator-approved auto rule `topic` names, paired with
/// the `id` of the single offered option whose label matches the rule's
/// approved choice. Anything ambiguous, stale, non-auto, or not matching an
/// offered option label uniquely is `None`.
pub fn match_auto_decision_rule(
    documents: &[CorpusDecisionDocument],
    topic: &str,
    answers: &[DecisionAnswer],
    today: &str,
    digests: &[CorpusDigest],
) -> Option<(CorpusDecisionRule, String)> {
    let candidates: Vec<(&str, CorpusDecisionRule)> = documents
        .iter()
        .flat_map(|document| {
            let slug = decision_document_slug(&document.path, &document.markdown).unwrap_or("");
            citable_decision_rules(&document.markdown, today, digests)
                .into_iter()
                .filter(|rule| rule.auto && rule.auto_set_by.as_deref() == Some(OPERATOR_AUTO))
                .map(move |rule| (slug, rule))
        })
        .collect();
    let rule = if let Some((slug, rule_id)) = topic.split_once('/') {
        if rule_id.contains('/')
            || documents
                .iter()
                .filter(|document| {
                    decision_document_slug(&document.path, &document.markdown) == Some(slug)
                })
                .nth(1)
                .is_some()
        {
            return None;
        }
        candidates
            .into_iter()
            .find_map(|(file, rule)| (file == slug && rule.id == rule_id).then_some(rule))
    } else {
        // A bare topic is a rule id. It answers only when that id appears in
        // exactly one rule across every decision file, whatever its status or
        // auto flag, so a collision anywhere keeps the request open. A file
        // slug is not a topic.
        let id_count = documents
            .iter()
            .flat_map(|document| parse_decision_rules(&document.markdown))
            .filter(|rule| rule.id == topic)
            .count();
        let by_id: Vec<_> = candidates
            .into_iter()
            .filter(|(_, rule)| rule.id == topic)
            .map(|(_, rule)| rule)
            .collect();
        if id_count == 1 {
            by_id.into_iter().next()
        } else {
            None
        }
    }?;
    let wanted = choice_key(&rule.answer);
    let mut matching = answers
        .iter()
        .filter(|answer| choice_key(&answer.label) == wanted);
    let chosen = matching.next()?;
    if matching.next().is_some() {
        return None;
    }
    let answer_id = chosen.id.clone();
    Some((rule, answer_id))
}

fn choice_key(value: &str) -> String {
    collapse(value).to_lowercase()
}

fn rule_is_citable(rule: &CorpusDecisionRule, today: &str, digests: &[CorpusDigest]) -> bool {
    if rule.status != CorpusRuleStatus::Current {
        return false;
    }
    let Ok(review) = NaiveDate::parse_from_str(&rule.review_by, "%Y-%m-%d") else {
        return false;
    };
    let Ok(today) = NaiveDate::parse_from_str(today, "%Y-%m-%d") else {
        return false;
    };
    if review < today {
        return false;
    }
    rule.depends_on.iter().all(|dependency| {
        dependency_name_ok(&dependency.kind, &dependency.name)
            && digest_of(digests, &dependency.kind, &dependency.name)
                .is_some_and(|digest| digest == dependency.digest)
    })
}

fn digest_of<'a>(digests: &'a [CorpusDigest], kind: &str, name: &str) -> Option<&'a str> {
    digests
        .iter()
        .find(|digest| digest.kind == kind && digest.name == name)
        .map(|digest| digest.digest.as_str())
}

pub(super) fn decision_document_slug<'a>(path: &'a str, markdown: &str) -> Option<&'a str> {
    let stem = decision_document_stem(path)?;
    Some(if corpus_path::has_numbering_metadata(markdown) {
        corpus_path::numbered_corpus_stem(stem).map_or(stem, |(_, slug)| slug)
    } else {
        stem
    })
}

fn decision_document_stem(path: &str) -> Option<&str> {
    path.strip_prefix("decisions/")?.strip_suffix(".md")
}

fn collapse(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Rules under `## Rules`, ignoring fences that are not a valid rule.
pub fn parse_decision_rules(markdown: &str) -> Vec<CorpusDecisionRule> {
    let Some(section) = rules_section(markdown) else {
        return Vec::new();
    };
    let mut rules = Vec::new();
    let mut lines = section.lines().peekable();
    while let Some(line) = lines.next() {
        let fence = line.trim();
        if fence != "```yaml" && fence != "```yml" {
            continue;
        }
        let mut body = String::new();
        for inner in lines.by_ref() {
            if inner.trim() == "```" {
                break;
            }
            body.push_str(inner);
            body.push('\n');
        }
        if let Some(rule) = parse_rule_yaml(&body) {
            rules.push(rule);
        }
    }
    rules
}

fn parse_rule_yaml(body: &str) -> Option<CorpusDecisionRule> {
    let parsed: RuleYaml = serde_yaml::from_str(body).ok()?;
    let status = CorpusRuleStatus::parse(&parsed.status)?;
    if !corpus_path::valid_corpus_slug(&parsed.id)
        || parsed.question.trim().is_empty()
        || parsed.answer.trim().is_empty()
    {
        return None;
    }
    let citations = parsed
        .citations
        .into_iter()
        .filter(|citation| {
            !citation.task.trim().is_empty()
                && NaiveDate::parse_from_str(citation.date.trim(), "%Y-%m-%d").is_ok()
                && !citation.option.trim().is_empty()
        })
        .map(|citation| CorpusRuleCitation {
            task: citation.task.trim().to_string(),
            date: citation.date.trim().to_string(),
            option: citation.option.trim().to_string(),
        })
        .collect();
    let depends_on = parsed
        .depends_on
        .into_iter()
        .map(|dependency| CorpusRuleDependency {
            kind: dependency.kind.trim().to_string(),
            name: dependency.name.trim().to_string(),
            digest: dependency.digest.trim().to_string(),
        })
        .collect();
    let auto_set_by = parsed.auto_set_by.and_then(|value| {
        let value = value.trim().to_string();
        (value == OPERATOR_AUTO).then_some(value)
    });
    Some(CorpusDecisionRule {
        id: parsed.id,
        question: collapse(&parsed.question),
        answer: parsed.answer.trim().to_string(),
        why: {
            let why = collapse(&parsed.why);
            if why.is_empty() {
                "The operator chose this option.".to_string()
            } else {
                why
            }
        },
        citations,
        depends_on,
        status,
        review_by: parsed.review_by.trim().to_string(),
        auto: parsed.auto,
        auto_set_by: parsed.auto.then_some(auto_set_by).flatten(),
    })
}

pub(super) fn dependency_name_ok(kind: &str, name: &str) -> bool {
    match kind {
        "path" => {
            !name.is_empty()
                && !name.starts_with('/')
                && !name
                    .split(['/', '\\'])
                    .any(|part| part.is_empty() || part == "." || part == "..")
        }
        "config" => {
            !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-')
        }
        _ => false,
    }
}

pub(super) fn rules_section(markdown: &str) -> Option<&str> {
    let start = markdown.find(RULES_HEADING)? + RULES_HEADING.len();
    let body = &markdown[start..];
    let mut offset = 0;
    for line in body.split_inclusive('\n') {
        if line.starts_with("## ") {
            return Some(&body[..offset]);
        }
        offset += line.len();
    }
    Some(body)
}

// Byte spans are derived from the original lines, including their line endings.
pub(super) fn rule_fences(section: &str) -> Vec<(usize, usize, CorpusDecisionRule)> {
    let mut fences = Vec::new();
    let mut offset = 0;
    let mut opening = None;
    for line in section.split_inclusive('\n') {
        let start = offset;
        offset += line.len();
        let trimmed = line.trim();
        if let Some((fence_start, body_start)) = opening {
            if trimmed == "```" {
                if let Some(rule) = parse_rule_yaml(&section[body_start..start]) {
                    fences.push((fence_start, offset, rule));
                }
                opening = None;
            }
        } else if trimmed == "```yaml" || trimmed == "```yml" {
            opening = Some((start, offset));
        }
    }
    // The reader (`parse_decision_rules`) accepts a final fence whose body
    // runs to the end of the section, so the span editor must too.
    if let Some((fence_start, body_start)) = opening
        && let Some(rule) = parse_rule_yaml(&section[body_start..])
    {
        fences.push((fence_start, section.len(), rule));
    }
    fences
}
