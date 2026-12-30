use chrono::{TimeZone, Utc};
use orbit_registry::workspace_registry::{
    WorkspaceValidationMode, assign_checkout_role, find_checkout_by_path, find_workspace,
    find_workspace_by_id, find_workspace_by_path, load_registry_from, load_validated_registry_from,
    load_validated_registry_from_with_machine, remove_workspace,
};
use orbit_types::workspace::{
    Workspace, WorkspaceCheckout, WorkspaceCheckoutRole, WorkspaceRegistry, WorkspaceStatus,
};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::tempdir;

fn timestamp() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 7, 18, 1, 2, 3)
        .single()
        .expect("fixed timestamp")
}

fn logical_workspace(id: &str, owner_machine_id: Option<&str>) -> Workspace {
    Workspace {
        id: id.to_string(),
        name: id.trim_start_matches("ws_").to_string(),
        retired_names: Vec::new(),
        owner_machine_id: owner_machine_id.map(str::to_string),
        git_remote: Some("git@example.test:orbit/repo.git".to_string()),
        ship_mode: Some("pr".to_string()),
        base_branch: "agent-main".to_string(),
        status: WorkspaceStatus::Active,
        created_at: timestamp(),
        updated_at: timestamp(),
    }
}

fn write_machine_identity(root: &Path, machine_id: &str) {
    fs::write(
        root.join("config.toml"),
        format!(
            "[machine]\nid = \"{machine_id}\"\nname = \"test-machine\"\ntask_prefix = \"ORB\"\n"
        ),
    )
    .expect("write machine identity");
}

fn write_json(path: &Path, value: &Value) -> Vec<u8> {
    let bytes = serde_json::to_vec_pretty(value).expect("serialize fixture");
    fs::write(path, &bytes).expect("write fixture");
    bytes
}

#[test]
fn a_machine_identity_requires_valid_checkout_roles_by_workspace_id() {
    let cases = [
        (
            json!({
                "workspace_id": "ws_missing_role",
                "repo_root": "/repos/missing",
                "orbit_dir": "/repos/missing/.orbit"
            }),
            "missing a local checkout role",
        ),
        (
            json!({
                "workspace_id": "ws_unknown_role",
                "repo_root": "/repos/unknown",
                "orbit_dir": "/repos/unknown/.orbit",
                "role": "secondary"
            }),
            "unknown checkout role 'secondary'",
        ),
        (
            json!({
                "workspace_id": "ws_contradictory",
                "repo_root": "/repos/contradictory",
                "orbit_dir": "/repos/contradictory/.orbit",
                "role": "owner"
            }),
            "logical owner is machine 'hm_remote'",
        ),
        (
            json!({
                "workspace_id": "ws_replica_without_owner",
                "repo_root": "/repos/replica",
                "orbit_dir": "/repos/replica/.orbit",
                "role": "replica"
            }),
            "replica role without owner_machine_id",
        ),
    ];

    for (checkout, expected) in cases {
        let root = tempdir().expect("tempdir");
        write_machine_identity(root.path(), "hm_local");
        let path = root.path().join("workspaces.json");
        let workspace_id = checkout["workspace_id"].as_str().expect("workspace id");
        let owner = match workspace_id {
            "ws_contradictory" | "ws_replica_without_owner" => Some("hm_remote"),
            _ => Some("hm_local"),
        };
        let original = write_json(
            &path,
            &json!({
                "schema_version": 1,
                "workspaces": [logical_workspace(workspace_id, owner)],
                "checkouts": [checkout]
            }),
        );

        let error = load_registry_from(&path).expect_err("invalid role must fail closed");
        let message = error.to_string();
        assert!(message.contains(workspace_id), "{message}");
        assert!(message.contains(expected), "{message}");
        assert_eq!(fs::read(&path).expect("read unchanged registry"), original);
        if workspace_id == "ws_missing_role" {
            assert!(
                message.contains("restore a known-good copy of"),
                "{message}"
            );
            let mut repaired: Value = serde_json::from_slice(&original).expect("registry JSON");
            repaired["checkouts"][0]["role"] = json!("owner");
            write_json(&path, &repaired);
            let recovered = load_registry_from(&path).expect("load restored registry");
            assert_eq!(
                recovered.checkouts[0].role,
                Some(WorkspaceCheckoutRole::Owner)
            );
        }
    }
}

/// A checkout is recorded at its resolved path. Once its directory is deleted
/// the path can no longer be canonicalized whole, so a spelling through a
/// symlinked ancestor has to be resolved up to the first directory that still
/// exists, or `workspace remove <path>` cannot name the checkout it recorded.
#[cfg(unix)]
#[test]
fn a_deleted_checkout_is_found_by_a_path_spelled_through_a_symlinked_ancestor() {
    let temp = tempfile::tempdir().expect("tempdir");
    let real = temp.path().join("real");
    std::fs::create_dir_all(real.join("repo")).expect("checkout directory");
    let linked = temp.path().join("linked");
    std::os::unix::fs::symlink(&real, &linked).expect("link the checkout parent");
    let recorded = linked
        .join("repo")
        .canonicalize()
        .expect("resolve the checkout");
    let registry = WorkspaceRegistry {
        workspaces: vec![logical_workspace("ws_gone", None)],
        checkouts: vec![WorkspaceCheckout::owner(
            "ws_gone".to_string(),
            recorded.clone(),
            recorded.join(".orbit"),
        )],
        ..Default::default()
    };
    std::fs::remove_dir_all(real.join("repo")).expect("delete the checkout");

    for spelled in [linked.join("repo"), linked.join("repo/src")] {
        assert_eq!(
            find_checkout_by_path(&registry, &spelled)
                .map(|checkout| checkout.workspace_id.as_str()),
            Some("ws_gone"),
            "{} names the deleted checkout recorded at {}",
            spelled.display(),
            recorded.display()
        );
    }
    assert!(find_checkout_by_path(&registry, &linked.join("elsewhere")).is_none());
}

/// An alias outside the checkout tree points at the checkout's physical root.
/// Deleting the checkout leaves the alias dangling, but its stored target still
/// names the recorded root, so the alias and a descendant spelling find it.
#[cfg(unix)]
#[test]
fn a_dangling_alias_to_a_deleted_checkout_still_names_the_checkout() {
    let temp = tempfile::tempdir().expect("tempdir");
    let physical = temp.path().join("physical");
    std::fs::create_dir_all(physical.join("checkout")).expect("checkout directory");
    let recorded = physical
        .join("checkout")
        .canonicalize()
        .expect("resolve the checkout");
    let alias = temp.path().join("alias");
    std::os::unix::fs::symlink(&recorded, &alias).expect("alias the checkout");
    let registry = WorkspaceRegistry {
        workspaces: vec![logical_workspace("ws_aliased", None)],
        checkouts: vec![WorkspaceCheckout::owner(
            "ws_aliased".to_string(),
            recorded.clone(),
            recorded.join(".orbit"),
        )],
        ..Default::default()
    };
    std::fs::remove_dir_all(&recorded).expect("delete the checkout");

    for spelled in [alias.clone(), alias.join("src"), recorded.join("src")] {
        assert_eq!(
            find_checkout_by_path(&registry, &spelled)
                .map(|checkout| checkout.workspace_id.as_str()),
            Some("ws_aliased"),
            "{} names the deleted checkout recorded at {}",
            spelled.display(),
            recorded.display()
        );
    }
    assert!(find_checkout_by_path(&registry, &temp.path().join("other")).is_none());
}

/// A stale checkout path may later be occupied by a symlink loop. The loop
/// cannot be followed, but the symlinked ancestor above it still resolves, so
/// the recorded checkout is found by the ancestor rather than lost to the raw
/// spelling.
#[cfg(unix)]
#[test]
fn a_looped_tail_keeps_the_resolved_ancestor_for_checkout_lookup() {
    let temp = tempfile::tempdir().expect("tempdir");
    let real = temp.path().join("real");
    std::fs::create_dir_all(real.join("stale")).expect("checkout directory");
    let linked = temp.path().join("linked");
    std::os::unix::fs::symlink(&real, &linked).expect("link the checkout parent");
    let recorded = linked
        .join("stale")
        .canonicalize()
        .expect("resolve the checkout");
    let registry = WorkspaceRegistry {
        workspaces: vec![logical_workspace("ws_looped", None)],
        checkouts: vec![WorkspaceCheckout::owner(
            "ws_looped".to_string(),
            recorded.clone(),
            recorded.join(".orbit"),
        )],
        ..Default::default()
    };
    std::fs::remove_dir_all(real.join("stale")).expect("delete the checkout");

    // Ordinary missing tail, before the loop exists.
    assert_eq!(
        find_checkout_by_path(&registry, &linked.join("stale/src"))
            .map(|checkout| checkout.workspace_id.as_str()),
        Some("ws_looped")
    );

    std::os::unix::fs::symlink(real.join("stale"), real.join("stale")).expect("loop at checkout");
    for spelled in [linked.join("stale"), linked.join("stale/src")] {
        assert_eq!(
            find_checkout_by_path(&registry, &spelled)
                .map(|checkout| checkout.workspace_id.as_str()),
            Some("ws_looped"),
            "{} names the checkout recorded at {}",
            spelled.display(),
            recorded.display()
        );
    }
    assert!(find_checkout_by_path(&registry, &linked.join("elsewhere/src")).is_none());
}

#[test]
fn exact_id_lookup_survives_a_name_that_matches_another_workspace_id() {
    let mut registry = WorkspaceRegistry {
        workspaces: vec![
            logical_workspace("ws_alpha", None),
            logical_workspace("ws_ws_alpha", None),
        ],
        checkouts: vec![
            WorkspaceCheckout::owner(
                "ws_alpha".to_string(),
                PathBuf::from("/repos/alpha"),
                PathBuf::from("/repos/alpha/.orbit"),
            ),
            WorkspaceCheckout::owner(
                "ws_ws_alpha".to_string(),
                PathBuf::from("/repos/ws_alpha"),
                PathBuf::from("/repos/ws_alpha/.orbit"),
            ),
        ],
        ..Default::default()
    };
    registry.workspaces[0].name = "alpha".to_string();
    registry.workspaces[1].name = "ws_alpha".to_string();
    let before = registry.clone();

    assert_eq!(
        find_workspace_by_id(&registry, "ws_alpha").map(|workspace| workspace.name.as_str()),
        Some("alpha")
    );
    assert_eq!(
        find_workspace_by_id(&registry, "ws_ws_alpha").map(|workspace| workspace.name.as_str()),
        Some("ws_alpha")
    );
    assert_eq!(
        find_workspace_by_path(&registry, Path::new("/repos/alpha/src"))
            .map(|workspace| workspace.id.as_str()),
        Some("ws_alpha")
    );

    let ambiguous = find_workspace(&registry, "ws_alpha")
        .expect_err("id-or-name selector must stay fail-closed")
        .to_string();
    assert!(
        ambiguous.contains("ambiguous workspace selector"),
        "{ambiguous}"
    );

    let removed = remove_workspace(&mut registry, "ws_alpha")
        .expect_err("removal must reject an ambiguous selector")
        .to_string();
    assert!(
        removed.contains("ambiguous workspace selector"),
        "{removed}"
    );
    assert_eq!(registry, before);

    let assigned = assign_checkout_role(
        &mut registry,
        "ws_alpha",
        WorkspaceCheckoutRole::Owner,
        None,
        None,
    )
    .expect_err("role assignment must reject an ambiguous selector")
    .to_string();
    assert!(
        assigned.contains("ambiguous workspace selector"),
        "{assigned}"
    );
    assert_eq!(registry, before);
}

#[cfg(unix)]
#[test]
fn registry_io_rejects_a_symlinked_registry_file() {
    let root = tempdir().expect("tempdir");
    let outside = tempdir().expect("tempdir");
    let target = outside.path().join("workspaces.json");
    fs::write(&target, b"not a registry").expect("write target");
    let path = root.path().join("workspaces.json");
    std::os::unix::fs::symlink(&target, &path).expect("create registry symlink");

    let error = load_registry_from(&path).expect_err("symlinked registry must fail");

    assert!(
        error.to_string().contains("must not be a symlink"),
        "unexpected: {error}"
    );
}

#[test]
fn workspace_rename_forwards_retired_names_and_enforces_uniqueness() {
    use orbit_registry::workspace_registry::{
        WorkspaceRegistryMachineContext, find_workspace_with_forward, register_workspace,
        rename_workspace, resolve_logical_workspace_with_forward, sync_replica_workspace_name,
        validate_workspace_registry, workspace_forward_warning,
    };

    let mut registry = WorkspaceRegistry::default();
    let now = Utc::now();
    register_workspace(
        &mut registry,
        Workspace {
            id: "ws_boson".into(),
            name: "boson".into(),
            retired_names: Vec::new(),
            owner_machine_id: None,
            git_remote: None,
            ship_mode: None,
            base_branch: "main".into(),
            status: WorkspaceStatus::Active,
            created_at: now,
            updated_at: now,
        },
    )
    .expect("register boson");
    register_workspace(
        &mut registry,
        Workspace {
            id: "ws_canon".into(),
            name: "canon".into(),
            retired_names: Vec::new(),
            owner_machine_id: None,
            git_remote: None,
            ship_mode: None,
            base_branch: "main".into(),
            status: WorkspaceStatus::Active,
            created_at: now,
            updated_at: now,
        },
    )
    .expect("register canon");

    // Rename boson -> limbus: id stays ws_boson, old name moves into retired_names.
    let renamed = rename_workspace(&mut registry, "boson", "limbus").expect("rename boson");
    assert!(renamed.changed);
    assert_eq!(renamed.workspace_id, "ws_boson");
    assert_eq!(renamed.old_name, "boson");
    assert_eq!(renamed.new_name, "limbus");
    assert_eq!(renamed.retired_names, vec!["boson"]);
    assert_eq!(renamed.forwarded_from, None);
    validate_workspace_registry(&mut registry, &WorkspaceRegistryMachineContext::default())
        .expect("registry stays valid");

    // Live name and id resolve with no forward; retired name resolves with forward + warning.
    let by_new = resolve_logical_workspace_with_forward(&registry, "limbus").expect("new name");
    assert_eq!(by_new.workspace.id, "ws_boson");
    assert_eq!(by_new.forwarded_from, None);

    let by_id = resolve_logical_workspace_with_forward(&registry, "ws_boson").expect("id");
    assert_eq!(by_id.workspace.name, "limbus");
    assert_eq!(by_id.forwarded_from, None);

    let by_old = resolve_logical_workspace_with_forward(&registry, "boson").expect("retired name");
    assert_eq!(by_old.workspace.id, "ws_boson");
    assert_eq!(by_old.workspace.name, "limbus");
    assert_eq!(by_old.forwarded_from, Some("boson"));
    let warning = workspace_forward_warning("boson", by_old.workspace);
    assert!(
        warning.contains("boson") && warning.contains("limbus") && warning.contains("ws_boson")
    );

    // Chained rename through retired name: limbus -> nexus; both boson and limbus forward.
    let chained = rename_workspace(&mut registry, "boson", "nexus").expect("chained rename");
    assert!(chained.changed);
    assert_eq!(chained.old_name, "limbus");
    assert_eq!(chained.new_name, "nexus");
    assert_eq!(chained.forwarded_from.as_deref(), Some("boson"));
    assert_eq!(chained.retired_names, vec!["boson", "limbus"]);
    assert_eq!(
        find_workspace_with_forward(&registry, "boson")
            .expect("boson")
            .expect("found")
            .workspace
            .name,
        "nexus"
    );
    assert_eq!(
        find_workspace_with_forward(&registry, "limbus")
            .expect("limbus")
            .expect("found")
            .forwarded_from,
        Some("limbus")
    );

    // No-op rename to current name reports changed=false.
    let noop = rename_workspace(&mut registry, "nexus", "nexus").expect("noop");
    assert!(!noop.changed);

    // Reclaiming own retired name moves it live and retires the previous live name.
    let reclaimed = rename_workspace(&mut registry, "nexus", "boson").expect("reclaim own retired");
    assert!(reclaimed.changed);
    assert_eq!(reclaimed.new_name, "boson");
    assert_eq!(reclaimed.retired_names, vec!["limbus", "nexus"]);
    validate_workspace_registry(&mut registry, &WorkspaceRegistryMachineContext::default())
        .expect("reclaimed registry stays valid");

    // Collisions are refused: live name, live id, and another workspace's retired name.
    assert!(rename_workspace(&mut registry, "boson", "canon").is_err());
    assert!(rename_workspace(&mut registry, "boson", "ws_canon").is_err());
    assert!(rename_workspace(&mut registry, "boson", "ws_boson").is_err());
    assert!(rename_workspace(&mut registry, "canon", "limbus").is_err());
    assert!(rename_workspace(&mut registry, "boson", "bad/name").is_err());
    assert!(rename_workspace(&mut registry, "boson", "   ").is_err());

    // Registering a new workspace with a retired name is refused.
    assert!(
        register_workspace(
            &mut registry,
            Workspace {
                id: "ws_other".into(),
                name: "limbus".into(),
                retired_names: Vec::new(),
                owner_machine_id: None,
                git_remote: None,
                ship_mode: None,
                base_branch: "main".into(),
                status: WorkspaceStatus::Active,
                created_at: now,
                updated_at: now,
            },
        )
        .is_err()
    );

    // Validation rejects hand-edited retired-name collisions with live names or ids.
    let mut bad = registry.clone();
    bad.workspaces[1].retired_names.push("ws_boson".into());
    assert!(
        validate_workspace_registry(&mut bad, &WorkspaceRegistryMachineContext::default()).is_err()
    );

    // Replica sync updates name and merges retired forwards without touching workspace_id.
    let mut replica = WorkspaceRegistry::default();
    register_workspace(
        &mut replica,
        Workspace {
            id: "ws_boson".into(),
            name: "boson".into(),
            retired_names: Vec::new(),
            owner_machine_id: None,
            git_remote: None,
            ship_mode: None,
            base_branch: "main".into(),
            status: WorkspaceStatus::Active,
            created_at: now,
            updated_at: now,
        },
    )
    .expect("register replica");
    let mut other = logical_workspace("ws_other", None);
    other.retired_names = vec!["reserved-on-replica".into()];
    register_workspace(&mut replica, other).expect("register retired forward");
    let before = replica.clone();
    let error = sync_replica_workspace_name(&mut replica, "ws_boson", "reserved-on-replica", &[])
        .expect_err("replica sync must respect another workspace's retired name");
    assert!(error.to_string().contains("retired forward"), "{error}");
    assert_eq!(replica, before);

    let synced =
        sync_replica_workspace_name(&mut replica, "ws_boson", "limbus", &["boson".to_string()])
            .expect("sync replica name");
    assert!(synced);
    assert_eq!(replica.workspaces[0].id, "ws_boson");
    assert_eq!(replica.workspaces[0].name, "limbus");
    assert_eq!(replica.workspaces[0].retired_names, vec!["boson"]);
}

fn registry_with_missing_owner_checkout(missing: &Path) -> Value {
    json!({
        "schema_version": 1,
        "workspaces": [logical_workspace("ws_orbit", None)],
        "checkouts": [{
            "workspace_id": "ws_orbit",
            "repo_root": missing.display().to_string(),
            "orbit_dir": missing.join(".orbit").display().to_string(),
            "role": "owner"
        }]
    })
}

fn persisted_status(path: &Path) -> String {
    let content = fs::read(path).expect("read persisted registry");
    let value: Value = serde_json::from_slice(&content).expect("parse persisted registry");
    value["workspaces"][0]["status"]
        .as_str()
        .expect("persisted status")
        .to_string()
}

/// BestEffort selector resolution must survive a read-only global root: when
/// only checkout liveness changed, it returns the in-memory validated
/// registry instead of failing on `.workspaces.json.lock`.
#[cfg(unix)]
#[test]
fn best_effort_validation_falls_back_to_in_memory_on_read_only_lock() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempdir().expect("tempdir");
    let missing = root.path().join("missing-checkout");
    assert!(!missing.exists());
    let path = root.path().join("workspaces.json");
    let original = write_json(&path, &registry_with_missing_owner_checkout(&missing));

    struct Restore {
        dir: PathBuf,
        file: PathBuf,
    }
    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.file, fs::Permissions::from_mode(0o644));
            let _ = fs::set_permissions(&self.dir, fs::Permissions::from_mode(0o755));
        }
    }
    let restore = Restore {
        dir: root.path().to_path_buf(),
        file: path.clone(),
    };
    fs::set_permissions(&path, fs::Permissions::from_mode(0o444))
        .expect("make registry file read-only");
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o555))
        .expect("make registry directory read-only");
    // A process that bypasses permission bits (e.g. root) cannot exercise the
    // read-only path; the writable test below still covers its behavior.
    if fs::write(root.path().join(".writability-probe"), b"probe").is_ok() {
        let _ = std::io::Write::write_all(
            &mut std::io::stderr(),
            b"skipping BestEffort read-only lock coverage: this process can write to a mode-0555 directory\n",
        );
        let _ = fs::remove_file(root.path().join(".writability-probe"));
        drop(restore);
        assert!(
            std::env::var_os("CI").is_none(),
            "CI must exercise the BestEffort read-only lock path"
        );
        return;
    }

    let registry = load_validated_registry_from(&path, WorkspaceValidationMode::BestEffort)
        .expect("BestEffort survives a read-only lock");
    assert_eq!(registry.workspaces[0].status, WorkspaceStatus::Invalid);
    assert_eq!(
        fs::read(&path).expect("read unchanged registry"),
        original,
        "BestEffort fallback must not rewrite a read-only registry"
    );
    drop(restore);
}

/// Persist stays fail-closed when the registry lock cannot be acquired, while
/// a writable BestEffort run still takes the lock and persists the validation
/// update.
#[cfg(unix)]
#[test]
fn persist_validation_stays_fail_closed_without_lock() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempdir().expect("tempdir");
    let missing = root.path().join("missing-checkout");
    let path = root.path().join("workspaces.json");
    let original = write_json(&path, &registry_with_missing_owner_checkout(&missing));

    fs::set_permissions(&path, fs::Permissions::from_mode(0o444))
        .expect("make registry file read-only");
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o555))
        .expect("make registry directory read-only");
    let readonly = fs::write(root.path().join(".writability-probe"), b"probe").is_err();
    let _ = fs::remove_file(root.path().join(".writability-probe"));
    if readonly {
        let error = load_validated_registry_from(&path, WorkspaceValidationMode::Persist)
            .expect_err("Persist must fail closed without the lock");
        assert!(
            error.is_readonly_or_access_failure(),
            "Persist lock failure must keep its read-only classification: {error:?}"
        );
        assert_eq!(
            fs::read(&path).expect("read unchanged registry"),
            original,
            "failed Persist must not rewrite a read-only registry"
        );
    } else {
        let _ = std::io::Write::write_all(
            &mut std::io::stderr(),
            b"skipping Persist read-only lock coverage: this process can write to a mode-0555 directory\n",
        );
    }
    let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o644));
    let _ = fs::set_permissions(root.path(), fs::Permissions::from_mode(0o755));

    // Writable BestEffort still acquires the lock and persists the liveness update.
    let writable = tempdir().expect("tempdir");
    let missing = writable.path().join("missing-checkout");
    let path = writable.path().join("workspaces.json");
    write_json(&path, &registry_with_missing_owner_checkout(&missing));
    let registry = load_validated_registry_from_with_machine(
        &path,
        WorkspaceValidationMode::BestEffort,
        &orbit_registry::machine_identity::MachineIdentityState::Absent,
    )
    .expect("writable BestEffort loads");
    assert_eq!(registry.workspaces[0].status, WorkspaceStatus::Invalid);
    assert_eq!(
        persisted_status(&path),
        "invalid",
        "writable BestEffort must persist the validation update"
    );
    assert!(
        readonly || std::env::var_os("CI").is_none(),
        "CI must exercise the Persist read-only lock path"
    );
}
