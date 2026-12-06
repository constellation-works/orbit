//  Existing task mutation cases through exported workspace backends.

fn store(temp: &TempDir) -> WorkspaceTaskBackends {
    let root = std::env::current_dir().unwrap();
    let registry = TaskRegistryStore::open(&task_registry_path(&root)).unwrap();
    let repo = temp.path().join("repo");
    let orbit_dir = repo.join(".orbit");
    std::fs::create_dir_all(&orbit_dir).unwrap();
    let binding = registry
        .bind_workspace(BindWorkspaceParams {
            partition_id: Some("orbit-test-123456".into()),
            slug: "Orbit Test repo".into(),
            repo_root: repo.clone(),
            workspace_path: repo,
            orbit_dir,
            repo_fingerprint: None,
        })
        .unwrap();
    let store = Store::open(&root.join("orbit.db")).unwrap();
    orbit_store::CoordinatedWorkspaceBackends::workspace_coordinated_backends(
        registry,
        binding.partition_id,
        store,
    )
    .unwrap()
    .task
}

// Disk snapshots are fixture evidence, not a copy of the bundle reader.
fn bundle_path(id: &str) -> std::path::PathBuf {
    let registry =
        TaskRegistryStore::open(&task_registry_path(&std::env::current_dir().unwrap())).unwrap();
    registry
        .find_task_binding(id)
        .unwrap()
        .unwrap()
        .canonical_path
}

fn snapshot(id: &str) -> Snapshot {
    let path = bundle_path(id);
    Snapshot {
        envelope: serde_yaml::from_slice(
            &std::fs::read(path.join(TASK_ENVELOPE_FILE_NAME)).unwrap(),
        )
        .unwrap(),
        events: std::fs::read_to_string(path.join(TASK_EVENTS_FILE_NAME))
            .unwrap()
            .lines()
            .map(|row| serde_json::from_str(row).unwrap())
            .collect(),
    }
}
