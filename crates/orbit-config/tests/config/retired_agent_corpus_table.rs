//  After Wave 1 compat purge, `[workflow.agent_corpus]` is an ordinary unknown
//  table: loading warns about it as unknown and ignores it, and
//  `admit_settable_config_key` refuses it.

#[test]
fn agent_corpus_table_loads_as_unknown_and_is_not_settable() {
    if !isolated("agent_corpus_table_loads_as_unknown_and_is_not_settable") {
        return;
    }
    for body in [
        "[workflow.agent_corpus]\nagent_implement = 'docs/agents/corpus/INDEX.md'\n",
        "[workflow.agent_corpus]\nagent_implement = false\n",
    ] {
        let (_config, logs) = load_workspace(body);
        assert!(
            logs.contains("unknown config key") && logs.contains("workflow.agent_corpus"),
            "the purged table warns as unknown: {logs}"
        );
    }
    admit_settable_config_key("workflow.agent_corpus").expect_err("unknown table");
}
