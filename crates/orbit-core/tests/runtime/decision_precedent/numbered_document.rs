//! Numbered and legacy decision documents resolve the same rule references.

use orbit_core::app::task;
use orbit_core::app::task::corpus_content_digest;

use super::{FUTURE, Fixture, raise_input, rule_doc};

fn numbered_doc(markdown: &str) -> String {
    markdown.replacen("---\n", "---\nfirst_seen: 2026-01-01\n", 1)
}

fn numbered_and_plain_decision_paths_accept_the_same_rule_references() {
    for (stem, topic) in [
        ("pricing", "pricing"),
        ("0014-pricing", "pricing"),
        ("2026-release", "2026-release"),
    ] {
        let fx = Fixture::new();
        let digest = corpus_content_digest(b"pub fn price() {}\n");
        let markdown = rule_doc("Raise the price 10%", "current", FUTURE, false, &digest);
        let markdown = if stem == "0014-pricing" {
            numbered_doc(&markdown)
        } else {
            markdown
        };
        fx.write_decision_file_committed(stem, &markdown);
        let operator = fx.operator();
        task::set_decision_rule_auto(
            operator.base(),
            &format!("{topic}/sign-off"),
            true,
            "human:operator",
        )
        .unwrap();
        task::set_decision_rule_auto(operator.base(), "sign-off", false, "human:operator").unwrap();
        task::set_decision_rule_auto(operator.base(), "sign-off", true, "human:operator").unwrap();
        fx.commit_all("approve the fixture rule");
        for topic in [format!("{topic}/sign-off"), "sign-off".into()] {
            let task = fx.task(&format!("Sign off on {topic}"));
            let result = fx
                .raise(raise_input(&task, "Which price do we ship?", Some(&topic)))
                .unwrap();
            assert_eq!(
                result["resolution"]["answer_id"], "1",
                "{stem} {topic}: {result}"
            );
        }
    }
}

crate::scenario_table!(
    numbered_corpus_scenarios,
    numbered_and_plain_decision_paths_accept_the_same_rule_references,
);
