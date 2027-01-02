//! Review preferences and the retired review keys, which load refuses or
//! ignores [ORB-13992].

use orbit_config::ConfigRoots;
use orbit_config::OperationLayerSource;
use orbit_config::ResolvedConfig;
use orbit_config::admit_settable_config_key;
use std::sync::{Arc, Mutex};
use tempfile::tempdir;

use super::review_layers_write_config;

const CODEQL_RULE: &str = "[[review.host_evidence]]\n\
    kind = \"codeql\"\n\
    name = \"Rust CodeQL (Linux)\"\n\
    paths = [\"**/*.rs\"]\n\
    os = \"linux\"\n\
    command = \"scripts/codeql-rust-local.sh --ram 16384 codeql/rust-queries:codeql-suites/rust-security-extended.qls\"\n\
    artifact = \"evidence/codeql-rust-linux.json\"\n";

/// Load `workspace` over an empty global layer, returning the resolved
/// config beside every `tracing` event the load wrote.
fn load_workspace(workspace_body: &str) -> (ResolvedConfig, String) {
    let global = tempdir().expect("global tempdir");
    let workspace = tempdir().expect("workspace tempdir");
    review_layers_write_config(workspace.path(), workspace_body);
    let (config, logs) = capture_logs(|| {
        ResolvedConfig::load(
            &orbit_common::Env::capture(),
            &ConfigRoots::new(global.path(), workspace.path()),
        )
    });
    (config.expect("workspace config loads"), logs)
}

pub(super) fn capture_logs<T>(f: impl FnOnce() -> T) -> (T, String) {
    use std::io::{self, Write};
    use tracing_subscriber::fmt::MakeWriter;

    #[derive(Clone)]
    struct Capture(Arc<Mutex<Vec<u8>>>);

    impl Write for Capture {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().expect("capture").extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl<'a> MakeWriter<'a> for Capture {
        type Writer = Capture;

        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    let buffer = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_writer(Capture(Arc::clone(&buffer)))
        .with_ansi(false)
        .without_time()
        .finish();
    let result = tracing::subscriber::with_default(subscriber, f);
    let logs = String::from_utf8(buffer.lock().expect("capture").clone()).expect("utf8 logs");
    (result, logs)
}

#[test]
fn review_table_sets_timing_and_minutes_with_their_layer() {
    let (config, logs) = load_workspace("[review]\ntiming = \"before_pr\"\nminutes = 45\n");

    let review = &config.operation;
    assert!(review.review_before_pr.value);
    assert_eq!(
        review.review_before_pr.source,
        OperationLayerSource::Workspace
    );
    assert_eq!(review.review_minutes.value, 45);
    assert_eq!(review.review_budget().minutes, 45);
    assert!(
        logs.contains("review.timing") && logs.contains("deprecated") && logs.contains("before_pr"),
        "canonical before_pr warns as deprecated but stays honoured: {logs}"
    );
}

#[test]
fn retired_operation_and_review_boolean_keys_are_unknown_and_ignored() {
    for (body, expected_key) in [
        (
            "[operation]\nreview_policy = \"after-landing\"\n",
            "operation",
        ),
        ("[operation]\nreview_policy = \"none\"\n", "operation"),
        ("[operation]\nreview_minutes = 120\n", "operation"),
        ("[operation]\nreview_crew = \"grok\"\n", "operation"),
        ("[review]\nbefore_pr = false\n", "review.before_pr"),
        (
            "[review]\nbefore_landing = false\n",
            "review.before_landing",
        ),
    ] {
        let (config, logs) = load_workspace(body);
        assert!(
            !config.operation.review_before_pr.value
                && !config.operation.review_before_landing.value,
            "purged key must have no effect: {body}"
        );
        assert!(
            logs.contains("unknown config key") && logs.contains(expected_key),
            "expected unknown warning for {expected_key}: {logs}"
        );
    }
}

#[test]
fn retired_enabled_review_gate_keys_fail_closed_unless_canonical_timing_is_set() {
    let refused = [
        (
            "[operation]\nreview_policy = \"before-pr\"\n",
            "review.timing = \"before_landing\"",
        ),
        (
            "[operation]\nreview_policy = \"before-pr\"\n[review]\ntiming = \"off\"\n",
            "review.timing = \"before_landing\"",
        ),
        (
            "[review]\nbefore_pr = true\n",
            "review.timing = \"before_landing\"",
        ),
        (
            "[review]\nbefore_pr = true\ntiming = \"off\"\n",
            "review.timing = \"before_landing\"",
        ),
        (
            "[review]\nbefore_landing = true\n",
            "review.timing = \"before_landing\"",
        ),
        (
            "[review]\nbefore_landing = true\ntiming = \"before_pr\"\n",
            "review.timing = \"before_landing\"",
        ),
    ];
    for (body, expected) in refused {
        let global = tempdir().expect("global tempdir");
        let workspace = tempdir().expect("workspace tempdir");
        review_layers_write_config(global.path(), body);
        let err = ResolvedConfig::load(
            &orbit_common::Env::capture(),
            &ConfigRoots::new(global.path(), workspace.path()),
        )
        .expect_err(&format!("must fail closed for {body:?}"))
        .to_string();
        assert!(err.contains(expected), "{body:?}: {err}");

        // The other layer setting `review.timing = "before_landing"` must not
        // mask an unmigrated retired gate in the global layer.
        review_layers_write_config(workspace.path(), "[review]\ntiming = \"before_landing\"\n");
        let masked_err = ResolvedConfig::load(
            &orbit_common::Env::capture(),
            &ConfigRoots::new(global.path(), workspace.path()),
        )
        .expect_err(&format!("other layer must not mask {body:?}"))
        .to_string();
        assert!(masked_err.contains(expected), "{body:?}: {masked_err}");
    }

    for allowed in [
        "[operation]\nreview_policy = \"before-pr\"\n[review]\ntiming = \"before_pr\"\n",
        "[operation]\nreview_policy = \"before-pr\"\n[review]\ntiming = \"before_landing\"\n",
        "[review]\nbefore_pr = true\ntiming = \"before_pr\"\n",
        "[review]\nbefore_pr = true\ntiming = \"before_landing\"\n",
        "[review]\nbefore_landing = true\ntiming = \"before_landing\"\n",
    ] {
        let (_config, _logs) = load_workspace(allowed);
    }
}

#[test]
fn retired_review_keys_are_not_settable() {
    for key in [
        "operation.review_policy",
        "operation.review_minutes",
        "operation.review_crew",
        "review.before_pr",
        "review.before_landing",
    ] {
        let error = admit_settable_config_key(key).expect_err("retired key refused");
        assert!(
            error.to_string().contains("unknown config key"),
            "{key} refused as unknown: {error}"
        );
    }
    admit_settable_config_key("review.timing").expect("live key");
    admit_settable_config_key("workflow.purpose_crews.review").expect("live key");
    admit_settable_config_key("review.minutes").expect("live key");
}

#[test]
fn host_evidence_rules_load_and_a_workspace_list_replaces_the_global_one() {
    let global = tempdir().expect("global tempdir");
    let workspace = tempdir().expect("workspace tempdir");
    review_layers_write_config(
        global.path(),
        "[[review.host_evidence]]\nkind = \"host_sandbox_test\"\nname = \"Seatbelt\"\n\
         paths = [\"crates/orbit-exec/**\"]\nos = \"macos\"\n\
         command = \"cargo test -p orbit-exec --test seatbelt\"\n\
         artifact = \"evidence/seatbelt-macos.json\"\n",
    );
    review_layers_write_config(workspace.path(), CODEQL_RULE);

    let config = ResolvedConfig::load(
        &orbit_common::Env::capture(),
        &ConfigRoots::new(global.path(), workspace.path()),
    )
    .expect("the rules load");
    let rules = &config.operation.review_host_evidence;
    assert_eq!(rules.source, OperationLayerSource::Workspace);
    assert_eq!(rules.value.len(), 1, "{rules:?}");
    assert_eq!(rules.value[0].name, "Rust CodeQL (Linux)");
    assert_eq!(
        rules.value[0].kind,
        orbit_types::workflow::ReviewEvidenceKind::CodeQl
    );
    assert_eq!(
        rules.value[0].os,
        orbit_types::workflow::EvidenceHostOs::Linux
    );

    assert_eq!(rules.value[0].hosted_check, None);
    assert!(rules.value[0].tags.is_empty());

    review_layers_write_config(
        workspace.path(),
        &format!("{CODEQL_RULE}tags = [\" Security \", \"security-review\"]\n"),
    );
    let tagged = ResolvedConfig::load(
        &orbit_common::Env::capture(),
        &ConfigRoots::new(global.path(), workspace.path()),
    )
    .expect("a rule may list task tags");
    assert_eq!(
        tagged.operation.review_host_evidence.value[0].tags,
        vec!["security".to_string(), "security-review".to_string()]
    );

    review_layers_write_config(
        workspace.path(),
        &format!("{CODEQL_RULE}hosted_check = \" CodeQL / Analyze (rust) \"\n"),
    );
    let declared = ResolvedConfig::load(
        &orbit_common::Env::capture(),
        &ConfigRoots::new(global.path(), workspace.path()),
    )
    .expect("a linux codeql rule may name its hosted check");
    assert_eq!(
        declared.operation.review_host_evidence.value[0]
            .hosted_check
            .as_deref(),
        Some("CodeQL / Analyze (rust)")
    );

    let (unset, _) = load_workspace("[review]\nbefore_pr = false\n");
    assert!(unset.operation.review_host_evidence.value.is_empty());
}

#[test]
fn host_evidence_rules_orbit_could_never_fulfil_fail_the_load() {
    let global = tempdir().expect("global tempdir");
    let workspace = tempdir().expect("workspace tempdir");
    let rule = |kind: &str, paths: &str, command: &str, artifact: &str| {
        format!(
            "[[review.host_evidence]]\nkind = \"{kind}\"\nname = \"Check\"\npaths = {paths}\n\
             os = \"linux\"\ncommand = \"{command}\"\nartifact = \"{artifact}\"\n"
        )
    };
    for body in [
        rule("hosted_ci", "[\"**/*.rs\"]", "ci", "evidence/ci.json"),
        rule(
            "codeql",
            "[]",
            "scripts/codeql-rust-local.sh",
            "evidence/a.json",
        ),
        rule("codeql", "[\"**/*.rs\"]", " ", "evidence/a.json"),
        rule(
            "codeql",
            "[\"**/*.rs\"]",
            "scripts/codeql-rust-local.sh",
            "evidence/a.log",
        ),
        rule(
            "codeql",
            "[\"**/*.rs\"]",
            "scripts/codeql-rust-local.sh",
            "../a.json",
        ),
        rule(
            "host_sandbox_test",
            "[\"**/*.rs\"]",
            "cargo test -p x --test y; rm -r x",
            "evidence/a.json",
        ),
        format!(
            "{}{}",
            rule(
                "codeql",
                "[\"**/*.rs\"]",
                "scripts/codeql-rust-local.sh",
                "evidence/a.json"
            ),
            rule(
                "codeql",
                "[\"**/*.rs\"]",
                "scripts/codeql-rust-local.sh",
                "evidence/a.json"
            ),
        ),
        format!("{CODEQL_RULE}timeout = 5\n"),
        format!("{CODEQL_RULE}hosted_check = \" \"\n"),
        // [ORB-24940] A blank tag names no task.
        format!("{CODEQL_RULE}tags = [\"security\", \" \"]\n"),
        format!("{CODEQL_RULE}tags = [\"\"]\n"),
        format!(
            "{}hosted_check = \"CI\"\n",
            rule(
                "host_sandbox_test",
                "[\"**/*.rs\"]",
                "cargo test -p x --test y",
                "evidence/a.json"
            )
        ),
    ] {
        review_layers_write_config(workspace.path(), &body);
        assert!(
            ResolvedConfig::load(
                &orbit_common::Env::capture(),
                &ConfigRoots::new(global.path(), workspace.path())
            )
            .is_err(),
            "refused: {body}"
        );
    }
}

/// Historical writers used both enum spellings; the resolved policy and its
/// provenance must depend only on the state, never its spelling.
#[test]
fn historical_review_timing_spellings_resolve_identically() {
    for (canonical, aliases, switches) in [
        (
            "off",
            &["off", "none", "after_landing", "after-landing"][..],
            (false, false),
        ),
        ("before_pr", &["before_pr", "before-pr"][..], (true, false)),
        (
            "before_landing",
            &["before_landing", "before-landing"][..],
            (false, true),
        ),
    ] {
        let (expected, _) = load_workspace(&format!("[review]\ntiming = {canonical:?}\n"));
        for alias in aliases {
            let (config, _) = load_workspace(&format!("[review]\ntiming = {alias:?}\n"));
            assert_eq!(config.operation, expected.operation, "{alias}");
            assert_eq!(config.snapshot.review_timing.as_str(), canonical, "{alias}");
            assert_eq!(
                (
                    config.operation.review_before_pr.value,
                    config.operation.review_before_landing.value
                ),
                switches
            );
        }
    }
}

#[test]
fn invalid_review_timing_names_the_file_key_value_and_accepted_spellings() {
    let global = tempdir().expect("config fixture");
    let workspace = tempdir().expect("config fixture");
    for root in [global.path(), workspace.path()] {
        review_layers_write_config(root, "[review]\ntiming = \"invalid-timing\"\n");
        let error = ResolvedConfig::load(
            &orbit_common::Env::capture(),
            &ConfigRoots::new(global.path(), workspace.path()),
        )
        .expect_err("invalid timing is refused")
        .to_string();
        for required in [
            crate::redact_home_dir(&root.join("config.toml").display().to_string()),
            "review.timing".into(),
            "invalid-timing".into(),
            "off".into(),
            "none".into(),
            "before_pr".into(),
            "before-pr".into(),
            "before_landing".into(),
            "before-landing".into(),
            "after_landing".into(),
            "after-landing".into(),
        ] {
            assert!(error.contains(&required), "missing {required}: {error}");
        }
        review_layers_write_config(root, "");
    }
}
