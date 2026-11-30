//! Render and edit curated rule Markdown while preserving surrounding text.

use super::rules::{
    CorpusDecisionRule, CorpusRuleStatus, OPERATOR_AUTO, rule_fences, rules_section,
};
use crate::application::task::corpus_path;

/// Replace `auto` on the rule `rule_ref` (`rule` or `topic/rule`) inside `markdown`.
/// Returns the rewritten document and the rule. `auto_set_by` is `operator`
/// only when `auto` is true; turning auto off clears it.
pub fn set_rule_auto_in_markdown(
    markdown: &str,
    rule_ref: &str,
    auto: bool,
) -> Option<(String, CorpusDecisionRule)> {
    let (topic, rule_id) = rule_ref.split_once('/').unwrap_or((rule_ref, rule_ref));
    if !corpus_path::valid_corpus_slug(rule_id) || !corpus_path::valid_corpus_slug(topic) {
        return None;
    }
    let section = rules_section(markdown)?;
    let (start, end, mut rule) = rule_fences(section)
        .into_iter()
        .find(|(_, _, rule)| rule.id == rule_id)?;
    if rule.status != CorpusRuleStatus::Current {
        return None;
    }
    rule.auto = auto;
    rule.auto_set_by = auto.then(|| OPERATOR_AUTO.to_string());
    let fence = &section[start..end];
    let newline = if fence.contains("\r\n") { "\r\n" } else { "\n" };
    let mut replacement = String::new();
    let mut found_auto = false;
    let mut found_actor = false;
    let mut found_closing = false;
    for line in fence.split_inclusive('\n') {
        let content = line.trim_end_matches(['\r', '\n']);
        let ending = &line[content.len()..];
        if content.starts_with("auto:") {
            replacement.push_str(if auto { "auto: true" } else { "auto: false" });
            replacement.push_str(ending);
            found_auto = true;
        } else if content.starts_with("auto_set_by:") {
            if auto {
                replacement.push_str("auto_set_by: \"operator\"");
                replacement.push_str(ending);
            }
            found_actor = true;
        } else if content.trim() == "```" {
            if !found_auto {
                replacement.push_str(if auto { "auto: true" } else { "auto: false" });
                replacement.push_str(newline);
            }
            if auto && !found_actor {
                replacement.push_str("auto_set_by: \"operator\"");
                replacement.push_str(newline);
            }
            replacement.push_str(line);
            found_closing = true;
        } else {
            replacement.push_str(line);
        }
    }
    if !found_closing {
        if !replacement.ends_with('\n') {
            replacement.push_str(newline);
        }
        if !found_auto {
            replacement.push_str(if auto { "auto: true" } else { "auto: false" });
            replacement.push_str(newline);
        }
        if auto && !found_actor {
            replacement.push_str("auto_set_by: \"operator\"");
            replacement.push_str(newline);
        }
        replacement.push_str("```");
        replacement.push_str(newline);
    }
    // Refuse forms we cannot safely edit as top-level lines (e.g. flow YAML).
    let replacement_rule = rule_fences(&replacement).into_iter().next()?.2;
    if replacement_rule != rule {
        return None;
    }
    let section_start = section.as_ptr() as usize - markdown.as_ptr() as usize;
    let mut out = markdown[..section_start + start].to_string();
    out.push_str(&replacement);
    out.push_str(&markdown[section_start + end..]);
    Some((out, rule))
}
