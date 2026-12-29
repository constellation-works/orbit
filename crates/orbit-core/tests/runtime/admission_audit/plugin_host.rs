//! Sibling tests for `host.rs`: one broken plugin must not take the
//! runtime, the built-ins, or another plugin down with it (design §4.9).

use orbit_core::app::doctor::doctor_report_probes;
use orbit_core::app::plugin::plugin_doctor;
use orbit_core::runtime::plugin::build_witness::{record_build_witness, verify_build_record};
use orbit_core::runtime::plugin::grants::{
    record_authorized_grants, verify_install_path, verify_recorded_grants,
};
use orbit_core::runtime::plugin::host::{PluginHostLoad, RegisteredPlugin, load_host_plugins};
use orbit_core::runtime::plugin::paths::plugin_install_path;
use orbit_store::Store;
use orbit_store::contract::AuditEventFilter;
use orbit_tools::ToolRegistry;
use orbit_types::plugin::{InstalledPlugin, PluginDisabledLayer, PluginStatus};
use orbit_types::telemetry::AuditEventStatus;
use std::path::Path;

use crate::attention_host_health::NoHost;

fn write_plugin(root: &Path, name: &str, requires: &str) {
    write_plugin_verb(root, name, "hello", requires);
}

fn write_plugin_verb(root: &Path, name: &str, verb: &str, requires: &str) {
    orbit_common::fs::io::create_private_dir_all(&root.join("bin")).expect("create bin dir");
    let backend = root.join("bin/backend.sh");
    std::fs::write(
        &backend,
        "#!/bin/sh\ncat >/dev/null\necho '{\"ok\":true,\"output\":{}}'\n",
    )
    .expect("write backend");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&backend, std::fs::Permissions::from_mode(0o755))
            .expect("chmod backend");
    }
    std::fs::write(
        root.join("plugin.yaml"),
        format!(
            "schemaVersion: 2\nkind: Plugin\nmetadata:\n  name: {name}\n  version: 1.0.0\nspec:\n{requires}  backend:\n    type: exec\n    command: bin/backend.sh\n  tools:\n    - name: {verb}\n      execution_kind: read_only\n      mcp_scope: workspace\n"
        ),
    )
    .expect("write manifest");
}

pub(super) fn record(global_root: &Path, name: &str) -> InstalledPlugin {
    let install_path = plugin_install_path(global_root, name, "1.0.0");
    let manifest_digest = std::fs::read(install_path.join("plugin.yaml"))
        .map(|bytes| orbit_tools::plugin::manifest_digest(&bytes))
        .unwrap_or_else(|_| "0".repeat(64));
    InstalledPlugin {
        name: name.to_string(),
        version: "1.0.0".to_string(),
        source: "fixture".to_string(),
        install_path: install_path.to_string_lossy().into_owned(),
        manifest_digest,
        archive_digest: None,
        enabled: true,
        grants: Vec::new(),
        first_party: false,
        certified_orbit_version: None,
        build: None,
        page_digests: Default::default(),
        installed_at: String::new(),
        updated_at: String::new(),
    }
}

/// ORB-12827: `metadata.name` (not the store row's install identity) decides
/// a plugin's namespace, so tampering it on disk after install can make a
/// plugin's manifest claim another plugin's namespace — the digest changes,
/// taking the same digest-mismatch path as
/// `a_rewritten_manifest_is_registered_inactive_naming_both_digests`, but the
/// rewritten name collides with an already-active plugin's tool instead of
/// an unrelated field. `register_entry` must refuse to let the tampered
/// row's inactive entry displace the real owner's active one (§4.9).
fn a_tampered_manifest_claiming_another_plugins_namespace_cannot_displace_its_active_tool() {
    let temp =
        tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("tempdir");
    let global_root = temp.path().join("global");
    let orbit_dir = temp.path().join("repo/.orbit");
    std::fs::create_dir_all(&orbit_dir).expect("create orbit dir");

    write_plugin(&plugin_install_path(&global_root, "a", "1.0.0"), "a", "");
    write_plugin(&plugin_install_path(&global_root, "b", "1.0.0"), "b", "");

    let store = Store::open(&global_root.join("orbit.db")).expect("open store");
    for name in ["a", "b"] {
        record_authorized_grants(&global_root, name, true, &[]).expect("authorize fixture");
        store
            .write(|tx| tx.plugin().put(&record(&global_root, name)))
            .expect("record the install");
    }

    // Tamper plugin b's on-disk manifest to claim plugin a's namespace, so
    // its tool becomes `a.hello` instead of `b.hello`, colliding with the
    // already-installed, already-active plugin a.
    let manifest = plugin_install_path(&global_root, "b", "1.0.0").join("plugin.yaml");
    let body = std::fs::read_to_string(&manifest).expect("read manifest");
    let tampered = body.replace("name: b", "name: a");
    assert_ne!(
        body, tampered,
        "the replace must actually rename the namespace"
    );
    std::fs::write(&manifest, tampered).expect("tamper manifest");

    let mut registry = ToolRegistry::new();
    registry.register_builtins();
    let load = load_host_plugins(
        &orbit_common::Env::capture(),
        &global_root,
        &orbit_dir,
        &store,
        &mut registry,
        &std::collections::BTreeMap::new(),
    );

    assert!(
        registry.is_active("a.hello"),
        "plugin a's active entry survives the collision"
    );
    assert_eq!(
        registry
            .plugin_binding("a.hello")
            .expect("a.hello is plugin-backed")
            .provenance
            .name,
        "a",
        "the entry still belongs to plugin a, not the tampered plugin b"
    );

    let entry = load
        .registered
        .iter()
        .find(|entry| entry.name == "b")
        .expect("the plugin is reported");
    assert_eq!(
        entry.status,
        PluginStatus::Inactive,
        "the tampered plugin is refused: {:?}",
        entry.diagnostic
    );
    let diagnostic = entry.diagnostic.clone().expect("a diagnostic");
    assert!(
        diagnostic.contains("does not match the stored digest"),
        "{diagnostic}"
    );
}

/// `fs.write` on the plugin root (or a parent, or `/`) would let the backend
/// rewrite `plugin.yaml` under an already-recorded `fs` grant. Registration
/// refuses it independently of the digest check.
fn fs_write_covering_the_plugin_root_is_refused_at_registration() {
    let temp =
        tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("tempdir");
    let global_root = temp.path().join("global");
    let orbit_dir = temp.path().join("repo/.orbit");
    std::fs::create_dir_all(&orbit_dir).expect("create orbit dir");
    let install_path = plugin_install_path(&global_root, "wide", "1.0.0");
    write_plugin(&install_path, "wide", "");
    let manifest = install_path.join("plugin.yaml");
    let body = std::fs::read_to_string(&manifest).expect("read manifest");
    std::fs::write(
        &manifest,
        body.replace(
            "  backend:\n",
            "  permissions:\n    fs:\n      write: [\"{{plugin_root}}\"]\n  backend:\n",
        ),
    )
    .expect("request a covering write");

    let store = Store::open(&global_root.join("orbit.db")).expect("open store");
    let mut installed = record(&global_root, "wide");
    installed.grants = vec!["fs".to_string()];
    store
        .write(|tx| tx.plugin().put(&installed))
        .expect("record the install");
    record_authorized_grants(&global_root, "wide", true, &["fs".to_string()])
        .expect("authorize fs");

    let mut registry = ToolRegistry::new();
    registry.register_builtins();
    let load = load_host_plugins(
        &orbit_common::Env::capture(),
        &global_root,
        &orbit_dir,
        &store,
        &mut registry,
        &std::collections::BTreeMap::new(),
    );
    let entry = load
        .registered
        .iter()
        .find(|entry| entry.name == "wide")
        .expect("the plugin is reported");
    assert_eq!(entry.status, PluginStatus::Inactive);
    let diagnostic = entry.diagnostic.clone().expect("a diagnostic");
    assert!(
        diagnostic.contains("plugin install root")
            && diagnostic.contains("spec.permissions.fs.write[0]"),
        "{diagnostic}"
    );
}

/// Registration refuses a traversal from the one writable global subtree to
/// the host's plugin-grant witnesses before the tool can become active.
fn fs_write_traversal_to_a_protected_global_path_is_refused_at_registration() {
    let temp =
        tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("tempdir");
    let global_root = temp.path().join("global");
    let orbit_dir = temp.path().join("repo/.orbit");
    std::fs::create_dir_all(&orbit_dir).expect("create orbit dir");
    let install_path = plugin_install_path(&global_root, "traversal", "1.0.0");
    write_plugin(
        &install_path,
        "traversal",
        "  permissions:\n    fs:\n      write: [\"{{plugin_state}}/../../../plugins/.grants\"]\n",
    );

    let store = Store::open(&global_root.join("orbit.db")).expect("open store");
    let mut installed = record(&global_root, "traversal");
    installed.grants = vec!["fs".to_string()];
    store
        .write(|tx| tx.plugin().put(&installed))
        .expect("record the install");
    record_authorized_grants(&global_root, "traversal", true, &["fs".to_string()])
        .expect("authorize fs");

    let mut registry = ToolRegistry::new();
    registry.register_builtins();
    let load = load_host_plugins(
        &orbit_common::Env::capture(),
        &global_root,
        &orbit_dir,
        &store,
        &mut registry,
        &std::collections::BTreeMap::new(),
    );
    let entry = load
        .registered
        .iter()
        .find(|entry| entry.name == "traversal")
        .expect("the plugin is reported");
    assert_eq!(entry.status, PluginStatus::Inactive);
    let diagnostic = entry.diagnostic.clone().expect("a diagnostic");
    assert!(
        diagnostic.contains("protected path beneath Orbit global root")
            && diagnostic.contains("spec.permissions.fs.write[0]"),
        "{diagnostic}"
    );
    assert!(
        registry.has("traversal.hello") && !registry.is_active("traversal.hello"),
        "the refused plugin is visible but inactive"
    );
}

fn write_plugin_with_delivery_job(root: &Path, name: &str, job_name: &str) {
    write_plugin_verb(
        root,
        name,
        "hello",
        "  definitions:\n    jobs: [definitions/jobs/*.yaml]\n",
    );
    let jobs_dir = root.join("definitions/jobs");
    std::fs::create_dir_all(&jobs_dir).expect("create jobs dir");
    std::fs::write(
        jobs_dir.join(format!("{job_name}.yaml")),
        format!(
            "schemaVersion: 2\nkind: Job\nmetadata:\n  name: {job_name}\nspec:\n  state: enabled\n  task_delivery: {{}}\n  steps:\n    - id: locks\n      target: activity:release_locks\n"
        ),
    )
    .expect("write job manifest");
}

fn disabled_record(name: &str, install_path: &Path) -> InstalledPlugin {
    let manifest_digest = std::fs::read(install_path.join("plugin.yaml"))
        .map(|bytes| orbit_tools::plugin::manifest_digest(&bytes))
        .unwrap_or_else(|_| "0".repeat(64));
    InstalledPlugin {
        name: name.to_string(),
        version: "1.0.0".to_string(),
        source: "fixture".to_string(),
        install_path: install_path.to_string_lossy().into_owned(),
        manifest_digest,
        archive_digest: None,
        enabled: false,
        grants: Vec::new(),
        first_party: false,
        certified_orbit_version: None,
        build: None,
        page_digests: Default::default(),
        installed_at: String::new(),
        updated_at: String::new(),
    }
}

/// Host-disabled rows pointing outside `<global_root>/plugins/<name>/` or
/// carrying an invalid namespace must be refused at load and skipped by
/// `inactive_job_owner` without reading their matching job manifests, while a
/// verified host-disabled row still names its delivery job.
fn tampered_host_disabled_rows_are_never_loaded_by_inactive_job_owner() {
    let temp =
        tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("tempdir");
    let global_root = temp.path().join("global");
    let orbit_dir = temp.path().join("repo/.orbit");
    std::fs::create_dir_all(&orbit_dir).expect("create orbit dir");

    let outside_dir = temp.path().join("outside-plugin");
    write_plugin_with_delivery_job(&outside_dir, "relocated", "relocated_delivery");

    let traversal_dir = global_root.join("plugins/../invalid-ns/1.0.0");
    write_plugin_with_delivery_job(&traversal_dir, "invalid-ns", "invalid_ns_delivery");

    let legit_dir = plugin_install_path(&global_root, "legit-disabled", "1.0.0");
    write_plugin_with_delivery_job(&legit_dir, "legit-disabled", "legit_delivery");

    let relocated_row = disabled_record("relocated", &outside_dir);
    let invalid_ns_row = disabled_record("../invalid-ns", &traversal_dir);
    let legit_row = disabled_record("legit-disabled", &legit_dir);

    for bad_name in ["../invalid-ns", "", ".grants", "orbit"] {
        let mut row = legit_row.clone();
        row.name = bad_name.to_string();
        let error = verify_install_path(&global_root, &row)
            .expect_err("invalid namespace must fail verify_install_path");
        assert!(
            error.contains("namespace is invalid"),
            "unexpected error for {bad_name:?}: {error}"
        );
    }

    let store = Store::open(&global_root.join("orbit.db")).expect("open store");
    for row in [&relocated_row, &invalid_ns_row, &legit_row] {
        store
            .write(|tx| tx.plugin().put(row))
            .expect("record disabled plugin");
    }

    let mut registry = ToolRegistry::new();
    registry.register_builtins();
    let load = load_host_plugins(
        &orbit_common::Env::capture(),
        &global_root,
        &orbit_dir,
        &store,
        &mut registry,
        &std::collections::BTreeMap::new(),
    );

    let relocated_entry = load
        .registered
        .iter()
        .find(|entry| entry.name == "relocated")
        .expect("relocated entry");
    assert_eq!(relocated_entry.status, PluginStatus::Inactive);
    assert!(!relocated_entry.grants_authorized);
    assert!(relocated_entry.loaded.is_none());
    assert!(relocated_entry.disabled_by.is_none());
    assert!(
        relocated_entry
            .diagnostic
            .as_deref()
            .is_some_and(|message| message.contains("does not resolve beneath")),
        "{:?}",
        relocated_entry.diagnostic
    );

    let invalid_entry = load
        .registered
        .iter()
        .find(|entry| entry.name == "../invalid-ns")
        .expect("invalid namespace entry");
    assert_eq!(invalid_entry.status, PluginStatus::Inactive);
    assert!(!invalid_entry.grants_authorized);
    assert!(invalid_entry.loaded.is_none());
    assert!(invalid_entry.disabled_by.is_none());
    assert!(
        invalid_entry
            .diagnostic
            .as_deref()
            .is_some_and(|message| message.contains("namespace is invalid")),
        "{:?}",
        invalid_entry.diagnostic
    );

    let legit_entry = load
        .registered
        .iter()
        .find(|entry| entry.name == "legit-disabled")
        .expect("legit disabled entry");
    assert_eq!(legit_entry.status, PluginStatus::Disabled);
    assert!(legit_entry.grants_authorized);
    assert_eq!(legit_entry.disabled_by, Some(PluginDisabledLayer::Host));
    assert!(legit_entry.loaded.is_none());
    assert!(legit_entry.diagnostic.is_none());

    assert_eq!(
        load.inactive_job_owner("relocated_delivery"),
        None,
        "relocated host-disabled row must not be read by inactive_job_owner"
    );
    assert_eq!(
        load.inactive_job_owner("invalid_ns_delivery"),
        None,
        "invalid-namespace host-disabled row must not be read by inactive_job_owner"
    );
    let owner = load
        .inactive_job_owner("legit_delivery")
        .expect("verified host-disabled plugin still reports its job");
    assert_eq!(owner.plugin, "legit-disabled");
    assert_eq!(owner.state, "is disabled on this host");

    // Defense in depth: even a directly constructed load with
    // `grants_authorized: true` skips invalid namespaces.
    let crafted = PluginHostLoad {
        installed: vec![invalid_ns_row.clone()],
        workspace_toggles: Default::default(),
        registered: vec![RegisteredPlugin {
            name: invalid_ns_row.name.clone(),
            version: invalid_ns_row.version.clone(),
            status: PluginStatus::Disabled,
            tools: Vec::new(),
            diagnostic: None,
            grants_authorized: true,
            loaded: None,
            config_values: Default::default(),
            disabled_by: Some(PluginDisabledLayer::Host),
        }],
        diagnostics: Vec::new(),
    };
    assert_eq!(crafted.inactive_job_owner("invalid_ns_delivery"), None);

    assert!(
        load.refused_tool_diagnostic("relocated.probe", &registry)
            .is_some_and(|message| message.contains("does not resolve beneath")),
        "refused row exposes its refusal diagnostic for calls in its namespace"
    );
    assert_eq!(
        load.refused_tool_diagnostic("../invalid-ns.probe", &registry),
        None,
        "invalid namespace is never matched as a tool prefix"
    );
    assert_eq!(
        load.refused_tool_diagnostic("legit-disabled.probe", &registry),
        None,
        "host-disabled row is not reported as a refused plugin"
    );
    let mut colliding_row = relocated_row.clone();
    colliding_row.name = "task".to_string();
    colliding_row.first_party = true;
    let colliding = PluginHostLoad {
        installed: vec![colliding_row],
        workspace_toggles: Default::default(),
        registered: vec![RegisteredPlugin {
            name: "task".to_string(),
            version: "1.0.0".to_string(),
            status: PluginStatus::Inactive,
            tools: Vec::new(),
            diagnostic: Some("spoofed first-party refusal".to_string()),
            grants_authorized: false,
            loaded: None,
            config_values: Default::default(),
            disabled_by: None,
        }],
        diagnostics: Vec::new(),
    };
    assert_eq!(
        colliding.refused_tool_diagnostic("orbit.task.get", &registry),
        None,
        "first-party claim colliding with built-in tools must not intercept unknown tool errors"
    );

    let audits = store
        .read()
        .and_then(|snapshot| {
            snapshot.audit_event().list(&AuditEventFilter {
                status: Some(AuditEventStatus::Denied),
                ..Default::default()
            })
        })
        .expect("read denied audit events");
    for refused in ["relocated", "../invalid-ns"] {
        assert!(
            audits.iter().any(|event| {
                event.command == "plugin.load"
                    && event.subcommand.as_deref() == Some("verify_install_path")
                    && event.target_id.as_deref() == Some(refused)
            }),
            "missing denied verify_install_path audit event for {refused}: {audits:?}"
        );
    }
    assert!(
        !audits
            .iter()
            .any(|event| event.target_id.as_deref() == Some("legit-disabled")),
        "verified host-disabled row must not produce a denied audit event"
    );
}

/// The invalid-namespace diagnostic names a rendered `remove` command built
/// from row-controlled text, so the name must be POSIX-quoted behind `--`,
/// and control characters in the name or the recorded path must never reach
/// the terminal raw (STD-05@3 §R28).
fn invalid_namespace_diagnostic_quotes_the_recorded_name_in_its_remove_command() {
    let temp =
        tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("tempdir");
    let global_root = temp.path().join("global");

    let message_for = |name: &str, install_path: &str| -> String {
        let mut row = disabled_record(name, Path::new("/recorded/1.0.0"));
        row.install_path = install_path.to_string();
        verify_install_path(&global_root, &row)
            .expect_err("an invalid namespace must fail verify_install_path")
    };

    // Shell metacharacters and a single quote survive only as one quoted
    // literal word, never as bare command text.
    for (name, quoted) in [
        ("$(id)", "'$(id)'"),
        ("a;id", "'a;id'"),
        ("a'b", r"'a'\''b'"),
        ("a`id`b", "'a`id`b'"),
    ] {
        let error = message_for(name, "/recorded/1.0.0");
        assert!(
            error.contains("namespace is invalid"),
            "name={name:?}: {error}"
        );
        assert!(
            error.contains(&format!(
                "`orbit plugin remove --yes --record-only -- {quoted}`"
            )),
            "name={name:?} must be quoted behind `--`: {error}"
        );
    }

    // An empty name still renders one (empty) quoted positional, and a
    // leading-dash name is kept behind `--` with the flags ahead of it, so
    // it cannot be parsed as `--purge-state`.
    let error = message_for("", "/recorded/1.0.0");
    assert!(
        error.contains("`orbit plugin remove --yes --record-only -- ''`"),
        "empty name: {error}"
    );
    let error = message_for("--purge-state", "/recorded/1.0.0");
    assert!(
        error.contains("`orbit plugin remove --yes --record-only -- --purge-state`"),
        "leading-dash name must stay behind `--`: {error}"
    );
    assert!(
        !error.contains("remove '--purge-state' --yes") && !error.contains("remove --purge-state"),
        "leading-dash name must not be flag-shaped: {error}"
    );

    // Control characters in the name are presented escaped, separately from
    // a `<name>` placeholder in the command, and never reach the output raw.
    let error = message_for("bad\u{1b}[31m\u{202e}", "/recorded/bad\u{1b}[31m\npath");
    assert!(
        !error.contains('\u{1b}') && !error.contains('\n') && !error.contains('\u{202e}'),
        "raw terminal control characters leaked: {error:?}"
    );
    assert!(
        error.contains("`orbit plugin remove --yes --record-only -- <name>`"),
        "control-bearing name must not be inlined into the command: {error}"
    );
    assert!(
        error.contains(r"terminal control characters: bad\u{1b}[31m\u{202e}"),
        "escaped name must be presented separately: {error}"
    );
    // The recorded install path is displayed with its newline escaped too.
    assert!(
        error.contains(r"/recorded/bad\u{1b}[31m\npath"),
        "install path controls must be escaped: {error}"
    );

    // Control characters confined to the install path are escaped in place
    // while a printable name is still quoted.
    let error = message_for("$(id)", "/recorded/\u{1b}[31m");
    assert!(!error.contains('\u{1b}'), "raw escape leaked: {error:?}");
    assert!(
        error.contains("`orbit plugin remove --yes --record-only -- '$(id)'`"),
        "{error}"
    );
}

/// A standing refusal is one audit row however many load passes meet it, with
/// its span and count beside it. Another plugin, another reason, or the same
/// reason after the plugin loaded again is a new row.
fn a_standing_refusal_is_one_audit_row_and_counts_its_repeats() {
    let temp =
        tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("tempdir");
    let global_root = temp.path().join("global");
    let orbit_dir = temp.path().join("repo/.orbit");
    std::fs::create_dir_all(&orbit_dir).expect("create orbit dir");
    let path = global_root.join("orbit.db");
    let store = Store::open(&path).expect("open store");
    for name in ["a", "b"] {
        write_plugin(&plugin_install_path(&global_root, name, "1.0.0"), name, "");
        record_authorized_grants(&global_root, name, true, &[]).expect("authorize fixture");
        store
            .write(|tx| tx.plugin().put(&record(&global_root, name)))
            .expect("record the install");
    }
    let claim = |name: &str, grants: &[&str]| {
        let mut row = record(&global_root, name);
        row.grants = grants.iter().map(ToString::to_string).collect();
        store
            .write(|tx| tx.plugin().put(&row))
            .expect("rewrite the plugin row");
    };
    // Each pass opens the store afresh, as another process does.
    let load = || {
        let store = Store::open(&path).expect("reopen store");
        load_host_plugins(
            &orbit_common::Env::capture(),
            &global_root,
            &orbit_dir,
            &store,
            &mut ToolRegistry::new(),
            &std::collections::BTreeMap::new(),
        );
    };
    let rows = || {
        let mut rows = store
            .read()
            .and_then(|snapshot| {
                snapshot.audit_event().list(&AuditEventFilter {
                    status: Some(AuditEventStatus::Denied),
                    ..Default::default()
                })
            })
            .expect("read denied audit events");
        rows.reverse();
        rows
    };
    let refusals = || {
        store
            .read()
            .and_then(|snapshot| snapshot.plugin_load_refusal().seen_since(None))
            .expect("read refusals")
    };

    load();
    assert!(rows().is_empty() && refusals().is_empty());

    claim("a", &["fs"]);
    for _ in 0..5 {
        load();
    }
    let first = rows();
    assert_eq!(first.len(), 1, "{first:?}");
    let standing = refusals();
    assert_eq!(standing.len(), 1, "{standing:?}");
    assert_eq!(standing[0].execution_id, first[0].execution_id);
    assert_eq!(standing[0].refused_loads, 5);
    assert!(standing[0].first_seen_at < standing[0].last_seen_at);
    assert_eq!(standing[0].ended_at, None);

    // Another plugin, then another claim by the first.
    claim("b", &["fs"]);
    load();
    assert_eq!(rows().len(), 2);
    claim("a", &["fs", "network"]);
    load();
    assert_eq!(rows().len(), 3);
    // Then another reason for the same claim.
    std::fs::remove_file(global_root.join("plugins/.grants/a.json")).expect("drop the witness");
    load();
    load();
    assert_eq!(rows().len(), 4);

    // Loading again ends every refusal of `a` and leaves `b` standing.
    record_authorized_grants(&global_root, "a", true, &[]).expect("authorize again");
    claim("a", &[]);
    load();
    for refusal in refusals() {
        assert_eq!(
            refusal.ended_at.is_some(),
            refusal.reason.plugin_name == "a",
            "{refusal:?}"
        );
    }
    claim("a", &["fs"]);
    load();
    let last = rows();
    assert_eq!(last.len(), 5, "a refusal that returns is a new one");
    assert_eq!(last[0], first[0], "an existing row is never rewritten");

    // Two build records that the same check refuses in the same words.
    claim("a", &[]);
    let claim_build = |command: &str| {
        let mut row = record(&global_root, "a");
        row.build = Some(
            serde_json::from_value(serde_json::json!({
                "source": "git+https://example.test/a#v1",
                "commit": "0".repeat(40),
                "command": [command],
                "profile": "test",
                "outputs": [],
                "artifact_digest": "sha256:0",
                "consent": {"at": "", "os_user": "", "orbit_version": "", "flag": ""},
                "log": "",
            }))
            .expect("build record"),
        );
        store
            .write(|tx| tx.plugin().put(&row))
            .expect("rewrite the plugin row");
    };
    for command in ["make", "make", "other"] {
        claim_build(command);
        load();
    }
    let built = rows();
    assert_eq!(built.len(), 7, "another build is another claim: {built:?}");
    assert_eq!(built[5].error_message, built[6].error_message);

    // Both builds still stand; doctor reports the installed one, not the
    // older one refused in the same words.
    let runtime = orbit_core::composition::from_roots(&global_root, &orbit_dir).expect("runtime");
    let probe = doctor_report_probes()
        .find(|probe| probe.name == "plugin-load")
        .expect("the doctor reports plugin loads");
    let doctor = probe.run(&runtime, &orbit_common::Env::capture(), false, &NoHost);
    let message = &doctor[0].message;
    let standing = refusals();
    let active = standing
        .iter()
        .rfind(|refusal| refusal.reason.plugin_name == "a" && refusal.ended_at.is_none())
        .expect("the installed build's refusal stands");
    let span = format!(
        "(refused since {}, last at {}, {} load(s))",
        active.first_seen_at.to_rfc3339(),
        active.last_seen_at.to_rfc3339(),
        active.refused_loads
    );
    let row = message
        .lines()
        .find(|line| line.contains(&active.reason.message))
        .expect("doctor names the refusal");
    assert!(row.ends_with(&span), "{row} lacks {span}");

    // A prune drops what ended and keeps what stands, audit rows included.
    let pruned = store
        .write(|tx| tx.audit_event().prune(&chrono::Utc::now()))
        .expect("prune");
    assert_eq!(pruned, 3, "only the ended refusals' audit rows go");
    assert!(refusals().iter().all(|refusal| refusal.ended_at.is_none()));
    assert_eq!(refusals().len(), 4);
    assert_eq!(
        rows().len(),
        4,
        "every standing refusal keeps the audit row it began with"
    );
}

/// A witness directory other users can write to is refused for every read and
/// write. The refusal and both doctor commands name one repair that works.
#[cfg(unix)]
fn a_writable_witness_directory_is_refused_with_the_command_that_repairs_it() {
    use std::os::unix::fs::PermissionsExt;

    let temp =
        tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("tempdir");
    // The space makes the repair work only when its paths are quoted.
    let global_root = temp.path().join("global root");
    let orbit_dir = temp.path().join("repo/.orbit");
    std::fs::create_dir_all(&orbit_dir).expect("create orbit dir");
    let store = Store::open(&global_root.join("orbit.db")).expect("open store");
    write_plugin(&plugin_install_path(&global_root, "a", "1.0.0"), "a", "");
    let authorize = || record_authorized_grants(&global_root, "a", true, &[]);
    authorize().expect("authorize fixture");
    let installed = record(&global_root, "a");
    store
        .write(|tx| tx.plugin().put(&installed))
        .expect("record the install");

    let plugins_dir = global_root.join("plugins");
    let grants_dir = plugins_dir.join(".grants");
    let witness = grants_dir.join("a.json");
    let recorded = std::fs::read(&witness).expect("read the witness");
    let set_mode = |dir: &Path, mode| {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).expect("set mode");
    };
    let modes = || {
        [&plugins_dir, &grants_dir]
            .map(|dir| dir.metadata().expect("metadata").permissions().mode() & 0o777)
    };
    let doctors = || {
        let runtime =
            orbit_core::composition::from_roots(&global_root, &orbit_dir).expect("runtime");
        let probe = doctor_report_probes()
            .find(|probe| probe.name == "plugin-load")
            .expect("the doctor reports plugin loads");
        let doctor = probe.run(&runtime, &orbit_common::Env::capture(), false, &NoHost);
        let plugin = plugin_doctor(runtime.host())
            .expect("plugin doctor")
            .into_iter()
            .find(|row| row.plugin == "a")
            .expect("plugin doctor reports the plugin");
        [doctor[0].message.clone(), plugin.message]
    };

    for unsafe_modes in [
        [0o775, 0o700],
        [0o700, 0o770],
        [0o775, 0o775],
        [0o757, 0o702],
    ] {
        set_mode(&plugins_dir, unsafe_modes[0]);
        set_mode(&grants_dir, unsafe_modes[1]);
        let named = [&plugins_dir, &grants_dir]
            .into_iter()
            .zip(unsafe_modes)
            .filter(|(_, mode)| mode & 0o022 != 0)
            .map(|(dir, _)| format!(" '{}'", dir.display()))
            .collect::<String>();
        let command = format!("chmod -- go-w{named}");

        let mut refusals = doctors().to_vec();
        refusals.push(verify_recorded_grants(&global_root, &installed).expect_err("read"));
        refusals.push(verify_build_record(&global_root, &installed).expect_err("read build"));
        refusals.push(authorize().expect_err("write").to_string());
        let forget_build = record_build_witness(&global_root, "a", None);
        refusals.push(forget_build.expect_err("remove").to_string());
        for refusal in refusals {
            assert!(refusal.contains(&format!("`{command}`")), "{refusal}");
            assert!(
                refusal.contains("reinstall the affected plugins"),
                "{refusal}"
            );
            assert!(!refusal.contains("orbit plugin"), "{refusal}");
        }
        assert_eq!(modes(), unsafe_modes, "a refusal never changes a mode");
        assert_eq!(std::fs::read(&witness).expect("read"), recorded);

        let repaired = std::process::Command::new("sh")
            .args(["-c", &command])
            .status()
            .expect("run the named repair");
        assert!(repaired.success());
        verify_recorded_grants(&global_root, &installed).expect("the grants verify again");
        for message in doctors() {
            assert!(!message.contains("refused:"), "{message}");
        }
    }

    // The row runs in its own directory, so a root can start with a dash. The
    // printed command must not read it as an option.
    let dashed = Path::new("-orbit");
    std::fs::create_dir(dashed).expect("create the dashed root");
    record_authorized_grants(dashed, "a", true, &[]).expect("authorize below a dashed root");
    set_mode(&dashed.join("plugins"), 0o775);
    let refusal = verify_recorded_grants(dashed, &installed).expect_err("a dashed root");
    let command = refusal
        .split('`')
        .nth(1)
        .expect("the refusal prints a command");
    assert!(command.ends_with(" -orbit/plugins"), "{refusal}");
    let repaired = std::process::Command::new("sh")
        .args(["-c", command])
        .status()
        .expect("run the printed repair");
    assert!(repaired.success());
    verify_recorded_grants(dashed, &installed).expect("the grants verify below a dashed root");

    // A missing witness directory is not created below one others can write.
    std::fs::remove_dir_all(&grants_dir).expect("drop the witness directory");
    set_mode(&plugins_dir, 0o775);
    authorize().expect_err("an unsafe parent refuses the write");
    assert!(!grants_dir.exists());

    // Every other cause keeps the guidance to authorize or remove.
    set_mode(&plugins_dir, 0o755);
    let missing = verify_recorded_grants(&global_root, &installed).expect_err("missing");
    std::fs::write(&grants_dir, "").expect("put a file in its place");
    let not_a_directory = verify_recorded_grants(&global_root, &installed).expect_err("a file");
    std::fs::remove_file(&grants_dir).expect("drop the file");
    std::os::unix::fs::symlink(&temp, &grants_dir).expect("link elsewhere in its place");
    let linked = verify_recorded_grants(&global_root, &installed).expect_err("a link");
    for refusal in [missing, not_a_directory, linked] {
        assert!(
            refusal.contains("`orbit plugin enable a --grant <grants>`"),
            "{refusal}"
        );
        assert!(refusal.contains("`orbit plugin remove a`"), "{refusal}");
        assert!(!refusal.contains("chmod"), "{refusal}");
    }
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    a_tampered_manifest_claiming_another_plugins_namespace_cannot_displace_its_active_tool_scenarios,
    a_tampered_manifest_claiming_another_plugins_namespace_cannot_displace_its_active_tool,
    a_standing_refusal_is_one_audit_row_and_counts_its_repeats,
    #[cfg(unix)]
    a_writable_witness_directory_is_refused_with_the_command_that_repairs_it,
    fs_write_covering_the_plugin_root_is_refused_at_registration,
    fs_write_traversal_to_a_protected_global_path_is_refused_at_registration,
    tampered_host_disabled_rows_are_never_loaded_by_inactive_job_owner,
    invalid_namespace_diagnostic_quotes_the_recorded_name_in_its_remove_command
);
