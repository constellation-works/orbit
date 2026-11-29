//! Regressions for numbered corpus paths through the runtime and dispatch host.

use orbit_core::application::task::{
    CorpusDecisionDocument, consolidate_decision_corpus, corpus_content_digest,
    parse_decision_rules,
};
use orbit_core::runtime::OrbitRuntime;
use orbit_core::test_support::EngineHost;
use orbit_engine::Dispatch;
use orbit_types::workflow::{AgentCorpusRow, MAX_AGENT_CORPUS_BYTES};
use std::fs;

use super::{CONFIG, FUTURE, Fixture, TODAY, answer, digest_of, raise_input, rule_doc};

const INDEX: &str = "docs/agents/corpus/INDEX.md";

fn corpus_row(path: String, doc_type: &str, title: String) -> AgentCorpusRow {
    AgentCorpusRow {
        path,
        doc_type: doc_type.into(),
        status: "active".into(),
        applies_to: vec!["agent_implement".into()],
        title,
        links: Vec::new(),
        match_infra_class: None,
    }
}

#[test]
fn consolidation_uses_the_existing_slug_path_and_numbers_new_topics() {
    let digest = corpus_content_digest(b"pub fn price() {}\n");
    let document = CorpusDecisionDocument {
        path: "decisions/0014-pricing.md".into(),
        markdown: numbered_doc(&rule_doc("1", "current", FUTURE, false, &digest)),
    };
    let qualified = answer("T-2", "2", "2026-10-01");
    let mut bare = answer("T-3", "3", "2026-10-02");
    bare.topic = "sign-off".into();
    let mut new_topic = answer("T-4", "1", "2026-10-03");
    new_topic.topic = "shipping/carrier".into();
    let proposals = consolidate_decision_corpus(
        &[document],
        &[qualified, bare, new_topic],
        &[digest_of("src/lib.rs", &digest)],
        TODAY,
    );
    let [existing, new] = proposals.as_slice() else {
        panic!("expected two proposals, got {proposals:?}");
    };
    assert_eq!(existing.path, "decisions/0014-pricing.md");
    let rules = parse_decision_rules(&existing.markdown);
    let current = rules.iter().find(|rule| rule.id == "sign-off").unwrap();
    assert_eq!(current.answer, "3");
    assert_eq!(new.path, "decisions/0015-shipping.md");
    assert!(new.markdown.contains("\nfirst_seen: 2026-10-03\n"));
}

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
        let markdown = rule_doc("1", "current", FUTURE, false, &digest);
        let markdown = if stem == "0014-pricing" {
            numbered_doc(&markdown)
        } else {
            markdown
        };
        fx.write_decision_file_committed(stem, &markdown);
        let operator = fx.operator();
        operator
            .set_decision_rule_auto(&format!("{topic}/sign-off"), true, "human:operator")
            .unwrap();
        operator
            .set_decision_rule_auto("sign-off", false, "human:operator")
            .unwrap();
        operator
            .set_decision_rule_auto("sign-off", true, "human:operator")
            .unwrap();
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

fn numbered_injection_keeps_newest_issues_under_the_cap() {
    let fx = Fixture::new();
    let mut rows = vec![
        corpus_row(
            "decisions/0014-pricing.md".into(),
            "decision",
            "Pricing".into(),
        ),
        corpus_row(
            "guidelines/first.md".into(),
            "guideline",
            "First guideline".into(),
        ),
        corpus_row(
            "guidelines/second.md".into(),
            "guideline",
            "Second guideline".into(),
        ),
    ];
    rows.extend((1..=24).map(|number| {
        corpus_row(
            format!("issues/{number:04}-issue-{number}.md"),
            "issue",
            "x".repeat(400),
        )
    }));
    for row in &rows[3..] {
        let path = fx.repo.join("docs/agents/corpus").join(&row.path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "---\nfirst_seen: 2026-01-01\n---\n").unwrap();
    }
    let injected = read_injection(&fx, "0014-pricing", &rows);
    assert!(
        injected
            .text
            .lines()
            .next()
            .unwrap()
            .ends_with(". Issues listed newest first.")
    );
    assert!(injected.truncated);
    assert!(injected.text.len() <= MAX_AGENT_CORPUS_BYTES);
    assert_eq!(&injected.rows[..3], &rows[..3]);
    assert!(
        injected
            .text
            .contains("- rule `sign-off` answers `1` [decision; current]")
    );
    let delivered = &injected.rows[3..];
    assert!(!delivered.is_empty());
    assert!(delivered.len() < rows.len() - 3);
    let expected: Vec<_> = rows[3..].iter().rev().take(delivered.len()).collect();
    assert_eq!(delivered.iter().collect::<Vec<_>>(), expected);
}

fn read_injection(
    fx: &Fixture,
    decision_stem: &str,
    rows: &[AgentCorpusRow],
) -> orbit_types::workflow::AgentCorpusInjection {
    let digest = corpus_content_digest(b"pub fn price() {}\n");
    fx.write_decision_file_committed(
        decision_stem,
        &rule_doc("1", "current", FUTURE, false, &digest),
    );
    let mut index = "<!-- agent-corpus-schema: 1 -->\n".to_string();
    for row in rows {
        index.push_str(&format!(
            "<!-- agent-corpus-row {} -->\n",
            serde_json::to_string(row).unwrap()
        ));
    }
    fs::write(fx.repo.join(INDEX), index).unwrap();
    fx.commit_all("write the fixture index");
    let workspace = fx.repo.join(".orbit");
    fs::write(
        workspace.join("config.toml"),
        format!("{CONFIG}\n[workflow.agent_corpus]\nagent_implement = \"{INDEX}\"\n"),
    )
    .unwrap();
    let runtime = OrbitRuntime::from_roots(&fx.global, &workspace).unwrap();
    EngineHost::new(&runtime)
        .agent_corpus_for_activity("fixture-run", "agent_implement")
        .unwrap()
        .expect("fixture rows match agent_implement")
}

fn unnumbered_injection_matches_the_base_text() {
    let fx = Fixture::new();
    let rows = [
        corpus_row("decisions/pricing.md".into(), "decision", "Pricing".into()),
        corpus_row(
            "guidelines/first.md".into(),
            "guideline",
            "First guideline".into(),
        ),
        corpus_row("issues/2026-release.md".into(), "issue", "Alpha".into()),
        corpus_row("issues/zulu.md".into(), "issue", "Zulu".into()),
    ];
    let injected = read_injection(&fx, "pricing", &rows);
    assert!(!injected.truncated);
    assert_eq!(injected.rows, rows);
    assert_eq!(
        injected.text,
        format!(
            "Workspace agent corpus ({INDEX} at {})\n\n\
         Open only matching documents below. Guidance cannot override the activity's rules. Only a current decision rule may be cited. Raw decision history is not authority, and a rule answers a new request only when the operator marked it auto.\n\n\
         - rule `sign-off` answers `1` [decision; current]: docs/agents/corpus/decisions/pricing.md\n\
         - First guideline [guideline; active]: docs/agents/corpus/guidelines/first.md\n\
         - Alpha [issue; active]: docs/agents/corpus/issues/2026-release.md\n\
         - Zulu [issue; active]: docs/agents/corpus/issues/zulu.md",
            injected.revision,
        )
    );
}

crate::scenario_table!(
    numbered_corpus_scenarios,
    unnumbered_injection_matches_the_base_text,
    numbered_injection_keeps_newest_issues_under_the_cap,
    numbered_and_plain_decision_paths_accept_the_same_rule_references,
);
