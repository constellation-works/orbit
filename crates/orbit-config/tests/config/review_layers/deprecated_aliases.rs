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
            "machine worker_containment_strict",
            "[machine]\nworker_containment_strict = true\n",
            &["machine.worker_containment_strict"],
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
    let global = tempdir().expect("global tempdir");
    let workspace = tempdir().expect("workspace tempdir");
    review_layers_write_config(global.path(), "[machine]\nworker_containment = false\n");
    let err = ResolvedConfig::load(
        &orbit_common::Env::capture(),
        &ConfigRoots::new(global.path(), workspace.path()),
    )
    .expect_err("boolean machine.worker_containment must be refused");
    assert!(
        err.to_string().contains("machine.worker_containment"),
        "{err}"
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
