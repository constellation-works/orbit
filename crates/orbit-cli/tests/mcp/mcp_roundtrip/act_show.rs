//! End-to-end `orbit_act_show` (direct and federated MCP) and
//! `orbit act show --host <remote>` over loopback SSH.

use super::*;

#[cfg(unix)]
#[test]
fn act_show_reads_local_and_remote_hosts_over_federated_mcp_and_cli() {
    use std::os::unix::fs::PermissionsExt;

    let local = McpWorkspace::init();
    let remote = McpWorkspace::init();
    let (local_id, local_name) = machine_identity(&local.home);
    let (remote_id, remote_name) = machine_identity(&remote.home);

    let local_cfg = r#"
[acts]
machine_approval = "off"
orbit = "single"
script = "single"
free_form = "all"

[[acts.allow]]
line = "make local-install"
cwd = "/srv/checkouts/local"
"#;
    let remote_cfg = r#"
[workflow]
default_crew = "gamma"

[crews.gamma]
provider = "openai"
model = "gpt-5"

[acts]
host_workspace = "ws_remote"
env_pass = ["CARGO_HOME"]
machine_approval = "shadow"
orbit = "single"
script = "quorum"
free_form = "all"
council = ["gamma"]
council_runs = "sandbox"

[acts.council_ceiling]
write_roots = ["/srv/checkouts/remote"]
network = "https"
env_pass = ["CARGO_HOME"]

[[acts.allow]]
line = "git tag -a v* * -m **"
cwd = "/srv/checkouts/remote"
branch = "main"
by = "any"
approval = "quorum"
timeout_seconds = 90
"#;
    let merge_config = |path: &Path, overlay: &str| {
        let existing = fs::read_to_string(path).unwrap_or_default();
        let mut merged: toml_edit::DocumentMut = existing.parse().expect("parse existing config");
        let overlay: toml_edit::DocumentMut = overlay.parse().expect("parse overlay config");
        for (key, item) in overlay.iter() {
            merged.insert(key, item.clone());
        }
        fs::write(path, merged.to_string()).expect("write merged config");
    };
    merge_config(&local.home.join(".orbit/config.toml"), local_cfg);
    merge_config(&remote.home.join(".orbit/config.toml"), remote_cfg);

    // Register remote host with loopback ssh pointing HOME at `remote.home`.
    let bin = McpWorkspace::stub_bin_dir(&local.home);
    fs::create_dir_all(&bin).expect("create stub bin");
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_orbit"), bin.join("orbit"))
        .expect("link orbit binary");
    let ssh = bin.join("ssh");
    fs::write(
        &ssh,
        format!(
            "#!/bin/sh\nfor last; do :; done\nHOME='{}'; export HOME\nexec sh -c \"$last\"\n",
            remote.home.display()
        ),
    )
    .expect("write loopback ssh");
    fs::set_permissions(&ssh, fs::Permissions::from_mode(0o755)).expect("chmod ssh");

    let hosts_toml = format!(
        "schema_version = 1\n\n[[hosts]]\nname = \"remote-box\"\nssh = \"operator@remote-box\"\n\
         machine_id = \"{remote_id}\"\ntask_prefix = \"RMT\"\n"
    );
    fs::write(local.home.join(".orbit/hosts.toml"), hosts_toml).expect("write hosts.toml");

    // Direct MCP exposes strictly read-only orbit_act_show and rejects `host`.
    let mut direct = local.serve();
    let direct_listed = direct.tools_list();
    let direct_tools = tool_names(&direct_listed);
    assert!(direct_tools.contains(&"orbit_act_show"), "{direct_tools:?}");
    assert!(
        !direct_tools
            .iter()
            .any(|name| name.starts_with("orbit_act_") && *name != "orbit_act_show"),
        "unexpected mutation tool in direct surface: {direct_tools:?}"
    );
    let direct_local = direct.call_tool_ok("orbit_act_show", json!({}));
    assert_eq!(direct_local["machine_id"], local_id, "{direct_local}");
    assert_eq!(direct_local["machine_name"], local_name, "{direct_local}");
    assert_eq!(direct_local["machine_approval"], "off", "{direct_local}");
    assert_eq!(
        direct_local["allow"][0]["line"], "make local-install",
        "{direct_local}"
    );
    let err = direct.call_tool_err("orbit_act_show", json!({ "host": "remote-box" }));
    assert_eq!(err["code"], "invalid_input", "{err}");
    drop(direct);

    // Federated MCP reads local (omitted host) and remote (`host: "remote-box"`).
    let mut fed_cmd = local.cmd();
    let path_env = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    fed_cmd.env("PATH", &path_env);
    fed_cmd.args(argv("mcp serve --mode federated"));
    let mut federated = handshake(&mut fed_cmd, "act-show-fed-test", None);
    let fed_listed = federated.tools_list();
    let fed_tools = tool_names(&fed_listed);
    assert!(fed_tools.contains(&"orbit_act_show"), "{fed_tools:?}");
    assert!(
        !fed_tools
            .iter()
            .any(|name| name.starts_with("orbit_act_") && *name != "orbit_act_show"),
        "unexpected mutation tool in federated surface: {fed_tools:?}"
    );
    let fed_local = federated.call_tool_ok("orbit_act_show", json!({}));
    assert_eq!(fed_local["machine_id"], local_id, "{fed_local}");
    assert_eq!(
        fed_local["allow"][0]["line"], "make local-install",
        "{fed_local}"
    );

    let fed_remote = federated.call_tool_ok("orbit_act_show", json!({ "host": "remote-box" }));
    assert_eq!(fed_remote["machine_id"], remote_id, "{fed_remote}");
    assert_eq!(fed_remote["machine_name"], remote_name, "{fed_remote}");
    assert_eq!(fed_remote["host_workspace"], "ws_remote", "{fed_remote}");
    assert_eq!(
        fed_remote["env_pass"],
        json!(["CARGO_HOME"]),
        "{fed_remote}"
    );
    assert_eq!(fed_remote["machine_approval"], "shadow", "{fed_remote}");
    assert_eq!(fed_remote["script"], "quorum", "{fed_remote}");
    assert_eq!(fed_remote["council"], json!(["gamma"]), "{fed_remote}");
    assert_eq!(
        fed_remote["council_ceiling"],
        json!({
            "write_roots": ["/srv/checkouts/remote"],
            "network": "https",
            "env_pass": ["CARGO_HOME"],
        }),
        "{fed_remote}"
    );
    assert_eq!(
        fed_remote["allow"],
        json!([{
            "name": "acts.allow[1]",
            "line": "git tag -a v* * -m **",
            "cwd": "/srv/checkouts/remote",
            "branch": "main",
            "by": "any",
            "approval": "quorum",
            "timeout_seconds": 90,
        }]),
        "{fed_remote}"
    );
    drop(federated);

    // CLI `orbit act show --host remote-box --json` returns the exact same payload.
    let mut cli_cmd = local.cmd();
    cli_cmd.env("PATH", &path_env);
    let cli_out = cli_cmd
        .args(["act", "show", "--host", "remote-box", "--json"])
        .output()
        .expect("run orbit act show --host");
    assert!(
        cli_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&cli_out.stderr)
    );
    let cli_remote: Value = serde_json::from_slice(&cli_out.stdout).expect("parse json");
    assert_eq!(
        cli_remote, fed_remote,
        "CLI --host JSON matches federated MCP"
    );
}
