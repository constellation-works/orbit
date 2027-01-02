//! Post-Wave-1 expired compatibility shim purge: expired spellings are no
//! longer translated on load (keys warn as unknown and are ignored; boolean
//! `machine.worker_containment` is refused as an invalid type).

use orbit_config::ConfigRoots;
use orbit_config::ResolvedConfig;
use orbit_config::load_effective_config;
use tempfile::tempdir;

use super::review_layers_write_config;

#[test]
fn purged_expired_keys_are_reported_as_unknown_and_ignored() {
    let cases: &[(&str, &str, &[&str])] = &[
        (
            "operation review_crew",
            "[operation]\nreview_crew = [\"sol\", \"grok\"]\n",
            &["operation"],
        ),
        (
            "workflow final_recovery_crews",
            "[workflow]\nfinal_recovery_crews = [\"sol:100\", \"grok:20\"]\n",
            &["workflow.final_recovery_crews"],
        ),
        (
            "legacy sweep pools",
            "[workflow.purpose_crews]\nci_failure_sweep = [\"sol\"]\n\
             dependabot = [\"sol\"]\nmerged_head_repair = [\"sol\"]\n",
            &[
                "workflow.purpose_crews.ci_failure_sweep",
                "workflow.purpose_crews.dependabot",
                "workflow.purpose_crews.merged_head_repair",
            ],
        ),
        (
            "review before_pr and before_landing booleans",
            "[review]\nbefore_pr = true\nbefore_landing = false\n",
            &["review.before_pr", "review.before_landing"],
        ),
        (
            "runtime backend and crew backend",
            "[runtime]\nbackend = \"cli\"\n\n[crews.sol]\nprovider = \"codex\"\n\
             model = \"gpt-5.6-sol\"\nbackend = \"cli\"\n",
            &["runtime", "crews.sol.backend"],
        ),
    ];
    for (name, body, expected_unknown) in cases {
        let dir = tempdir().expect("tempdir");
        review_layers_write_config(dir.path(), body);
        let unknown = orbit_config::unknown_config_keys_at(&dir.path().join("config.toml"))
            .expect("diagnose unknown keys");
        let keys: Vec<&str> = unknown.iter().map(|entry| entry.key.as_str()).collect();
        for want in *expected_unknown {
            assert!(
                keys.contains(want),
                "{name}: expected unknown {want}: {keys:?}"
            );
        }
        let compat = orbit_config::compatibility_config_keys_at(&dir.path().join("config.toml"))
            .expect("diagnose compat keys");
        assert!(
            compat.is_empty(),
            "{name}: expected no compat shims: {compat:?}"
        );
    }
}

#[test]
fn boolean_worker_containment_is_rejected() {
    for (body, expected_mode) in [
        ("[machine]\nworker_containment = true\n", "\"warn\""),
        (
            "[machine]\nworker_containment = true\nworker_containment_strict = true\n",
            "\"strict\"",
        ),
        (
            "[machine]\nworker_containment = false\nworker_containment_strict = true\n",
            "conflicts with retired machine.worker_containment_strict = true",
        ),
        ("[machine]\nworker_containment = false\n", "\"off\""),
    ] {
        let global = tempdir().expect("global tempdir");
        let workspace = tempdir().expect("workspace tempdir");
        review_layers_write_config(global.path(), body);
        let err = ResolvedConfig::load(
            &orbit_common::Env::capture(),
            &ConfigRoots::new(global.path(), workspace.path()),
        )
        .expect_err("boolean machine.worker_containment must be refused");
        let message = err.to_string();
        assert!(
            message.contains("machine.worker_containment")
                && message.contains(expected_mode)
                && message.contains("\"off\"")
                && message.contains("\"warn\"")
                && message.contains("\"strict\""),
            "{body}: {message}"
        );
    }
}

#[test]
fn deprecated_worker_containment_strict_translates_warns_and_keeps_doctor_refusal() {
    let cases = [
        (
            "[machine]\nworker_containment_strict = true\n",
            orbit_config::WorkerContainmentMode::Strict,
            true,
        ),
        (
            "[machine]\nworker_containment_strict = false\n",
            orbit_config::WorkerContainmentMode::Warn,
            false,
        ),
        (
            "[machine]\nworker_containment_strict = true\nworker_containment = \"warn\"\n",
            orbit_config::WorkerContainmentMode::Warn,
            true,
        ),
        (
            "[machine]\nworker_containment_strict = true\nworker_containment = \"off\"\n",
            orbit_config::WorkerContainmentMode::Off,
            true,
        ),
        (
            "[machine]\nworker_containment_strict = true\nworker_containment = \"strict\"\n",
            orbit_config::WorkerContainmentMode::Strict,
            false,
        ),
    ];
    for (global_body, expected_mode, doctor_must_refuse) in cases {
        let global = tempdir().expect("global tempdir");
        let workspace = tempdir().expect("workspace tempdir");
        review_layers_write_config(global.path(), global_body);
        let path = global.path().join("config.toml");

        let (loaded, logs) = super::operation::capture_logs(|| {
            ResolvedConfig::load(
                &orbit_common::Env::capture(),
                &ConfigRoots::new(global.path(), workspace.path()),
            )
        });
        let config =
            loaded.unwrap_or_else(|err| panic!("expected load for {global_body:?}: {err}"));
        assert_eq!(
            config.snapshot.machine_worker_containment, expected_mode,
            "{global_body:?}"
        );
        assert!(
            logs.contains("machine.worker_containment_strict") && logs.contains("deprecated"),
            "{global_body:?}: expected deprecation warning: {logs}"
        );

        let compat = orbit_config::compatibility_config_keys_at(&path).expect("compat keys");
        assert!(
            compat.iter().any(|entry| {
                entry.key == "machine.worker_containment_strict"
                    && entry.disposition
                        == orbit_config::CompatibilityConfigKeyDisposition::Deprecated
            }),
            "{global_body:?}: expected deprecated compat entry: {compat:?}"
        );
        let unknown = orbit_config::unknown_config_keys_at(&path).expect("unknown keys");
        assert!(
            !unknown
                .iter()
                .any(|entry| entry.key == "machine.worker_containment_strict"),
            "{global_body:?}: deprecated key must not also be unknown: {unknown:?}"
        );

        let doc: toml::Value = toml::from_str(global_body).expect("valid TOML");
        let doctor_guard = orbit_config::reject_retired_strict_or_review_gate_keys(&doc, &path);
        assert_eq!(
            doctor_guard.is_err(),
            doctor_must_refuse,
            "{global_body:?}: doctor guard mismatch: {doctor_guard:?}"
        );
        if doctor_must_refuse {
            let err = doctor_guard.expect_err("must refuse").to_string();
            assert!(
                err.contains("machine.worker_containment = \"strict\""),
                "{global_body:?}: {err}"
            );
        }
    }

    // Non-boolean values fail closed.
    let global = tempdir().expect("global tempdir");
    let workspace = tempdir().expect("workspace tempdir");
    review_layers_write_config(
        global.path(),
        "[machine]\nworker_containment_strict = \"yes\"\n",
    );
    let err = ResolvedConfig::load(
        &orbit_common::Env::capture(),
        &ConfigRoots::new(global.path(), workspace.path()),
    )
    .expect_err("non-boolean worker_containment_strict must fail closed")
    .to_string();
    assert!(
        err.contains("machine.worker_containment_strict"),
        "expected key in error: {err}"
    );

    // Config set refuses writing the deprecated key with its migration note.
    let set_err = orbit_config::admit_settable_config_key("machine.worker_containment_strict")
        .expect_err("deprecated key must not be settable")
        .to_string();
    assert!(
        set_err.contains("machine.worker_containment_strict")
            && set_err.contains("machine.worker_containment"),
        "{set_err}"
    );
}

/// Settings lists one spelling per `review.timing` value, while every older
/// spelling still loads from a file and shows its canonical current value.
#[test]
fn review_timing_settings_list_each_value_once_and_older_spellings_still_load() {
    assert_eq!(
        orbit_config::config_key_options("review.timing"),
        ["off", "before_pr", "before_landing"],
    );
    for spelling in orbit_config::ReviewTimingSetting::CHOICES {
        let canonical = orbit_config::ReviewTimingSetting::parse(spelling)
            .unwrap_or_else(|error| panic!("{spelling} is accepted: {error}"))
            .as_str();
        let global = tempdir().expect("global tempdir");
        let workspace = tempdir().expect("workspace tempdir");
        review_layers_write_config(
            global.path(),
            &format!("[review]\ntiming = \"{spelling}\"\n"),
        );
        let config = load_effective_config(
            &orbit_common::Env::capture(),
            &ConfigRoots::new(global.path(), workspace.path()),
        )
        .unwrap_or_else(|error| panic!("{spelling} loads from a file: {error}"));
        let row = config
            .values()
            .iter()
            .find(|row| row.key == "review.timing")
            .expect("review.timing is reported");
        assert_eq!(row.value, serde_json::json!(canonical), "{spelling}");
    }
}

/// Each removed key keeps loading, changes nothing, is diagnosed as
/// removed rather than unknown, and can no longer be read or written.
#[test]
fn removed_keys_load_without_effect_and_are_refused() {
    let removed = [
        ("machine.github_quota.agent_reserve_percent", "0"),
        ("machine.github_quota.background_reserve_percent", "0"),
        ("machine.github_quota.delivery_reserve_percent", "0"),
        ("machine.github_quota.refresh_interval_seconds", "10"),
        ("machine.script_timeout_max_seconds", "7200"),
        ("machine.script_scratch_max_bytes", "1"),
        ("workflow.ci_infrastructure_retry.max_attempts", "0"),
        ("workflow.ci_infrastructure_retry.backoff_seconds", "1"),
        ("workflow.ci_sweep_resolution_runs", "0"),
        ("workflow.final_recovery_wait_hours", "1"),
        ("decision_channel.notice_after", "\"off\""),
        ("pr.publish_held_task_text", "true"),
        ("tasks.id_start", "10000"),
    ];
    let body: String = removed
        .iter()
        .map(|(key, value)| format!("{key} = {value}\n"))
        .collect();
    let global = tempdir().expect("global tempdir");
    let workspace = tempdir().expect("workspace tempdir");
    let roots = ConfigRoots::new(global.path(), workspace.path());
    let env = orbit_common::Env::capture();
    review_layers_write_config(global.path(), "");
    let without = ResolvedConfig::load(&env, &roots).expect("load without the keys");
    review_layers_write_config(global.path(), &body);
    let with = ResolvedConfig::load(&env, &roots).expect("removed keys still load");
    assert_eq!(
        format!("{:?}", with.snapshot),
        format!("{:?}", without.snapshot)
    );
    assert_eq!(with.pr, without.pr);

    let path = global.path().join("config.toml");
    let found = orbit_config::compatibility_config_keys_at(&path).expect("diagnose");
    for (key, _) in removed {
        assert!(
            found.iter().any(|entry| entry.key == key
                && entry.disposition == orbit_config::CompatibilityConfigKeyDisposition::Removed),
            "{key}: {found:?}"
        );
        let error = orbit_config::admit_config_key(key)
            .expect_err("a removed key is refused")
            .to_string();
        assert!(error.contains("was removed and is ignored"), "{error}");
    }
    let unknown = orbit_config::unknown_config_keys_at(&path).expect("diagnose unknown");
    assert!(unknown.is_empty(), "{unknown:?}");
}
