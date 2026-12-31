use orbit_core::composition::from_roots;
use orbit_types::policy::{FsOperation, RUSTDOC_ENV_PAGES};
use std::fs;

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
    let bundled = include_str!("../../../assets/policies/default.yaml");
    let legacy = bundled.replace(
        "  annotations:\n    orbit.stock-dotenv-sidecars: \"1\"\n",
        "",
    );
    assert_ne!(
        bundled, legacy,
        "fixture simulates the unannotated old default"
    );
    fs::write(&persisted, &legacy).expect("install the old default");
    let stamp = global.join("resources/.orbit-global-defaults.json");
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
    let customized = legacy.replace("  denyRead:\n", "  denyRead:\n    - 'vault/**'\n");
    fs::write(&persisted, &customized).expect("install a customized old default");
    fs::write(stamp, "{}").expect("simulate an older release's defaults stamp");
    let runtime = from_roots(&global, &repo.join(".orbit")).expect("open customized default");
    assert!(!runtime.base().policy_engine().def().skip_rustdoc_env_pages);
    assert_eq!(
        fs::read_to_string(&persisted).expect("customized file"),
        customized
    );
}
