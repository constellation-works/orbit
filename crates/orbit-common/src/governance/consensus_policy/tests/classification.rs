//! Selector precedence and the floor: the rules that decide a resident
//! call's consensus list.

use std::collections::BTreeMap;

use crate::governance::consensus_policy::{
    ConsensusList, ConsensusTable, DecidedBy, RuleSource, Selector, consensus_operation,
};

/// One expected classification: the call's inputs, its list and the
/// selector that decided it.
type Case = (
    &'static [(&'static str, &'static str)],
    ConsensusList,
    &'static str,
);

fn overrides(entries: &[(ConsensusList, &str)]) -> Vec<(ConsensusList, Selector)> {
    entries
        .iter()
        .map(|(list, text)| (*list, Selector::parse(text).expect(text)))
        .collect()
}

fn inputs(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
        .collect()
}

#[test]
fn most_specific_selector_wins_ties_go_stricter_and_file_order_is_irrelevant() {
    use ConsensusList::{LeaderApproval, NoApproval, OperatorOnly, QuorumApproval};
    let invoke = "orbit.pipeline.invoke";
    let entries = [
        (QuorumApproval, "orbit.pipeline.invoke job_name=*"),
        (
            LeaderApproval,
            "orbit.pipeline.invoke job_name=store_gc_pipeline",
        ),
        (
            NoApproval,
            "orbit.pipeline.invoke job_name=store_gc_pipeline priority=low",
        ),
        (
            LeaderApproval,
            "orbit.pipeline.invoke job_name=tie priority=high",
        ),
        (
            OperatorOnly,
            "orbit.pipeline.invoke job_name=tie workspace=a",
        ),
    ];
    // (call inputs, expected list, expected deciding selector)
    let cases: &[Case] = &[
        // More pairs beat fewer, even toward a weaker list.
        (
            &[("job_name", "store_gc_pipeline"), ("priority", "low")],
            NoApproval,
            "orbit.pipeline.invoke job_name=store_gc_pipeline priority=low",
        ),
        // An exact value beats `*` at the same pair count, even toward a
        // weaker list.
        (
            &[("job_name", "store_gc_pipeline")],
            LeaderApproval,
            "orbit.pipeline.invoke job_name=store_gc_pipeline",
        ),
        (
            &[("job_name", "worktree_gc_pipeline")],
            QuorumApproval,
            "orbit.pipeline.invoke job_name=*",
        ),
        // Equal specificity: the stricter list wins.
        (
            &[
                ("job_name", "tie"),
                ("priority", "high"),
                ("workspace", "a"),
            ],
            OperatorOnly,
            "orbit.pipeline.invoke job_name=tie workspace=a",
        ),
    ];
    let forward = ConsensusTable::new(&overrides(&entries));
    let mut reversed_entries = entries;
    reversed_entries.reverse();
    let reversed = ConsensusTable::new(&overrides(&reversed_entries));
    for (call, list, selector) in cases {
        for table in [&forward, &reversed] {
            let classified = table.classify(invoke, &inputs(call));
            assert_eq!(classified.list, Some(*list), "{call:?}");
            assert_eq!(
                classified.decided_by,
                DecidedBy::Rule {
                    selector: (*selector).to_string(),
                    source: RuleSource::Override,
                },
                "{call:?}"
            );
        }
    }
    // An unlisted write keeps its shipped default; a read is never classified.
    let comment = forward.classify("orbit.task.update", &inputs(&[("id", "ORB-1")]));
    assert_eq!(comment.list, Some(NoApproval));
    assert_eq!(
        forward
            .classify("orbit.task.show", &BTreeMap::new())
            .decided_by,
        DecidedBy::Read
    );
    // An operation the catalogue does not hold needs leader approval.
    let unknown = forward.classify("vendor.plugin.tool", &BTreeMap::new());
    assert_eq!(
        (unknown.list, unknown.decided_by),
        (Some(LeaderApproval), DecidedBy::NoMatch)
    );
}

#[test]
fn read_only_plugin_tool_is_not_a_consensus_write() {
    let operation = consensus_operation("plugin.tool.read_only").expect("catalogue operation");
    assert!(operation.reads);

    let table = ConsensusTable::new(&[]);
    assert!(
        table
            .rules()
            .iter()
            .all(|rule| rule.selector.operation().id != "plugin.tool.read_only")
    );
    let classification = table.classify("plugin.tool.read_only", &BTreeMap::new());
    assert_eq!(
        (classification.list, classification.decided_by),
        (None, DecidedBy::Read)
    );
    assert!(
        Selector::parse("plugin.tool.read_only")
            .unwrap_err()
            .contains("only reads")
    );
}

#[test]
fn floor_calls_stay_operator_only_and_a_weaker_listing_warns() {
    let weaker = overrides(&[
        (ConsensusList::NoApproval, "orbit.resident.grant"),
        (ConsensusList::LeaderApproval, "config.set key=*"),
        (
            ConsensusList::NoApproval,
            "orbit.decision.answer gate=final_recovery_triage",
        ),
    ]);
    let warnings = ConsensusTable::floor_warnings(&weaker);
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    assert!(warnings[0].contains("orbit.resident.grant"), "{warnings:?}");
    assert!(warnings[1].contains("config.set key=*"), "{warnings:?}");
    let table = ConsensusTable::new(&weaker);
    for (operation, call) in [
        ("orbit.resident.grant", inputs(&[])),
        ("config.set", inputs(&[("key", "decision.council.crews")])),
        (
            "orbit.decision.answer",
            inputs(&[("gate", "resident_authority")]),
        ),
    ] {
        let classified = table.classify(operation, &call);
        assert_eq!(
            classified.list,
            Some(ConsensusList::OperatorOnly),
            "{operation}"
        );
        assert!(
            matches!(classified.decided_by, DecidedBy::Floor(_)),
            "{operation}"
        );
    }
    // Off the floor, the operator's list applies.
    let triage = table.classify(
        "orbit.decision.answer",
        &inputs(&[("gate", "final_recovery_triage")]),
    );
    assert_eq!(triage.list, Some(ConsensusList::NoApproval));
    // Unknown operations and inputs are refused with the entry.
    let unknown = Selector::parse("orbit.task.nope").unwrap_err();
    assert!(unknown.contains("orbit.task.nope"), "{unknown}");
    let input = Selector::parse("orbit.pipeline.invoke job=x").unwrap_err();
    assert!(input.contains("`job` is not an input"), "{input}");
}
