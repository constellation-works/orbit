//! Regression checks for the retired provider lanes (ORB-18096).

use tempfile::tempdir;

use super::lib::{roots, write_config};
use crate::ResolvedConfig;

#[test]
fn crew_naming_a_retired_provider_fails_with_named_refusal() {
    for provider in ["cursor", "pi", "opencode"] {
        let global = tempdir().expect("global");
        let workspace = tempdir().expect("workspace");
        write_config(
            global.path(),
            &format!("[crews.legacy]\nprovider = \"{provider}\"\nmodel = \"fixture\"\n"),
        );
        let error = ResolvedConfig::load(
            &orbit_common::EnvSnapshot::capture(),
            &roots(global.path(), workspace.path()),
        )
        .expect_err("retired provider must not load")
        .to_string();
        assert!(error.contains("legacy"), "{error}");
        assert!(error.contains(provider), "{error}");
        assert!(error.contains("retired"), "{error}");
        assert!(error.contains("pick a supported provider"), "{error}");
        assert!(!error.contains("unknown provider"), "{error}");
    }
}

#[test]
fn retired_provider_refusal_is_case_insensitive() {
    let global = tempdir().expect("global");
    let workspace = tempdir().expect("workspace");
    write_config(
        global.path(),
        "[crews.legacy]\nprovider = \"Cursor\"\nmodel = \"fixture\"\n",
    );
    let error = ResolvedConfig::load(
        &orbit_common::EnvSnapshot::capture(),
        &roots(global.path(), workspace.path()),
    )
    .expect_err("retired provider must not load")
    .to_string();
    assert!(
        error.contains("cursor") && error.contains("retired"),
        "{error}"
    );
}

#[test]
fn supported_provider_crew_still_loads_and_defaults_have_no_retired_crews() {
    let global = tempdir().expect("global");
    let workspace = tempdir().expect("workspace");
    write_config(global.path(), "");
    let loaded = ResolvedConfig::load(
        &orbit_common::EnvSnapshot::capture(),
        &roots(global.path(), workspace.path()),
    )
    .expect("defaults");
    for retired in ["cursor", "pi", "opencode"] {
        assert!(!loaded.crews.contains_key(retired), "{retired} seeded");
        assert!(
            loaded
                .crews
                .values()
                .all(|crew| crew.assignment.provider != retired),
            "a default crew uses {retired}"
        );
    }
    write_config(
        global.path(),
        "[workflow]\ndefault_crew = \"main\"\n[crews.main]\nprovider = \"copilot\"\nmodel = \"fixture\"\n",
    );
    let loaded = ResolvedConfig::load(
        &orbit_common::EnvSnapshot::capture(),
        &roots(global.path(), workspace.path()),
    )
    .expect("supported provider loads");
    assert_eq!(loaded.crews["main"].assignment.provider, "copilot");

    // Retired built-in crews (`argon`, `gemini-flash`) are absent from defaults,
    // fail bare references with replacement guidance, and keep working when
    // explicitly defined as custom `[crews.<name>]` tables.
    write_config(global.path(), "");
    let defaults = ResolvedConfig::load(
        &orbit_common::EnvSnapshot::capture(),
        &roots(global.path(), workspace.path()),
    )
    .expect("default crews");
    assert!(!defaults.crews.contains_key("argon"));
    assert!(!defaults.crews.contains_key("gemini-flash"));
    assert_eq!(
        defaults.crews["neon"].assignment.model,
        orbit_common::model_defaults::ANTIGRAVITY_DEFAULT_MODEL
    );
    assert_eq!(
        defaults.crews["neon"].assignment.model,
        "gemini-4-neon-high"
    );
    assert_eq!(
        defaults.crews["hydrogen"].assignment.model,
        "gemini-4-hydrogen-high"
    );
    assert_eq!(
        defaults.crews["carbon"].assignment.model,
        "gemini-4-carbon-high"
    );

    for (retired, config_body) in [
        ("argon", "[workflow]\ndefault_crew = \"argon\"\n"),
        (
            "gemini-flash",
            "[workflow]\ndefault_crew = \"gemini-flash\"\n",
        ),
        ("argon", "[workflow]\nhard_complexity_crews = [\"argon\"]\n"),
        (
            "gemini-flash",
            "[workflow]\nlow_complexity_crews = [\"gemini-flash\"]\n",
        ),
    ] {
        write_config(global.path(), config_body);
        let error = ResolvedConfig::load(
            &orbit_common::EnvSnapshot::capture(),
            &roots(global.path(), workspace.path()),
        )
        .expect_err("bare reference to retired built-in crew must fail")
        .to_string();
        assert!(
            error.contains(&format!("built-in crew '{retired}' was removed")),
            "{error}"
        );
        assert!(error.contains("neon"), "{error}");
        assert!(error.contains(&format!("[crews.{retired}]")), "{error}");
        assert!(crate::is_retired_builtin_crew_message(&error), "{error}");
    }

    write_config(
        global.path(),
        r#"
[workflow]
default_crew = "argon"
low_complexity_crews = ["gemini-flash"]
hard_complexity_crews = ["argon"]

[crews.argon]
provider = "antigravity"
model = "gemini-4-argon-high"

[crews.gemini-flash]
provider = "antigravity"
model = "gemini-3.8-flash-high"
"#,
    );
    let custom = ResolvedConfig::load(
        &orbit_common::EnvSnapshot::capture(),
        &roots(global.path(), workspace.path()),
    )
    .expect("explicit custom [crews.argon] and [crews.gemini-flash] still load");
    assert_eq!(custom.default_crew.as_deref(), Some("argon"));
    assert_eq!(custom.crews["argon"].assignment.provider, "antigravity");
    assert_eq!(
        custom.crews["argon"].assignment.model,
        "gemini-4-argon-high"
    );
    assert_eq!(
        custom.crews["gemini-flash"].assignment.model,
        "gemini-3.8-flash-high"
    );
}
