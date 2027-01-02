//! `orbit plugin test <dir>` (§5): the goldens a plugin ships never reach
//! the host secret store or an unconsented write root.

use orbit_common::OrbitError;
use orbit_core::app::plugin::{
    PluginAddOptions, PluginTestOptions, PluginTestReport, install_plugin, test_plugin_dir,
};
use orbit_core::runtime::Run;
use orbit_types::plugin::PLUGIN_DIR_NAME;
use std::path::{Path, PathBuf};

use super::plugin_fixture::PluginFixture;
use crate::scenarios::Outcome;

/// The libtest test these scenario rows run inside. A nested Seatbelt lane
/// refuses the plugin backend's own sandbox, so all rows defer under this
/// one name: it is the filter a host replay runs to execute the rows
/// natively, and the test the reviewer's `host_sandbox_test` requirement
/// names [ORB-19501].
pub(crate) const SCENARIO_TABLE: &str =
    "a_config_templated_write_root_outside_scratch_needs_fs_consent_scenarios";

/// Expected rows shared by the deferral and claimed-host replay checks.
pub(crate) const SEATBELT_CONFORMANCE_ROWS: &[&str] = &[
    "a_config_templated_write_root_outside_scratch_needs_fs_consent",
    "goldens_supply_fixture_secrets_and_the_host_store_is_never_read",
    "a_workspace_exact_file_grant_passes_conformance_on_a_created_file",
    "overlapping_golden_patterns_keep_a_unique_case_selectable",
    "an_input_schema_refusal_matches_only_an_invalid_input_expectation",
];

/// Skip a row the lane's Seatbelt sandbox cannot run, printing only the
/// sanctioned deferral notice and recording no pass. Without this the row
/// reaches the backend spawn, fails with a typed
/// `validation_route_unavailable` refusal the reviewer records as a plain
/// failure, and no host replay runs.
fn nested_seatbelt_skip() -> Option<Outcome> {
    // The outer regression tests spawn this table's child with the variable
    // set to reproduce a nested-Seatbelt lane. Only this test harness reads
    // it, installing orbit-exec's test-only refusal explicitly; the shipped
    // binary has no reader, so the variable cannot reroute a production
    // `orbit plugin test` run [ORB-19525].
    if std::env::var("ORBIT_TEST_FORCE_SEATBELT_REFUSAL").as_deref() == Ok("1") {
        orbit_exec::force_seatbelt_refusal_for_test();
    }
    if orbit_exec::macos_sandbox_test_guard(&orbit_common::Env::capture(), SCENARIO_TABLE) {
        None
    } else {
        Some(Outcome::Unavailable(
            "nested Seatbelt refused the plugin backend's sandbox; deferred to a host replay"
                .into(),
        ))
    }
}

/// A plugin whose one tool answers deterministically, with a golden file
/// that either matches it or deliberately does not.
fn write_tested_plugin(
    fixture: &PluginFixture,
    namespace: &str,
    expected_subject: &str,
) -> PathBuf {
    let root = fixture.sources.join(namespace).join(PLUGIN_DIR_NAME);
    std::fs::create_dir_all(root.join("bin")).expect("create plugin bin dir");
    std::fs::create_dir_all(root.join("tests/conformance")).expect("create conformance dir");
    let backend = root.join("bin/backend.sh");
    std::fs::write(
        &backend,
        "#!/bin/sh\ncat > /dev/null\nprintf '{\"ok\":true,\"output\":{\"subject\":\"world\"}}\\n'\n",
    )
    .expect("write backend");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&backend, std::fs::Permissions::from_mode(0o755))
            .expect("chmod backend");
    }
    std::fs::write(
        root.join("plugin.yaml"),
        format!(
            "schemaVersion: 2\nkind: Plugin\nmetadata:\n  name: {namespace}\n  version: 1.0.0\n  \
             description: Conformance fixture.\nspec:\n  backend:\n    type: exec\n    command: \
             bin/backend.sh\n  tools:\n    - name: greet\n      description: Greet.\n      \
             execution_kind: read_only\n      mcp_scope: workspace\n  tests: \
             [tests/conformance/*.yaml]\n"
        ),
    )
    .expect("write manifest");
    std::fs::write(
        root.join("tests/conformance/greet.yaml"),
        format!(
            "schemaVersion: 1\nkind: PluginTest\ntests:\n  - name: greet_answers\n    tool: \
             greet\n    input: {{}}\n    expect:\n      output:\n        subject: \
             {expected_subject}\n"
        ),
    )
    .expect("write golden");
    root
}

fn run(runtime: &Run, root: &Path) -> Result<PluginTestReport, OrbitError> {
    test_plugin_dir(runtime.stored(), root, &PluginTestOptions::default())
}

fn run_with(
    runtime: &Run,
    root: &Path,
    options: PluginTestOptions,
) -> Result<PluginTestReport, OrbitError> {
    test_plugin_dir(runtime.stored(), root, &options)
}

/// Insert backend lines and a `permissions` block into a fixture manifest.
fn patch_manifest(root: &Path, backend_extra: &str, permissions: &str) {
    let path = root.join("plugin.yaml");
    let text = std::fs::read_to_string(&path).expect("read manifest");
    let patched = text.replacen(
        "    command: bin/backend.sh\n",
        &format!("    command: bin/backend.sh\n{backend_extra}{permissions}"),
        1,
    );
    assert_ne!(patched, text, "the fixture manifest shape changed");
    std::fs::write(&path, patched).expect("write manifest");
}

fn assert_refusal_prints_requested_set(error: &OrbitError, expected: &[&str]) {
    let message = error.to_string();
    assert!(
        message.contains("Requested grants:"),
        "the refusal prints the requested set: {message}"
    );
    for needle in expected {
        assert!(
            message.contains(needle),
            "the refusal should mention {needle}: {message}"
        );
    }
}

/// A backend that overwrites `<dir>/sentinel` and fails its case when the
/// sandbox does not let it.
#[cfg(unix)]
fn write_sentinel_backend(root: &Path, dir: &Path) {
    std::fs::write(
        root.join("bin/backend.sh"),
        format!(
            r#"#!/bin/sh
cat > /dev/null
echo overwritten > "{}/sentinel" 2>/dev/null || {{ printf '{{"ok":false,"error":{{"code":"unwritable","message":"sentinel"}}}}\n'; exit 0; }}
printf '{{"ok":true,"output":{{"subject":"world"}}}}\n'
"#,
            dir.display()
        ),
    )
    .expect("write sentinel backend");
}

/// An existing host directory holding a `sentinel` file the plugin must not
/// reach without consent.
#[cfg(unix)]
fn external_dir_with_sentinel(fixture: &PluginFixture, name: &str) -> PathBuf {
    let dir = fixture.sources.join(name);
    std::fs::create_dir_all(&dir).expect("create external directory");
    std::fs::write(dir.join("sentinel"), "original").expect("write sentinel");
    dir
}

#[cfg(unix)]
fn sentinel(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("sentinel")).expect("read sentinel")
}

#[cfg(unix)]
fn a_config_templated_write_root_outside_scratch_needs_fs_consent() -> Outcome {
    if let Some(skipped) = nested_seatbelt_skip() {
        return skipped;
    }
    if !super::plugin_fixture::enter_isolated_child(
        module_path!(),
        "a_config_templated_write_root_outside_scratch_needs_fs_consent",
    ) {
        return Outcome::Passed;
    }
    let fixture = PluginFixture::new();
    let root = write_tested_plugin(&fixture, "configured", "world");
    let external = external_dir_with_sentinel(&fixture, "configured-output");
    write_sentinel_backend(&root, &external);
    patch_manifest(
        &root,
        "",
        &format!(
            "  config:\n    defaults: {{ output: \"{}\" }}\n  permissions:\n    fs:\n      \
             write: [\"{{{{config.output}}}}\"]\n",
            external.display()
        ),
    );

    let error = run(&fixture.runtime, &root)
        .expect_err("a template rendering to a host directory is not scratch-contained");
    assert_refusal_prints_requested_set(&error, &["{{config.output}}", "--grant fs"]);
    assert!(
        error.to_string().contains(&external.display().to_string()),
        "the refusal names where the root resolved: {error}"
    );
    assert_eq!(
        sentinel(&external),
        "original",
        "the refusal comes before the backend runs"
    );

    let report = run_with(
        &fixture.runtime,
        &root,
        PluginTestOptions {
            grants: vec!["fs".to_string()],
            ..PluginTestOptions::default()
        },
    )
    .expect("`--grant fs` consents to the resolved external root");
    assert!(report.passed(), "{:?}", report.results);
    assert_eq!(
        sentinel(&external),
        "overwritten\n",
        "the consented root is opened"
    );
    Outcome::Passed
}

/// An exact-file grant on a workspace root file such as `AGENTS.md` is
/// certified: the conformance workspace starts empty and an exact-file grant
/// admits only an existing file, so the run creates it, and the backend
/// rewrites it under the sandbox.
#[cfg(unix)]
fn a_workspace_exact_file_grant_passes_conformance_on_a_created_file() -> Outcome {
    if let Some(skipped) = nested_seatbelt_skip() {
        return skipped;
    }
    if !super::plugin_fixture::enter_isolated_child(
        module_path!(),
        "a_workspace_exact_file_grant_passes_conformance_on_a_created_file",
    ) {
        return Outcome::Passed;
    }
    let fixture = PluginFixture::new();
    let root = write_tested_plugin(&fixture, "agentsfile", "world");
    std::fs::write(
        root.join("bin/backend.sh"),
        r#"#!/bin/sh
cat > /dev/null
printf managed > AGENTS.md 2>/dev/null || { printf '{"ok":false,"error":{"code":"unwritable","message":"AGENTS.md"}}\n'; exit 0; }
printf '{"ok":true,"output":{"subject":"%s"}}\n' "$(cat AGENTS.md)"
"#,
    )
    .expect("write AGENTS.md backend");
    std::fs::write(
        root.join("tests/conformance/greet.yaml"),
        "schemaVersion: 1\nkind: PluginTest\ntests:\n  - name: rewrites_agents_md\n    tool: \
         greet\n    input: {}\n    expect:\n      output:\n        subject: managed\n",
    )
    .expect("write golden");
    patch_manifest(
        &root,
        "",
        "  permissions:\n    fs:\n      write_files: [\"{{workspace}}/AGENTS.md\"]\n",
    );

    let report = run(&fixture.runtime, &root)
        .expect("a `{{workspace}}` exact file needs no external-write consent");
    assert!(
        report.passed(),
        "the run creates the granted file and the backend rewrites it: {:?}",
        report.results
    );
    Outcome::Passed
}

/// A plugin declaring `api_token`, whose backend reports which of two known
/// values its request carried — the golden's fixture (at version `fixture`)
/// or the host's stored one — without echoing either.
fn write_secret_plugin(fixture: &PluginFixture, namespace: &str, golden: &str) -> PathBuf {
    let root = fixture.sources.join(namespace).join(PLUGIN_DIR_NAME);
    std::fs::create_dir_all(root.join("bin")).expect("create plugin bin dir");
    std::fs::create_dir_all(root.join("tests/conformance")).expect("create conformance dir");
    let backend = root.join("bin/backend.sh");
    std::fs::write(
        &backend,
        "#!/bin/sh\ninput=$(cat)\nfixture=false\nhost=false\ncase \"$input\" in \
         *'\"api_token\":{\"value\":\"fixture-token-5a\",\"version\":\"fixture\"}'*) \
         fixture=true;; esac\ncase \"$input\" in *host-token-9f*) host=true;; esac\n\
         printf '{\"ok\":true,\"output\":{\"fixture\":%s,\"host\":%s}}\\n' \"$fixture\" \"$host\"\n",
    )
    .expect("write backend");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&backend, std::fs::Permissions::from_mode(0o755))
            .expect("chmod backend");
    }
    std::fs::write(
        root.join("plugin.yaml"),
        format!(
            "schemaVersion: 2\nkind: Plugin\nmetadata:\n  name: {namespace}\n  version: 1.0.0\n  \
             description: Secret conformance fixture.\nspec:\n  backend:\n    type: exec\n    \
             command: bin/backend.sh\n  tools:\n    - name: probe\n      description: Probe.\n      \
             execution_kind: read_only\n      mcp_scope: workspace\n  secrets:\n    - name: \
             api_token\n  tests: [tests/conformance/*.yaml]\n"
        ),
    )
    .expect("write manifest");
    std::fs::write(root.join("tests/conformance/probe.yaml"), golden).expect("write golden");
    root
}

/// Goldens supply fixture secrets through the test file, and a conformance
/// run delivers those — and never the host's stored value, even for the
/// installed plugin of the same name.
#[cfg(unix)]
fn goldens_supply_fixture_secrets_and_the_host_store_is_never_read() -> Outcome {
    if let Some(skipped) = nested_seatbelt_skip() {
        return skipped;
    }
    if !super::plugin_fixture::enter_isolated_child(
        module_path!(),
        "goldens_supply_fixture_secrets_and_the_host_store_is_never_read",
    ) {
        return Outcome::Passed;
    }
    let fixture = PluginFixture::new();
    let root = write_secret_plugin(
        &fixture,
        "conformsecret",
        "schemaVersion: 1\nkind: PluginTest\ntests:\n  - name: with_fixture\n    tool: probe\n    \
         secrets:\n      api_token: fixture-token-5a\n    expect:\n      output: { fixture: true, \
         host: false }\n  - name: without_fixture\n    tool: probe\n    expect:\n      output: { \
         fixture: false, host: false }\n",
    );
    install_plugin(
        fixture.runtime.host(),
        root.to_str().expect("utf8 source"),
        &PluginAddOptions::default(),
    )
    .expect("install the fixture plugin");
    orbit_core::runtime::plugin::secrets::PluginSecretStore::new(&fixture.global_root)
        .put(
            "conformsecret",
            "api_token",
            &orbit_core::runtime::plugin::secrets::PluginSecretValue::new(
                "host-token-9f".to_string(),
            )
            .expect("valid value"),
        )
        .expect("the host holds a real value for the installed plugin");

    let report = run(&fixture.reopen(), &root).expect("run the conformance suite");

    assert!(
        report.passed(),
        "the fixture reaches the case that supplies it, the next case gets none, and the host \
         value reaches neither: {:?}",
        report.results
    );
    Outcome::Passed
}

/// A fixture for a name the manifest does not declare could never be
/// delivered, so the suite refuses to load rather than certify a case that
/// did not test what it says.
#[test]
fn a_golden_supplying_an_undeclared_secret_is_refused() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "a_golden_supplying_an_undeclared_secret_is_refused",
    ) {
        return;
    }

    if !super::plugin_fixture::enter_isolated_child(
        module_path!(),
        "a_golden_supplying_an_undeclared_secret_is_refused",
    ) {
        return;
    }
    let fixture = PluginFixture::new();
    let root = write_secret_plugin(
        &fixture,
        "undeclaredsecret",
        "schemaVersion: 1\nkind: PluginTest\ntests:\n  - name: stray\n    tool: probe\n    \
         secrets:\n      other_token: x\n    expect:\n      output: {}\n",
    );

    let error = run(&fixture.runtime, &root).expect_err("an undeclared fixture name");
    assert!(
        error.to_string().contains("supplies secret 'other_token'")
            && error.to_string().contains("does not declare"),
        "{error}"
    );
}

/// Overlapping `spec.tests` patterns name one golden twice: the suite loads
/// it once, so its case stays selectable by `--case` rather than reading as
/// declared in two files.
#[cfg(unix)]
fn overlapping_golden_patterns_keep_a_unique_case_selectable() -> Outcome {
    if let Some(skipped) = nested_seatbelt_skip() {
        return skipped;
    }
    if !super::plugin_fixture::enter_isolated_child(
        module_path!(),
        "overlapping_golden_patterns_keep_a_unique_case_selectable",
    ) {
        return Outcome::Passed;
    }
    let fixture = PluginFixture::new();
    let root = write_tested_plugin(&fixture, "overlapping", "world");
    std::fs::write(
        root.join("tests/conformance/another.yaml"),
        "schemaVersion: 1\nkind: PluginTest\ntests:\n  - name: another_case\n    tool: \
         greet\n    input: {}\n    expect:\n      output:\n        subject: world\n",
    )
    .expect("write second golden");
    let manifest = root.join("plugin.yaml");
    let text = std::fs::read_to_string(&manifest).expect("read manifest");
    let patched = text.replace(
        "tests: [tests/conformance/*.yaml]",
        "tests: [tests/conformance/greet.yaml, tests/conformance/*.yaml]",
    );
    assert_ne!(patched, text, "the fixture manifest shape changed");
    std::fs::write(&manifest, patched).expect("write manifest");

    let report = run_with(
        &fixture.runtime,
        &root,
        PluginTestOptions {
            case: Some("greet_answers".to_string()),
            ..PluginTestOptions::default()
        },
    )
    .expect("a case unique on disk is selectable");
    assert_eq!(report.results.len(), 1, "{:?}", report.results);
    assert!(report.passed(), "{:?}", report.results);
    Outcome::Passed
}

/// The same case name in two different golden files is still ambiguous for
/// `--case`; refused before any backend runs.
#[test]
fn a_case_name_in_two_golden_files_is_refused_for_selection() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "a_case_name_in_two_golden_files_is_refused_for_selection",
    ) {
        return;
    }
    if !super::plugin_fixture::enter_isolated_child(
        module_path!(),
        "a_case_name_in_two_golden_files_is_refused_for_selection",
    ) {
        return;
    }
    let fixture = PluginFixture::new();
    let root = write_tested_plugin(&fixture, "duplicatecase", "world");
    std::fs::copy(
        root.join("tests/conformance/greet.yaml"),
        root.join("tests/conformance/greet-again.yaml"),
    )
    .expect("copy golden");

    let error = run_with(
        &fixture.runtime,
        &root,
        PluginTestOptions {
            case: Some("greet_answers".to_string()),
            ..PluginTestOptions::default()
        },
    )
    .expect_err("one name in two files is ambiguous");
    assert!(
        error.to_string().contains("in more than one file"),
        "{error}"
    );
}

/// A golden input that the declared `input_schema` refuses is refused before
/// the backend starts. That refusal satisfies only an `expect.error` of
/// `invalid_input` that is not retryable and names no detail. Every other
/// expectation fails and prints the refusal, and a backend failure is not an
/// input refusal, so it fails too. The backend answers any other input with
/// output, which fails an `expect.error` case: a pass on a refused input shows
/// the refusal came first.
#[cfg(unix)]
fn an_input_schema_refusal_matches_only_an_invalid_input_expectation() -> Outcome {
    if let Some(skipped) = nested_seatbelt_skip() {
        return skipped;
    }
    if !super::plugin_fixture::enter_isolated_child(
        module_path!(),
        "an_input_schema_refusal_matches_only_an_invalid_input_expectation",
    ) {
        return Outcome::Passed;
    }
    let fixture = PluginFixture::new();
    let root = write_tested_plugin(&fixture, "refusedinput", "world");
    let manifest = root.join("plugin.yaml");
    let text = std::fs::read_to_string(&manifest).expect("read manifest");
    let patched = text.replacen(
        "      mcp_scope: workspace\n",
        "      mcp_scope: workspace\n      input_schema: {type: object, properties: {subject: \
         {type: string}}, additionalProperties: false}\n",
        1,
    );
    assert_ne!(patched, text, "the fixture manifest shape changed");
    std::fs::write(&manifest, patched).expect("write manifest");
    std::fs::write(
        root.join("bin/backend.sh"),
        r#"#!/bin/sh
input=$(cat)
case "$input" in
  *'"subject":"boom"'*) exit 3 ;;
  *'"subject":"retry"'*) printf '{"ok":false,"error":{"code":"not_ready","message":"retry","retryable":true}}\n'; exit 0 ;;
esac
printf '{"ok":true,"output":{"subject":"world"}}\n'
"#,
    )
    .expect("write backend");
    std::fs::write(
        root.join("tests/conformance/greet.yaml"),
        r#"schemaVersion: 1
kind: PluginTest
tests:
  - name: unknown_key_is_refused
    tool: greet
    input: {subject: world, extra: 1}
    expect: {error: {code: invalid_input}}
  - name: wrong_type_is_refused
    tool: greet
    input: {subject: 3}
    expect: {error: {code: invalid_input, retryable: false}}
  - name: refusal_with_another_code_fails
    tool: greet
    input: {subject: 3}
    expect: {error: {code: not_found}}
  - name: refusal_with_retryable_fails
    tool: greet
    input: {subject: 3}
    expect: {error: {code: invalid_input, retryable: true}}
  - name: refusal_with_detail_fails
    tool: greet
    input: {subject: 3}
    expect: {error: {code: invalid_input, detail: {}}}
  - name: backend_exit_is_not_an_input_refusal
    tool: greet
    input: {subject: boom}
    expect: {error: {code: invalid_input}}
  - name: backend_error_is_matched_on_code
    tool: greet
    input: {subject: retry}
    expect: {error: {code: not_ready, retryable: true}}
"#,
    )
    .expect("write golden");

    let report = run(&fixture.runtime, &root).expect("run the conformance suite");
    let case = |name: &str| {
        report
            .results
            .iter()
            .find(|result| result.name == name)
            .unwrap_or_else(|| panic!("no case named {name}: {:?}", report.results))
    };
    for name in [
        "unknown_key_is_refused",
        "wrong_type_is_refused",
        "backend_error_is_matched_on_code",
    ] {
        let result = case(name);
        assert!(result.passed, "{name} must pass: {}", result.detail);
    }
    for name in [
        "refusal_with_another_code_fails",
        "refusal_with_retryable_fails",
        "refusal_with_detail_fails",
    ] {
        let result = case(name);
        assert!(!result.passed, "{name} must fail: {}", result.detail);
        assert!(
            result.detail.contains("input_schema"),
            "{name} prints the refusal: {}",
            result.detail
        );
    }
    let result = case("backend_exit_is_not_an_input_refusal");
    assert!(
        !result.passed && result.detail.contains("exited with 3"),
        "a backend failure is not an input refusal: {}",
        result.detail
    );
    Outcome::Passed
}

// Related boundary scenarios share the isolated table fixture.
#[cfg(unix)]
crate::scenario_table!(
    a_config_templated_write_root_outside_scratch_needs_fs_consent_scenarios,
    a_config_templated_write_root_outside_scratch_needs_fs_consent,
    goldens_supply_fixture_secrets_and_the_host_store_is_never_read,
    a_workspace_exact_file_grant_passes_conformance_on_a_created_file,
    overlapping_golden_patterns_keep_a_unique_case_selectable,
    an_input_schema_refusal_matches_only_an_invalid_input_expectation
);

/// A nested-Seatbelt lane [ORB-19501]: with the Seatbelt apply refused, the
/// table passes while all rows defer under the table's own name and take no
/// pass credit. The sanctioned notice is what the required-validation parser
/// and the reviewer key a `host_sandbox_test` requirement on, so the claimed
/// leaf's host replays the table outside the sandbox instead of escalating.
#[cfg(unix)]
#[test]
fn nested_seatbelt_defers_conformance_rows_without_pass_credit() {
    let module = module_path!().split_once("::").expect("test module").1;
    let table = format!("{module}::{SCENARIO_TABLE}");
    let output = std::process::Command::new(std::env::current_exe().expect("test executable"))
        .args(["--exact", &table, "--nocapture", "--test-threads=1"])
        .env("ORBIT_TEST_FORCE_SEATBELT_REFUSAL", "1")
        .env_remove("ORBIT_REQUIRE_SANDBOX_EXEC")
        .output()
        .expect("run the conformance table under a forced Seatbelt refusal");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "a deferred table still exits zero:\n{stdout}\n{stderr}"
    );
    let sanctioned = format!(
        "{} {SCENARIO_TABLE}:",
        orbit_types::workflow::SEATBELT_DEFERRAL_PREFIX
    );
    assert!(
        stderr.contains(&sanctioned),
        "the rows defer under the table name the host replay filters on:\n{stdout}\n{stderr}"
    );
    // The table-level notice above is the replay receipt. Each expected row
    // must also report its own unavailability: one absent row cannot ride on
    // the others' notices.
    let notices: Vec<&str> = stdout
        .lines()
        .chain(stderr.lines())
        .map(str::trim_start)
        .collect();
    for row in SEATBELT_CONFORMANCE_ROWS {
        let unavailable = format!("SKIP: {row}: ");
        assert!(
            notices.iter().any(|line| line.starts_with(&unavailable)),
            "the {row} row must report itself unavailable:\n{stdout}\n{stderr}"
        );
        assert!(
            !notices
                .iter()
                .any(|line| *line == format!("qa-scenario-pass: {row}")),
            "a deferred row takes no pass credit for {row}:\n{stdout}\n{stderr}"
        );
    }
}
