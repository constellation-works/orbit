use orbit_policy::PolicyEngine;
use orbit_types::policy::{FsOperation, FsProfile, PolicyDef};
use std::collections::HashMap;

fn policy(modify: &[&str], deny_modify: &[&str]) -> PolicyDef {
    PolicyDef {
        name: "test".into(),
        description: None,
        deny_read: vec![],
        deny_modify: deny_modify.iter().map(|rule| (*rule).into()).collect(),
        skip_rustdoc_env_pages: false,
        fs_profiles: HashMap::from([(
            "implementer".into(),
            FsProfile {
                read: vec!["**".into()],
                modify: modify.iter().map(|rule| (*rule).into()).collect(),
            },
        )]),
        created_at: None,
        updated_at: None,
    }
}

#[test]
fn workspace_modify_rules_preserve_order_across_host_exceptions() {
    // ORB-14290: a repeated workspace deny was dropped before it could narrow
    // a host exception. Repeated exceptions must also retain their position.
    for (host, workspace, path, allowed) in [
        (
            vec![".orbit/**", "!.orbit/tmp/**"],
            vec![".orbit/**"],
            ".orbit/tmp/x",
            false,
        ),
        (
            vec![".orbit/**", "!.orbit/tmp/x"],
            vec![".orbit/**"],
            ".orbit/tmp/x",
            false,
        ),
        (
            vec![".orbit/**", " !.orbit/tmp/** "],
            vec![".orbit/**"],
            ".orbit/tmp/x",
            false,
        ),
        (
            vec![".orbit/**", "!.orbit/tmp/**", ".orbit/**"],
            vec![".orbit/**"],
            ".orbit/tmp/x",
            false,
        ),
        (
            vec![".orbit/**", "!.orbit/tmp/**", "!.orbit/resources/**"],
            vec![".orbit/**"],
            ".orbit/resources/x",
            false,
        ),
        (
            vec![".orbit/**", "!.orbit/tmp/**"],
            vec![".orbit/**", "!.orbit/tmp/**"],
            ".orbit/tmp/x",
            true,
        ),
        (
            vec![".orbit/**", "!.orbit/tmp/**"],
            vec![".orbit/**", "!.orbit/tmp/**", ".orbit/**"],
            ".orbit/tmp/x",
            false,
        ),
        (
            vec![".orbit/**", "!.orbit/tmp/**"],
            vec![".orbit/tmp/x", "!.orbit/tmp/**"],
            ".orbit/tmp/x",
            true,
        ),
        (
            vec![".orbit/**", "!.orbit/tmp/**"],
            vec![".orbit/tmp/x", "!.orbit/tmp/**"],
            ".orbit/other/x",
            false,
        ),
        (
            vec![".orbit/**", "!.orbit/tmp/**"],
            vec![".orbit/resources/**"],
            ".orbit/tmp/x",
            true,
        ),
        (vec![".orbit/**"], vec![".orbit/**"], ".orbit/tmp/x", false),
        // ORB-14744: a repeated workspace exception must not reopen a host
        // deny that follows the host exception.
        (
            vec![".orbit/**", "!.orbit/tmp/**", ".orbit/tmp/secret/**"],
            vec!["!.orbit/tmp/**"],
            ".orbit/tmp/secret/x",
            false,
        ),
        (
            vec![".orbit/**", "!.orbit/tmp/**", ".orbit/tmp/secret/**"],
            vec!["!.orbit/tmp/**"],
            ".orbit/tmp/x",
            true,
        ),
        (
            vec![".orbit/**", "!.orbit/tmp/**", ".orbit/tmp/secret/**"],
            vec![".orbit/tmp/x", "!.orbit/tmp/**"],
            ".orbit/tmp/secret/x",
            false,
        ),
        (
            vec![".orbit/**", "!.orbit/tmp/**", ".orbit/tmp/secret/**"],
            vec![".orbit/tmp/x", "!.orbit/tmp/**"],
            ".orbit/tmp/x",
            true,
        ),
        (
            vec![".orbit/**", "!.orbit/tmp/**", ".orbit/tmp/secret/**"],
            vec!["!.orbit/tmp/sub/**"],
            ".orbit/tmp/secret/x",
            false,
        ),
    ] {
        let merged = PolicyDef::merged(&policy(&["**"], &host), &policy(&["**"], &workspace))
            .expect("merge valid ordered modify rules");
        let engine = PolicyEngine::from_def(&merged).expect("validated merged policy");
        let result = engine
            .check("implementer", FsOperation::Modify, path)
            .expect("check merged modify authority");
        assert_eq!(
            result.allowed, allowed,
            "ORB-14290: merge must preserve workspace deny/exception order: \
             host={host:?}, workspace={workspace:?}, path={path}, result={result:?}"
        );
    }
}

#[test]
fn modify_exception_respects_the_last_covering_profile_rule() {
    // ORB-14286: an early nested allow was replayed after a covering deny.
    for (modify, path, allowed) in [
        (vec!["a/b/x", "!a/**"], "a/b/x", false),
        (vec!["a/b/**", "!a/**"], "a/b/x", false),
        (vec!["a/b/x", "!a/b/**"], "a/b/x", false),
        (vec!["a/b/x", "!**"], "a/b/x", false),
        (vec!["!a/b/x", "**"], "a/b/x", true),
        (vec!["a/b/x", "!a/**", "a/b/keep/**"], "a/b/x", false),
        (vec!["a/b/x", "!a/**", "a/b/keep/**"], "a/b/keep/x", true),
        (vec!["a/b/x", "!a/**", "a/b/x"], "a/b/x", true),
    ] {
        let profile = policy(&modify, &[]);
        let with_exception = policy(&modify, &["a/**", "!a/b/**"]);
        for def in [&profile, &with_exception] {
            let result = def
                .check_path("implementer", FsOperation::Modify, path)
                .expect("check_path");
            assert_eq!(
                result.allowed, allowed,
                "ORB-14286: last covering rule must settle earlier nested rules: \
                 modify={modify:?}, denyModify={:?}, path={path}",
                def.deny_modify
            );
            let engine = PolicyEngine::from_def(def).expect("validated policy engine");
            assert_eq!(
                engine
                    .check("implementer", FsOperation::Modify, path)
                    .expect("engine check")
                    .allowed,
                allowed,
                "PolicyEngine must preserve check_path's authority decision"
            );
        }
    }
}

#[test]
fn modify_exceptions_never_expand_profile_authority_across_rule_orders() {
    let rules = [
        "**",
        "!**",
        "a/b/**",
        "!a/b/**",
        "!a/**",
        "a/b/x",
        "!a/b/x",
        "**/x",
        "!**/x",
        "a/b/keep/**",
    ];
    let paths = [
        "a",
        "a/b",
        "a/b/x",
        "a/b/y",
        "a/b/keep",
        "a/b/keep/x",
        "a/b/keep/y",
        "a/b/deep/x",
        "a/c/x",
        "a/c/y",
        "src/x",
        "src/y",
    ];

    // Enumerate every sequence of zero to three rules, including repeats.
    // Compile once per resolved profile through the public API, as sandbox
    // consumers do, instead of rebuilding its regexes for every probe path.
    for length in 0..=3 {
        for mut ordinal in 0..rules.len().pow(length) {
            let mut modify = Vec::new();
            for _ in 0..length {
                modify.push(rules[ordinal % rules.len()]);
                ordinal /= rules.len();
            }
            let profile = PolicyEngine::from_def(&policy(&modify, &[])).expect("profile engine");
            let profile_rules = profile
                .def()
                .effective_profile("implementer")
                .expect("profile")
                .compile(FsOperation::Modify)
                .expect("compiled profile");
            for exception in ["!a/b/**", "!a/b/x", "!a/b/keep/**", "!a/c/**"] {
                let engine = PolicyEngine::from_def(&policy(&modify, &["a/**", exception]))
                    .expect("exception engine");
                let resolved = engine
                    .def()
                    .effective_profile("implementer")
                    .expect("exception profile")
                    .compile(FsOperation::Modify)
                    .expect("compiled exception profile");
                for path in paths {
                    let before = profile_rules.evaluate(path).expect("profile check");
                    let after = resolved.evaluate(path).expect("exception check");
                    assert!(
                        !after.allowed || before.allowed,
                        "ORB-14286: a host exception cannot grant authority the profile denies: \
                         modify={modify:?}, exception={exception}, path={path}, \
                         profile={before:?}, resolved={after:?}"
                    );
                }
            }
        }
    }
}

/// The shipped secret globs stay fail-closed, including rust-docs under the
/// `.orbit/tmp` write exception. [ORB-14337]
#[test]
fn shipped_env_denies_reject_dotenv_files_and_rust_docs_under_tmp() {
    let deny_read = ["**/.env", "**/.env.*", "**/*.env", "**/*.env.*"];
    let deny_modify = [
        ".orbit/**",
        "!.orbit/tmp/**",
        "**/.env",
        "**/.env.*",
        "**/*.env",
        "**/*.env.*",
    ];
    let docs = ".orbit/tmp/toolchains/1.96.0-x86_64-unknown-linux-gnu/share/doc/rust/html/core/macro.env.html";
    let named = [
        ("**/.env", ".env", FsOperation::Read),
        ("**/.env", ".env", FsOperation::Modify),
        ("**/.env.*", ".env.local", FsOperation::Read),
        ("**/.env.*", ".env.local", FsOperation::Modify),
        ("**/*.env", "secrets.env", FsOperation::Read),
        ("**/*.env", "secrets.env", FsOperation::Modify),
        ("**/*.env.*", docs, FsOperation::Read),
        ("**/*.env.*", docs, FsOperation::Modify),
    ];
    for (rule, path, operation) in named {
        let def = PolicyDef {
            name: "shipped-env".into(),
            description: None,
            deny_read: if operation == FsOperation::Read {
                vec![rule.into()]
            } else {
                vec![]
            },
            deny_modify: if operation == FsOperation::Modify {
                vec![rule.into()]
            } else {
                vec![]
            },
            skip_rustdoc_env_pages: false,
            fs_profiles: HashMap::from([(
                "implementer".into(),
                FsProfile {
                    read: vec!["**".into()],
                    modify: vec!["**".into()],
                },
            )]),
            created_at: None,
            updated_at: None,
        };
        let decision = PolicyEngine::from_def(&def)
            .expect("policy")
            .check("implementer", operation, path)
            .expect("check");
        assert!(
            !decision.allowed,
            "ORB-14337: {rule} must deny {path} for {operation:?}: {decision:?}"
        );
        assert_eq!(
            decision.matched_rule, rule,
            "ORB-14337: {path} must be settled by {rule}"
        );
    }

    let mut profiles = HashMap::new();
    profiles.insert(
        "implementer".into(),
        FsProfile {
            read: vec!["**".into()],
            modify: vec!["**".into()],
        },
    );
    let shipped = PolicyDef {
        name: "default-shape".into(),
        description: None,
        deny_read: deny_read.into_iter().map(str::to_string).collect(),
        deny_modify: deny_modify.into_iter().map(str::to_string).collect(),
        skip_rustdoc_env_pages: false,
        fs_profiles: profiles,
        created_at: None,
        updated_at: None,
    };
    let engine = PolicyEngine::from_def(&shipped).expect("shipped shape");
    for (operation, path) in [
        (FsOperation::Read, ".env"),
        (FsOperation::Modify, ".env"),
        (FsOperation::Read, ".env.local"),
        (FsOperation::Modify, ".env.local"),
        (FsOperation::Read, "secrets.env"),
        (FsOperation::Modify, "secrets.env"),
        (FsOperation::Read, docs),
        (FsOperation::Modify, docs),
    ] {
        let decision = engine
            .check("implementer", operation, path)
            .expect("shipped check");
        assert!(
            !decision.allowed,
            "ORB-14337: shipped denies must still reject {path} for {operation:?} after the tmp exception: {decision:?}"
        );
    }
    let ordinary = engine
        .check("implementer", FsOperation::Modify, ".orbit/tmp/ok.txt")
        .expect("ordinary scratch");
    assert!(
        ordinary.allowed,
        "the tmp exception must still allow a non-secret scratch file: {ordinary:?}"
    );
    let docs_decision = engine
        .check("implementer", FsOperation::Modify, docs)
        .expect("docs");
    assert_eq!(
        docs_decision.matched_rule, "**/*.env.*",
        "the later env rule must beat the .orbit/tmp exception: {docs_decision:?}"
    );
}

#[test]
fn stock_dotenv_policy_resource_roundtrip_and_workspace_layer_rules() {
    let yaml = include_str!("../../../orbit-core/assets/policies/default.yaml");
    let resource = orbit_common::protocol::yaml::parse_policy_resource(yaml, "shipped default")
        .expect("shipped default");
    let stock = PolicyDef::from_resource(resource, true);
    assert!(stock.skip_rustdoc_env_pages);
    assert_eq!(
        stock
            .deny_read
            .iter()
            .filter(|rule| rule.as_str() == "**/*.env.*")
            .count(),
        1
    );
    assert_eq!(
        stock
            .deny_modify
            .iter()
            .filter(|rule| rule.as_str() == "**/*.env.*")
            .count(),
        1
    );

    // Host resource round-trip preserves both `**/*.env.*` and the flag without
    // duplicating the rule.
    let saved_host = stock.to_resource(true);
    let reloaded_host = PolicyDef::from_resource(saved_host, true);
    assert_eq!(reloaded_host, stock);

    // Non-host resource round-trip preserves `**/*.env.*` and disables the flag.
    let saved_ws = stock.to_resource(false);
    let reloaded_ws = PolicyDef::from_resource(saved_ws, false);
    assert!(!reloaded_ws.skip_rustdoc_env_pages);
    assert_eq!(reloaded_ws.deny_read, stock.deny_read);
    assert_eq!(reloaded_ws.deny_modify, stock.deny_modify);

    // Explicit positive `**/*.env.*` in a profile is still rejected when the
    // stock rustdoc exception is active.
    let mut bad = stock.clone();
    bad.fs_profiles
        .get_mut("implementer")
        .expect("implementer")
        .read
        .push("**/*.env.*".to_string());
    assert!(bad.validate().is_err());

    // Workspace layer adding an unrelated deny keeps the stock exception.
    let unrelated_ws = PolicyDef {
        name: "default".into(),
        description: None,
        deny_read: vec!["vault/**".into()],
        deny_modify: Vec::new(),
        skip_rustdoc_env_pages: false,
        fs_profiles: HashMap::new(),
        created_at: None,
        updated_at: None,
    };
    let merged_unrelated = PolicyDef::merged(&stock, &unrelated_ws).expect("merged unrelated");
    assert!(merged_unrelated.skip_rustdoc_env_pages);
    assert!(
        merged_unrelated
            .check_path(
                "implementer",
                FsOperation::Modify,
                "target/doc/struct.Env.html"
            )
            .expect("check")
            .allowed
    );
    assert!(
        !merged_unrelated
            .check_path("implementer", FsOperation::Read, "vault/key")
            .expect("check")
            .allowed
    );

    // Workspace layer writing `**/*.env.*` in either list turns the flag off
    // while keeping `**/*.env.*` active on both read and modify.
    let ws_read_only = PolicyDef {
        name: "default".into(),
        description: None,
        deny_read: vec!["**/*.env.*".into()],
        deny_modify: Vec::new(),
        skip_rustdoc_env_pages: false,
        fs_profiles: HashMap::new(),
        created_at: None,
        updated_at: None,
    };
    let merged_strict = PolicyDef::merged(&stock, &ws_read_only).expect("merged strict");
    assert!(!merged_strict.skip_rustdoc_env_pages);
    for op in [FsOperation::Read, FsOperation::Modify] {
        let decision = merged_strict
            .check_path("implementer", op, "target/doc/struct.Env.html")
            .expect("strict check");
        assert!(!decision.allowed, "{op:?}: {decision:?}");
        assert_eq!(decision.matched_rule, "**/*.env.*");
    }
    // Saving a merged policy never duplicates `**/*.env.*`.
    let saved_merged = merged_strict.to_resource(false);
    assert_eq!(
        saved_merged
            .spec
            .deny_read
            .iter()
            .filter(|rule| rule.as_str() == "**/*.env.*")
            .count(),
        1
    );
    assert_eq!(
        saved_merged
            .spec
            .deny_modify
            .iter()
            .filter(|rule| rule.as_str() == "**/*.env.*")
            .count(),
        1
    );

    // Anchored profile evaluation (used by provider environment checks) obeys
    // `skip_rustdoc_env_pages` while keeping real `.env.` files denied.
    let anchored_stock = orbit_types::policy::ResolvedFsProfile {
        name: "implementer".into(),
        read: vec!["/ws/**".into(), "!/ws/**/*.env.*".into()],
        modify: vec!["/ws/**".into(), "!/ws/**/*.env.*".into()],
        skip_rustdoc_env_pages: true,
    };
    assert!(
        anchored_stock
            .evaluate_absolute_path(
                FsOperation::Modify,
                std::path::Path::new("/ws/.orbit/tmp/cargo-deny-advisory-db"),
            )
            .expect("scratch allowed")
            .allowed
    );
    assert!(
        anchored_stock
            .evaluate_absolute_path(
                FsOperation::Modify,
                std::path::Path::new("/ws/target/doc/struct.Env.html"),
            )
            .expect("listed page allowed")
            .allowed
    );
    assert!(
        !anchored_stock
            .evaluate_absolute_path(
                FsOperation::Modify,
                std::path::Path::new("/ws/prod.env.local"),
            )
            .expect("secret denied")
            .allowed
    );
    assert!(
        !anchored_stock
            .evaluate_absolute_path(
                FsOperation::Modify,
                std::path::Path::new("/ws/target/doc/struct.Env.html.bak"),
            )
            .expect("near miss denied")
            .allowed
    );
    let anchored_strict = orbit_types::policy::ResolvedFsProfile {
        skip_rustdoc_env_pages: false,
        ..anchored_stock
    };
    assert!(
        !anchored_strict
            .evaluate_absolute_path(
                FsOperation::Modify,
                std::path::Path::new("/ws/target/doc/struct.Env.html"),
            )
            .expect("strict denies listed page")
            .allowed
    );
}
