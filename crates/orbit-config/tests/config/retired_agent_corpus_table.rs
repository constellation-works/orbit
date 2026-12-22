//  A retired `[workflow.agent_corpus]` table loads through the public loader,
//  warns that the key is deprecated, keeps its legacy pilot mapping and is
//  refused by the settable-key check.

#[test]
fn agent_corpus_table_loads_with_a_deprecation_warning() {
    for (body, expected_index) in [
        (
            "[workflow.agent_corpus]\nagent_implement = 'docs/agents/corpus/INDEX.md'\n",
            Some("docs/agents/corpus/INDEX.md"),
        ),
        ("[workflow.agent_corpus]\nagent_implement = false\n", None),
    ] {
        let (config, logs) = load_workspace(body);
        assert!(
            logs.lines()
                .any(|line| line.contains("workflow.agent_corpus")
                    && line.contains("config key is deprecated")),
            "the retired activity setting warns: {logs}"
        );
        assert!(!logs.contains("unknown config key"), "{logs}");
        assert_eq!(
            config
                .legacy_pilot_corpus_mapping
                .get("agent_implement")
                .map(String::as_str),
            expected_index,
        );
    }
    admit_settable_config_key("workflow.agent_corpus").expect_err("deprecated table");
}
