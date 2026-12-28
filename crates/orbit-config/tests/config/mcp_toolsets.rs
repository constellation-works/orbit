// [ORB-22711] The retired `agent-invoke` MCP toolset stays loadable: a
// stored `machine.mcp.toolsets` entry naming it is ignored with a warning,
// so hosts that opted in before ORB-20383 keep resolving config after the
// toolset's removal.

fn mcp_toolsets_write_global(root: &Path, body: &str) {
    std::fs::create_dir_all(root).expect("global config directory");
    std::fs::write(root.join("config.toml"), body).expect("global config");
}

fn mcp_toolsets_write_workspace(root: &Path, body: &str) {
    std::fs::create_dir_all(root).expect("workspace config directory");
    std::fs::write(root.join("config.toml"), body).expect("workspace config");
}

fn mcp_toolsets_load_with_logs(roots: &ConfigRoots) -> (ResolvedConfig, String) {
    let buffer = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_writer(McpToolsetsCapture(buffer.clone()))
        .with_ansi(false)
        .finish();
    let config = tracing::subscriber::with_default(subscriber, || {
        ResolvedConfig::load(&orbit_common::Env::capture(), roots)
    })
    .expect("retired toolset must not fail config resolution");
    let logs = String::from_utf8(buffer.lock().expect("logs").clone()).expect("utf8 logs");
    (config, logs)
}

#[test]
fn mcp_toolsets_retired_agent_invoke_toolset_is_ignored_with_a_warning() {
    let global = tempfile::tempdir().expect("global directory");
    let workspace = tempfile::tempdir().expect("workspace directory");
    let roots = ConfigRoots::new(global.path(), workspace.path());
    mcp_toolsets_write_global(
        global.path(),
        "[machine.mcp]\ntoolsets = [\"agent-invoke\"]\n",
    );
    mcp_toolsets_write_workspace(workspace.path(), "");

    let (config, logs) = mcp_toolsets_load_with_logs(&roots);
    assert!(
        !config
            .snapshot
            .machine_mcp_toolsets
            .iter()
            .any(|name| name.trim() == "agent-invoke"),
        "the retired entry is ignored: {:?} ({logs})",
        config.snapshot.machine_mcp_toolsets
    );
    assert!(
        logs.contains("agent-invoke") && logs.contains("removed"),
        "the load warns naming the removal: {logs}"
    );
}

#[test]
fn mcp_toolsets_retired_agent_invoke_direct_parse_names_the_removal() {
    let error = "agent-invoke"
        .parse::<orbit_types::tool::McpToolset>()
        .expect_err("a direct parse names the removal instead of unknown toolset");
    let message = error.to_string();
    assert!(
        message.contains("was removed") && message.contains("agent-invoke"),
        "the refusal names the removal: {message}"
    );
}

#[test]
fn mcp_toolsets_retired_agent_invoke_toolset_mixed_with_a_live_toolset_keeps_the_live_one() {
    let global = tempfile::tempdir().expect("global directory");
    let workspace = tempfile::tempdir().expect("workspace directory");
    let roots = ConfigRoots::new(global.path(), workspace.path());
    mcp_toolsets_write_global(
        global.path(),
        "[machine.mcp]\ntoolsets = [\"agent-invoke\", \"leases\"]\n",
    );
    mcp_toolsets_write_workspace(workspace.path(), "");

    let (config, logs) = mcp_toolsets_load_with_logs(&roots);
    assert_eq!(
        config.snapshot.machine_mcp_toolsets,
        vec!["leases".to_string()],
        "only the live entry survives ({logs})"
    );
}

// [ORB-42423] A stored `local` entry keeps loading as a valid name: the
// selection drops it (Local never serves), but existing configs must not fail.
// The `mcp_toolsets_` prefix keeps this file's tests selectable by name: it is
// `include!`d at the config binary's root, so there is no module path to filter on.
#[test]
fn mcp_toolsets_local_name_stays_loadable_in_config() {
    let global = tempfile::tempdir().expect("global directory");
    let workspace = tempfile::tempdir().expect("workspace directory");
    let roots = ConfigRoots::new(global.path(), workspace.path());
    mcp_toolsets_write_global(
        global.path(),
        "[machine.mcp]\ntoolsets = [\"local\", \"runs\"]\n",
    );
    mcp_toolsets_write_workspace(workspace.path(), "");

    let (config, logs) = mcp_toolsets_load_with_logs(&roots);
    assert_eq!(
        config.snapshot.machine_mcp_toolsets,
        vec!["local".to_string(), "runs".to_string()],
        "a stored local entry is kept as written ({logs})"
    );
}
