use orbit_core::composition::from_roots;
use orbit_types::policy::{FsOperation, PolicyDef, PolicyTimestamp, RUSTDOC_ENV_PAGES};
use std::fs;
use std::time::SystemTime;

use super::engine_support::runtime_with_workspace_layout;

#[test]
fn stock_dotenv_policy_upgrades_and_keeps_workspace_denies() {
    let test = "stock_dotenv_policy_upgrades_and_keeps_workspace_denies";
    if !super::isolate(module_path!(), test) {
        return;
    }

    let (_root, runtime, repo) = runtime_with_workspace_layout();
    let delivered = runtime.base().policy_engine().def().clone();
    assert!(
        delivered.skip_rustdoc_env_pages,
        "fresh default gets the stock rule"
    );
    let global = runtime.base().global_root().to_path_buf();
    let workspace_policy = runtime.base().paths().policies_dir.join("default.yaml");
    drop(runtime);

    let persisted = global.join("resources/policies/default.yaml");
    let stamp = global.join("resources/.orbit-global-defaults.json");
    let bundled = include_str!("../../../assets/policies/default.yaml");

    // Build the exact byte-for-byte file an older Orbit wrote (with timestamps
    // and no `orbit.stock-dotenv-sidecars` annotation).
    let mut older_def = PolicyDef::from_resource(
        orbit_common::protocol::yaml::parse_policy_resource(bundled, "shipped default")
            .expect("shipped default"),
        false,
    );
    let then = PolicyTimestamp::try_from(SystemTime::now()).expect("timestamp");
    older_def.created_at = Some(then);
    older_def.updated_at = Some(then);
    let older_rendered =
        serde_yaml::to_string(&older_def.to_resource(false)).expect("older rendered yaml");

    fs::write(&persisted, &older_rendered).expect("install exact older default");
    fs::write(&stamp, "{}").expect("simulate an older release's defaults stamp");
    let runtime = from_roots(&global, &repo.join(".orbit")).expect("open and migrate");
    let migrated = runtime.base().policy_engine().def();
    assert!(migrated.skip_rustdoc_env_pages);
    let saved = fs::read_to_string(&persisted).expect("upgraded policy");
    let saved = orbit_common::protocol::yaml::parse_policy_resource(&saved, "upgraded policy")
        .expect("same policy resource format");
    assert_eq!(
        saved.spec.deny_read.last().map(String::as_str),
        Some("**/*.env.*")
    );
    assert_eq!(
        saved.spec.deny_modify.last().map(String::as_str),
        Some("**/*.env.*")
    );

    for operation in [FsOperation::Read, FsOperation::Modify] {
        for page in RUSTDOC_ENV_PAGES {
            assert!(
                migrated
                    .check_path("implementer", operation, page)
                    .expect("stock check")
                    .allowed
            );
        }
        for denied in [
            ".env",
            ".env.local",
            "prod.env.local",
            "macro.env.html.bak",
            "PROD.ENV.BAK",
        ] {
            assert_eq!(
                migrated
                    .check_path("implementer", operation, denied)
                    .expect("stock check")
                    .allowed,
                denied == "PROD.ENV.BAK" && !cfg!(any(target_os = "macos", windows)),
                "{denied}"
            );
        }
    }
    assert!(
        !migrated
            .check_path("reviewer", FsOperation::Modify, "macro.env.html")
            .expect("reviewer check")
            .allowed
    );
    drop(runtime);

    // A workspace copy of the default policy switches the exception off.
    fs::create_dir_all(workspace_policy.parent().expect("policy directory"))
        .expect("workspace policy directory");
    fs::write(&workspace_policy, bundled).expect("workspace copies the same policy");
    let runtime = from_roots(&global, &repo.join(".orbit")).expect("open layered policy");
    for operation in [FsOperation::Read, FsOperation::Modify] {
        let decision = runtime
            .base()
            .policy_engine()
            .check("implementer", operation, "target/doc/macro.env.html")
            .expect("workspace decision");
        assert!(!decision.allowed);
        assert_eq!(decision.matched_rule, "**/*.env.*");
    }
    drop(runtime);
    fs::remove_file(&workspace_policy).expect("remove the fixture's workspace policy");

    // Any operator edit — comment, label, explicit `"0"`, removed annotation
    // leaving `annotations: {}` or hand-edited copy without Orbit timestamps,
    // or a custom deny rule — keeps the file untouched byte-for-byte with
    // `skip_rustdoc_env_pages == false`.
    let with_comment = format!("# keep strict\n{older_rendered}");
    let with_label = older_rendered.replace(
        "metadata:\n  name: default\n",
        "metadata:\n  name: default\n  labels:\n    owner: ops\n",
    );
    let with_zero = older_rendered.replace(
        "metadata:\n  name: default\n",
        "metadata:\n  name: default\n  annotations:\n    orbit.stock-dotenv-sidecars: '0'\n",
    );
    let with_removed_annotation = older_rendered.replace(
        "metadata:\n  name: default\n",
        "metadata:\n  name: default\n  annotations: {}\n",
    );
    let bundled_without_annotation = bundled.replace(
        "  annotations:\n    orbit.stock-dotenv-sidecars: \"1\"\n",
        "",
    );
    let customized_rule = older_rendered.replace("  denyRead:\n", "  denyRead:\n  - vault/**\n");

    for (label, content) in [
        ("comment", with_comment),
        ("label", with_label),
        ("annotation-zero", with_zero),
        ("annotation-removed-empty-map", with_removed_annotation),
        ("hand-copied-without-annotation", bundled_without_annotation),
        ("custom-deny-rule", customized_rule),
    ] {
        assert_ne!(content, older_rendered, "{label} fixture must differ");
        fs::write(&persisted, &content).expect("write operator policy");
        fs::write(&stamp, "{}").expect("simulate an older release's defaults stamp");
        let runtime = from_roots(&global, &repo.join(".orbit")).expect("open operator policy");
        assert!(
            !runtime.base().policy_engine().def().skip_rustdoc_env_pages,
            "{label} must keep skip_rustdoc_env_pages off"
        );
        assert_eq!(
            fs::read_to_string(&persisted).expect("read operator policy"),
            content,
            "{label} must remain untouched byte-for-byte"
        );
        drop(runtime);
    }
}
