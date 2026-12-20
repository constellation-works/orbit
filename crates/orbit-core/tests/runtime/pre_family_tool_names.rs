//! Stored pre-family tool names converge to family actions [ORB-23552]:
//! once on upgrade, and again wherever Orbit meets one (admission, auto-task
//! mint), without turning a managed definition into a fork.

use orbit_core::app::auto_task::AutoTaskBody;
use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_core::app::workspace::reconcile_workspace_managed_artifacts;
use orbit_core::runtime::Run;
use orbit_engine::Recovery;
use orbit_types::plugin::InstalledPlugin;
use orbit_types::task::TASK_ENVELOPE_FILE_NAME;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

/// Family actions and the operation names 0.46 stored for them.
const RENAMES: &[(&str, &str)] = &[
    ("orbit.task.artifact:put", "orbit.task.artifact.put"),
    ("orbit.task.artifact:get", "orbit.task.artifact.get"),
    ("orbit.decision:raise", "orbit.decision.raise"),
];

const MIGRATION_MARKER: &str = "tool-family-names-v1.migrated";

const PLUGIN_MIGRATION_MARKER: &str = "plugin-tool-family-names-v4.migrated";

// The intermediate scanner published this marker without recognizing a
// historical rewrite.
const PLUGIN_V2_MIGRATION_MARKER: &str = "plugin-tool-family-names-v2.migrated";

// The receipt-backed scanner published this marker after skipping a pre-receipt
// rewrite it could not reconstruct.
const PLUGIN_V3_MIGRATION_MARKER: &str = "plugin-tool-family-names-v3.migrated";

const AUTO_TASK_MIGRATION_MARKER: &str = "auto-task-tool-family-names-v2.migrated";

const MIGRATION_LEDGER: &str = "tool-name-migrations.jsonl";

const MANAGED_MANIFEST: &str = ".orbit-managed-assets.json";

const BOUNDARY_DEFINITION: &str = "\
schemaVersion: 1
name: boundary-review
description: Workspace-local review
enabled: false
schedule:
  cron: 0 * * * *
template:
  title: Boundary review
  description: Review orbit.task.artifact.put in prose.
  required_tools:
    - \"orbit.task.artifact.get\"  # [orbit.task.artifact.put], - orbit.decision.raise
    - orbit.task.show  # then orbit.task.artifact.put, a note
    # orbit.task.artifact.put is named in a comment line
    # [orbit.task.artifact.put], - orbit.decision.raise
    - orbit.task.artifact.put.extra
    - orbit.task.artifact.put ready
    - orbit.task.artifactput
    - orbit.decision.raise  # ask, orbit.task.artifact.put, the operator
  tags: [boundary]
";

const BOUNDARY_HEALED: &str = "\
schemaVersion: 1
name: boundary-review
description: Workspace-local review
enabled: false
schedule:
  cron: 0 * * * *
template:
  title: Boundary review
  description: Review orbit.task.artifact.put in prose.
  required_tools:
    - \"orbit.task.artifact:get\"  # [orbit.task.artifact.put], - orbit.decision.raise
    - orbit.task.show  # then orbit.task.artifact.put, a note
    # orbit.task.artifact.put is named in a comment line
    # [orbit.task.artifact.put], - orbit.decision.raise
    - orbit.task.artifact.put.extra
    - orbit.task.artifact.put ready
    - orbit.task.artifactput
    - orbit.decision:raise  # ask, orbit.task.artifact.put, the operator
  tags: [boundary]
";

struct Fixture {
    _root: TempDir,
    global: PathBuf,
    workspace: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
        let global = root.path().join("global");
        let workspace = root.path().join("repo/.orbit");
        std::fs::create_dir_all(&global).unwrap();
        std::fs::create_dir_all(workspace.join("auto_tasks")).unwrap();
        Self {
            _root: root,
            global,
            workspace,
        }
    }

    fn open(&self) -> Run {
        orbit_core::composition::from_roots(&self.global, &self.workspace).unwrap()
    }

    fn auto_task(&self, name: &str) -> PathBuf {
        self.workspace.join(format!("auto_tasks/{name}.yaml"))
    }

    /// Forget the upgrade pass, as a store 0.46 wrote never ran it.
    fn forget_migration(&self) {
        for (root, name) in [
            (&self.global, PLUGIN_MIGRATION_MARKER),
            (&self.global, PLUGIN_V2_MIGRATION_MARKER),
            (&self.global, PLUGIN_V3_MIGRATION_MARKER),
            (&self.global, MIGRATION_MARKER),
            (&self.workspace, MIGRATION_MARKER),
            (&self.workspace, AUTO_TASK_MIGRATION_MARKER),
        ] {
            let marker = root.join("state").join(name);
            if marker.exists() {
                std::fs::remove_file(marker).unwrap();
            }
        }
    }
}

/// `text` with every family action a block list names renamed to the
/// operation 0.46 stored; prose is left alone.
fn pre_family(text: &str) -> String {
    RENAMES
        .iter()
        .fold(text.to_string(), |text, (family, operation)| {
            text.replace(&format!("- {family}\n"), &format!("- {operation}\n"))
        })
}

fn sha256(bytes: &[u8]) -> String {
    orbit_common::security::release::sha256_hex(bytes)
}

/// Record `name`'s current bytes as the ones Orbit wrote, as 0.46's sync did.
fn track_as_managed(workspace: &Path, name: &str) {
    let dir = workspace.join("auto_tasks");
    let manifest_path = dir.join(MANAGED_MANIFEST);
    let mut manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
    let digest = sha256(&std::fs::read(dir.join(format!("{name}.yaml"))).unwrap());
    let assets = manifest
        .as_object_mut()
        .unwrap()
        .values_mut()
        .find(|value| value.get(name).is_some())
        .unwrap_or_else(|| panic!("the manifest tracks {name}: {manifest_path:?}"));
    assets[name] = serde_json::Value::String(digest);
    std::fs::write(
        &manifest_path,
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();
}

fn task_envelope(global: &Path, id: &str) -> PathBuf {
    fn find(dir: &Path, id: &str) -> Option<PathBuf> {
        for entry in std::fs::read_dir(dir).ok()?.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            if path.file_name().is_some_and(|name| name == id)
                && path.join(TASK_ENVELOPE_FILE_NAME).is_file()
            {
                return Some(path.join(TASK_ENVELOPE_FILE_NAME));
            }
            if let Some(found) = find(&path, id) {
                return Some(found);
            }
        }
        None
    }
    find(global, id).unwrap_or_else(|| panic!("task {id} has a bundle under {global:?}"))
}

/// Write `required` and `granted` into the task's stored envelope, as 0.46
/// stored them.
fn store_pre_family_task_tools(global: &Path, id: &str, required: &[&str], granted: &[&str]) {
    let path = task_envelope(global, id);
    let mut envelope: serde_yaml::Value =
        serde_yaml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let list = |names: &[&str]| {
        serde_yaml::Value::Sequence(
            names
                .iter()
                .map(|name| serde_yaml::Value::String((*name).to_string()))
                .collect(),
        )
    };
    envelope["required_tools"] = list(required);
    envelope["granted_tools"] = list(granted);
    std::fs::write(&path, serde_yaml::to_string(&envelope).unwrap()).unwrap();
}

fn add_task(runtime: &Run, title: &str) -> String {
    task::add_task(
        runtime,
        TaskAddParams {
            title: title.into(),
            ..Default::default()
        },
    )
    .unwrap()
    .id
}

fn history_events(runtime: &Run, id: &str) -> Vec<(String, String)> {
    task::get_task_history(runtime.stored(), id)
        .unwrap()
        .into_iter()
        .map(|entry| (entry.event, entry.note.unwrap_or_default()))
        .collect()
}

const LOCAL_DEFINITION: &str = "\
schemaVersion: 1
name: perf-review
description: Workspace-local review
enabled: false
# keep this note
schedule:
  cron: 0 * * * *
template:
  title: Perf review
  description: Review performance.
  required_tools:
    - orbit.task.show
    - orbit.task.artifact.put  # attach the report
  tags: [perf]
";

#[test]
fn upgrade_from_a_pre_family_store_rewrites_every_stored_tool_name() {
    if !super::dispatch_admission::isolated(
        "pre_family_tool_names::upgrade_from_a_pre_family_store_rewrites_every_stored_tool_name",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let runtime = fixture.open();
    reconcile_workspace_managed_artifacts(&fixture.global, &fixture.workspace, None, "main", false)
        .unwrap();

    // A managed default whose bundled body 0.46 shipped with operation
    // names, a fork of another default, and a workspace-local definition.
    let managed = fixture.auto_task("code-review");
    let shipped = std::fs::read_to_string(&managed).unwrap();
    assert_ne!(
        pre_family(&shipped),
        shipped,
        "code-review requires a family action"
    );
    std::fs::write(&managed, pre_family(&shipped)).unwrap();
    track_as_managed(&fixture.workspace, "code-review");
    assert_eq!(
        orbit_core::app::auto_task::auto_task_layering(runtime.base(), "code-review")
            .unwrap()
            .body,
        AutoTaskBody::Managed
    );
    let forked = fixture.auto_task("qa-full-sweep");
    let shipped_fork = std::fs::read_to_string(&forked).unwrap();
    std::fs::write(
        &forked,
        format!("# operator note\n{}", pre_family(&shipped_fork)),
    )
    .unwrap();
    let forked_fields_before =
        orbit_core::app::auto_task::auto_task_layering(runtime.base(), "qa-full-sweep")
            .unwrap()
            .forked_fields;
    std::fs::write(fixture.auto_task("perf-review"), LOCAL_DEFINITION).unwrap();

    // Tasks minted before tool families, with a requirement and a grant.
    let task = add_task(&runtime, "Minted by 0.46");
    store_pre_family_task_tools(
        &fixture.global,
        &task,
        &["orbit.task.artifact.put", "orbit.task.show"],
        &["orbit.decision.raise"],
    );
    let current = add_task(&runtime, "Minted by 0.47");

    // An installed plugin whose manifest 0.46 recorded under its digest.
    let install = fixture.global.join("plugins/callback/1.0.0");
    orbit_common::fs::io::create_private_dir_all(&install).unwrap();
    let manifest = "schemaVersion: 2\nkind: Plugin\nmetadata:\n  name: callback\n  version: 1.0.0\nspec:\n  permissions:\n    # callbacks it makes\n    orbit_tools: [orbit.task.show, orbit.task.artifact.get]\n  backend:\n    type: exec\n    command: bin/backend.sh\n  tools:\n    - name: hello\n      execution_kind: read_only\n      mcp_scope: workspace\n";
    std::fs::write(install.join("plugin.yaml"), manifest).unwrap();
    let plugins = runtime.stored().sqlite_store().unwrap();
    plugins
        .write(|tx| {
            tx.plugin().put(&InstalledPlugin {
                name: "callback".into(),
                version: "1.0.0".into(),
                source: "fixture".into(),
                install_path: install.to_string_lossy().into_owned(),
                archive_digest: None,
                manifest_digest: orbit_tools::plugin::manifest_digest(manifest.as_bytes()),
                enabled: true,
                grants: vec!["orbit_tools".into()],
                first_party: false,
                certified_orbit_version: None,
                build: None,
                page_digests: Default::default(),
                installed_at: String::new(),
                updated_at: String::new(),
            })
        })
        .unwrap();
    drop(runtime);
    fixture.forget_migration();

    // The upgrade: the next writable open converges everything.
    let runtime = fixture.open();

    let managed_after = std::fs::read_to_string(&managed).unwrap();
    assert_eq!(
        managed_after, shipped,
        "the managed body holds family actions"
    );
    assert_eq!(
        orbit_core::app::auto_task::auto_task_layering(runtime.base(), "code-review")
            .unwrap()
            .body,
        AutoTaskBody::Managed,
        "the rename keeps a managed definition managed"
    );
    let fork_after = std::fs::read_to_string(&forked).unwrap();
    assert_eq!(fork_after, format!("# operator note\n{shipped_fork}"));
    let fork_layering =
        orbit_core::app::auto_task::auto_task_layering(runtime.base(), "qa-full-sweep").unwrap();
    assert_eq!(fork_layering.body, AutoTaskBody::Forked);
    assert!(
        fork_layering
            .forked_fields
            .iter()
            .all(|field| forked_fields_before.contains(field)),
        "the rename adds no forked field: {:?} then {:?}",
        forked_fields_before,
        fork_layering.forked_fields
    );
    let local_after = std::fs::read_to_string(fixture.auto_task("perf-review")).unwrap();
    assert_eq!(
        local_after,
        LOCAL_DEFINITION.replace("orbit.task.artifact.put", "orbit.task.artifact:put"),
        "a workspace-local definition is rewritten in place, comments kept"
    );
    assert_eq!(
        orbit_core::app::auto_task::auto_task_show(runtime.base(), "perf-review")
            .unwrap()
            .unwrap()
            .template
            .required_tools,
        vec!["orbit.task.artifact:put", "orbit.task.show"]
    );

    let migrated = task::get_task(runtime.stored(), &task).unwrap();
    assert_eq!(
        migrated.required_tools,
        vec!["orbit.task.artifact:put", "orbit.task.show"]
    );
    assert_eq!(migrated.granted_tools, vec!["orbit.decision:raise"]);
    assert!(
        history_events(&runtime, &task)
            .iter()
            .any(|(event, note)| event == "tool_names_migrated"
                && note.contains("orbit.task.artifact.put")
                && note.contains("orbit.task.artifact:put")),
        "the rewrite is recorded in the task's history"
    );
    assert!(
        !history_events(&runtime, &current)
            .iter()
            .any(|(event, _)| event == "tool_names_migrated"),
        "a task already holding family actions is untouched"
    );

    let manifest_after = std::fs::read_to_string(install.join("plugin.yaml")).unwrap();
    assert_eq!(
        manifest_after,
        manifest.replace("orbit.task.artifact.get", "orbit.task.artifact:get")
    );
    assert_eq!(
        plugins
            .read()
            .and_then(|snapshot| snapshot.plugin().get("callback"))
            .unwrap()
            .unwrap()
            .manifest_digest,
        orbit_tools::plugin::manifest_digest(manifest_after.as_bytes()),
        "the install record follows the rewritten manifest"
    );

    let workspace_ledger =
        std::fs::read_to_string(fixture.workspace.join("state").join(MIGRATION_LEDGER)).unwrap();
    for name in ["code-review", "qa-full-sweep", "perf-review"] {
        assert!(
            workspace_ledger.contains(&format!("\"name\":\"{name}\"")),
            "{name} rewrite recorded: {workspace_ledger}"
        );
    }
    let global_ledger =
        std::fs::read_to_string(fixture.global.join("state").join(MIGRATION_LEDGER)).unwrap();
    assert!(global_ledger.contains("\"name\":\"callback\""));

    // Workspace sync then finds nothing left to fork or rename.
    let report = reconcile_workspace_managed_artifacts(
        &fixture.global,
        &fixture.workspace,
        None,
        "main",
        true,
    )
    .unwrap();
    assert!(
        !report.actions.iter().any(|action| action
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("pre-family"))),
        "{report:?}"
    );
}

#[test]
fn admission_and_mint_rewrite_pre_family_names_they_meet() {
    if !super::dispatch_admission::isolated(
        "pre_family_tool_names::admission_and_mint_rewrite_pre_family_names_they_meet",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let runtime = fixture.open();

    // Admission: a task stored with an operation name admits as its family
    // action, and the stored task is rewritten.
    let task = add_task(&runtime, "Stored before tool families");
    store_pre_family_task_tools(&fixture.global, &task, &["orbit.task.artifact.put"], &[]);
    let runtime = fixture.open();
    let admitted = orbit_core::test_support::EngineHost::new(&runtime)
        .resolve_activity_tools(std::slice::from_ref(&task), &[])
        .unwrap();
    assert_eq!(admitted.requested_tools, vec!["orbit.task.artifact:put"]);
    assert_eq!(
        task::get_task(runtime.stored(), &task)
            .unwrap()
            .required_tools,
        vec!["orbit.task.artifact:put"]
    );
    assert!(
        history_events(&runtime, &task)
            .iter()
            .any(|(event, _)| event == "tool_names_migrated")
    );

    // Mint: a definition written with operation names is rewritten, and
    // the task it mints holds family actions.
    std::fs::write(fixture.auto_task("perf-review"), LOCAL_DEFINITION).unwrap();
    let minted = orbit_core::app::auto_task::auto_task_mint(&runtime, "perf-review").unwrap();
    assert_eq!(
        minted.required_tools,
        vec!["orbit.task.artifact:put", "orbit.task.show"]
    );
    assert_eq!(
        std::fs::read_to_string(fixture.auto_task("perf-review")).unwrap(),
        LOCAL_DEFINITION.replace("orbit.task.artifact.put", "orbit.task.artifact:put")
    );
    let ledger =
        std::fs::read_to_string(fixture.workspace.join("state").join(MIGRATION_LEDGER)).unwrap();
    assert!(ledger.contains("\"name\":\"perf-review\""), "{ledger}");
}

const CALLBACK_MANIFEST: &str = "\
schemaVersion: 2
kind: Plugin
metadata:
  name: callback
  version: 1.0.0
  description: Callback fixture.
spec:
  permissions:
    # callbacks it makes
    orbit_tools: [orbit.task.show, orbit.task.artifact.get, orbit.workflow.run.list, orbit.decision.raise]
  backend:
    type: exec
    command: bin/backend.sh
  tools:
    - name: hello
      description: Say hello.
      execution_kind: read_only
      mcp_scope: workspace
";

fn healed_callback_manifest() -> String {
    CALLBACK_MANIFEST
        .replace("orbit.task.artifact.get", "orbit.task.artifact:get")
        .replace("orbit.workflow.run.list", "orbit.run:list")
        .replace("orbit.decision.raise", "orbit.decision:raise")
}

fn install_callback_tree(install: &Path) {
    orbit_common::fs::io::create_private_dir_all(&install.join("bin")).unwrap();
    let backend = install.join("bin/backend.sh");
    std::fs::write(&backend, "#!/bin/sh\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&backend, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::fs::write(install.join("plugin.yaml"), CALLBACK_MANIFEST).unwrap();
}

fn record_callback(runtime: &Run, install: &Path, manifest: &str) {
    record_plugin(runtime, "callback", install, manifest);
}

fn record_plugin(runtime: &Run, name: &str, install: &Path, manifest: &str) {
    let plugins = runtime.stored().sqlite_store().unwrap();
    plugins
        .write(|tx| {
            tx.plugin().put(&InstalledPlugin {
                name: name.into(),
                version: "1.0.0".into(),
                source: "fixture".into(),
                install_path: install.to_string_lossy().into_owned(),
                archive_digest: None,
                manifest_digest: orbit_tools::plugin::manifest_digest(manifest.as_bytes()),
                enabled: true,
                grants: vec!["orbit_tools".into()],
                first_party: false,
                certified_orbit_version: None,
                build: None,
                page_digests: Default::default(),
                installed_at: String::new(),
                updated_at: String::new(),
            })
        })
        .unwrap();
    // The loader trusts the grant set only when `orbit plugin enable` wrote
    // this witness. It is not keyed on the manifest digest.
    orbit_core::runtime::plugin::grants::record_authorized_grants(
        &runtime.base().global_root(),
        name,
        true,
        &["orbit_tools".to_string()],
    )
    .unwrap();
}

fn callback_plugin(runtime: &Run) -> orbit_core::app::plugin::PluginSummary {
    orbit_core::app::plugin::list_plugins(runtime.host())
        .unwrap()
        .into_iter()
        .find(|plugin| plugin.name == "callback")
        .expect("callback is installed")
}

fn assert_callback_loads(runtime: &Run, manifest: &str) {
    let plugin = callback_plugin(runtime);
    let diagnostic = plugin.diagnostic.clone().unwrap_or_default();
    assert_eq!(
        plugin.status,
        orbit_types::plugin::PluginStatus::Active,
        "callback did not load: {diagnostic}"
    );
    assert!(
        !diagnostic.contains("does not match the stored digest"),
        "digest mismatch refused the plugin: {diagnostic}"
    );
    assert_eq!(
        plugin.manifest_digest,
        orbit_tools::plugin::manifest_digest(manifest.as_bytes()),
        "the loaded plugin is not the manifest this open read"
    );
}

/// Abort a plugin-row update that changes `manifest_digest`, as a store
/// error would between the manifest rewrite and its recorded digest.
struct PluginDigestWriteFault(rusqlite::Connection);

impl PluginDigestWriteFault {
    fn install(global: &Path) -> Self {
        let connection = rusqlite::Connection::open(global.join("orbit.db")).unwrap();
        connection
            .busy_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        connection
            .execute_batch(
                "CREATE TRIGGER fail_plugin_manifest_digest \
                 BEFORE UPDATE OF manifest_digest ON plugins \
                 WHEN NEW.manifest_digest != OLD.manifest_digest \
                 BEGIN SELECT RAISE(ABORT, 'injected plugin digest write failure'); END;",
            )
            .unwrap();
        Self(connection)
    }
}

impl Drop for PluginDigestWriteFault {
    fn drop(&mut self) {
        self.0
            .execute_batch("DROP TRIGGER IF EXISTS fail_plugin_manifest_digest;")
            .unwrap();
    }
}

#[test]
fn a_failed_plugin_digest_record_does_not_refuse_the_plugin() {
    if !super::dispatch_admission::isolated(
        "pre_family_tool_names::a_failed_plugin_digest_record_does_not_refuse_the_plugin",
    ) {
        return;
    }
    let fixture = Fixture::new();
    // The upgrade pass records its marker only when the state directory
    // already exists. Create it so the empty first open is remembered and
    // later opens do not migrate until this test forgets that marker.
    std::fs::create_dir_all(fixture.global.join("state")).unwrap();
    std::fs::create_dir_all(fixture.workspace.join("state")).unwrap();
    drop(fixture.open());
    let install = fixture.global.join("plugins/callback/1.0.0");
    install_callback_tree(&install);
    let healed = healed_callback_manifest();
    assert_ne!(healed, CALLBACK_MANIFEST);

    // The upgrade marker from the empty first open is still set, so recording
    // the pre-family install does not migrate it. Plugin load is a snapshot
    // from open, so the next open is the one that must serve this row.
    let runtime = fixture.open();
    record_callback(&runtime, &install, CALLBACK_MANIFEST);
    drop(runtime);
    let runtime = fixture.open();
    assert_callback_loads(&runtime, CALLBACK_MANIFEST);
    drop(runtime);

    fixture.forget_migration();
    let fault = PluginDigestWriteFault::install(&fixture.global);
    // The failing record restores the consented bytes. Plugin load happens
    // before that pass, so the following open is the one that must still
    // load the plugin.
    drop(fixture.open());
    let runtime = fixture.open();
    assert_eq!(
        std::fs::read_to_string(install.join("plugin.yaml")).unwrap(),
        CALLBACK_MANIFEST,
        "a failed digest record must keep the consented manifest"
    );
    assert_callback_loads(&runtime, CALLBACK_MANIFEST);
    assert!(
        !fixture
            .global
            .join("state")
            .join(PLUGIN_MIGRATION_MARKER)
            .exists(),
        "the failed pass must retry on the next open"
    );
    drop(runtime);
    drop(fault);

    drop(fixture.open());
    let runtime = fixture.open();
    assert_eq!(
        std::fs::read_to_string(install.join("plugin.yaml")).unwrap(),
        healed,
        "the retry rewrites the manifest once the digest record can land"
    );
    assert_callback_loads(&runtime, &healed);

    // A rewrite that landed on disk without its digest (the restore itself
    // failed) is finished on the next pass, and the pass after that loads it.
    let plugins = runtime.stored().sqlite_store().unwrap();
    let mut installed = plugins
        .read()
        .and_then(|snapshot| snapshot.plugin().get("callback"))
        .unwrap()
        .unwrap();
    installed.manifest_digest = orbit_tools::plugin::manifest_digest(CALLBACK_MANIFEST.as_bytes());
    plugins.write(|tx| tx.plugin().put(&installed)).unwrap();
    drop(plugins);
    drop(runtime);
    fixture.forget_migration();
    drop(fixture.open());
    let runtime = fixture.open();
    assert_eq!(
        std::fs::read_to_string(install.join("plugin.yaml")).unwrap(),
        healed,
        "finishing the digest must not rewrite the healed manifest again"
    );
    assert_callback_loads(&runtime, &healed);

    // A competing opener can record the new digest before this opener's
    // failed update restores the old manifest bytes. The next pass must
    // recognize the digest of the consented rewrite and finish the file.
    let plugins = runtime.stored().sqlite_store().unwrap();
    let mut installed = plugins
        .read()
        .and_then(|snapshot| snapshot.plugin().get("callback"))
        .unwrap()
        .unwrap();
    installed.manifest_digest = orbit_tools::plugin::manifest_digest(healed.as_bytes());
    plugins.write(|tx| tx.plugin().put(&installed)).unwrap();
    drop(plugins);
    std::fs::write(install.join("plugin.yaml"), CALLBACK_MANIFEST).unwrap();
    drop(runtime);
    fixture.forget_migration();
    let runtime = fixture.open();
    assert_eq!(
        std::fs::read_to_string(install.join("plugin.yaml")).unwrap(),
        healed,
        "a recorded healed digest must finish a restored original manifest"
    );
    drop(runtime);
    let runtime = fixture.open();
    assert_callback_loads(&runtime, &healed);
}

fn edited_recorded_manifest() -> String {
    CALLBACK_MANIFEST
        .replace("name: callback", "name: edited")
        .replace(
            "description: Callback fixture.",
            "description: Edited fixture.",
        )
}

#[test]
fn historical_plugin_comment_rewrite_recovers_only_with_consent() {
    if !super::dispatch_admission::isolated(
        "pre_family_tool_names::historical_plugin_comment_rewrite_recovers_only_with_consent",
    ) {
        return;
    }
    let original = CALLBACK_MANIFEST.replace(
        "orbit_tools: [orbit.task.show, orbit.task.artifact.get, orbit.workflow.run.list, orbit.decision.raise]",
        "orbit_tools: [orbit.task.show, orbit.task.artifact.get]  # [orbit.decision.raise]",
    );
    // These literal replacements are the bytes published by the former scanner.
    let historical = original
        .replace("orbit.task.artifact.get", "orbit.task.artifact:get")
        .replace("# [orbit.decision.raise]", "# [orbit.decision:raise]");
    for case in ["authentic", "edited", "wrong original"] {
        let fixture = Fixture::new();
        std::fs::create_dir_all(fixture.global.join("state")).unwrap();
        drop(fixture.open());
        let install = fixture.global.join("plugins/callback/1.0.0");
        install_callback_tree(&install);
        let runtime = fixture.open();
        record_callback(&runtime, &install, &original);
        drop(runtime);
        let digest = orbit_tools::plugin::manifest_digest(original.as_bytes());
        let originals = fixture.global.join("state/plugin-tool-name-originals");
        std::fs::create_dir_all(&originals).unwrap();
        let retained = if case == "wrong original" {
            original.replace("Callback fixture.", "Different original.")
        } else {
            original.clone()
        };
        std::fs::write(originals.join(format!("{digest}.yaml")), retained).unwrap();
        let on_disk = if case == "edited" {
            historical.replace("Callback fixture.", "Unconsented edit.")
        } else {
            historical.clone()
        };
        std::fs::write(install.join("plugin.yaml"), &on_disk).unwrap();
        fixture.forget_migration();
        drop(fixture.open());
        let runtime = fixture.open();
        // A retained file that fails the recorded digest is never trusted, but
        // the bounded reconstruction still proves the real original.
        if case != "edited" {
            assert_callback_loads(&runtime, &historical);
        } else {
            let plugin = callback_plugin(&runtime);
            assert_eq!(plugin.status, orbit_types::plugin::PluginStatus::Inactive);
            assert_eq!(plugin.manifest_digest, digest);
            assert!(
                plugin
                    .diagnostic
                    .unwrap_or_default()
                    .contains("does not match the stored digest")
            );
        }
        assert_eq!(
            std::fs::read_to_string(install.join("plugin.yaml")).unwrap(),
            on_disk
        );
    }
}

#[test]
fn pre_receipt_plugin_comment_rewrite_recovers_without_a_retained_original() {
    if !super::dispatch_admission::isolated(
        "pre_family_tool_names::pre_receipt_plugin_comment_rewrite_recovers_without_a_retained_original",
    ) {
        return;
    }
    let original = CALLBACK_MANIFEST.replace(
        "orbit_tools: [orbit.task.show, orbit.task.artifact.get, orbit.workflow.run.list, orbit.decision.raise]",
        "orbit_tools: [orbit.task.show, orbit.task.artifact.get]  # [orbit.decision.raise]",
    );
    // The bytes the pre-receipt writer published: it rewrote the comment too
    // and kept no original.
    let historical = original
        .replace("orbit.task.artifact.get", "orbit.task.artifact:get")
        .replace("# [orbit.decision.raise]", "# [orbit.decision:raise]");
    for case in ["authentic", "edited"] {
        let fixture = Fixture::new();
        std::fs::create_dir_all(fixture.global.join("state")).unwrap();
        drop(fixture.open());
        let install = fixture.global.join("plugins/callback/1.0.0");
        install_callback_tree(&install);
        let runtime = fixture.open();
        record_callback(&runtime, &install, &original);
        drop(runtime);
        let digest = orbit_tools::plugin::manifest_digest(original.as_bytes());
        let on_disk = if case == "edited" {
            historical.replace("Callback fixture.", "Unconsented edit.")
        } else {
            historical.clone()
        };
        std::fs::write(install.join("plugin.yaml"), &on_disk).unwrap();
        fixture.forget_migration();
        assert!(
            !fixture
                .global
                .join("state/plugin-tool-name-originals")
                .exists(),
            "no original may be retained"
        );
        // The receipt-backed pass skipped this pair and still published its
        // completion marker, which stays in place.
        let v3_marker = fixture
            .global
            .join("state")
            .join(PLUGIN_V3_MIGRATION_MARKER);
        std::fs::write(&v3_marker, "2026-01-01T00:00:00Z\n").unwrap();

        // Ordinary writable opens reconcile the digest without removing a marker.
        drop(fixture.open());
        for _ in 0..2 {
            let runtime = fixture.open();
            if case == "authentic" {
                assert_callback_loads(&runtime, &historical);
            } else {
                let plugin = callback_plugin(&runtime);
                assert_eq!(plugin.status, orbit_types::plugin::PluginStatus::Inactive);
                assert_eq!(plugin.manifest_digest, digest);
            }
            assert_eq!(
                std::fs::read_to_string(install.join("plugin.yaml")).unwrap(),
                on_disk
            );
        }
        assert!(v3_marker.exists(), "the earlier marker is never removed");
    }
}

#[test]
fn historical_plugin_rewrite_retries_after_the_intermediate_scanner_marked_it_complete() {
    if !super::dispatch_admission::isolated(
        "pre_family_tool_names::historical_plugin_rewrite_retries_after_the_intermediate_scanner_marked_it_complete",
    ) {
        return;
    }
    let original = CALLBACK_MANIFEST.replace(
        "orbit_tools: [orbit.task.show, orbit.task.artifact.get, orbit.workflow.run.list, orbit.decision.raise]",
        "orbit_tools: [orbit.task.show, orbit.task.artifact.get]  # [orbit.decision.raise]",
    );
    let historical = original
        .replace("orbit.task.artifact.get", "orbit.task.artifact:get")
        .replace("# [orbit.decision.raise]", "# [orbit.decision:raise]");
    for case in ["authentic", "edited", "wrong original"] {
        let fixture = Fixture::new();
        std::fs::create_dir_all(fixture.global.join("state")).unwrap();
        drop(fixture.open());
        let install = fixture.global.join("plugins/callback/1.0.0");
        install_callback_tree(&install);
        let runtime = fixture.open();
        record_callback(&runtime, &install, &original);
        drop(runtime);
        let digest = orbit_tools::plugin::manifest_digest(original.as_bytes());
        let originals = fixture.global.join("state/plugin-tool-name-originals");
        std::fs::create_dir_all(&originals).unwrap();
        let retained = if case == "wrong original" {
            original.replace("Callback fixture.", "Different original.")
        } else {
            original.clone()
        };
        std::fs::write(originals.join(format!("{digest}.yaml")), retained).unwrap();
        let on_disk = if case == "edited" {
            historical.replace("Callback fixture.", "Unconsented edit.")
        } else {
            historical.clone()
        };
        std::fs::write(install.join("plugin.yaml"), &on_disk).unwrap();
        // The intermediate scanner skipped this file and still published its
        // completion marker; no other marker exists.
        fixture.forget_migration();
        let state = fixture.global.join("state");
        std::fs::write(
            state.join(PLUGIN_V2_MIGRATION_MARKER),
            "2026-01-01T00:00:00Z\n",
        )
        .unwrap();

        // Ordinary writable opens reconcile the digest without removing a marker.
        drop(fixture.open());
        for _ in 0..2 {
            let runtime = fixture.open();
            // A wrong retained file is ignored; reconstruction proves the original.
            if case != "edited" {
                assert_callback_loads(&runtime, &historical);
            } else {
                let plugin = callback_plugin(&runtime);
                assert_eq!(plugin.status, orbit_types::plugin::PluginStatus::Inactive);
                assert_eq!(plugin.manifest_digest, digest);
            }
            assert_eq!(
                std::fs::read_to_string(install.join("plugin.yaml")).unwrap(),
                on_disk
            );
        }
    }
}

#[test]
fn mixed_plugin_tool_rewrites_recover_without_accepting_unrelated_edits() {
    if !super::dispatch_admission::isolated(
        "pre_family_tool_names::mixed_plugin_tool_rewrites_recover_without_accepting_unrelated_edits",
    ) {
        return;
    }
    for retained_original in [false, true] {
        let fixture = Fixture::new();
        std::fs::create_dir_all(fixture.global.join("state")).unwrap();
        std::fs::create_dir_all(fixture.workspace.join("state")).unwrap();
        drop(fixture.open());
        let install = fixture.global.join("plugins/callback/1.0.0");
        install_callback_tree(&install);
        let tools = if retained_original {
            // More ambiguous occurrences than compatibility recovery tries:
            // only the exact retained original can recover this torn pair.
            format!(
                "orbit.task.artifact.get, {}",
                ["orbit.decision:raise"; 12].join(", ")
            )
        } else {
            "orbit.task.artifact.get, orbit.decision:raise".to_string()
        };
        let original = CALLBACK_MANIFEST.replace(
            "orbit.task.show, orbit.task.artifact.get, orbit.workflow.run.list, orbit.decision.raise",
            &tools,
        );
        let healed = original.replace("orbit.task.artifact.get", "orbit.task.artifact:get");
        std::fs::write(install.join("plugin.yaml"), &original).unwrap();
        let runtime = fixture.open();
        record_callback(&runtime, &install, &original);
        drop(runtime);
        fixture.forget_migration();
        if retained_original {
            // Let the real forward rewrite land, fail its digest record and
            // suppress rollback deterministically, as an interruption would.
            orbit_core::test_support::with_plugin_manifest_publish_hook(
                || {
                    orbit_core::test_support::fail_next_plugin_digest_upsert();
                    orbit_core::test_support::fail_next_plugin_manifest_restore();
                },
                || drop(fixture.open()),
            );
            let digest = orbit_tools::plugin::manifest_digest(original.as_bytes());
            assert_eq!(
                std::fs::read_to_string(
                    fixture
                        .global
                        .join(format!("state/plugin-tool-name-originals/{digest}.yaml"))
                )
                .unwrap(),
                original,
                "the original must survive before the torn pair is published"
            );
            assert_eq!(
                std::fs::read_to_string(install.join("plugin.yaml")).unwrap(),
                healed
            );
            let connection = rusqlite::Connection::open(fixture.global.join("orbit.db")).unwrap();
            let stored_digest: String = connection
                .query_row(
                    "SELECT manifest_digest FROM plugins WHERE name = 'callback'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(stored_digest, digest, "the digest record did not land");
            assert!(
                !fixture
                    .global
                    .join("state")
                    .join(PLUGIN_MIGRATION_MARKER)
                    .exists()
            );
        } else {
            // An older binary left no original, and incorrectly marked its
            // pass complete. Ordinary opens must revisit that v1 marker.
            std::fs::write(install.join("plugin.yaml"), &healed).unwrap();
            std::fs::write(
                fixture.global.join("state").join(MIGRATION_MARKER),
                "old pass\n",
            )
            .unwrap();
        }
        drop(fixture.open());
        let runtime = fixture.open();
        assert_callback_loads(&runtime, &healed);
        assert!(
            fixture
                .global
                .join("state")
                .join(PLUGIN_MIGRATION_MARKER)
                .is_file()
        );

        // Even with a retained original, an unrelated edit must not gain
        // consent. Reset only the row to emulate the same torn pair again.
        record_callback(&runtime, &install, &original);
        drop(runtime);
        let edited = healed.replace("Callback fixture.", "Unconsented description.");
        std::fs::write(install.join("plugin.yaml"), &edited).unwrap();
        fixture.forget_migration();
        drop(fixture.open());
        let runtime = fixture.open();
        let plugin = callback_plugin(&runtime);
        assert_eq!(plugin.status, orbit_types::plugin::PluginStatus::Inactive);
        assert!(
            plugin
                .diagnostic
                .unwrap_or_default()
                .contains("does not match the stored digest")
        );
        assert_eq!(
            std::fs::read_to_string(install.join("plugin.yaml")).unwrap(),
            edited
        );
        assert_eq!(
            plugin.manifest_digest,
            orbit_tools::plugin::manifest_digest(original.as_bytes()),
            "an unrelated edit must not acquire consent during recovery"
        );
    }
}

fn edited_unconsented_manifest() -> String {
    edited_recorded_manifest().replace(
        "description: Edited fixture.",
        "description: Operator edited this manifest.",
    )
}

/// Overlapping opens: one pass finishes the plugin rewrite and its marker,
/// the other pass's digest record then fails. The later open must load the
/// plugin without anyone deleting that marker, and an unconsented edit in
/// the same pass must stay refused.
#[test]
fn a_competing_plugin_migration_survives_a_failed_digest_write() {
    if !super::dispatch_admission::isolated(
        "pre_family_tool_names::a_competing_plugin_migration_survives_a_failed_digest_write",
    ) {
        return;
    }
    let fixture = Fixture::new();
    // The marker is recorded only when the state directory already exists.
    std::fs::create_dir_all(fixture.global.join("state")).unwrap();
    std::fs::create_dir_all(fixture.workspace.join("state")).unwrap();
    drop(fixture.open());

    let callback_install = fixture.global.join("plugins/callback/1.0.0");
    install_callback_tree(&callback_install);
    let edited_install = fixture.global.join("plugins/edited/1.0.0");
    let edited_recorded = edited_recorded_manifest();
    let edited_on_disk = edited_unconsented_manifest();
    assert_ne!(edited_recorded, edited_on_disk);
    install_callback_tree(&edited_install);
    std::fs::write(edited_install.join("plugin.yaml"), &edited_recorded).unwrap();

    // Record both rows while the empty open's marker suppresses migration,
    // then plant the unconsented edit before the marker is forgotten.
    let runtime = fixture.open();
    record_callback(&runtime, &callback_install, CALLBACK_MANIFEST);
    record_plugin(&runtime, "edited", &edited_install, &edited_recorded);
    drop(runtime);
    std::fs::write(edited_install.join("plugin.yaml"), &edited_on_disk).unwrap();
    fixture.forget_migration();

    let healed = healed_callback_manifest();
    let global = fixture.global.clone();
    let workspace = fixture.workspace.clone();
    orbit_core::test_support::with_plugin_manifest_publish_hook(
        move || {
            // The competing opener reads the consented manifest, records the
            // healed digest and publishes the completion marker before this
            // opener writes the file.
            orbit_core::composition::from_roots(&global, &workspace).unwrap();
            orbit_core::test_support::fail_next_plugin_digest_upsert();
        },
        || drop(fixture.open()),
    );

    let marker = fixture.global.join("state").join(PLUGIN_MIGRATION_MARKER);
    assert!(
        marker.is_file(),
        "the completed competing pass keeps the marker"
    );
    assert_eq!(
        std::fs::read_to_string(callback_install.join("plugin.yaml")).unwrap(),
        healed,
        "a failed digest write must not restore a rewrite the competing pass recorded"
    );
    assert_eq!(
        std::fs::read_to_string(edited_install.join("plugin.yaml")).unwrap(),
        edited_on_disk,
        "an unconsented manifest edit is not rewritten"
    );

    let runtime = fixture.open();
    assert_callback_loads(&runtime, &healed);
    let edited = orbit_core::app::plugin::list_plugins(runtime.host())
        .unwrap()
        .into_iter()
        .find(|plugin| plugin.name == "edited")
        .expect("edited is installed");
    assert_eq!(
        edited.status,
        orbit_types::plugin::PluginStatus::Inactive,
        "an unconsented manifest stays refused: {}",
        edited.diagnostic.clone().unwrap_or_default()
    );
    let diagnostic = edited.diagnostic.unwrap_or_default();
    assert!(
        diagnostic.contains("does not match the stored digest"),
        "digest mismatch refused the unconsented manifest: {diagnostic}"
    );
    assert!(
        marker.is_file(),
        "the later open loads the plugin without deleting the marker"
    );
}

/// Only a whole list item is offered to the mapper. A quoted item and an item
/// with a trailing comment convert; a partial name, an item followed by prose,
/// and whole-line or trailing comments (including bracketed, comma-separated, or
/// dash-prefixed spellings) stay byte for byte across forward rewrites and
/// legacy preimage recovery.
#[test]
fn token_boundaries_rewrite_only_whole_list_items() {
    if !super::dispatch_admission::isolated(
        "pre_family_tool_names::token_boundaries_rewrite_only_whole_list_items",
    ) {
        return;
    }
    let fixture = Fixture::new();
    std::fs::write(fixture.auto_task("boundary-review"), BOUNDARY_DEFINITION).unwrap();
    let install = fixture.global.join("plugins/callback/1.0.0");
    install_callback_tree(&install);
    let plugin_manifest = "\
schemaVersion: 2
kind: Plugin
metadata:
  name: callback
  version: 1.0.0
  description: Callback fixture.
spec:
  permissions:
    # [orbit.task.artifact.get], - orbit.decision.raise
    # [orbit.task.artifact:get], - orbit.decision:raise
    orbit_tools: [orbit.task.show, orbit.task.artifact.get]  # [orbit.decision.raise], orbit.decision:raise
  backend:
    type: exec
    command: bin/backend.sh
  tools:
    - name: hello
      description: Say hello.
      execution_kind: read_only
      mcp_scope: workspace
";
    let plugin_healed = plugin_manifest.replace(
        "orbit_tools: [orbit.task.show, orbit.task.artifact.get]",
        "orbit_tools: [orbit.task.show, orbit.task.artifact:get]",
    );
    std::fs::write(install.join("plugin.yaml"), plugin_manifest).unwrap();
    let runtime = fixture.open();
    record_callback(&runtime, &install, plugin_manifest);
    drop(runtime);
    fixture.forget_migration();
    let runtime = fixture.open();
    assert_eq!(
        std::fs::read_to_string(fixture.auto_task("boundary-review")).unwrap(),
        BOUNDARY_HEALED,
    );
    assert_eq!(
        std::fs::read_to_string(install.join("plugin.yaml")).unwrap(),
        plugin_healed,
        "plugin forward rewrite keeps whole-line and trailing comments byte-identical"
    );
    assert_callback_loads(&runtime, &plugin_healed);

    // Pre-receipt legacy preimage recovery (without a retained original) must
    // also keep comments byte-identical so the recovered preimage matches the
    // original manifest digest.
    let originals_dir = fixture.global.join("state/plugin-tool-name-originals");
    if originals_dir.exists() {
        std::fs::remove_dir_all(&originals_dir).unwrap();
    }
    record_callback(&runtime, &install, plugin_manifest);
    drop(runtime);
    fixture.forget_migration();
    drop(fixture.open());
    let runtime = fixture.open();
    assert_eq!(
        std::fs::read_to_string(install.join("plugin.yaml")).unwrap(),
        plugin_healed
    );
    assert_callback_loads(&runtime, &plugin_healed);
}

#[test]
fn interrupted_managed_auto_task_migration_converges_without_converting_forks() {
    if !super::dispatch_admission::isolated(
        "pre_family_tool_names::interrupted_managed_auto_task_migration_converges_without_converting_forks",
    ) {
        return;
    }
    let fixture = Fixture::new();
    std::fs::create_dir_all(fixture.global.join("state")).unwrap();
    std::fs::create_dir_all(fixture.workspace.join("state")).unwrap();
    drop(fixture.open());
    reconcile_workspace_managed_artifacts(&fixture.global, &fixture.workspace, None, "main", false)
        .unwrap();

    let managed = fixture.auto_task("code-review");
    let shipped = std::fs::read_to_string(&managed).unwrap();
    let legacy = pre_family(&shipped);
    assert_ne!(legacy, shipped);

    // Keep an operator-forked definition in the same catalog so every recovery
    // path must preserve it as a fork.
    let forked = fixture.auto_task("qa-full-sweep");
    let shipped_fork = std::fs::read_to_string(&forked).unwrap();
    std::fs::write(&forked, format!("# operator fork note\n{shipped_fork}")).unwrap();

    let manifest_digest_for = |name: &str| -> String {
        let manifest: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(fixture.workspace.join("auto_tasks").join(MANAGED_MANIFEST))
                .unwrap(),
        )
        .unwrap();
        manifest["assets"][name].as_str().unwrap().to_string()
    };

    // 1. A failed manifest write with working rollback restores the pre-family
    // file and keeps the upgrade marker absent so the next open finishes it.
    std::fs::write(&managed, &legacy).unwrap();
    track_as_managed(&fixture.workspace, "code-review");
    fixture.forget_migration();
    orbit_core::test_support::with_auto_task_publish_hook(
        orbit_core::test_support::fail_next_auto_task_manifest_write,
        || drop(fixture.open()),
    );
    assert_eq!(std::fs::read_to_string(&managed).unwrap(), legacy);
    assert!(
        !fixture
            .workspace
            .join("state")
            .join(MIGRATION_MARKER)
            .exists(),
        "failed manifest write must keep the migration marker absent"
    );
    let runtime = fixture.open();
    assert_eq!(std::fs::read_to_string(&managed).unwrap(), shipped);
    assert_eq!(
        manifest_digest_for("code-review"),
        sha256(shipped.as_bytes())
    );
    assert_eq!(
        orbit_core::app::auto_task::auto_task_layering(runtime.base(), "code-review")
            .unwrap()
            .body,
        AutoTaskBody::Managed
    );
    assert_eq!(
        orbit_core::app::auto_task::auto_task_layering(runtime.base(), "qa-full-sweep")
            .unwrap()
            .body,
        AutoTaskBody::Forked
    );
    drop(runtime);

    // 2. When rollback fails/crashes after publishing the rewritten definition,
    // all four paths (upgrade, scheduler load, mint, workspace sync) converge
    // the manifest digest to the healed bytes without converting the fork.
    let plant_torn_pair = |with_retained_original: bool| {
        let originals = fixture
            .workspace
            .join("state/auto-task-tool-name-originals");
        if originals.exists() {
            std::fs::remove_dir_all(&originals).unwrap();
        }
        std::fs::write(&managed, &legacy).unwrap();
        track_as_managed(&fixture.workspace, "code-review");
        if with_retained_original {
            fixture.forget_migration();
            orbit_core::test_support::with_auto_task_publish_hook(
                || {
                    orbit_core::test_support::fail_next_auto_task_manifest_write();
                    orbit_core::test_support::fail_next_auto_task_manifest_restore();
                },
                || drop(fixture.open()),
            );
            assert_eq!(std::fs::read_to_string(&managed).unwrap(), shipped);
            assert_eq!(
                manifest_digest_for("code-review"),
                sha256(legacy.as_bytes())
            );
        } else {
            std::fs::write(&managed, &shipped).unwrap();
            assert_eq!(
                manifest_digest_for("code-review"),
                sha256(legacy.as_bytes())
            );
        }
    };

    // 2a. Upgrade path (including revisiting a v1 marker left by an older pass).
    plant_torn_pair(true);
    std::fs::write(
        fixture.workspace.join("state").join(MIGRATION_MARKER),
        "old pass\n",
    )
    .unwrap();
    let runtime = fixture.open();
    assert_eq!(
        manifest_digest_for("code-review"),
        sha256(shipped.as_bytes())
    );
    assert_eq!(
        orbit_core::app::auto_task::auto_task_layering(runtime.base(), "code-review")
            .unwrap()
            .body,
        AutoTaskBody::Managed
    );
    assert_eq!(
        orbit_core::app::auto_task::auto_task_layering(runtime.base(), "qa-full-sweep")
            .unwrap()
            .body,
        AutoTaskBody::Forked
    );

    // 2b. Scheduler definition load path (also without retained original).
    plant_torn_pair(false);
    orbit_core::app::auto_task::run_auto_task_scheduler_at(
        &runtime,
        chrono::Utc::now(),
        orbit_core::app::auto_task::SchedulerOptions::default(),
    )
    .unwrap();
    assert_eq!(
        manifest_digest_for("code-review"),
        sha256(shipped.as_bytes())
    );
    assert_eq!(
        orbit_core::app::auto_task::auto_task_layering(runtime.base(), "code-review")
            .unwrap()
            .body,
        AutoTaskBody::Managed
    );
    assert_eq!(
        orbit_core::app::auto_task::auto_task_layering(runtime.base(), "qa-full-sweep")
            .unwrap()
            .body,
        AutoTaskBody::Forked
    );

    // 2c. Mint path. A fresh open would already heal the torn pair (2a), so
    // mint runs on the runtime opened before it was planted.
    plant_torn_pair(true);
    assert_eq!(
        manifest_digest_for("code-review"),
        sha256(legacy.as_bytes()),
        "only mint may heal the torn pair"
    );
    orbit_core::app::auto_task::auto_task_mint(&runtime, "code-review").unwrap();
    assert_eq!(
        manifest_digest_for("code-review"),
        sha256(shipped.as_bytes())
    );
    assert_eq!(
        orbit_core::app::auto_task::auto_task_layering(runtime.base(), "code-review")
            .unwrap()
            .body,
        AutoTaskBody::Managed
    );
    assert_eq!(
        orbit_core::app::auto_task::auto_task_layering(runtime.base(), "qa-full-sweep")
            .unwrap()
            .body,
        AutoTaskBody::Forked
    );

    // 2d. Workspace sync path.
    plant_torn_pair(false);
    let report = reconcile_workspace_managed_artifacts(
        &fixture.global,
        &fixture.workspace,
        None,
        "main",
        false,
    )
    .unwrap();
    assert_eq!(
        manifest_digest_for("code-review"),
        sha256(shipped.as_bytes())
    );
    assert_eq!(
        orbit_core::app::auto_task::auto_task_layering(runtime.base(), "code-review")
            .unwrap()
            .body,
        AutoTaskBody::Managed
    );
    assert_eq!(
        orbit_core::app::auto_task::auto_task_layering(runtime.base(), "qa-full-sweep")
            .unwrap()
            .body,
        AutoTaskBody::Forked
    );
    assert!(
        !report.actions.iter().any(|action| {
            action.name == "code-review"
                && action.outcome == orbit_core::app::workspace::ManagedArtifactOutcome::Preserved
        }),
        "recovered managed definition must not be treated as a fork: {report:?}"
    );
}
