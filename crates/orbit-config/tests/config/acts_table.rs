//! The `[acts]` approval table (operator acts §5): its defaults, the check
//! across keys, and the file it may live in.

use orbit_config::{
    ConfigRoots, ConfigScope, ConfigStore, ConfigValueSourceKind, ResolvedConfig,
    load_effective_config,
};
use orbit_types::task::{ActApproval, CouncilRuns, MachineApproval};
use orbit_types::workflow::activity_job::ScriptNetwork;
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::tempdir;

const CREWS: &str = "[crews.sol]\nmodel = \"gpt-5.5\"\nprovider = \"codex\"\n\n\
                     [crews.opus]\nprovider = \"claude\"\nmodel = \"claude-opus-5-5\"\n\n";

const WORKSPACE_CREW: &str = "[crews.local]\nprovider = \"claude\"\nmodel = \"claude-opus-5-5\"\n";

fn load_global(text: &str) -> Result<ResolvedConfig, orbit_common::OrbitError> {
    let global = tempdir().expect("global tempdir");
    fs::write(global.path().join("config.toml"), text).expect("write global config");
    ResolvedConfig::load(
        &orbit_common::EnvSnapshot::capture(),
        &ConfigRoots::global_only(global.path()),
    )
}

#[test]
fn unset_table_leaves_every_act_to_the_operator() {
    let acts = load_global("").expect("empty config loads").snapshot.acts();
    assert_eq!(acts.machine_approval, MachineApproval::Off);
    assert_eq!(acts.orbit, ActApproval::Single);
    assert_eq!(acts.script, ActApproval::Single);
    assert_eq!(acts.free_form, ActApproval::All);
    assert!(acts.council.is_empty());
    assert_eq!(acts.council_runs, CouncilRuns::Sandbox);
    assert!(acts.council_ceiling.write_roots.is_empty());
    assert_eq!(acts.council_ceiling.network, ScriptNetwork::None);
    assert!(acts.council_ceiling.env_pass.is_empty());
    for kind in ["orbit", "script", "free_form"] {
        assert_eq!(acts.table_entry(kind), None, "{kind} is not read while off");
    }
}

#[test]
fn a_filled_table_is_read_only_while_machine_approval_is_shadow_or_on() {
    let table = "[acts]\norbit = \"quorum\"\nscript = \"all\"\nfree_form = \"single\"\n\
                 council = [\"sol\", \"opus\"]\ncouncil_runs = \"host\"\n\n\
                 [acts.council_ceiling]\nwrite_roots = [\"/srv/out\", \"/srv/out\"]\n\
                 network = \"https\"\nenv_pass = [\"GH_TOKEN\"]\n";
    let off = load_global(&format!("{CREWS}{table}"))
        .expect("a filled table with machine approval off loads")
        .snapshot
        .acts();
    assert_eq!(off.council, ["sol", "opus"]);
    assert_eq!(off.council_runs, CouncilRuns::Host);
    assert_eq!(off.council_ceiling.write_roots, [PathBuf::from("/srv/out")]);
    assert_eq!(off.council_ceiling.network, ScriptNetwork::Https);
    assert_eq!(off.council_ceiling.env_pass, ["GH_TOKEN"]);
    assert_eq!(off.table_entry("orbit"), None);

    for mode in ["shadow", "on"] {
        let acts = load_global(&format!(
            "{CREWS}{}",
            table.replace(
                "[acts]\n",
                &format!("[acts]\nmachine_approval = \"{mode}\"\n")
            )
        ))
        .unwrap_or_else(|error| panic!("{mode} with a council loads: {error}"))
        .snapshot
        .acts();
        assert_eq!(acts.table_entry("orbit"), Some(ActApproval::Quorum));
        assert_eq!(acts.table_entry("script"), Some(ActApproval::All));
        assert_eq!(acts.table_entry("free_form"), Some(ActApproval::Single));
    }
}

#[test]
fn machine_approval_without_a_council_fails_the_load() {
    for mode in ["shadow", "on"] {
        for council in ["", "council = []\n"] {
            let error = load_global(&format!("[acts]\nmachine_approval = \"{mode}\"\n{council}"))
                .expect_err("machine approval with nobody to approve must fail")
                .to_string();
            assert!(
                error.contains("acts.machine_approval") && error.contains("acts.council is empty"),
                "{mode}: {error}"
            );
        }
    }
}

#[test]
fn table_values_outside_their_vocabulary_fail_the_load() {
    for (entry, named) in [
        ("machine_approval = \"maybe\"", "acts.machine_approval"),
        ("orbit = \"operator\"", "acts.orbit"),
        ("script = \"none\"", "acts.script"),
        ("free_form = \"most\"", "acts.free_form"),
        ("council_runs = \"anywhere\"", "acts.council_runs"),
        ("council = [\"nobody\"]", "acts.council"),
        ("council = [\"sol\", \"sol\"]", "acts.council"),
        ("council = [\" \"]", "acts.council"),
    ] {
        let error = load_global(&format!("{CREWS}[acts]\n{entry}\n"))
            .expect_err(entry)
            .to_string();
        assert!(error.contains(named), "{entry}: {error}");
    }
    for (entry, named) in [
        (
            "write_roots = [\"relative/out\"]",
            "acts.council_ceiling.write_roots",
        ),
        (
            "write_roots = [\"/srv/../etc\"]",
            "acts.council_ceiling.write_roots",
        ),
        ("network = \"lan\"", "acts.council_ceiling.network"),
        (
            "env_pass = [\"ORBIT_OPERATOR\"]",
            "acts.council_ceiling.env_pass",
        ),
    ] {
        let error = load_global(&format!("[acts.council_ceiling]\n{entry}\n"))
            .expect_err(entry)
            .to_string();
        assert!(error.contains(named), "{entry}: {error}");
    }
}

#[test]
fn an_acts_table_in_a_workspace_file_fails_the_load() {
    let global = tempdir().expect("global tempdir");
    let workspace = tempdir().expect("workspace tempdir");
    fs::write(
        global.path().join("config.toml"),
        format!("{CREWS}[acts]\nmachine_approval = \"on\"\ncouncil = [\"sol\"]\n"),
    )
    .expect("write global config");
    let roots = ConfigRoots::new(global.path(), workspace.path());
    let workspace_file: &Path = &workspace.path().join("config.toml");
    for section in [
        "[acts]\nmachine_approval = \"off\"\n",
        "[acts]\ncouncil = [\"sol\"]\n",
        "[acts.council_ceiling]\nnetwork = \"any\"\n",
        "[[acts.allow]]\nline = \"make install\"\ncwd = \"/srv/checkouts/orbit\"\n",
    ] {
        fs::write(workspace_file, section).expect("write workspace config");
        let error = ResolvedConfig::load(&orbit_common::EnvSnapshot::capture(), &roots)
            .expect_err(section)
            .to_string();
        assert!(
            error.contains("[acts] is not a workspace setting"),
            "{section}: {error}"
        );
    }
}

fn write_layers(global: &str, workspace: &str) -> (tempfile::TempDir, tempfile::TempDir) {
    let global_dir = tempdir().expect("global tempdir");
    let workspace_dir = tempdir().expect("workspace tempdir");
    fs::write(global_dir.path().join("config.toml"), global).expect("write global config");
    fs::write(workspace_dir.path().join("config.toml"), workspace).expect("write workspace config");
    (global_dir, workspace_dir)
}

#[test]
fn a_council_crew_only_the_workspace_defines_fails_the_layered_and_host_loads() {
    let (global, workspace) = write_layers(
        &format!("{CREWS}[acts]\ncouncil = [\"local\"]\n"),
        WORKSPACE_CREW,
    );
    let env = orbit_common::EnvSnapshot::capture();
    let layered = ResolvedConfig::load(&env, &ConfigRoots::new(global.path(), workspace.path()))
        .expect_err("a workspace-only crew cannot seat the council")
        .to_string();
    let host = ResolvedConfig::load(&env, &ConfigRoots::global_only(global.path()))
        .expect_err("the host's global-only load refuses the same council")
        .to_string();
    for error in [&layered, &host] {
        assert!(
            error.contains("acts.council") && error.contains("'local'"),
            "{error}"
        );
    }
}

#[test]
fn a_council_resolves_against_the_global_crew_a_workspace_overlays() {
    // `fast` takes `xhigh` on grok-4.7 but not on the workspace's grok-4.5.
    let (global, workspace) = write_layers(
        "[workflow]\ndefault_crew = \"sol\"\n\n[crews.fast]\nprovider = \"grok\"\nmodel = \"grok-4.7\"\n\n\
         [crews.sol]\nmodel = \"gpt-5.5\"\nprovider = \"codex\"\n\n\
         [acts]\ncouncil = [\"fast@xhigh\", \"sol\"]\n",
        "[crews.fast]\nmodel = \"grok-4.5\"\n",
    );
    let env = orbit_common::EnvSnapshot::capture();
    let layered = ResolvedConfig::load(&env, &ConfigRoots::new(global.path(), workspace.path()))
        .expect("the council follows the global crew, not the overlay");
    assert_eq!(layered.snapshot.acts().council, ["fast@xhigh", "sol"]);
    let host = ResolvedConfig::load(&env, &ConfigRoots::global_only(global.path()))
        .expect("the host load admits the same council");
    assert_eq!(
        host.snapshot.acts().council,
        layered.snapshot.acts().council
    );
}

#[test]
fn a_council_refuses_multiple_efforts_of_the_same_global_crew() {
    let env = orbit_common::EnvSnapshot::capture();
    for council in [
        "council = [\"fast\", \"fast@xhigh\"]\n",
        "council = [\"fast@high\", \"fast@xhigh\"]\n",
    ] {
        let (global, workspace) = write_layers(
            &format!(
                "{CREWS}[crews.fast]\nprovider = \"grok\"\nmodel = \"grok-4.7\"\n\n\
                 [acts]\n{council}"
            ),
            WORKSPACE_CREW,
        );
        let roots = ConfigRoots::new(global.path(), workspace.path());
        let layered = ResolvedConfig::load(&env, &roots)
            .expect_err("a layered council cannot seat multiple efforts of one crew")
            .to_string();
        let global_only = ResolvedConfig::load(&env, &ConfigRoots::global_only(global.path()))
            .expect_err("a global-only council cannot seat multiple efforts of one crew")
            .to_string();

        for error in [&layered, &global_only] {
            assert!(
                error.contains("acts.council") && error.contains("crew 'fast'"),
                "{error}"
            );
        }
    }
}

#[test]
fn unrelated_crew_layering_succeeds_when_acts_council_is_set() {
    let env = orbit_common::EnvSnapshot::capture();
    for (global_patch, workspace_patch) in [
        (
            "[crews.patch]\nprovider = \"grok\"\n",
            "[crews.patch]\nmodel = \"grok-4.7\"\n",
        ),
        (
            "[crews.patch]\nmodel = \"grok-4.7\"\n",
            "[crews.patch]\nprovider = \"grok\"\n",
        ),
    ] {
        let (global, workspace) = write_layers(
            &format!(
                "[workflow]\ndefault_crew = \"sol\"\n\n\
                 [crews.sol]\nmodel = \"gpt-5.5\"\nprovider = \"codex\"\n\n\
                 [crews.fast]\nprovider = \"grok\"\nmodel = \"grok-4.7\"\n\n\
                 {global_patch}\n\
                 [acts]\ncouncil = [\"fast@xhigh\"]\n"
            ),
            workspace_patch,
        );
        let layered =
            ResolvedConfig::load(&env, &ConfigRoots::new(global.path(), workspace.path()))
                .expect("layered load admits unrelated crew split across global and workspace");
        assert_eq!(layered.snapshot.acts().council, ["fast@xhigh"]);
        let patch = layered
            .crews
            .get("patch")
            .expect("layered patch crew is admitted");
        assert_eq!(patch.assignment.provider, "grok");
        assert_eq!(patch.assignment.model, "grok-4.7");

        let store = ConfigStore::open(
            &env,
            ConfigScope::Workspace,
            workspace.path().join("config.toml"),
        )
        .expect("open workspace store");
        store
            .validate_workspace_with_global(global.path())
            .expect("staged workspace validation admits split crew with council set");

        let host_error = ResolvedConfig::load(&env, &ConfigRoots::global_only(global.path()))
            .expect_err("host-only load still diagnoses incomplete standalone global crew")
            .to_string();
        assert!(host_error.contains("[crews.patch]."), "{host_error}");
    }
}

#[test]
fn council_preflight_layers_overwritten_unrelated_invalid_fields() {
    let env = orbit_common::EnvSnapshot::capture();
    for (global_fields, workspace_fields, invalid_field) in [
        ("model = 7\n", "model = \"grok-4.7\"\n", "model"),
        (
            "model = \"grok-4.7\"\nkind = \"legacy\"\n",
            "kind = \"agent\"\n",
            "kind",
        ),
    ] {
        let (global, workspace) = write_layers(
            &format!(
                "[workflow]\ndefault_crew = \"sol\"\n\n\
                 [crews.sol]\nprovider = \"codex\"\nmodel = \"gpt-5.5\"\n\n\
                 [crews.fast]\nprovider = \"grok\"\nmodel = \"grok-4.7\"\n\n\
                 [crews.patch]\nprovider = \"grok\"\n{global_fields}\n\
                 [acts]\ncouncil = [\"fast@xhigh\"]\n"
            ),
            &format!("[crews.patch]\n{workspace_fields}"),
        );
        let layered =
            ResolvedConfig::load(&env, &ConfigRoots::new(global.path(), workspace.path()))
                .expect("workspace overrides invalid unrelated global field");
        assert_eq!(layered.crews["patch"].assignment.model, "grok-4.7");
        assert_eq!(layered.snapshot.acts().council, ["fast@xhigh"]);
        ConfigStore::open(
            &env,
            ConfigScope::Workspace,
            workspace.path().join("config.toml"),
        )
        .expect("open workspace store")
        .validate_workspace_with_global(global.path())
        .expect("staged workspace overrides invalid unrelated global field");
        let error = ResolvedConfig::load(&env, &ConfigRoots::global_only(global.path()))
            .expect_err("standalone global config remains invalid")
            .to_string();
        assert!(error.contains(invalid_field), "{error}");
    }
}

#[test]
fn council_preflight_rejects_invalid_selected_global_fields_despite_workspace_overrides() {
    let env = orbit_common::EnvSnapshot::capture();
    for (global_fields, workspace_fields, invalid_field) in [
        ("model = 7\n", "model = \"grok-4.7\"\n", "model"),
        (
            "model = \"grok-4.7\"\nkind = \"legacy\"\n",
            "kind = \"agent\"\n",
            "kind",
        ),
    ] {
        let (global, workspace) = write_layers(
            &format!(
                "[workflow]\ndefault_crew = \"fast\"\n\n\
                 [crews.fast]\nprovider = \"grok\"\n{global_fields}\n\
                 [acts]\ncouncil = [\"fast\"]\n"
            ),
            &format!("[crews.fast]\n{workspace_fields}"),
        );
        let error = ResolvedConfig::load(&env, &ConfigRoots::new(global.path(), workspace.path()))
            .expect_err("invalid global council member must be refused")
            .to_string();
        assert!(error.contains(invalid_field), "{error}");
        let error = ConfigStore::open(
            &env,
            ConfigScope::Workspace,
            workspace.path().join("config.toml"),
        )
        .expect("open workspace store")
        .validate_workspace_with_global(global.path())
        .expect_err("staged validation must refuse invalid global council member")
        .to_string();
        assert!(error.contains(invalid_field), "{error}");
    }
}

#[test]
fn council_ignores_workspace_completion_and_uses_global_definition_with_partial_unrelated_crews() {
    let env = orbit_common::EnvSnapshot::capture();

    // Workspace-only council member is still rejected when an unrelated crew layers.
    let (global, workspace) = write_layers(
        "[workflow]\ndefault_crew = \"sol\"\n\n\
         [crews.sol]\nmodel = \"gpt-5.5\"\nprovider = \"codex\"\n\n\
         [crews.patch]\nprovider = \"grok\"\n\n\
         [acts]\ncouncil = [\"local\"]\n",
        &format!("[crews.patch]\nmodel = \"grok-4.7\"\n\n{WORKSPACE_CREW}"),
    );
    let workspace_only_err =
        ResolvedConfig::load(&env, &ConfigRoots::new(global.path(), workspace.path()))
            .expect_err("workspace-only crew cannot seat council")
            .to_string();
    assert!(
        workspace_only_err.contains("acts.council") && workspace_only_err.contains("'local'"),
        "{workspace_only_err}"
    );

    // A council member incomplete in global is still refused even if the workspace completes it.
    let (global, workspace) = write_layers(
        "[workflow]\ndefault_crew = \"sol\"\n\n\
         [crews.sol]\nmodel = \"gpt-5.5\"\nprovider = \"codex\"\n\n\
         [crews.patch]\nprovider = \"grok\"\n\n\
         [acts]\ncouncil = [\"patch\"]\n",
        "[crews.patch]\nmodel = \"grok-4.7\"\n",
    );
    let incomplete_council_err =
        ResolvedConfig::load(&env, &ConfigRoots::new(global.path(), workspace.path()))
            .expect_err("council member incomplete in global must not rely on workspace field")
            .to_string();
    assert!(
        incomplete_council_err.contains("[crews.patch].model must not be empty"),
        "{incomplete_council_err}"
    );

    // Council still validates against global definition (grok-4.5 rejects xhigh)
    // even when workspace overlays it to grok-4.7 and completes an unrelated crew.
    let (global, workspace) = write_layers(
        "[workflow]\ndefault_crew = \"sol\"\n\n\
         [crews.sol]\nmodel = \"gpt-5.5\"\nprovider = \"codex\"\n\n\
         [crews.fast]\nprovider = \"grok\"\nmodel = \"grok-4.5\"\n\n\
         [crews.patch]\nprovider = \"grok\"\n\n\
         [acts]\ncouncil = [\"fast@xhigh\"]\n",
        "[crews.fast]\nmodel = \"grok-4.7\"\n\n[crews.patch]\nmodel = \"grok-4.7\"\n",
    );
    let global_def_err =
        ResolvedConfig::load(&env, &ConfigRoots::new(global.path(), workspace.path()))
            .expect_err("council uses global fast (grok-4.5), not workspace overlay (grok-4.7)")
            .to_string();
    assert!(
        global_def_err.contains("acts.council") && global_def_err.contains("fast@xhigh"),
        "{global_def_err}"
    );
}

#[test]
fn human_only_global_crews_keep_builtin_council_while_partial_agent_crew_blocks_builtin_council() {
    let env = orbit_common::EnvSnapshot::capture();

    // Global defines only a human crew, so built-in agent crews remain available to the council.
    let (global, workspace) = write_layers(
        "[crews.dk]\nkind = \"human\"\n\n[acts]\ncouncil = [\"sol\"]\n",
        &format!("[workflow]\ndefault_crew = \"local\"\n\n{WORKSPACE_CREW}"),
    );
    let layered = ResolvedConfig::load(&env, &ConfigRoots::new(global.path(), workspace.path()))
        .expect("human-only global crews retain built-in council crews");
    assert_eq!(layered.snapshot.acts().council, ["sol"]);

    // Adding an agent crew table in global replaces built-in defaults on host even if partial.
    let (global, workspace) = write_layers(
        "[crews.dk]\nkind = \"human\"\n\n[crews.patch]\nprovider = \"grok\"\n\n\
         [acts]\ncouncil = [\"sol\"]\n",
        "[workflow]\ndefault_crew = \"patch\"\n\n[crews.patch]\nmodel = \"grok-4.7\"\n",
    );
    let err = ResolvedConfig::load(&env, &ConfigRoots::new(global.path(), workspace.path()))
        .expect_err("global agent crew disables built-in crews for acts.council")
        .to_string();
    assert!(
        err.contains("acts.council") && err.contains("'sol'"),
        "{err}"
    );
}

#[test]
fn effective_provenance_preserves_council_global_crews() {
    let (global, workspace) = write_layers(
        "[workflow]\ndefault_crew = \"sol\"\nbase_branch = \"main\"\n\n\
         [crews.fast]\nprovider = \"grok\"\nmodel = \"grok-4.7\"\n\n\
         [crews.sol]\nmodel = \"gpt-5.5\"\nprovider = \"codex\"\n\n\
         [acts]\ncouncil = [\"fast@xhigh\"]\n",
        "[workflow]\nbase_branch = \"topic\"\n\n[crews.fast]\nmodel = \"grok-4.5\"\n",
    );
    let env = orbit_common::EnvSnapshot::capture();
    let roots = ConfigRoots::new(global.path(), workspace.path());
    let effective = load_effective_config(&env, &roots).expect("effective config loads");
    let branch = effective
        .values()
        .iter()
        .find(|entry| entry.key == "workflow.base_branch")
        .expect("workflow.base_branch row");
    assert_eq!(branch.source.kind(), ConfigValueSourceKind::Workspace);
    assert_eq!(branch.global_value, Some(json!("main")));
    let fallback = branch.fallback.as_ref().expect("global fallback");
    assert_eq!(fallback.layer, ConfigValueSourceKind::Global);
    assert_eq!(fallback.value, json!("main"));
}

/// The layered and host-only refusals for one council, as `(layered, host)`.
fn council_refusals(global: &str, workspace: &str) -> (String, String) {
    let (global, workspace) = write_layers(global, workspace);
    let env = orbit_common::EnvSnapshot::capture();
    let layered = ResolvedConfig::load(&env, &ConfigRoots::new(global.path(), workspace.path()))
        .expect_err("the layered load refuses the council")
        .to_string();
    let host = ResolvedConfig::load(&env, &ConfigRoots::global_only(global.path()))
        .expect_err("the host load refuses the council")
        .to_string();
    (layered, host)
}

#[test]
fn a_council_refusal_ignores_a_same_named_workspace_human_crew() {
    // The council resolves against the global crews alone, so a workspace
    // human crew named `local` neither explains nor changes the refusal.
    let (layered, host) = council_refusals(
        &format!("{CREWS}[acts]\ncouncil = [\"local\"]\n"),
        "[crews.local]\nkind = \"human\"\n",
    );
    assert_eq!(layered, host);
    assert!(
        host.contains("acts.council: crew 'local' is not defined in [crews.*]")
            && host.contains("acts.council reads the global config's crews"),
        "{host}"
    );
}

#[test]
fn a_council_refusal_names_a_global_human_crew_a_workspace_agent_overlays() {
    // The global human crew is what the council names, whatever the workspace
    // declares under the same name, and the refusal keeps the global scope.
    let (layered, host) = council_refusals(
        &format!("{CREWS}[crews.local]\nkind = \"human\"\n\n[acts]\ncouncil = [\"local\"]\n"),
        "[crews.local]\nkind = \"agent\"\nprovider = \"claude\"\nmodel = \"claude-opus-5-5\"\n",
    );
    assert_eq!(layered, host);
    assert!(
        host.contains("acts.council names crew 'local', which is a human crew")
            && host.contains("acts.council reads the global config's crews"),
        "{host}"
    );
}

#[test]
fn a_workspace_default_crew_naming_a_human_crew_keeps_the_workspace_diagnosis() {
    // Workspace dispatch settings take their human crews from the effective
    // workspace, so their refusal carries no global-scope note.
    let (global, workspace) = write_layers(
        &format!("{CREWS}[acts]\ncouncil = [\"sol\"]\n"),
        "[workflow]\ndefault_crew = \"dk\"\n\n[crews.dk]\nkind = \"human\"\n",
    );
    let error = ResolvedConfig::load(
        &orbit_common::EnvSnapshot::capture(),
        &ConfigRoots::new(global.path(), workspace.path()),
    )
    .expect_err("a workspace default crew cannot be a human crew")
    .to_string();
    assert!(
        error.contains("configuration names crew 'dk', which is a human crew")
            && !error.contains("global config"),
        "{error}"
    );
}

#[test]
fn a_global_human_crew_named_for_a_builtin_crew_is_refused_with_workspace_agent_crews() {
    let env = orbit_common::EnvSnapshot::capture();
    let local = format!("[workflow]\ndefault_crew = \"local\"\n\n{WORKSPACE_CREW}");
    let overlay = "[workflow]\ndefault_crew = \"sol\"\n\n[crews.sol]\nkind = \"agent\"\n\
                   provider = \"claude\"\nmodel = \"claude-opus-5-5\"\n";
    for (human_crew, extra_acts, workspace) in [
        ("sol", "", local.as_str()),
        ("opus", "", local.as_str()),
        ("sol", "", overlay),
        ("sol", "machine_approval = \"on\"\n", local.as_str()),
    ] {
        let (global, workspace) = write_layers(
            &format!(
                "[crews.{human_crew}]\nkind = \"human\"\n\n[acts]\ncouncil = [\"{human_crew}\"]\n{extra_acts}"
            ),
            workspace,
        );
        let host = ResolvedConfig::load(&env, &ConfigRoots::global_only(global.path()))
            .expect_err("the host load refuses the colliding human crew")
            .to_string();
        assert!(host.contains("is also a built-in agent crew"), "{host}");
        let layered =
            ResolvedConfig::load(&env, &ConfigRoots::new(global.path(), workspace.path()))
                .expect_err("the layered load refuses what the host load refuses")
                .to_string();
        assert_eq!(layered, host);
        let staged = ConfigStore::open(
            &env,
            ConfigScope::Workspace,
            workspace.path().join("config.toml"),
        )
        .expect("open workspace store")
        .validate_workspace_with_global(global.path())
        .expect_err("staged validation refuses what the host load refuses")
        .to_string();
        assert_eq!(staged, host);
    }
}

#[test]
fn a_non_colliding_global_human_crew_keeps_builtin_council_crews_in_staged_validation() {
    let env = orbit_common::EnvSnapshot::capture();
    let (global, workspace) = write_layers(
        "[crews.dk]\nkind = \"human\"\n\n[acts]\ncouncil = [\"sol\"]\n",
        &format!("[workflow]\ndefault_crew = \"local\"\n\n{WORKSPACE_CREW}"),
    );
    ConfigStore::open(
        &env,
        ConfigScope::Workspace,
        workspace.path().join("config.toml"),
    )
    .expect("open workspace store")
    .validate_workspace_with_global(global.path())
    .expect("a human crew sharing no built-in name keeps the built-in council crews");
}
