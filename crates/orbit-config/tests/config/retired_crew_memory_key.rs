//  Crew memory's retired switch through the public loader: a config that
//  still sets `crew_memory.enabled` loads, warns that the key is deprecated
//  and ignored, and is not reported as unknown.

#[test]
fn crew_memory_enabled_key_loads_with_a_deprecation_warning() {
    let (_config, logs) = load_workspace("[crew_memory]\nenabled = true\n");

    assert!(
        logs.lines().any(|line| line.contains("crew_memory.enabled")
            && line.contains("config key is deprecated")),
        "the retired key warns as deprecated: {logs}"
    );
    assert!(
        !logs.lines().any(|line| line.contains("unknown config key")),
        "the retired key is not reported as unknown: {logs}"
    );
    admit_settable_config_key("crew_memory.enabled").expect_err("the retired key is not settable");
}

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
