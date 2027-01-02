use orbit_common::security::release::sha256_hex;
use orbit_core::app::doctor::{
    ArtifactCondition, ArtifactHealth, ArtifactKind, inspect_definition_artifacts,
    remove_stale_definition_artifacts,
};
use orbit_core::runtime::Run;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use tempfile::tempdir_in;

const MANAGED_ASSET_MANIFEST_FILE: &str = ".orbit-managed-assets.json";

fn workspace_runtime(root: &Path) -> (Run, PathBuf, PathBuf) {
    let global_root = root.join("global");
    let workspace_root = root.join("repo/.orbit");
    std::fs::create_dir_all(&global_root).expect("create global root");
    std::fs::create_dir_all(&workspace_root).expect("create workspace root");
    let runtime =
        orbit_core::composition::from_roots(&global_root, &workspace_root).expect("build runtime");
    let activities = workspace_root.join("resources/activities");
    std::fs::create_dir_all(&activities).expect("create workspace activities");
    (runtime, workspace_root, activities)
}

fn agent_loop_yaml(name: &str, extra_spec: &str) -> String {
    format!(
        "schemaVersion: 2\nkind: Activity\nmetadata:\n  name: {name}\nspec:\n  type: agent_loop\n  description: workspace fixture\n  instruction: do the work\n  # keep this comment\n{extra_spec}"
    )
}

fn health_of(report: &[ArtifactHealth], kind: ArtifactKind) -> &ArtifactHealth {
    report
        .iter()
        .find(|health| health.kind == kind)
        .unwrap_or_else(|| panic!("missing artifact health for {kind:?}"))
}

#[cfg(unix)]
#[test]
fn activity_catalog_health_reports_unreadable_directories() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "activity_catalog_health_reports_unreadable_directories",
    ) {
        return;
    }

    use std::os::unix::fs::PermissionsExt;

    use orbit_engine::activity_job::CatalogError;

    // Restore access even if an assertion unwinds, before TempDir cleans up.
    struct RestorePermissions(PathBuf, std::fs::Permissions);
    impl Drop for RestorePermissions {
        fn drop(&mut self) {
            std::fs::set_permissions(&self.0, self.1.clone())
                .expect("restore directory permissions");
        }
    }

    for nested in [false, true] {
        let root = tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("fixture root");
        let (runtime, _, activities) = workspace_runtime(root.path());
        let blocked = if nested {
            activities.join("unreadable")
        } else {
            activities.clone()
        };
        std::fs::create_dir_all(&blocked).expect("catalog directory");
        std::fs::write(blocked.join("hidden.yaml"), agent_loop_yaml("hidden", ""))
            .expect("activity in unreadable directory");
        let permissions = blocked
            .metadata()
            .expect("directory metadata")
            .permissions();
        let restore = RestorePermissions(blocked.clone(), permissions.clone());
        // Searchable but not listable: is_dir still succeeds for the root.
        std::fs::set_permissions(&blocked, std::fs::Permissions::from_mode(0o100))
            .expect("deny directory listing");
        assert_eq!(
            std::fs::read_dir(&blocked)
                .expect_err("fixture requires a Unix user without directory permission bypass")
                .kind(),
            std::io::ErrorKind::PermissionDenied
        );
        let source_error = match runtime
            .host()
            .v2_activity_catalog()
            .expect_err("dispatch must fail")
        {
            CatalogError::ReadDir { path, source } => {
                assert_eq!(path, blocked);
                assert_eq!(source.kind(), std::io::ErrorKind::PermissionDenied);
                source.to_string()
            }
            error => panic!("expected a traversal failure: {error}"),
        };
        let report = inspect_definition_artifacts(runtime.host()).expect("doctor scan");
        let findings = &health_of(&report, ArtifactKind::Activity).findings;
        let fault = findings
            .iter()
            .find(|finding| finding.path == blocked)
            .unwrap_or_else(|| panic!("doctor must report {}: {findings:?}", blocked.display()));
        assert_eq!(fault.condition, ArtifactCondition::Faulty);
        assert!(
            fault
                .detail
                .contains(blocked.to_str().expect("fixture path"))
        );
        assert!(fault.detail.contains(&source_error), "{fault:?}");
        drop(restore);
        assert_eq!(
            blocked
                .metadata()
                .expect("restored directory")
                .permissions()
                .mode(),
            permissions.mode()
        );
        runtime
            .host()
            .v2_activity_catalog()
            .expect("loading recovers");
        let report = inspect_definition_artifacts(runtime.host()).expect("doctor recovers");
        assert!(
            health_of(&report, ArtifactKind::Activity)
                .findings
                .is_empty()
        );
    }

    let root = tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("absent fixture");
    let (runtime, _, activities) = workspace_runtime(root.path());
    std::fs::remove_dir(&activities).expect("remove empty optional catalog directory");
    assert!(!activities.exists());
    runtime
        .host()
        .v2_activity_catalog()
        .expect("absent catalogs are permitted");
    let report = inspect_definition_artifacts(runtime.host()).expect("doctor scan");
    assert!(
        health_of(&report, ArtifactKind::Activity)
            .findings
            .is_empty()
    );
}

#[test]
fn activity_catalog_health_matches_runtime_duplicate_admission() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "activity_catalog_health_matches_runtime_duplicate_admission",
    ) {
        return;
    }

    use orbit_engine::activity_job::CatalogError;

    const NAME: &str = "duplicate_admission_fixture";
    for case in ["same-root", "cross-root", "retired"] {
        let root = tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("fixture root");
        let (runtime, _, activities) = workspace_runtime(root.path());
        let global = root.path().join("global/resources/activities");
        std::fs::create_dir_all(&global).expect("global activities");
        let preferred = global.join("preferred.yaml");
        std::fs::write(&preferred, agent_loop_yaml(NAME, "")).expect("global activity");
        let first = activities.join("first.yaml");
        std::fs::write(&first, agent_loop_yaml(NAME, "")).expect("workspace activity");
        let second = activities.join("nested/second.yml");
        if case != "cross-root" {
            std::fs::create_dir_all(second.parent().expect("nested directory"))
                .expect("nested activities");
            let yaml = agent_loop_yaml(NAME, "");
            let yaml = if case == "retired" {
                yaml.replacen("schemaVersion: 2", "schemaVersion: 1", 1)
            } else {
                yaml
            };
            std::fs::write(&second, yaml).expect("second activity");
        }

        let catalog = runtime.host().v2_activity_catalog();
        let report = inspect_definition_artifacts(runtime.host()).expect("doctor scan");
        let findings = &health_of(&report, ArtifactKind::Activity).findings;
        if case == "same-root" {
            match catalog.expect_err("even shadowed lower-layer duplicates block loading") {
                CatalogError::DuplicateName {
                    name,
                    first: a,
                    second: b,
                } => {
                    assert_eq!(name, NAME);
                    assert!(
                        (a == first && b == second) || (a == second && b == first),
                        "loader must identify both conflicting files: {a:?}, {b:?}"
                    );
                }
                error => panic!("expected duplicate-name error: {error}"),
            }
            let faults: Vec<_> = findings
                .iter()
                .filter(|finding| finding.condition == ArtifactCondition::Faulty)
                .collect();
            assert_eq!(
                faults.len(),
                1,
                "doctor must expose the duplicate blocker: {findings:?}"
            );
            let fault = faults[0];
            assert_eq!(fault.name, NAME);
            assert!(fault.path == first || fault.path == second);
            for path in [&first, &second] {
                assert!(
                    fault.detail.contains(path.to_str().expect("fixture path")),
                    "doctor must name both conflicting files: {fault:?}"
                );
            }
        } else {
            let catalog = catalog.expect("cross-root overrides and retired duplicates are legal");
            assert_eq!(catalog.source(NAME), Some(preferred.as_path()));
            assert!(
                findings.is_empty(),
                "{case} must stay healthy: {findings:?}"
            );
        }
    }
}

#[test]
fn stale_workspace_activity_is_isolated_and_reported() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "stale_workspace_activity_is_isolated_and_reported",
    ) {
        return;
    }

    use orbit_engine::activity_job::{ResolveError, load_job_asset, resolve_job_target_refs};

    let root = tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("fixture root");
    let (runtime, _, activities) = workspace_runtime(root.path());
    let stale = activities.join("agent_invoke.yaml");
    std::fs::write(
        &stale,
        agent_loop_yaml("agent_invoke", "  trustedHostExecution: true\n"),
    )
    .expect("stale workspace activity");
    std::fs::write(
        activities.join("good_activity.yaml"),
        agent_loop_yaml("good_activity", ""),
    )
    .expect("good workspace activity");

    // The stale file must not fail catalog construction for unrelated jobs.
    let catalog = runtime
        .host()
        .v2_activity_catalog()
        .expect("catalog builds despite the stale workspace-local activity");
    assert!(catalog.get("good_activity").is_some());
    assert!(catalog.get("agent_invoke").is_none());
    let reason = catalog
        .unavailable_reason("agent_invoke")
        .expect("stale activity is recorded unavailable");
    assert!(reason.contains(&stale.display().to_string()), "{reason}");
    assert!(reason.contains("trustedHostExecution"), "{reason}");
    assert!(reason.contains("use a task workflow"), "{reason}");

    let job_yaml = |name: &str, activity: &str| {
        format!(
            "schemaVersion: 2\nkind: Job\nmetadata:\n  name: {name}\nspec:\n  state: enabled\n  kind: workflow\n  steps:\n    - id: run_it\n      target: activity:{activity}\n"
        )
    };
    let mut unrelated =
        load_job_asset(&job_yaml("unrelated_job", "good_activity")).expect("unrelated job");
    resolve_job_target_refs(&mut unrelated.spec, &catalog)
        .expect("a job not referencing the stale activity still resolves");

    let mut referencing =
        load_job_asset(&job_yaml("referencing_job", "agent_invoke")).expect("referencing job");
    let error = resolve_job_target_refs(&mut referencing.spec, &catalog)
        .expect_err("a job referencing the stale activity is refused");
    assert!(
        matches!(
            &error,
            ResolveError::ActivityUnavailable { name, .. } if name == "agent_invoke"
        ),
        "expected ActivityUnavailable for agent_invoke, got {error}"
    );
    assert!(
        error.to_string().contains("trustedHostExecution"),
        "{error}"
    );
    assert!(
        error.to_string().contains(&stale.display().to_string()),
        "{error}"
    );

    // Doctor names the same file, error and remedy.
    let report = inspect_definition_artifacts(runtime.host()).expect("doctor scan");
    let findings = &health_of(&report, ArtifactKind::Activity).findings;
    let fault = findings
        .iter()
        .find(|finding| finding.path == stale)
        .unwrap_or_else(|| panic!("doctor must report {}: {findings:?}", stale.display()));
    assert_eq!(fault.condition, ArtifactCondition::Faulty);
    assert!(
        fault.detail.contains(&stale.display().to_string()),
        "{fault:?}"
    );
    assert!(fault.detail.contains("trustedHostExecution"), "{fault:?}");
    assert!(fault.detail.contains("use a task workflow"), "{fault:?}");
    assert!(fault.remediation.contains("agent_invoke.yaml"), "{fault:?}");
}

#[test]
fn stale_activity_with_mismatched_filename_is_reported_by_declared_name() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "stale_activity_with_mismatched_filename_is_reported_by_declared_name",
    ) {
        return;
    }

    use orbit_engine::activity_job::{ResolveError, load_job_asset, resolve_job_target_refs};

    let root = tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("fixture root");
    let (runtime, _, activities) = workspace_runtime(root.path());
    let stale = activities.join("different_filename.yaml");
    std::fs::write(
        &stale,
        agent_loop_yaml("probe", "  trustedHostExecution: true\n"),
    )
    .expect("stale activity with mismatched filename");
    std::fs::write(
        activities.join("good_activity.yaml"),
        agent_loop_yaml("good_activity", ""),
    )
    .expect("good workspace activity");
    // An invalid file whose declared name cannot be recovered stays
    // isolated under its file-stem fallback.
    let unreadable = activities.join("unreadable_identity.yaml");
    std::fs::write(&unreadable, "schemaVersion: [unclosed\n").expect("unreadable activity");

    let catalog = runtime
        .host()
        .v2_activity_catalog()
        .expect("catalog builds despite the stale workspace-local activities");
    assert!(catalog.get("good_activity").is_some());
    assert!(catalog.get("probe").is_none());
    let reason = catalog
        .unavailable_reason("probe")
        .expect("stale activity is recorded unavailable by its declared name");
    assert!(reason.contains(&stale.display().to_string()), "{reason}");
    assert!(reason.contains("trustedHostExecution"), "{reason}");
    assert!(reason.contains("use a task workflow"), "{reason}");
    assert!(
        catalog.unavailable_reason("unreadable_identity").is_some(),
        "unrecoverable identity keeps the file-stem fallback"
    );

    let job_yaml = |name: &str, activity: &str| {
        format!(
            "schemaVersion: 2\nkind: Job\nmetadata:\n  name: {name}\nspec:\n  state: enabled\n  kind: workflow\n  steps:\n    - id: run_it\n      target: activity:{activity}\n"
        )
    };
    let mut unrelated =
        load_job_asset(&job_yaml("unrelated_job", "good_activity")).expect("unrelated job");
    resolve_job_target_refs(&mut unrelated.spec, &catalog)
        .expect("a job not referencing the stale activity still resolves");

    let mut referencing =
        load_job_asset(&job_yaml("referencing_job", "probe")).expect("referencing job");
    let error = resolve_job_target_refs(&mut referencing.spec, &catalog)
        .expect_err("a job referencing the declared name is refused");
    assert!(
        matches!(&error, ResolveError::ActivityUnavailable { name, .. } if name == "probe"),
        "expected ActivityUnavailable for probe, got {error}"
    );
    assert!(
        error.to_string().contains("trustedHostExecution"),
        "{error}"
    );
    assert!(
        error.to_string().contains(&stale.display().to_string()),
        "{error}"
    );
    assert!(error.to_string().contains("use a task workflow"), "{error}");
}

#[test]
fn withdrawn_workspace_activity_stays_refused_over_plugin_layer() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "withdrawn_workspace_activity_stays_refused_over_plugin_layer",
    ) {
        return;
    }

    use orbit_engine::activity_job::{
        ResolveError, V2ActivityCatalog, load_job_asset, resolve_job_target_refs,
    };

    let job_yaml = |name: &str, activity: &str| {
        format!(
            "schemaVersion: 2\nkind: Job\nmetadata:\n  name: {name}\nspec:\n  state: enabled\n  kind: workflow\n  steps:\n    - id: run_it\n      target: activity:{activity}\n"
        )
    };
    let resolve = |catalog: &V2ActivityCatalog, job: &str, activity: &str| {
        let mut job = load_job_asset(&job_yaml(job, activity)).expect("job asset");
        resolve_job_target_refs(&mut job.spec, catalog)
    };

    // Withdrawn workspace-local name colliding with a valid plugin file.
    let root = tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("fixture root");
    let workspace = root.path().join("workspace-activities");
    let plugin = root.path().join("plugin-activities");
    std::fs::create_dir_all(&workspace).expect("workspace activities");
    std::fs::create_dir_all(&plugin).expect("plugin activities");
    let stale = workspace.join("probe.yaml");
    std::fs::write(
        &stale,
        agent_loop_yaml("probe", "  trustedHostExecution: true\n"),
    )
    .expect("stale workspace activity");
    std::fs::write(
        workspace.join("good_activity.yaml"),
        agent_loop_yaml("good_activity", ""),
    )
    .expect("good workspace activity");
    let plugin_probe = plugin.join("probe.yaml");
    std::fs::write(&plugin_probe, agent_loop_yaml("probe", "")).expect("plugin probe");
    let plugin_only = plugin.join("plugin_only.yaml");
    std::fs::write(&plugin_only, agent_loop_yaml("plugin_only", "")).expect("plugin-only");

    let mut catalog = V2ActivityCatalog::new();
    let (_, failures) = catalog
        .load_dir_skipping_retired_prefer_existing_where_best_effort(&workspace, |_| true)
        .expect("workspace layer loads best-effort");
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert!(catalog.get("probe").is_none());
    assert!(catalog.unavailable_reason("probe").is_some());
    let reserved = plugin.join("renamed.yaml");
    std::fs::write(&reserved, agent_loop_yaml("shipped", "")).expect("reserved name");
    let (_, failures) = catalog.load_plugin_files(
        &[
            plugin_probe,
            plugin.join("missing.yaml"),
            reserved,
            plugin_only,
        ],
        |name| name != "shipped",
    );
    assert_eq!(failures.len(), 1);
    assert!(catalog.unavailable_reason("missing").is_some());
    assert!(catalog.get("shipped").is_none());

    assert!(
        catalog.get("probe").is_none(),
        "plugin must not revive a withdrawn workspace activity"
    );
    let reason = catalog
        .unavailable_reason("probe")
        .expect("withdrawal survives plugin layer");
    assert!(reason.contains("trustedHostExecution"), "{reason}");
    assert!(reason.contains(&stale.display().to_string()), "{reason}");
    assert!(catalog.get("good_activity").is_some());
    assert!(catalog.get("plugin_only").is_some());

    let error = resolve(&catalog, "referencing_job", "probe")
        .expect_err("job referencing withdrawn activity is refused over plugin layer");
    assert!(
        matches!(&error, ResolveError::ActivityUnavailable { name, .. } if name == "probe"),
        "expected ActivityUnavailable for probe, got {error}"
    );
    assert!(
        error.to_string().contains("trustedHostExecution"),
        "{error}"
    );
    resolve(&catalog, "unrelated_job", "good_activity").expect("unrelated workspace job resolves");
    resolve(&catalog, "plugin_job", "plugin_only").expect("unrelated plugin job resolves");

    // An authoritative entry loaded before the stale workspace file retains
    // precedence: the stale file neither displaces it nor withdraws the name.
    let root = tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("fixture root");
    let global = root.path().join("global-activities");
    let workspace = root.path().join("workspace-activities");
    std::fs::create_dir_all(&global).expect("global activities");
    std::fs::create_dir_all(&workspace).expect("workspace activities");
    let authoritative = global.join("probe.yaml");
    std::fs::write(&authoritative, agent_loop_yaml("probe", "")).expect("global probe");
    std::fs::write(
        workspace.join("probe.yaml"),
        agent_loop_yaml("probe", "  trustedHostExecution: true\n"),
    )
    .expect("stale workspace probe");
    let mut catalog = V2ActivityCatalog::new();
    catalog
        .load_dir_skipping_retired_prefer_existing(&global)
        .expect("global layer loads");
    let (_, failures) = catalog
        .load_dir_skipping_retired_prefer_existing_where_best_effort(&workspace, |_| true)
        .expect("workspace layer loads best-effort");
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert_eq!(catalog.source("probe"), Some(authoritative.as_path()));
    assert!(catalog.unavailable_reason("probe").is_none());
    resolve(&catalog, "authoritative_job", "probe").expect("authoritative probe still resolves");
}

#[cfg(unix)]
#[test]
fn doctor_retirement_confines_linked_and_regular_skill_assets() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "doctor_retirement_confines_linked_and_regular_skill_assets",
    ) {
        return;
    }

    const CHILD_FLAG: &str = "ORBIT_ARTIFACT_RETIRE_FIXTURE_CHILD";
    if std::env::var_os(CHILD_FLAG).is_none() {
        run_isolated_child_fixture(
            "doctor_retirement_confines_linked_and_regular_skill_assets",
            CHILD_FLAG,
        );
        return;
    }

    use std::os::unix::fs::symlink;

    let root = tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("fixture root");
    let (runtime, _, _) = workspace_runtime(root.path());
    let skills = root.path().join("global/skills");
    let external = root.path().join("external");
    std::fs::create_dir_all(&skills).expect("skills catalog");
    std::fs::create_dir_all(&external).expect("external fixture");
    let original = "previous managed skill\n";
    let modified = "operator edited skill\n";
    let mut assets = BTreeMap::new();
    let mut linked_targets = Vec::new();

    for (name, body) in [
        ("confined-clean", original),
        ("confined-modified", modified),
    ] {
        let path = skills.join(name).join("SKILL.md");
        std::fs::create_dir_all(path.parent().expect("skill directory"))
            .expect("create confined skill");
        std::fs::write(&path, body).expect("write confined skill");
        assets.insert(format!("{name}/SKILL.md"), sha256_hex(original.as_bytes()));
    }

    for (name, body, intermediate) in [
        ("linked-dir-clean", original, true),
        ("linked-dir-modified", modified, true),
        ("linked-file-clean", original, false),
        ("linked-file-modified", modified, false),
    ] {
        let external_path = if intermediate {
            let directory = external.join(name);
            std::fs::create_dir_all(&directory).expect("external skill directory");
            directory.join("SKILL.md")
        } else {
            external.join(format!("{name}.md"))
        };
        std::fs::write(&external_path, body).expect("write external skill");
        let link = if intermediate {
            let link = skills.join(name);
            symlink(external_path.parent().expect("external directory"), &link)
                .expect("link intermediate directory");
            link
        } else {
            let directory = skills.join(name);
            std::fs::create_dir_all(&directory).expect("confined skill directory");
            let link = directory.join("SKILL.md");
            symlink(&external_path, &link).expect("link final file");
            link
        };
        assets.insert(format!("{name}/SKILL.md"), sha256_hex(original.as_bytes()));
        linked_targets.push((name, link, external_path, body));
    }

    let manifest_path = skills.join(MANAGED_ASSET_MANIFEST_FILE);
    std::fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&serde_json::json!({
            "schemaVersion": 1,
            "assetKind": "skill",
            "assets": assets,
        }))
        .expect("encode manifest"),
    )
    .expect("write retired provenance");

    assert_eq!(
        remove_stale_definition_artifacts(runtime.base()).expect("doctor retirement pass"),
        2,
        "only confined files may leave the catalog"
    );
    assert!(!skills.join("confined-clean/SKILL.md").exists());
    assert!(!skills.join("confined-modified/SKILL.md").exists());
    assert_eq!(
        std::fs::read_to_string(
            root.path()
                .join("global/.retired-managed/skills/confined-modified/SKILL.md")
        )
        .expect("read preserved confined edit"),
        modified
    );

    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&manifest_path).expect("read manifest after doctor"))
            .expect("parse manifest after doctor");
    let remaining = manifest["assets"]
        .as_object()
        .expect("remaining provenance");
    assert_eq!(remaining.len(), linked_targets.len());
    let report =
        inspect_definition_artifacts(runtime.host()).expect("doctor still reports skipped assets");
    let findings = &health_of(&report, ArtifactKind::Skill).findings;
    for (name, link, external_path, body) in &linked_targets {
        assert!(
            link.symlink_metadata()
                .expect("link survives")
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            std::fs::read_to_string(external_path).expect("external bytes survive"),
            *body
        );
        assert!(
            remaining.contains_key(&format!("{name}/SKILL.md")),
            "{name} provenance must remain"
        );
        let finding = findings
            .iter()
            .find(|finding| finding.name == format!("{name}/SKILL.md"))
            .expect("doctor must still report linked retired asset");
        assert_eq!(finding.condition, ArtifactCondition::Deprecated);
        assert!(
            finding.detail.contains("retirement is skipped"),
            "doctor must explain the linked-path refusal for {name}: {}",
            finding.detail
        );
        assert!(
            !root
                .path()
                .join(format!("global/.retired-managed/skills/{name}/SKILL.md"))
                .exists(),
            "doctor must not preserve an external file under {name}"
        );
    }
    assert_eq!(
        remove_stale_definition_artifacts(runtime.base()).expect("second doctor pass"),
        0
    );
}

/// Re-run `test_name` in a child test process with an isolated `HOME`, failing
/// if it does not finish within a bounded wait instead of hanging CI, or if the
/// filter matched no test (libtest names omit the crate prefix).
#[cfg(unix)]
fn run_isolated_child_fixture(test_name: &str, child_flag: &str) {
    use std::time::{Duration, Instant};

    let home = tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("isolated home");
    let stdout_path = home.path().join("child.stdout");
    let stderr_path = home.path().join("child.stderr");
    let mut command = std::process::Command::new(std::env::current_exe().expect("test binary"));
    orbit_common::test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    let module = module_path!()
        .strip_prefix(concat!(env!("CARGO_CRATE_NAME"), "::"))
        .unwrap_or(module_path!());
    let mut child = command
        .args(["--exact", &format!("{module}::{test_name}"), "--nocapture"])
        .env(child_flag, "1")
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .stdout(std::fs::File::create(&stdout_path).expect("child stdout"))
        .stderr(std::fs::File::create(&stderr_path).expect("child stderr"))
        .spawn()
        .expect("spawn isolated fixture");
    let deadline = Instant::now() + Duration::from_secs(120);
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll isolated fixture") {
            break Some(status);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let output = format!(
        "{}\n{}",
        std::fs::read_to_string(&stdout_path).unwrap_or_default(),
        std::fs::read_to_string(&stderr_path).unwrap_or_default()
    );
    let status = status.unwrap_or_else(|| panic!("{test_name} did not finish in time\n{output}"));
    assert!(status.success(), "{output}");
    assert!(
        output.contains("test result: ok. 1 passed;"),
        "the isolated fixture must run `{module}::{test_name}` exactly once: {output}"
    );
}

#[cfg(unix)]
#[test]
fn activity_catalog_scan_confines_links_cycles_and_special_files() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "activity_catalog_scan_confines_links_cycles_and_special_files",
    ) {
        return;
    }

    const CHILD_FLAG: &str = "ORBIT_ACTIVITY_REPAIR_FIXTURE_CHILD";
    if std::env::var_os(CHILD_FLAG).is_none() {
        run_isolated_child_fixture(
            "activity_catalog_scan_confines_links_cycles_and_special_files",
            CHILD_FLAG,
        );
        return;
    }

    use std::os::unix::fs::symlink;

    let root = tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("fixture root");
    let (runtime, _workspace, activities) = workspace_runtime(root.path());
    let external = root.path().join("external");
    std::fs::create_dir_all(external.join("dir")).expect("external fixture");

    // Links below the catalog root to external retired-backend activities.
    let external_final = external.join("final.yaml");
    let external_nested = external.join("dir/nested.yaml");
    let external_hard = external.join("hard.yaml");
    let external_final_body = agent_loop_yaml("external_final", "  backend: http\n");
    let external_nested_body = agent_loop_yaml("external_nested", "  backend: http\n");
    let external_hard_body = agent_loop_yaml("hard_linked", "  backend: http\n");
    std::fs::write(&external_final, &external_final_body).expect("write external final");
    std::fs::write(&external_nested, &external_nested_body).expect("write external nested");
    std::fs::write(&external_hard, &external_hard_body).expect("write external hard");
    let final_link = activities.join("final_link.yaml");
    symlink(&external_final, &final_link).expect("link final file");
    let dir_link = activities.join("linked");
    symlink(external.join("dir"), &dir_link).expect("link intermediate directory");
    let hard_link = activities.join("hard_linked.yaml");
    std::fs::hard_link(&external_hard, &hard_link).expect("hard link external file");

    // A linked directory cycle and a FIFO that would block a plain read.
    std::fs::create_dir_all(activities.join("nested")).expect("nested catalog dir");
    let cycle = activities.join("nested/cycle");
    symlink(&activities, &cycle).expect("link directory cycle");
    let fifo = activities.join("pipe.yaml");
    let mkfifo = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .expect("run mkfifo");
    assert!(mkfifo.success(), "mkfifo fixture");

    // Ordinary in-catalog retired backends, including one in a real subdirectory.
    let regular = activities.join("regular_loop.yaml");
    let deep = activities.join("nested/deep_loop.yaml");
    std::fs::write(
        &regular,
        agent_loop_yaml("regular_loop", "  backend: http\n"),
    )
    .expect("write regular");
    std::fs::write(&deep, agent_loop_yaml("deep_loop", "  backend: auto\n")).expect("write deep");

    // A configured root that is itself a link stays a root.
    let linked_catalog = root.path().join("linked_catalog");
    std::fs::create_dir_all(&linked_catalog).expect("linked catalog");
    let global_resources = root.path().join("global/resources");
    std::fs::create_dir_all(&global_resources).expect("global resources");
    symlink(&linked_catalog, global_resources.join("activities")).expect("link global root");
    std::fs::write(
        linked_catalog.join("global_loop.yaml"),
        agent_loop_yaml("global_loop", "  backend: http\n"),
    )
    .expect("write global root activity");

    let refused = [&final_link, &dir_link, &cycle, &fifo];
    let report = inspect_definition_artifacts(runtime.host()).expect("doctor scan finishes");
    let findings = &health_of(&report, ArtifactKind::Activity).findings;
    for path in refused {
        let finding = findings
            .iter()
            .find(|finding| &finding.path == path)
            .unwrap_or_else(|| panic!("doctor must report {}: {findings:?}", path.display()));
        assert_eq!(finding.condition, ArtifactCondition::Faulty);
    }
    assert!(
        findings
            .iter()
            .all(|finding| !finding.path.starts_with(&external)),
        "doctor must not inspect through links: {findings:?}"
    );

    assert!(
        global_resources
            .join("activities")
            .symlink_metadata()
            .expect("configured root link survives")
            .file_type()
            .is_symlink()
    );
}

#[cfg(unix)]
#[test]
fn remove_stale_definition_artifacts_retires_shared_auto_tasks_in_linked_worktree() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "remove_stale_definition_artifacts_retires_shared_auto_tasks_in_linked_worktree",
    ) {
        return;
    }

    let root = tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("fixture root");
    let global_root = root.path().join("global");
    let shared_root = root.path().join("primary/.orbit");
    let local_root = root.path().join("linked/.orbit");
    for dir in [&global_root, &shared_root, &local_root] {
        std::fs::create_dir_all(dir).expect("create runtime root");
    }
    let runtime = orbit_core::composition::from_resolved_roots(
        &orbit_common::Env::default(),
        &global_root,
        &shared_root,
        &local_root,
    )
    .expect("build split-root runtime");
    assert_ne!(runtime.base().local_root(), runtime.base().shared_root());

    let shared_auto_tasks = shared_root.join("auto_tasks");
    let local_auto_tasks = local_root.join("auto_tasks");
    std::fs::create_dir_all(&shared_auto_tasks).expect("create shared auto_tasks");
    std::fs::create_dir_all(&local_auto_tasks).expect("create local auto_tasks");

    let original = "name: retired\ndescription: previous default\n";
    let modified = "name: retired\ndescription: operator edited\n";

    std::fs::write(shared_auto_tasks.join("retired-shared.yaml"), original)
        .expect("write unmodified retired shared auto-task");
    std::fs::write(
        shared_auto_tasks.join("retired-shared-modified.yaml"),
        modified,
    )
    .expect("write modified retired shared auto-task");
    std::fs::write(local_auto_tasks.join("retired-local.yaml"), original)
        .expect("write unmodified retired local auto-task");

    let digest = sha256_hex(original.as_bytes());
    std::fs::write(
        shared_auto_tasks.join(MANAGED_ASSET_MANIFEST_FILE),
        serde_json::to_vec_pretty(&serde_json::json!({
            "schemaVersion": 1,
            "assetKind": "auto_task",
            "assets": BTreeMap::from([
                ("retired-shared", digest.clone()),
                ("retired-shared-modified", digest.clone()),
            ]),
        }))
        .expect("encode shared manifest"),
    )
    .expect("write shared manifest");
    std::fs::write(
        local_auto_tasks.join(MANAGED_ASSET_MANIFEST_FILE),
        serde_json::to_vec_pretty(&serde_json::json!({
            "schemaVersion": 1,
            "assetKind": "auto_task",
            "assets": BTreeMap::from([("retired-local", digest)]),
        }))
        .expect("encode local manifest"),
    )
    .expect("write local manifest");

    let before = inspect_definition_artifacts(runtime.host()).expect("inspect before repair");
    let deprecated_before: Vec<_> = health_of(&before, ArtifactKind::AutoTask)
        .findings
        .iter()
        .filter(|finding| finding.condition == ArtifactCondition::Deprecated)
        .collect();
    assert_eq!(
        deprecated_before.len(),
        3,
        "expected shared and local deprecated auto-tasks: {deprecated_before:?}"
    );
    for finding in &deprecated_before {
        assert_eq!(
            finding.remediation, "Run `orbit doctor --fix-stale-artifacts`.",
            "{finding:?}"
        );
    }

    assert_eq!(
        remove_stale_definition_artifacts(runtime.base()).expect("retire deprecated auto-tasks"),
        3,
        "both shared and local deprecated auto-tasks must be retired"
    );
    assert!(!shared_auto_tasks.join("retired-shared.yaml").exists());
    assert!(
        !shared_auto_tasks
            .join("retired-shared-modified.yaml")
            .exists()
    );
    assert!(!local_auto_tasks.join("retired-local.yaml").exists());
    assert_eq!(
        std::fs::read_to_string(
            shared_root.join(".retired-managed/auto_tasks/retired-shared-modified.yaml")
        )
        .expect("read preserved modified shared auto-task"),
        modified
    );

    for manifest_path in [
        shared_auto_tasks.join(MANAGED_ASSET_MANIFEST_FILE),
        local_auto_tasks.join(MANAGED_ASSET_MANIFEST_FILE),
    ] {
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&manifest_path).expect("read manifest"))
                .expect("parse manifest");
        assert!(
            manifest["assets"].as_object().expect("assets").is_empty(),
            "retired entries must be removed from {}: {manifest}",
            manifest_path.display()
        );
    }

    let after = inspect_definition_artifacts(runtime.host()).expect("inspect after repair");
    let deprecated_after: Vec<_> = health_of(&after, ArtifactKind::AutoTask)
        .findings
        .iter()
        .filter(|finding| finding.condition == ArtifactCondition::Deprecated)
        .collect();
    assert!(
        deprecated_after.is_empty(),
        "no deprecated auto-tasks may remain after repair: {deprecated_after:?}"
    );
    assert_eq!(
        remove_stale_definition_artifacts(runtime.base()).expect("second retire pass"),
        0
    );
}

#[test]
fn remove_stale_definition_artifacts_preserves_concurrent_primary_delete_opt_out() {
    use orbit_common::fs::io::{FileLockOptions, with_exclusive_file_lock_options};
    use orbit_core::app::auto_task::{AutoTaskDeleteParams, auto_task_delete, auto_task_show};
    use orbit_core::app::routine::RoutineSeedIdentity;
    use orbit_core::app::workspace::reconcile_workspace_managed_artifacts;
    use orbit_core::bootstrap::init::{InitOptions, init_workspace_at_root};
    use orbit_core::test_support::with_auto_task_manifest_read_hook;
    use orbit_store::cursor_state_path;
    use std::sync::Arc;
    use std::sync::mpsc::{RecvTimeoutError, sync_channel};
    use std::time::Duration;

    if !crate::admission_audit::isolate(
        module_path!(),
        "remove_stale_definition_artifacts_preserves_concurrent_primary_delete_opt_out",
    ) {
        return;
    }

    let root = tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("fixture root");
    let env = orbit_common::Env::capture();
    let global_root = root.path().join("global");
    let shared_root = root.path().join("primary/.orbit");
    let local_root = root.path().join("linked/.orbit");
    std::fs::create_dir_all(&local_root).expect("create linked root");

    let identity =
        RoutineSeedIdentity::new("repo", "hm_test", "main").expect("routine seed identity");
    init_workspace_at_root(
        &env,
        &global_root,
        InitOptions {
            global_only: true,
            refresh_defaults: true,
            ..Default::default()
        },
    )
    .expect("initialize global defaults");
    init_workspace_at_root(
        &env,
        &shared_root,
        InitOptions {
            refresh_defaults: true,
            global_root_override: Some(global_root.clone()),
            routine_seed_identity: Some(identity),
            ..Default::default()
        },
    )
    .expect("initialize primary workspace defaults");

    let primary_runtime = Arc::new(
        orbit_core::composition::from_roots(&global_root, &shared_root).expect("primary runtime"),
    );
    let linked_runtime =
        orbit_core::composition::from_resolved_roots(&env, &global_root, &shared_root, &local_root)
            .expect("linked runtime");
    assert_ne!(
        linked_runtime.base().local_root(),
        linked_runtime.base().shared_root()
    );

    let shared_auto_tasks = shared_root.join("auto_tasks");
    let manifest_path = shared_auto_tasks.join(MANAGED_ASSET_MANIFEST_FILE);
    let target_name = "qa-sweep";
    let target_path = shared_auto_tasks.join(format!("{target_name}.yaml"));
    assert!(target_path.exists(), "shipped default must be seeded");

    // Seed a deprecated managed auto-task so Doctor retirement must rewrite
    // the shared manifest. Leave `local_root/auto_tasks` without a manifest
    // so the one-shot read hook pauses immediately after reading the shared one.
    let retired_name = "retired-shared";
    let retired_body = "name: retired-shared\ndescription: previous default\n";
    let retired_path = shared_auto_tasks.join(format!("{retired_name}.yaml"));
    std::fs::write(&retired_path, retired_body).expect("write deprecated shared auto-task");
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&manifest_path).expect("read shared manifest"))
            .expect("parse shared manifest");
    manifest["assets"].as_object_mut().expect("assets").insert(
        retired_name.to_string(),
        serde_json::Value::String(sha256_hex(retired_body.as_bytes())),
    );
    std::fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest).expect("encode shared manifest"),
    )
    .expect("update shared manifest");

    let assert_opt_out_preserved = || {
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&manifest_path).expect("read manifest"))
                .expect("parse manifest");
        let assets = manifest["assets"].as_object().expect("assets");
        assert!(
            !retired_path.exists() && !assets.contains_key(retired_name),
            "deprecated shared auto-task must be retired: {manifest}"
        );
        assert!(
            !target_path.exists(),
            "deleted shipped default must remain absent"
        );
        assert!(
            !assets.contains_key(target_name),
            "deleted shipped default must have no managed provenance: {manifest}"
        );
        assert!(
            manifest["optedOut"]
                .as_array()
                .is_some_and(|names| names.iter().any(|entry| entry == target_name)),
            "primary delete opt-out must survive linked-worktree retirement and sync: {manifest}"
        );
    };

    let (read_tx, read_rx) = sync_channel(1);
    let (resume_tx, resume_rx) = sync_channel(1);
    let (started_tx, started_rx) = sync_channel(1);
    let (done_tx, done_rx) = sync_channel(1);
    std::thread::scope(|scope| {
        let retire = scope.spawn(|| {
            with_auto_task_manifest_read_hook(
                move || {
                    read_tx.send(()).expect("manifest read rendezvous");
                    resume_rx
                        .recv_timeout(Duration::from_secs(30))
                        .expect("release paused retirement");
                },
                || remove_stale_definition_artifacts(linked_runtime.base()),
            )
        });
        read_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("doctor loaded the shared auto-task manifest");
        let lock_probe = with_exclusive_file_lock_options(
            &cursor_state_path(&primary_runtime.base().paths().state_dir),
            "auto-task cursor",
            FileLockOptions {
                timeout: Duration::ZERO,
                ..Default::default()
            },
            || Ok::<_, std::io::Error>(()),
        );
        let locked = match lock_probe {
            Ok(()) => false,
            Err(error) if error.kind() == std::io::ErrorKind::TimedOut => true,
            Err(error) => panic!("cursor lock probe failed: {error}"),
        };
        let delete = scope.spawn(|| {
            started_tx.send(()).expect("delete start rendezvous");
            let outcome = auto_task_delete(
                &primary_runtime,
                AutoTaskDeleteParams {
                    name: target_name.to_string(),
                    ..Default::default()
                },
            );
            done_tx.send(outcome).expect("delete result");
        });
        started_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("delete thread started after manifest read");
        let early = if locked {
            match done_rx.recv_timeout(Duration::from_secs(1)) {
                Err(RecvTimeoutError::Timeout) => None,
                outcome => Some(outcome.expect("delete channel")),
            }
        } else {
            Some(
                done_rx
                    .recv_timeout(Duration::from_secs(30))
                    .expect("unlocked delete commits"),
            )
        };
        resume_tx.send(()).expect("resume doctor retirement");
        let removed = retire
            .join()
            .expect("doctor thread")
            .expect("doctor retirement succeeds");
        let wrote_early = early.is_some();
        let report = early
            .unwrap_or_else(|| {
                done_rx
                    .recv_timeout(Duration::from_secs(30))
                    .expect("delete completes after retirement")
            })
            .expect("primary delete succeeds");
        delete.join().expect("delete thread");

        assert_eq!(removed, 1, "doctor must retire the deprecated auto-task");
        assert!(report.opted_out, "primary delete must record an opt-out");
        assert!(
            locked,
            "linked-worktree retirement must hold the shared cursor sidecar"
        );
        assert!(
            !wrote_early,
            "primary delete must wait for linked-worktree retirement to release the lock"
        );
        assert_opt_out_preserved();
    });

    reconcile_workspace_managed_artifacts(&global_root, &shared_root, None, "main", false)
        .expect("later workspace sync");
    assert_opt_out_preserved();
    assert!(
        auto_task_show(primary_runtime.base(), target_name)
            .expect("lookup deleted default")
            .is_none(),
        "deleted shipped default must stay absent after later sync"
    );
}

#[test]
fn retires_routine_when_auto_task_manifests_absent_and_cursor_unavailable() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "retires_routine_when_auto_task_manifests_absent_and_cursor_unavailable",
    ) {
        return;
    }

    let root = tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("fixture root");
    let global_root = root.path().join("global");
    let shared_root = root.path().join("primary/.orbit");
    let local_root = root.path().join("linked/.orbit");
    for dir in [&global_root, &shared_root, &local_root] {
        std::fs::create_dir_all(dir).expect("create runtime root");
    }
    let runtime = orbit_core::composition::from_resolved_roots(
        &orbit_common::Env::default(),
        &global_root,
        &shared_root,
        &local_root,
    )
    .expect("build split-root runtime");
    assert_ne!(runtime.base().local_root(), runtime.base().shared_root());

    // Neither the local nor the shared auto-task catalog has a managed
    // manifest, so auto-task retirement has nothing to read or persist.
    for orbit_root in [&shared_root, &local_root] {
        let auto_tasks = orbit_root.join("auto_tasks");
        std::fs::create_dir_all(&auto_tasks).expect("create auto_tasks");
        assert!(
            !auto_tasks.join(MANAGED_ASSET_MANIFEST_FILE).exists(),
            "fixture must start without an auto-task manifest in {}",
            auto_tasks.display()
        );
    }

    // The shared cursor sidecar cannot be acquired: its lock file path is a
    // directory, so the lock helper fails immediately.
    std::fs::create_dir_all(shared_root.join("state/.auto-tasks.json.lock"))
        .expect("create unavailable cursor lock path");

    // A deprecated managed routine in the shared catalog.
    let routines = shared_root.join("routines");
    std::fs::create_dir_all(&routines).expect("create routines");
    let body = "name: retired_routine_fixture\ndescription: previous default\n";
    let routine_path = routines.join("retired_routine_fixture.yaml");
    std::fs::write(&routine_path, body).expect("write deprecated routine");
    let routine_manifest_path = routines.join(MANAGED_ASSET_MANIFEST_FILE);
    std::fs::write(
        &routine_manifest_path,
        serde_json::to_vec_pretty(&serde_json::json!({
            "schemaVersion": 1,
            "assetKind": "routine",
            "assets": BTreeMap::from([
                ("retired_routine_fixture", sha256_hex(body.as_bytes())),
            ]),
        }))
        .expect("encode routine manifest"),
    )
    .expect("write routine manifest");

    assert_eq!(
        remove_stale_definition_artifacts(runtime.base()).expect(
            "doctor retirement must not require the auto-task cursor when no \
             auto-task manifest exists"
        ),
        1,
        "the deprecated routine must be retired and reported"
    );
    assert!(
        !routine_path.exists(),
        "deprecated routine must leave the catalog"
    );
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&routine_manifest_path).expect("read manifest"))
            .expect("parse manifest");
    assert!(
        manifest["assets"].as_object().expect("assets").is_empty(),
        "retired routine entry must be removed from the manifest: {manifest}"
    );
    assert_eq!(
        remove_stale_definition_artifacts(runtime.base()).expect("second doctor pass"),
        0
    );
}

// Related boundary scenarios share the isolated table fixture.

#[cfg(unix)]
#[test]
fn remove_stale_definition_artifacts_validates_shared_auto_tasks_root_in_linked_worktree() {
    use orbit_common::OrbitError;
    use std::os::unix::fs::symlink;

    if !crate::admission_audit::isolate(
        module_path!(),
        "remove_stale_definition_artifacts_validates_shared_auto_tasks_root_in_linked_worktree",
    ) {
        return;
    }

    let write_catalog = |dir: &Path, name: &str, body: &str| -> String {
        std::fs::create_dir_all(dir).expect("create auto_tasks");
        std::fs::write(dir.join(format!("{name}.yaml")), body).expect("write auto-task");
        let manifest = serde_json::to_string_pretty(&serde_json::json!({
            "schemaVersion": 1,
            "assetKind": "auto_task",
            "assets": BTreeMap::from([(name, sha256_hex(body.as_bytes()))]),
        }))
        .expect("encode manifest");
        std::fs::write(dir.join(MANAGED_ASSET_MANIFEST_FILE), &manifest).expect("write manifest");
        manifest
    };

    let build_linked_runtime = |root: &Path| {
        let global_root = root.join("global");
        let shared_root = root.join("primary/.orbit");
        let local_root = root.join("linked/.orbit");
        for dir in [&global_root, &shared_root, &local_root] {
            std::fs::create_dir_all(dir).expect("create runtime root");
        }
        let runtime = orbit_core::composition::from_resolved_roots(
            &orbit_common::Env::default(),
            &global_root,
            &shared_root,
            &local_root,
        )
        .expect("build split-root runtime");
        assert_ne!(runtime.base().local_root(), runtime.base().shared_root());
        (runtime, shared_root, local_root)
    };

    let external_body = "name: retired-external\ndescription: outside default\n";
    let local_body = "name: retired-local\ndescription: local default\n";

    // Refused roots: symlink to an external directory (with and without a local
    // manifest and with an unavailable cursor lock), dangling symlink, and a
    // regular file.
    for case in [
        "symlink-to-dir",
        "symlink-to-dir-no-local-manifest",
        "dangling-symlink",
        "regular-file",
    ] {
        let root = tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("fixture root");
        let (runtime, shared_root, local_root) = build_linked_runtime(root.path());
        let shared_auto_tasks = shared_root.join("auto_tasks");
        let local_auto_tasks = local_root.join("auto_tasks");
        let local_manifest = (case != "symlink-to-dir-no-local-manifest")
            .then(|| write_catalog(&local_auto_tasks, "retired-local", local_body));

        let external = root.path().join("external/auto_tasks");
        let external_manifest = match case {
            "symlink-to-dir" | "symlink-to-dir-no-local-manifest" => {
                let manifest = write_catalog(&external, "retired-external", external_body);
                symlink(&external, &shared_auto_tasks).expect("symlink shared auto_tasks");
                if case == "symlink-to-dir-no-local-manifest" {
                    std::fs::create_dir_all(shared_root.join("state/.auto-tasks.json.lock"))
                        .expect("block cursor lock");
                }
                Some(manifest)
            }
            "dangling-symlink" => {
                symlink(root.path().join("missing/auto_tasks"), &shared_auto_tasks)
                    .expect("dangling shared auto_tasks symlink");
                None
            }
            "regular-file" => {
                std::fs::write(&shared_auto_tasks, "not a directory\n")
                    .expect("file at shared auto_tasks");
                None
            }
            _ => unreachable!(),
        };

        let error = remove_stale_definition_artifacts(runtime.base())
            .expect_err(&format!("{case} must be refused before retirement"));
        assert!(
            matches!(
                &error,
                OrbitError::InvalidInput(message)
                    if message.contains("regular directory directly under")
            ),
            "{case} must fail closed with InvalidInput, got {error:?}"
        );

        if let Some(expected_manifest) = external_manifest {
            assert!(
                shared_auto_tasks
                    .symlink_metadata()
                    .expect("shared link survives")
                    .file_type()
                    .is_symlink(),
                "{case}: symlink must remain untouched"
            );
            assert_eq!(
                std::fs::read_to_string(external.join("retired-external.yaml"))
                    .expect("external definition survives"),
                external_body,
                "{case}: external definition must remain untouched"
            );
            assert_eq!(
                std::fs::read_to_string(external.join(MANAGED_ASSET_MANIFEST_FILE))
                    .expect("external manifest survives"),
                expected_manifest,
                "{case}: external manifest must remain untouched"
            );
            assert!(
                !shared_root.join(".retired-managed").exists()
                    && !root.path().join("external/.retired-managed").exists(),
                "{case}: no preservation directory may be created"
            );
        } else if case == "dangling-symlink" {
            assert!(
                shared_auto_tasks
                    .symlink_metadata()
                    .expect("dangling link survives")
                    .file_type()
                    .is_symlink(),
                "{case}: dangling symlink must remain untouched"
            );
        } else {
            assert_eq!(
                std::fs::read_to_string(&shared_auto_tasks).expect("file survives"),
                "not a directory\n",
                "{case}: regular file must remain untouched"
            );
        }

        if let Some(expected_local_manifest) = local_manifest {
            assert_eq!(
                std::fs::read_to_string(local_auto_tasks.join("retired-local.yaml"))
                    .expect("local definition survives"),
                local_body,
                "{case}: local definition must remain untouched when shared root is refused"
            );
            assert_eq!(
                std::fs::read_to_string(local_auto_tasks.join(MANAGED_ASSET_MANIFEST_FILE))
                    .expect("local manifest survives"),
                expected_local_manifest,
                "{case}: local manifest must remain untouched when shared root is refused"
            );
        }
    }

    // Absent shared catalog: treated as missing, so local retirement continues normally.
    let root = tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("fixture root");
    let (runtime, shared_root, local_root) = build_linked_runtime(root.path());
    let shared_auto_tasks = shared_root.join("auto_tasks");
    let local_auto_tasks = local_root.join("auto_tasks");
    assert!(
        std::fs::symlink_metadata(&shared_auto_tasks)
            .expect_err("shared auto_tasks must be absent")
            .kind()
            == std::io::ErrorKind::NotFound
    );
    write_catalog(&local_auto_tasks, "retired-local", local_body);

    assert_eq!(
        remove_stale_definition_artifacts(runtime.base())
            .expect("absent shared catalog must not block local retirement"),
        1,
        "local deprecated auto-task must retire when shared catalog is absent"
    );
    assert!(
        !local_auto_tasks.join("retired-local.yaml").exists(),
        "local deprecated auto-task must be removed"
    );
    let local_manifest: serde_json::Value = serde_json::from_slice(
        &std::fs::read(local_auto_tasks.join(MANAGED_ASSET_MANIFEST_FILE))
            .expect("read local manifest"),
    )
    .expect("parse local manifest");
    assert!(
        local_manifest["assets"]
            .as_object()
            .expect("assets")
            .is_empty(),
        "retired local entry must be removed from the manifest: {local_manifest}"
    );
    assert_eq!(
        remove_stale_definition_artifacts(runtime.base()).expect("second retire pass"),
        0
    );
}

/// Write one auto-task definition and a managed manifest recording it, and
/// return the manifest text as written.
fn write_managed_auto_task_catalog(dir: &Path, name: &str, body: &str) -> String {
    std::fs::create_dir_all(dir).expect("create auto_tasks");
    std::fs::write(dir.join(format!("{name}.yaml")), body).expect("write auto-task");
    let manifest = serde_json::to_string_pretty(&serde_json::json!({
        "schemaVersion": 1,
        "assetKind": "auto_task",
        "assets": BTreeMap::from([(name, sha256_hex(body.as_bytes()))]),
    }))
    .expect("encode manifest");
    std::fs::write(dir.join(MANAGED_ASSET_MANIFEST_FILE), &manifest).expect("write manifest");
    manifest
}

#[cfg(unix)]
#[test]
fn remove_stale_definition_artifacts_validates_local_auto_tasks_root() {
    use orbit_common::OrbitError;
    use std::os::unix::fs::symlink;

    if !crate::admission_audit::isolate(
        module_path!(),
        "remove_stale_definition_artifacts_validates_local_auto_tasks_root",
    ) {
        return;
    }

    let external_body = "name: retired-external\ndescription: outside default\n";
    let shared_body = "name: retired-shared\ndescription: shared default\n";

    // The local catalog is the shared one in a primary checkout, and the
    // linked worktree's own `.orbit` otherwise. Each refused local root must
    // fail closed before any manifest is read, leaving the external target
    // and, in a linked worktree, the shared catalog untouched.
    for linked in [false, true] {
        for case in ["symlink-to-dir", "dangling-symlink", "regular-file"] {
            let label = format!("{} {case}", if linked { "linked" } else { "primary" });
            let root =
                tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("fixture root");
            let global_root = root.path().join("global");
            let shared_root = root.path().join("primary/.orbit");
            let linked_root = root.path().join("linked/.orbit");
            std::fs::create_dir_all(&global_root).expect("create global root");
            std::fs::create_dir_all(&shared_root).expect("create shared root");
            let runtime = if linked {
                std::fs::create_dir_all(&linked_root).expect("create linked root");
                orbit_core::composition::from_resolved_roots(
                    &orbit_common::Env::default(),
                    &global_root,
                    &shared_root,
                    &linked_root,
                )
                .expect("build split-root runtime")
            } else {
                orbit_core::composition::from_roots(&global_root, &shared_root)
                    .expect("build primary runtime")
            };
            let local_root = if linked {
                assert_ne!(runtime.base().local_root(), runtime.base().shared_root());
                linked_root.clone()
            } else {
                assert_eq!(runtime.base().local_root(), runtime.base().shared_root());
                shared_root.clone()
            };

            let local_auto_tasks = local_root.join("auto_tasks");
            let external = root.path().join("external/auto_tasks");
            let external_manifest =
                write_managed_auto_task_catalog(&external, "retired-external", external_body);
            match case {
                "symlink-to-dir" => {
                    symlink(&external, &local_auto_tasks).expect("symlink local auto_tasks");
                }
                "dangling-symlink" => {
                    symlink(root.path().join("missing/auto_tasks"), &local_auto_tasks)
                        .expect("dangling local auto_tasks symlink");
                }
                "regular-file" => {
                    std::fs::write(&local_auto_tasks, "not a directory\n")
                        .expect("file at local auto_tasks");
                }
                _ => unreachable!(),
            }
            let shared_manifest = linked.then(|| {
                write_managed_auto_task_catalog(
                    &shared_root.join("auto_tasks"),
                    "retired-shared",
                    shared_body,
                )
            });

            let error = remove_stale_definition_artifacts(runtime.base())
                .expect_err(&format!("{label} must be refused before retirement"));
            assert!(
                matches!(
                    &error,
                    OrbitError::InvalidInput(message)
                        if message.contains("regular directory directly under")
                ),
                "{label} must fail closed with InvalidInput, got {error:?}"
            );

            if case == "regular-file" {
                assert_eq!(
                    std::fs::read_to_string(&local_auto_tasks).expect("file survives"),
                    "not a directory\n",
                    "{label}: regular file must remain untouched"
                );
            } else {
                assert!(
                    local_auto_tasks
                        .symlink_metadata()
                        .expect("local link survives")
                        .file_type()
                        .is_symlink(),
                    "{label}: local symlink must remain untouched"
                );
            }
            assert_eq!(
                std::fs::read_to_string(external.join("retired-external.yaml"))
                    .expect("external definition survives"),
                external_body,
                "{label}: external definition must remain untouched"
            );
            assert_eq!(
                std::fs::read_to_string(external.join(MANAGED_ASSET_MANIFEST_FILE))
                    .expect("external manifest survives"),
                external_manifest,
                "{label}: external manifest must remain untouched"
            );
            if let Some(expected) = shared_manifest {
                let shared_auto_tasks = shared_root.join("auto_tasks");
                assert_eq!(
                    std::fs::read_to_string(shared_auto_tasks.join("retired-shared.yaml"))
                        .expect("shared definition survives"),
                    shared_body,
                    "{label}: shared definition must remain untouched when local root is refused"
                );
                assert_eq!(
                    std::fs::read_to_string(shared_auto_tasks.join(MANAGED_ASSET_MANIFEST_FILE))
                        .expect("shared manifest survives"),
                    expected,
                    "{label}: shared manifest must remain untouched when local root is refused"
                );
            }
            assert!(
                !shared_root.join(".retired-managed").exists()
                    && !linked_root.join(".retired-managed").exists()
                    && !root.path().join("external/.retired-managed").exists(),
                "{label}: no preservation directory may be created"
            );
        }
    }
}

#[test]
fn remove_stale_definition_artifacts_keeps_ordinary_and_absent_auto_task_catalogs() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "remove_stale_definition_artifacts_keeps_ordinary_and_absent_auto_task_catalogs",
    ) {
        return;
    }

    let body = "name: retired-ordinary\ndescription: previous default\n";

    // Primary checkout, ordinary catalog: the deprecated entry is retired once,
    // and a second pass finds nothing left.
    let root = tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("fixture root");
    let global_root = root.path().join("global");
    let shared_root = root.path().join("primary/.orbit");
    std::fs::create_dir_all(&global_root).expect("create global root");
    std::fs::create_dir_all(&shared_root).expect("create primary root");
    let runtime = orbit_core::composition::from_roots(&global_root, &shared_root)
        .expect("build primary runtime");
    let auto_tasks = shared_root.join("auto_tasks");
    write_managed_auto_task_catalog(&auto_tasks, "retired-ordinary", body);
    assert_eq!(
        remove_stale_definition_artifacts(runtime.base())
            .expect("ordinary primary catalog must retire"),
        1
    );
    assert!(!auto_tasks.join("retired-ordinary.yaml").exists());
    assert_eq!(
        remove_stale_definition_artifacts(runtime.base()).expect("second primary pass"),
        0
    );

    // Primary checkout, absent catalog: nothing is retired and nothing is created.
    let root = tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("fixture root");
    let global_root = root.path().join("global");
    let shared_root = root.path().join("primary/.orbit");
    std::fs::create_dir_all(&global_root).expect("create global root");
    std::fs::create_dir_all(&shared_root).expect("create primary root");
    let runtime = orbit_core::composition::from_roots(&global_root, &shared_root)
        .expect("build primary runtime");
    assert_eq!(
        remove_stale_definition_artifacts(runtime.base())
            .expect("absent primary catalog must not block retirement"),
        0
    );
    assert!(!shared_root.join("auto_tasks").exists());

    // Linked worktree, absent local catalog: the shared catalog still retires.
    let root = tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("fixture root");
    let global_root = root.path().join("global");
    let shared_root = root.path().join("primary/.orbit");
    let linked_root = root.path().join("linked/.orbit");
    for dir in [&global_root, &shared_root, &linked_root] {
        std::fs::create_dir_all(dir).expect("create runtime root");
    }
    let runtime = orbit_core::composition::from_resolved_roots(
        &orbit_common::Env::default(),
        &global_root,
        &shared_root,
        &linked_root,
    )
    .expect("build split-root runtime");
    let shared_auto_tasks = shared_root.join("auto_tasks");
    write_managed_auto_task_catalog(&shared_auto_tasks, "retired-ordinary", body);
    assert_eq!(
        remove_stale_definition_artifacts(runtime.base())
            .expect("absent local catalog must not block shared retirement"),
        1
    );
    assert!(!shared_auto_tasks.join("retired-ordinary.yaml").exists());
    assert!(
        !linked_root.join("auto_tasks").exists(),
        "absent local catalog must stay absent"
    );
}

#[test]
fn remove_stale_definition_artifacts_takes_no_routines_lock_without_manifest() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "remove_stale_definition_artifacts_takes_no_routines_lock_without_manifest",
    ) {
        return;
    }

    // Without a routines managed manifest, retirement is a no-op and must not
    // create `.routines.lock`.
    let root = tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("fixture root");
    let (runtime, shared_root, _) = workspace_runtime(root.path());
    assert_eq!(
        remove_stale_definition_artifacts(runtime.base())
            .expect("retirement without routines manifest succeeds"),
        0
    );
    assert!(
        !shared_root.join(".routines.lock").exists(),
        "absent routines manifest must not create the routines lock file"
    );

    // Even when the routines lock path is unavailable, missing manifest skips
    // acquisition completely.
    std::fs::create_dir_all(shared_root.join(".routines.lock"))
        .expect("block routines lock path with a directory");
    assert_eq!(
        remove_stale_definition_artifacts(runtime.base())
            .expect("retirement without routines manifest must not require the routines lock"),
        0
    );
}

#[test]
fn remove_stale_definition_artifacts_serializes_routine_retirement_with_toggle() {
    use orbit_automation::routines::loader::{LoadedRoutine, ROUTINES_DIR, RoutineOrigin};
    use orbit_common::fs::io::{
        FileLockOptions, hold_exclusive_file_lock_options, with_exclusive_file_lock_options,
    };
    use orbit_common::protocol::yaml::parse_routine_yaml;
    use orbit_core::app::routine::set_routine_enabled;
    use orbit_core::test_support::with_routine_retire_read_hook;
    use std::sync::mpsc::{RecvTimeoutError, sync_channel};
    use std::time::Duration;

    if !crate::admission_audit::isolate(
        module_path!(),
        "remove_stale_definition_artifacts_serializes_routine_retirement_with_toggle",
    ) {
        return;
    }

    let sample_routine = |name: &str| {
        format!(
            "schemaVersion: 1\nname: {name}\ndescription: deprecated fixture\nenabled: false\n\
             trigger:\n  cron: \"0 1 * * *\"\n  missed_run: skip\ntarget: job:sample_job\n\
             policy:\n  timeout_minutes: 10\n  overlap: forbid\n"
        )
    };
    let write_retired_routine = |shared_root: &Path, name: &str| -> (LoadedRoutine, PathBuf) {
        let routines_dir = shared_root.join(ROUTINES_DIR);
        std::fs::create_dir_all(&routines_dir).expect("create routines dir");
        let body = sample_routine(name);
        let path = routines_dir.join(format!("{name}.yaml"));
        std::fs::write(&path, &body).expect("write deprecated routine");
        let manifest_path = routines_dir.join(MANAGED_ASSET_MANIFEST_FILE);
        std::fs::write(
            &manifest_path,
            serde_json::to_vec_pretty(&serde_json::json!({
                "schemaVersion": 1,
                "assetKind": "routine",
                "assets": BTreeMap::from([(name, sha256_hex(body.as_bytes()))]),
            }))
            .expect("encode routine manifest"),
        )
        .expect("write routine manifest");
        let loaded = LoadedRoutine {
            definition: parse_routine_yaml(&body).expect("parse deprecated routine"),
            origin: RoutineOrigin::Workspace,
            source_workspace: "ws".to_string(),
            source_orbit_dir: shared_root.to_path_buf(),
            path,
        };
        (loaded, manifest_path)
    };

    // Case 1: doctor holds the routines lock first and pauses right after
    // reading the deprecated routine file. The overlapping toggle must wait
    // until doctor removes the file and releases the lock, then fail cleanly
    // instead of reporting `changed: true` before deletion.
    let root = tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("fixture root");
    let (runtime, shared_root, _) = workspace_runtime(root.path());
    let (loaded, manifest_path) = write_retired_routine(&shared_root, "retired-doctor-first");
    let lock_target = shared_root.join(ROUTINES_DIR);

    let (read_tx, read_rx) = sync_channel(1);
    let (resume_tx, resume_rx) = sync_channel(1);
    let (toggle_done_tx, toggle_done_rx) = sync_channel(1);

    std::thread::scope(|scope| {
        let retire = scope.spawn(|| {
            with_routine_retire_read_hook(
                move || {
                    read_tx.send(()).expect("signal after routine read");
                    resume_rx
                        .recv_timeout(Duration::from_secs(30))
                        .expect("release paused retirement");
                },
                || remove_stale_definition_artifacts(runtime.base()),
            )
        });
        read_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("doctor paused after reading deprecated routine");
        let lock_probe = with_exclusive_file_lock_options(
            &lock_target,
            "routines",
            FileLockOptions {
                timeout: Duration::ZERO,
                ..Default::default()
            },
            || Ok::<_, std::io::Error>(()),
        );
        assert!(
            matches!(lock_probe, Err(ref error) if error.kind() == std::io::ErrorKind::TimedOut),
            "doctor routine retirement must hold the routines lock across read and delete: {lock_probe:?}"
        );

        let toggle_routine = loaded.clone();
        let toggle = scope.spawn(move || {
            let outcome = set_routine_enabled(&toggle_routine, false, true);
            toggle_done_tx.send(outcome).expect("toggle result");
        });
        assert!(
            matches!(
                toggle_done_rx.recv_timeout(Duration::from_millis(250)),
                Err(RecvTimeoutError::Timeout)
            ),
            "routine toggle must wait for doctor retirement to release the routines lock"
        );

        resume_tx.send(()).expect("resume doctor retirement");
        let removed = retire
            .join()
            .expect("doctor thread")
            .expect("doctor retirement succeeds");
        let toggle_result = toggle_done_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("toggle completes after retirement releases lock");
        toggle.join().expect("toggle thread");

        assert_eq!(removed, 1, "doctor must retire the unmodified routine");
        assert!(
            toggle_result.is_err(),
            "toggle must not succeed on a routine deleted by doctor: {toggle_result:?}"
        );
    });
    assert!(!loaded.path.exists());
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&manifest_path).expect("read manifest"))
            .expect("parse manifest");
    assert!(
        manifest["assets"].as_object().expect("assets").is_empty(),
        "retired routine entry must be removed from manifest: {manifest}"
    );

    // Case 2: toggle holds the lock first (re-entrant on the holding thread).
    // Overlapping doctor retirement must wait, then observe the edited bytes
    // and preserve them under `.retired-managed/routines/` instead of deleting
    // them.
    let (loaded, manifest_path) = write_retired_routine(&shared_root, "retired-toggle-first");
    let (retire_done_tx, retire_done_rx) = sync_channel(1);
    std::thread::scope(|scope| {
        let lock =
            hold_exclusive_file_lock_options(&lock_target, "routines", FileLockOptions::default())
                .expect("hold routines lock");
        let retire = scope.spawn(|| {
            let outcome = remove_stale_definition_artifacts(runtime.base());
            retire_done_tx.send(outcome).expect("doctor result");
        });
        assert!(
            matches!(
                retire_done_rx.recv_timeout(Duration::from_millis(250)),
                Err(RecvTimeoutError::Timeout)
            ),
            "doctor retirement must wait while a routine toggle holds the routines lock"
        );

        let toggle_result = set_routine_enabled(&loaded, false, true);
        assert!(
            matches!(toggle_result, Ok(Ok(outcome)) if outcome.changed),
            "toggle must re-enter the held routines lock on the same thread: {toggle_result:?}"
        );
        drop(lock);

        let removed = retire_done_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("doctor retirement completes after lock release")
            .expect("doctor retirement succeeds");
        retire.join().expect("doctor thread");
        assert_eq!(removed, 1, "modified routine leaves the active catalog");
    });

    assert!(!loaded.path.exists());
    let preserved = shared_root.join(".retired-managed/routines/retired-toggle-first.yaml");
    let preserved_raw =
        std::fs::read_to_string(&preserved).expect("toggled routine must be preserved");
    assert!(
        parse_routine_yaml(&preserved_raw)
            .expect("parse preserved routine")
            .enabled,
        "preserved routine must retain the toggle's enabled=true"
    );
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&manifest_path).expect("read manifest"))
            .expect("parse manifest");
    assert!(
        manifest["assets"].as_object().expect("assets").is_empty(),
        "retired routine entry must be removed from manifest: {manifest}"
    );
    assert!(
        shared_root.join(".routines.lock").is_file(),
        "routines lock file sits beside the routines directory"
    );
    assert!(
        !shared_root
            .join(ROUTINES_DIR)
            .join(".routines.lock")
            .exists(),
        "routines lock file must stay outside the routines directory"
    );
}
