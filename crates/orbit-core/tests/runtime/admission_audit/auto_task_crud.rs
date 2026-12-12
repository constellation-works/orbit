//! Definition lookups stay confined to the workspace's auto-task directory.

use orbit_common::OrbitError;
use orbit_core::app::task;
use orbit_core::runtime::OrbitRuntime;
use orbit_types::workflow::{DedupePolicy, auto_task_tag};
use std::fs;
use std::path::Path;
use tempfile::tempdir_in;

use super::interval_params;

fn runtime() -> OrbitRuntime {
    orbit_core::composition::in_memory().expect("build in-memory runtime")
}

fn write_external_definition(directory: &Path, name: &str) {
    fs::create_dir_all(directory).expect("definition directory");
    fs::write(
        directory.join(format!("{name}.yaml")),
        format!(
            r#"schemaVersion: 1
name: {name}
description: outside the definition directory
schedule:
  every_minutes: 60
template:
  title: Outside {name}
"#
        ),
    )
    .expect("write external definition");
}

fn assert_lookup_refused(runtime: &OrbitRuntime, name: &str) {
    let shown = orbit_core::app::auto_task::auto_task_show(runtime.base(), name);
    assert!(
        matches!(shown, Err(OrbitError::InvalidInput(_))),
        "show {name:?} must refuse the lookup before accepting it, got {shown:?}"
    );
    let minted = orbit_core::app::auto_task::auto_task_mint(runtime.run(), name);
    assert!(
        matches!(minted, Err(OrbitError::InvalidInput(_))),
        "mint {name:?} must refuse the lookup before creating a task, got {minted:?}"
    );
}

fn task_count(runtime: &OrbitRuntime) -> usize {
    task::list_tasks(runtime.stored())
        .expect("list tasks")
        .len()
}

#[test]
fn doc_duties_mint_drops_missing_contributing_anchor() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "doc_duties_mint_drops_missing_contributing_anchor",
    ) {
        return;
    }

    let runtime = runtime();
    let definitions = runtime.paths().local_dir.join("auto_tasks");
    fs::create_dir_all(&definitions).expect("definition directory");
    let repo = &runtime.paths().repo_root;
    fs::create_dir_all(repo.join("docs")).expect("docs fixture");
    fs::write(repo.join("README.md"), "fixture\n").expect("README fixture");
    assert!(
        !repo.join("CONTRIBUTING.md").exists(),
        "the fixture must reproduce a checkout without CONTRIBUTING.md"
    );
    fs::write(
        definitions.join("doc-duties.yaml"),
        include_str!("../../../assets/auto_tasks/doc-duties.yaml"),
    )
    .expect("materialize shipped doc-duties definition");

    let task = orbit_core::app::auto_task::auto_task_mint(runtime.run(), "doc-duties")
        .expect("mint shipped doc-duties task");
    assert_eq!(
        task.context_files,
        vec!["dir:docs".to_string(), "file:README.md".to_string()],
        "manual mint omits a provably missing anchor so the pilot does not drop it with a holding warning"
    );
}

#[test]
fn implementation_mints_enter_proposed_including_legacy_workspace_forks() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "implementation_mints_enter_proposed_including_legacy_workspace_forks",
    ) {
        return;
    }

    use orbit_core::app::auto_task::{AutoTaskTemplatePatch, AutoTaskUpdateParams};
    use orbit_types::task::TaskStatus;
    use orbit_types::workflow::AutoTaskDefinition;

    let runtime = runtime();
    let definitions = runtime.paths().local_dir.join("auto_tasks");
    fs::create_dir_all(&definitions).expect("definition directory");
    // Give the bundled doc-duties selectors real fixture targets.
    let repo = &runtime.paths().repo_root;
    fs::create_dir_all(repo.join("docs")).expect("docs fixture");
    for path in ["README.md", "CONTRIBUTING.md"] {
        fs::write(repo.join(path), "fixture").expect("context fixture");
    }

    for source in [
        include_str!("../../../assets/auto_tasks/doc-duties.yaml"),
        include_str!("../../../assets/auto_tasks/comment-hygiene.yaml"),
        include_str!("../../../assets/auto_tasks/host-health.yaml"),
    ] {
        let definition: AutoTaskDefinition = serde_yaml::from_str(source).expect("bundled body");
        let no_diff = definition
            .template
            .tags
            .iter()
            .any(|tag| tag == "no-diff-expected");
        fs::write(
            definitions.join(format!("{}.yaml", definition.name)),
            source,
        )
        .expect("materialize bundled body");
        let expected = if no_diff {
            definition.template.status
        } else {
            TaskStatus::Proposed
        };
        let task = orbit_core::app::auto_task::auto_task_mint(runtime.run(), &definition.name)
            .expect("mint shipped definition");
        assert_eq!(
            task.status, expected,
            "minted status for {}",
            definition.name
        );
        let history = task::get_task_history(runtime.stored(), &task.id).expect("mint history");
        let created = history
            .iter()
            .find(|entry| entry.event == "created")
            .expect("creation history");
        assert_eq!(created.by, "system");
        assert_eq!(created.to_status, Some(expected));
        assert!(task.tags.contains(&auto_task_tag(&definition.name)));
        assert_eq!(
            task.tags.iter().any(|tag| tag == "no-diff-expected"),
            no_diff
        );

        // A persisted workspace fork from an older binary keeps backlog in
        // its body. Minting must still send implementation work to the pilot.
        orbit_core::app::auto_task::auto_task_update(
            runtime.run(),
            &definition.name,
            AutoTaskUpdateParams {
                template: Some(AutoTaskTemplatePatch {
                    status: Some(TaskStatus::Backlog),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .expect("fork with legacy backlog status");
        assert_eq!(
            orbit_core::app::auto_task::auto_task_show(runtime.base(), &definition.name)
                .expect("show fork")
                .expect("fork exists")
                .template
                .status,
            TaskStatus::Backlog
        );
        let forked = orbit_core::app::auto_task::auto_task_mint(runtime.run(), &definition.name)
            .expect("mint workspace fork");
        assert_eq!(
            forked.status,
            if no_diff {
                TaskStatus::Backlog
            } else {
                TaskStatus::Proposed
            }
        );
        assert_eq!(
            task::get_task(runtime.stored(), &forked.id)
                .expect("persisted mint")
                .status,
            forked.status
        );
        assert!(
            orbit_core::app::auto_task::open_auto_task_instance(runtime.stored(), &definition)
                .expect("open mint lookup")
                .is_some()
        );
    }

    // Decide from the normalized tags the minted task actually stores, and
    // preserve deliberate non-backlog statuses for either kind of chore.
    for (name, tags, status) in [
        (
            "normalized-no-diff",
            vec![" No-Diff-Expected ".into()],
            TaskStatus::Backlog,
        ),
        ("paused-implementation", vec![], TaskStatus::Someday),
        (
            "proposed-no-diff",
            vec!["no-diff-expected".into()],
            TaskStatus::Proposed,
        ),
    ] {
        let mut params = interval_params(name, 60);
        params.template.tags = tags;
        params.template.status = status;
        orbit_core::app::auto_task::auto_task_add(runtime.run(), params)
            .expect("custom definition");
        let task =
            orbit_core::app::auto_task::auto_task_mint(runtime.run(), name).expect("custom mint");
        assert_eq!(task.status, status, "status override for {name}");
        if name == "normalized-no-diff" {
            assert!(task.tags.iter().any(|tag| tag == "no-diff-expected"));
        }
    }
}

#[test]
fn show_and_mint_reject_absolute_and_traversal_lookups() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "show_and_mint_reject_absolute_and_traversal_lookups",
    ) {
        return;
    }

    let runtime = runtime();
    let orbit = runtime.paths().local_dir.clone();
    write_external_definition(&orbit, "outside");
    let absolute_root = tempdir_in(orbit_common::test_env::bulk_write_temp_dir())
        .expect("absolute definition root");
    write_external_definition(absolute_root.path(), "escaped");
    let absolute_name = absolute_root
        .path()
        .join("escaped")
        .to_str()
        .expect("utf-8 absolute path")
        .to_string();

    for name in [
        "../outside",
        "..",
        "foo/../../outside",
        absolute_name.as_str(),
    ] {
        assert_lookup_refused(&runtime, name);
    }
    assert_eq!(task_count(&runtime), 0);

    let params = interval_params("chore", 60);
    assert_eq!(params.dedupe, DedupePolicy::SkipIfOpen);
    orbit_core::app::auto_task::auto_task_add(runtime.run(), params)
        .expect("add in-scope definition");
    orbit_core::app::auto_task::auto_task_toggle(runtime.run(), "chore", false)
        .expect("disable definition");
    let shown = orbit_core::app::auto_task::auto_task_show(runtime.base(), "chore")
        .expect("show regular definition")
        .expect("regular definition is present");
    assert_eq!(shown.name, "chore");
    assert!(!shown.enabled);

    let first = orbit_core::app::auto_task::auto_task_mint(runtime.run(), "chore")
        .expect("mint disabled definition");
    let second = orbit_core::app::auto_task::auto_task_mint(runtime.run(), "chore")
        .expect("mint again while an instance is open");
    assert_ne!(first.id, second.id);
    assert!(first.tags.contains(&auto_task_tag("chore")));
    assert_eq!(task_count(&runtime), 2);

    assert_lookup_refused(&runtime, "../outside");
    assert_lookup_refused(&runtime, &absolute_name);
    assert_eq!(task_count(&runtime), 2);
}

#[cfg(unix)]
fn show_and_mint_refuse_symlinked_definition_file() {
    use std::os::unix::fs::symlink;

    let runtime = runtime();
    orbit_core::app::auto_task::auto_task_add(runtime.run(), interval_params("local", 60))
        .expect("add regular definition");
    let outside =
        tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("symlink target root");
    write_external_definition(outside.path(), "linked");
    symlink(
        outside.path().join("linked.yaml"),
        runtime.paths().local_dir.join("auto_tasks/linked.yaml"),
    )
    .expect("definition symlink");

    let shown = orbit_core::app::auto_task::auto_task_show(runtime.base(), "local")
        .expect("show regular sibling")
        .expect("regular sibling is present");
    assert_eq!(shown.name, "local");
    assert_lookup_refused(&runtime, "linked");
    orbit_core::app::auto_task::auto_task_mint(runtime.run(), "local")
        .expect("mint regular sibling");
    assert_eq!(task_count(&runtime), 1);
    assert_lookup_refused(&runtime, "linked");
    assert_eq!(task_count(&runtime), 1);
}

#[cfg(unix)]
fn show_and_mint_refuse_symlinked_auto_tasks_directory() {
    use std::os::unix::fs::symlink;

    let runtime = runtime();
    let outside = tempdir_in(orbit_common::test_env::bulk_write_temp_dir())
        .expect("outside definitions root");
    let outside_definitions = outside.path().join("auto_tasks");
    write_external_definition(&outside_definitions, "escaped");
    let definitions = runtime.paths().local_dir.join("auto_tasks");
    match fs::symlink_metadata(&definitions) {
        Ok(metadata) if metadata.file_type().is_symlink() || metadata.file_type().is_file() => {
            fs::remove_file(&definitions).expect("clear auto_tasks path");
        }
        Ok(_) => fs::remove_dir_all(&definitions).expect("clear auto_tasks directory"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => panic!("inspect auto_tasks before symlink fixture: {error}"),
    }
    symlink(&outside_definitions, &definitions).expect("directory symlink");

    assert_lookup_refused(&runtime, "escaped");
    let missing = orbit_core::app::auto_task::auto_task_show(runtime.base(), "missing");
    assert!(
        matches!(missing, Err(OrbitError::InvalidInput(_))),
        "a symlinked auto_tasks directory is refused before the lookup reads it, got {missing:?}"
    );
    assert_eq!(task_count(&runtime), 0);
}

// Related boundary scenarios share the isolated table fixture.
#[cfg(unix)]
crate::scenario_table!(
    show_and_mint_refuse_symlinked_definition_file_scenarios,
    show_and_mint_refuse_symlinked_definition_file,
    show_and_mint_refuse_symlinked_auto_tasks_directory
);

#[test]
fn shared_mint_admission_refusal_and_receipt_profiles() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "shared_mint_admission_refusal_and_receipt_profiles",
    ) {
        return;
    }

    use orbit_common::governance::auto_task::AutoTaskVerb;
    use orbit_core::app::DashboardOrigin;
    use orbit_core::app::auto_task::{
        AutoTaskMintError, AutoTaskMintProfile, AutoTaskMintRefusal, Command, DashboardWrite,
        DashboardWritten, Input, Outcome, exec, project_auto_task_mint_receipt,
        validate_mint_acknowledgement,
    };
    use serde_json::json;

    let runtime = runtime();
    orbit_core::app::auto_task::auto_task_add(runtime.run(), interval_params("mint-shared", 60))
        .expect("add definition");
    let core = orbit_core::composition::core_for_command(runtime.clone());

    let expected_refusal =
        "mint requires acknowledgement that schedule, enabled and dedupe are ignored";

    // The guarded HTTP surface runs this rule before dashboard authorization.
    let refusal =
        validate_mint_acknowledgement(false).expect_err("false acknowledgement must be refused");
    assert_eq!(refusal, AutoTaskMintRefusal::UnconditionalNotAcknowledged);
    let mapped = OrbitError::from(AutoTaskMintError::from(refusal));
    assert!(
        matches!(&mapped, OrbitError::InvalidInput(message) if message == expected_refusal),
        "unexpected OrbitError conversion: {mapped:?}"
    );
    validate_mint_acknowledgement(true).expect("acknowledged mint passes the rule");

    let exec_refused = exec(
        &core,
        Command::AcknowledgedMint {
            name: "mint-shared".into(),
            workspace: "ws_shared".into(),
            acknowledge_unconditional: false,
        },
    )
    .map(Outcome::into_value);
    assert!(
        matches!(
            exec_refused,
            Err(OrbitError::InvalidInput(ref message)) if message == expected_refusal
        ),
        "exec refusal mismatch: {exec_refused:?}"
    );
    assert_eq!(task_count(&runtime), 0);

    // CLI and plain MCP mint through the registry verb; its receipt is the complete task document.
    let fields = json!({ "name": "mint-shared" })
        .as_object()
        .cloned()
        .expect("mint fields");
    let tool_receipt = exec(
        &core,
        Command::Operation(AutoTaskVerb::Mint, Input::new(fields)),
    )
    .expect("unconditional mint succeeds")
    .into_value();
    let minted = task::list_tasks(runtime.stored()).expect("list tasks");
    assert_eq!(minted.len(), 1);
    assert_eq!(tool_receipt["id"], json!(minted[0].id));
    assert_eq!(tool_receipt["title"], json!(minted[0].title));
    assert_eq!(tool_receipt["status"], json!(minted[0].status));

    let exec_ok = exec(
        &core,
        Command::AcknowledgedMint {
            name: "mint-shared".into(),
            workspace: "ws_shared".into(),
            acknowledge_unconditional: true,
        },
    )
    .expect("acknowledged exec mint")
    .into_value();
    let minted_id = exec_ok["task_id"].as_str().expect("task_id");
    assert_ne!(json!(minted_id), tool_receipt["id"]);
    assert_eq!(
        exec_ok,
        json!({
            "task_id": minted_id,
            "schema_version": 1,
            "workspace": "ws_shared",
            "action": "mint",
            "kind": "auto_task",
            "name": "mint-shared",
        })
    );
    assert_eq!(task_count(&runtime), 2);

    // The dashboard HTTP receipt projects the report of the same governed mint,
    // written from an operator session as the guarded HTTP surface holds it.
    let operator_session = orbit_core::composition::core_for_session(
        runtime.clone(),
        orbit_core::app::Session::new(true),
    );
    let written = exec(
        &operator_session,
        Command::Dashboard(
            DashboardOrigin::default(),
            DashboardWrite::Mint {
                name: "mint-shared".into(),
                acknowledge_unconditional: true,
            },
        ),
    )
    .expect("dashboard mint");
    let Outcome::Dashboard(written) = written else {
        panic!("a dashboard mint answers with a dashboard outcome");
    };
    let DashboardWritten::Minted(Ok(report)) = *written else {
        panic!("an acknowledged dashboard mint creates the task");
    };
    let http_receipt = project_auto_task_mint_receipt(&core, &report, AutoTaskMintProfile::Http)
        .expect("http receipt");
    assert_eq!(
        http_receipt,
        json!({
            "name": "mint-shared",
            "task_id": report.task.id,
            "status": report.task.status,
            "message": format!("Minted {} ({})", report.task.id, report.task.status),
        })
    );
    assert_eq!(task_count(&runtime), 3);
}
