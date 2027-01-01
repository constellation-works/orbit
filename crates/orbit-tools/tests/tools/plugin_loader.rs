//! `orbit plugin validate` semantics against the design's manifest example
//! and the documented rejections (docs/design/plugins/2_design.md §2), and the
//! archive members a plugin source install refuses.
#![allow(missing_docs)]
#![allow(clippy::expect_used, clippy::unwrap_used)]

use orbit_tools::plugin::{
    PluginLoadError, PluginSourceRequest, PluginValidationPolicy, load_plugin_dir,
    load_plugin_dir_without_tests, load_sidecar_manifest, migrate_sidecars,
    resolve_plugin_definitions, resolve_plugin_source, validate_loaded_plugin,
};
use orbit_types::plugin::{
    MANIFEST_FILE_NAME, PLUGIN_DIR_NAME, PluginBackendType, PluginMcpScope, SemverRange,
};
use std::io::Write;
use std::path::{Path, PathBuf};

const VALID_GOLDEN: &str = "\
schemaVersion: 1
kind: PluginTest
tests:
  - name: status_ok
    tool: status
    input: {}
    expect:
      output: {}
";

/// One zip member: a regular file, or a symbolic link to `target`.
enum ZipMember<'a> {
    File(&'a str),
    Symlink(&'a str, &'a str),
}

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

/// The design example's plugin root: the `.orbit-plugin/` of its source.
fn graph_example() -> PathBuf {
    fixtures().join("plugins/graph-example/.orbit-plugin")
}

/// Copy the design example into a scratch dir so a test can edit it.
fn scratch_example() -> tempfile::TempDir {
    let temp = tempfile::tempdir().expect("tempdir");
    let source = graph_example();
    copy_tree(&source, temp.path());
    temp
}

fn copy_tree(source: &Path, target: &Path) {
    for entry in std::fs::read_dir(source).expect("read fixture dir") {
        let entry = entry.expect("entry");
        let destination = target.join(entry.file_name());
        if entry.file_type().expect("file type").is_dir() {
            std::fs::create_dir_all(&destination).expect("mkdir");
            copy_tree(&entry.path(), &destination);
        } else {
            std::fs::copy(entry.path(), &destination).expect("copy");
        }
    }
}

fn manifest_field(error: PluginLoadError) -> String {
    match error {
        PluginLoadError::Manifest(error) => error.field,
        other => panic!("expected a manifest error, got: {other}"),
    }
}

fn rewrite_manifest(root: &Path, from: &str, to: &str) {
    let path = root.join("plugin.yaml");
    let raw = std::fs::read_to_string(&path).expect("read manifest");
    assert!(raw.contains(from), "fixture no longer contains {from:?}");
    std::fs::write(&path, raw.replace(from, to)).expect("write manifest");
}

#[test]
fn design_example_loads_and_validates_with_unused_sections_tolerated() {
    let plugin = load_plugin_dir(&graph_example()).expect("loads");
    validate_loaded_plugin(&plugin, &PluginValidationPolicy::host_default()).expect("valid");

    assert_eq!(plugin.namespace(), "graph");
    assert!(plugin.manifest.spec.web.is_some(), "web: is parsed");
    assert!(
        plugin.manifest.spec.definitions.is_some(),
        "definitions: is parsed"
    );
    let verbs: Vec<&str> = plugin.tools.iter().map(|tool| tool.verb.as_str()).collect();
    assert_eq!(verbs, ["recommend", "status", "maintain"]);
    let recommend = &plugin.tools[0];
    assert_eq!(recommend.mcp_scope, PluginMcpScope::Workspace);
    assert!(
        recommend
            .parameters
            .iter()
            .any(|param| param.name == "repository" && param.required),
        "$ref input schema flattened into parameters: {:?}",
        recommend.parameters
    );
    assert!(recommend.output_schema.is_some());
    assert!(recommend.compiled_input_schema.is_some());
    assert_eq!(plugin.manifest_digest.len(), 64);
    // Not first-party: no `origin`, so tools are `graph.<verb>`.
    assert_eq!(plugin.tool_name("recommend", false), "graph.recommend");
}

fn write_golden(root: &Path, body: &str) {
    let dir = root.join("tests/conformance");
    std::fs::create_dir_all(&dir).expect("golden dir");
    std::fs::write(dir.join("golden.yaml"), body).expect("write golden");
}

#[test]
fn full_loader_reads_goldens_and_host_loader_skips_them() {
    let temp = scratch_example();
    write_golden(temp.path(), VALID_GOLDEN);

    let full = load_plugin_dir(temp.path()).expect("full load reads goldens");
    assert_eq!(full.tests.len(), 1);
    assert_eq!(full.tests[0].file.tests.len(), 1);
    assert_eq!(full.tests[0].file.tests[0].name, "status_ok");

    let host = load_plugin_dir_without_tests(temp.path()).expect("host load skips goldens");
    assert!(host.tests.is_empty(), "host load must not parse goldens");
    assert_eq!(host.manifest, full.manifest);
    assert_eq!(host.manifest_digest, full.manifest_digest);
    assert_eq!(host.backend_command, full.backend_command);
    assert_eq!(host.tools, full.tools);
    assert_eq!(host.definitions, full.definitions);
    assert_eq!(host.skills, full.skills);
    assert_eq!(host.config_schema, full.config_schema);
    assert_eq!(host.config_defaults, full.config_defaults);
}

#[test]
fn host_loader_tolerates_goldens_the_full_loader_refuses() {
    for (body, why) in [
        ("schemaVersion: [", "invalid YAML"),
        (
            "schemaVersion: 99\nkind: PluginTest\ntests:\n  - name: x\n    tool: status\n    input: {}\n    expect:\n      output: {}\n",
            "unsupported schemaVersion",
        ),
        (
            "schemaVersion: 1\nkind: PluginTest\ntests:\n  - name: x\n    tool: nope\n    input: {}\n    expect:\n      output: {}\n",
            "undeclared tool",
        ),
    ] {
        let temp = scratch_example();
        write_golden(temp.path(), body);
        let error = match load_plugin_dir(temp.path()) {
            Ok(_) => panic!("full loader refuses {why} golden"),
            Err(error) => error,
        };
        let field = manifest_field(error);
        assert!(field.starts_with("spec.tests"), "{why}: field {field}");
        let host = load_plugin_dir_without_tests(temp.path())
            .unwrap_or_else(|error| panic!("host loader skips {why} golden: {error}"));
        assert!(host.tests.is_empty());
    }

    // A literal golden pattern naming no file: the full loader refuses it
    // during pattern resolution; the host loader never resolves the pattern.
    let temp = scratch_example();
    rewrite_manifest(
        temp.path(),
        "tests: [tests/conformance/*.yaml]",
        "tests: [tests/conformance/missing.yaml]",
    );
    assert!(load_plugin_dir(temp.path()).is_err());
    let host = load_plugin_dir_without_tests(temp.path()).expect("host load skips missing golden");
    assert!(host.tests.is_empty());
}

/// Overlapping patterns (a literal before a wildcard that matches it again)
/// load each canonical file once, at its first occurrence, for goldens and
/// definitions alike.
#[test]
fn overlapping_patterns_load_each_file_once_in_first_occurrence_order() {
    let temp = scratch_example();
    let goldens = temp.path().join("tests/conformance");
    std::fs::create_dir_all(&goldens).expect("golden dir");
    for name in ["a", "b"] {
        std::fs::write(
            goldens.join(format!("{name}.yaml")),
            VALID_GOLDEN.replace("status_ok", &format!("status_{name}")),
        )
        .expect("write golden");
    }
    rewrite_manifest(
        temp.path(),
        "tests: [tests/conformance/*.yaml]",
        "tests: [tests/conformance/b.yaml, tests/conformance/*.yaml, tests/conformance/b*]",
    );
    let activities = temp.path().join("definitions/activities");
    std::fs::create_dir_all(&activities).expect("activities dir");
    for name in ["a", "b"] {
        std::fs::write(activities.join(format!("{name}.yaml")), "{}\n").expect("definition");
    }
    rewrite_manifest(
        temp.path(),
        "activities: [definitions/activities/*.yaml]",
        "activities: [definitions/activities/b.yaml, definitions/activities/*.yaml, \
         definitions/activities/b*]",
    );

    let plugin = load_plugin_dir(temp.path()).expect("overlapping patterns load");
    let names: Vec<String> = plugin
        .tests
        .iter()
        .map(|file| {
            file.path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert_eq!(
        names,
        ["b.yaml", "a.yaml"],
        "one entry per file, first occurrence first"
    );
    let expanded = resolve_plugin_definitions(&plugin.root, &plugin.manifest).expect("expands");
    assert_eq!(expanded.activities, plugin.definitions.activities);
    let names: Vec<String> = expanded
        .activities
        .iter()
        .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["b.yaml", "a.yaml"]);
}

#[test]
fn design_example_supports_the_shipped_orbit_host() {
    let plugin = load_plugin_dir(&graph_example()).expect("loads");
    let requirement = plugin
        .manifest
        .spec
        .requires
        .orbit
        .as_deref()
        .expect("design example declares its host requirement");
    let range = SemverRange::parse(requirement).expect("host requirement parses");
    let host_version = env!("CARGO_PKG_VERSION")
        .parse()
        .expect("crate version is semver");

    assert!(
        range.matches(&host_version),
        "design example must support this shipped Orbit host"
    );
}

#[test]
fn rejects_unknown_keys_naming_the_field() {
    let temp = scratch_example();
    rewrite_manifest(
        temp.path(),
        "network: none",
        "network: none\n    colour: blue",
    );
    let error = load_plugin_dir(temp.path()).unwrap_err();
    assert_eq!(manifest_field(error), "colour");
}

#[test]
fn plugin_manifest_round_trips_anchors_and_block_scalars() {
    let temp = scratch_example();
    rewrite_manifest(
        temp.path(),
        "  publisher: constellation-works",
        "  publisher: &publisher constellation-works",
    );
    rewrite_manifest(
        temp.path(),
        "  description: Leakage-safe file/symbol recommendations from verified change history.",
        "  description: |-\n    Unicode: café\n    literal: on, null",
    );
    rewrite_manifest(
        temp.path(),
        "    programs: [git]",
        "    programs: [*publisher]",
    );
    let loaded = load_plugin_dir(temp.path()).expect("compatible YAML loads");
    assert_eq!(
        loaded.manifest.metadata.description,
        "Unicode: café\nliteral: on, null"
    );
    assert_eq!(
        loaded.manifest.spec.requires.programs,
        ["constellation-works"]
    );
    std::fs::write(
        temp.path().join("plugin.yaml"),
        serde_yaml::to_string(&loaded.manifest).expect("serialize manifest"),
    )
    .expect("save manifest");
    let reloaded = load_plugin_dir(temp.path()).expect("serialized manifest loads");
    assert_eq!(reloaded.manifest, loaded.manifest);
    assert_eq!(reloaded.tools.len(), loaded.tools.len());
}

#[test]
fn malformed_plugin_yaml_preserves_field_and_location_diagnostics() {
    for (from, to, field, detail) in [
        ("  version: 0.4.1", "", "version", "missing field"),
        (
            "  version: 0.4.1",
            "  version: 0.4.1\n  version: 0.5.0",
            "manifest",
            "duplicate field",
        ),
        ("  version: 0.4.1", "  version: [", "manifest", "line"),
    ] {
        let temp = scratch_example();
        rewrite_manifest(temp.path(), from, to);
        let error = load_plugin_dir(temp.path()).expect_err("invalid YAML refused");
        let message = error.to_string();
        assert_eq!(manifest_field(error), field);
        assert!(
            message.contains("invalid plugin.yaml") && message.contains(detail),
            "{message}"
        );
        assert!(
            message.contains("line") && message.contains("column"),
            "{message}"
        );
    }
    let temp = scratch_example();
    let path = temp.path().join("plugin.yaml");
    let mut bytes = std::fs::read(&path).expect("read manifest");
    bytes.extend_from_slice(b"\n---\nschemaVersion: 2\n");
    std::fs::write(&path, bytes).expect("write document stream");
    assert!(load_plugin_dir(temp.path()).is_err());
    std::fs::write(&path, [0xff, 0xfe]).expect("write invalid encoding");
    assert!(load_plugin_dir(temp.path()).is_err());
}

#[test]
fn referenced_yaml_schema_resolves_aliases_and_reports_invalid_yaml() {
    let temp = scratch_example();
    rewrite_manifest(
        temp.path(),
        "schemas/recommend.request.json",
        "schemas/recommend.request.yaml",
    );
    let path = temp.path().join("schemas/recommend.request.yaml");
    std::fs::write(&path, "type: object\nproperties:\n  query: &text {type: string}\n  repository: *text\nrequired: [query]\n")
        .expect("write YAML schema");
    let loaded = load_plugin_dir(temp.path()).expect("YAML schema loads");
    assert_eq!(
        loaded.tools[0].input_schema["properties"]["repository"]["type"],
        "string"
    );
    assert!(
        loaded.tools[0]
            .parameters
            .iter()
            .any(|param| param.name == "query" && param.required)
    );
    std::fs::write(&path, "type: [").expect("write invalid YAML schema");
    let error = load_plugin_dir(temp.path()).expect_err("invalid schema refused");
    assert!(error.to_string().contains("not valid YAML"), "{error}");
    assert_eq!(manifest_field(error), "spec.tools[0].input_schema.$ref");
}

/// Load the design example with `status` carrying `output_schema` (flow YAML)
/// and return what its compiled output schema says about `instance`.
fn status_output_violations(output_schema: &str, instance: &serde_json::Value) -> Option<String> {
    let temp = scratch_example();
    rewrite_manifest(
        temp.path(),
        "input_schema: { type: object, properties: { repository: { type: string } } }",
        &format!(
            "input_schema: {{ type: object, properties: {{ repository: {{ type: string }} }} }}\n      output_schema: {output_schema}"
        ),
    );
    let loaded = load_plugin_dir(temp.path()).expect("schema loads");
    let tool = loaded
        .tools
        .iter()
        .find(|tool| tool.verb == "status")
        .expect("status tool");
    tool.output_schema
        .as_ref()
        .expect("compiled output schema")
        .violations(instance)
}

#[test]
fn versionless_schema_uri_keeps_draft_7_tuples_and_formats() {
    for uri in [
        "http://json-schema.org/schema#",
        "http://json-schema.org/schema",
        "https://json-schema.org/schema#",
        "https://json-schema.org/schema",
    ] {
        let tuple = format!(
            "{{ $schema: \"{uri}\", type: array, items: [{{ type: integer }}, {{ type: string }}] }}"
        );
        assert_eq!(
            status_output_violations(&tuple, &serde_json::json!([1, "a"])),
            None,
            "{uri}"
        );
        assert!(
            status_output_violations(&tuple, &serde_json::json!(["a", 1])).is_some(),
            "{uri} checks each tuple position"
        );
        let email = format!("{{ $schema: \"{uri}\", type: string, format: email }}");
        assert!(
            status_output_violations(&email, &serde_json::json!("not an email")).is_some(),
            "{uri} asserts formats"
        );
    }
}

#[test]
fn explicit_2019_09_and_2020_12_schema_uris_still_select_their_drafts() {
    // `prefixItems` and `dependentRequired` are ignored by Draft 7, so a
    // violation here proves the named draft compiled the schema.
    let prefix = "{ $schema: \"https://json-schema.org/draft/2020-12/schema\", \
                  prefixItems: [{ type: integer }] }";
    assert!(status_output_violations(prefix, &serde_json::json!(["a"])).is_some());
    let dependent = "{ $schema: \"https://json-schema.org/draft/2019-09/schema\", \
                     dependentRequired: { a: [b] } }";
    assert!(status_output_violations(dependent, &serde_json::json!({"a": 1})).is_some());
    let draft7 = "{ $schema: \"http://json-schema.org/draft-07/schema#\", \
                  prefixItems: [{ type: integer }] }";
    assert_eq!(
        status_output_violations(draft7, &serde_json::json!(["a"])),
        None
    );
}

#[test]
fn rejects_a_ref_escaping_the_plugin_root() {
    let temp = tempfile::tempdir().expect("tempdir");
    let plugin_root = temp.path().join("plugin");
    std::fs::create_dir_all(&plugin_root).expect("create plugin root");
    copy_tree(&graph_example(), &plugin_root);
    let outside = temp.path().join("outside.json");
    std::fs::write(&outside, "{\"type\":\"object\"}").expect("write outside schema");
    rewrite_manifest(
        &plugin_root,
        "input_schema:  { $ref: schemas/recommend.request.json }",
        "input_schema:  { $ref: ../outside.json }",
    );
    let error = load_plugin_dir(&plugin_root).unwrap_err();
    assert_eq!(
        manifest_field(error.clone()),
        "spec.tools[0].input_schema.$ref"
    );
    assert!(
        error.to_string().contains("escapes the plugin root"),
        "{error}"
    );
}

#[test]
fn rejects_first_party_namespace_without_a_verified_origin() {
    let temp = scratch_example();
    rewrite_manifest(
        temp.path(),
        "  publisher: constellation-works\n",
        "  publisher: constellation-works\n  origin: orbit\n",
    );
    let plugin = load_plugin_dir(temp.path()).expect("loads");
    let policy = PluginValidationPolicy::host_default();
    let error = validate_loaded_plugin(&plugin, &policy).unwrap_err();
    assert_eq!(error.field, "metadata.origin");
    assert!(error.message.contains("orbit.graph.*"), "{error}");

    validate_loaded_plugin(&plugin, &policy.with_first_party_verified(true))
        .expect("a verified first-party source may claim orbit.graph.*");
    assert_eq!(plugin.tool_name("recommend", true), "orbit.graph.recommend");
}

#[test]
fn rejects_namespace_collisions_with_builtin_tools_and_cli_commands() {
    let policy = PluginValidationPolicy::host_default();

    let temp = scratch_example();
    rewrite_manifest(temp.path(), "  name: graph ", "  name: proc  ");
    let plugin = load_plugin_dir(temp.path()).expect("loads");
    let error = validate_loaded_plugin(&plugin, &policy).unwrap_err();
    assert_eq!(error.field, "metadata.name");
    assert!(error.message.contains("proc.spawn"), "{error}");

    let temp = scratch_example();
    rewrite_manifest(temp.path(), "  name: graph ", "  name: task  ");
    let plugin = load_plugin_dir(temp.path()).expect("loads");
    let error = validate_loaded_plugin(&plugin, &policy).unwrap_err();
    assert_eq!(error.field, "metadata.name");
    assert!(error.message.contains("`orbit task` command"), "{error}");

    let temp = scratch_example();
    rewrite_manifest(temp.path(), "  name: graph ", "  name: completions ");
    let plugin = load_plugin_dir(temp.path()).expect("loads");
    let error = validate_loaded_plugin(&plugin, &policy).unwrap_err();
    assert_eq!(error.field, "metadata.name");
    assert!(
        error.message.contains("`orbit completions` command"),
        "{error}"
    );

    for name in ["notice", "host"] {
        let temp = scratch_example();
        rewrite_manifest(temp.path(), "  name: graph ", &format!("  name: {name} "));
        let plugin = load_plugin_dir(temp.path()).expect("loads");
        let error = validate_loaded_plugin(&plugin, &policy).unwrap_err();
        assert_eq!(error.field, "metadata.name");
        assert!(
            error.message.contains(&format!("`orbit {name}` command")),
            "{error}"
        );
    }

    let temp = scratch_example();
    let plugin = load_plugin_dir(temp.path()).expect("loads");
    validate_loaded_plugin(&plugin, &policy).expect("distinct namespace is accepted");
}

#[test]
fn rejects_other_schema_versions_and_accepts_both_backend_types() {
    let temp = scratch_example();
    rewrite_manifest(temp.path(), "schemaVersion: 2", "schemaVersion: 1");
    assert_eq!(
        manifest_field(load_plugin_dir(temp.path()).unwrap_err()),
        "schemaVersion"
    );

    let temp = scratch_example();
    rewrite_manifest(temp.path(), "type: exec ", "type: mcp  ");
    let plugin = load_plugin_dir(temp.path()).expect("the mcp backend loads");
    assert_eq!(
        plugin.manifest.spec.backend.backend_type,
        PluginBackendType::Mcp
    );
}

#[test]
fn rejects_a_template_variable_outside_the_allowed_set() {
    let temp = scratch_example();
    rewrite_manifest(
        temp.path(),
        "write: [\"{{workspace}}/.orbit-graph\", \"{{plugin_state}}\"]",
        "write: [\"{{home}}/.orbit-graph\"]",
    );
    let error = load_plugin_dir(temp.path()).unwrap_err();
    assert_eq!(
        manifest_field(error.clone()),
        "spec.permissions.fs.write[0]"
    );
    assert!(error.to_string().contains("{{home}}"), "{error}");
}

#[test]
fn rejects_a_missing_backend_command() {
    let temp = scratch_example();
    std::fs::remove_file(temp.path().join("bin/graph-backend")).expect("remove backend");
    let error = load_plugin_dir(temp.path()).unwrap_err();
    assert_eq!(manifest_field(error), "spec.backend.command");
}

#[test]
fn migrate_folds_the_orbit_graph_sidecars_into_one_v2_manifest() {
    let dir = fixtures().join("orbit-graph-sidecars");
    let mut sidecars = Vec::new();
    for name in [
        "orbit-graph-recommend.orbit-tool.yaml",
        "orbit-graph-status.orbit-tool.yaml",
        "orbit-graph-maintain.orbit-tool.yaml",
    ] {
        sidecars.push(load_sidecar_manifest(&dir.join(name)).expect("sidecar"));
    }
    let manifest = migrate_sidecars(&sidecars, "bin/orbit-graph", "0.4.1", None).expect("migrate");
    assert_eq!(manifest.metadata.name, "graph");
    assert_eq!(manifest.metadata.publisher, None);
    assert_eq!(manifest.metadata.origin, None);
    assert!(
        !manifest.claims_first_party_namespace(),
        "migration cannot carry a v1 name's unverified first-party claim into v2"
    );
    manifest.validate_structure().expect("structure");

    // Write it out and load it through the same path `orbit plugin validate` uses.
    let temp = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(temp.path().join("bin")).expect("bin");
    std::fs::write(temp.path().join("bin/orbit-graph"), "#!/bin/sh\n").expect("stub");
    std::fs::write(
        temp.path().join("plugin.yaml"),
        serde_yaml::to_string(&manifest).expect("serialize"),
    )
    .expect("write manifest");
    let loaded = load_plugin_dir(temp.path()).expect("migrated manifest loads");
    validate_loaded_plugin(&loaded, &PluginValidationPolicy::host_default())
        .expect("migrated manifest validates without first-party provenance");

    let names: Vec<String> = loaded
        .tools
        .iter()
        .map(|tool| loaded.tool_name(&tool.verb, false))
        .collect();
    assert_eq!(
        names,
        ["graph.recommend", "graph.status", "graph.maintain"],
        "the migrated local tree gets the unreserved graph.* namespace"
    );
    let recommend = &loaded.tools[0];
    let v1 = &sidecars[0].parameters;
    assert_eq!(recommend.parameters.len(), v1.len());
    for param in v1 {
        let migrated = recommend
            .parameters
            .iter()
            .find(|candidate| candidate.name == param.name)
            .unwrap_or_else(|| panic!("parameter {} survived migration", param.name));
        assert_eq!(migrated.required, param.required, "{}", param.name);
        assert_eq!(migrated.description, param.description, "{}", param.name);
    }
}

/// Write a `.zip` plugin source whose first member is a manifest, followed by
/// `members`, and resolve it the way `orbit plugin add <path>` does.
fn install_zip(members: &[ZipMember<'_>]) -> (tempfile::TempDir, Result<(), String>) {
    let staging = tempfile::tempdir().expect("staging dir");
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = || {
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored)
    };
    writer
        .start_file(format!("{PLUGIN_DIR_NAME}/{MANIFEST_FILE_NAME}"), options())
        .expect("manifest member");
    writer
        .write_all(b"schemaVersion: 2\nkind: Plugin\n")
        .expect("manifest body");
    for member in members {
        match member {
            ZipMember::File(name) => {
                writer.start_file(*name, options()).expect("file member");
                writer.write_all(b"owned").expect("file body");
            }
            ZipMember::Symlink(name, target) => {
                writer
                    .add_symlink(*name, *target, options())
                    .expect("symlink member");
            }
        }
    }
    let bytes = writer.finish().expect("finish zip").into_inner();
    let archive = staging.path().join("plugin.zip");
    std::fs::write(&archive, bytes).expect("write zip");
    let source = archive.to_str().expect("utf-8 path").to_string();
    let result = resolve_plugin_source(
        &orbit_common::Env::capture(),
        &PluginSourceRequest {
            source: &source,
            scratch_root: staging.path(),
            expected_digest: None,
            digest_origin: "the test source",
        },
    )
    .map(|_| ())
    .map_err(|error| error.to_string());
    (staging, result)
}

/// Zip member names are bare strings with no path semantics of their own, so
/// the installer refuses each spelling of an escape rather than trusting the
/// unpack library to skip it: `..`, an absolute path, and a Windows `\`
/// separator that a zip writer may have produced.
#[test]
fn a_zip_source_with_a_member_escaping_the_unpack_root_is_refused() {
    let outside = tempfile::tempdir().expect("outside dir");
    let absolute = outside
        .path()
        .join("planted")
        .to_string_lossy()
        .replace('\\', "/");
    for (member, why) in [
        ("../escaped.txt", "`..`"),
        (absolute.as_str(), "absolute path"),
        ("..\\escaped.txt", "`\\` as a path separator"),
    ] {
        let (_staging, result) = install_zip(&[ZipMember::File(member)]);
        let error = result.expect_err("an escaping member must refuse the install");
        assert!(
            error.contains(member) && error.contains(why),
            "the refusal must name {member:?} and say why ({why}): {error}"
        );
    }
    assert!(
        !outside.path().join("planted").exists(),
        "an absolute member must not be written anywhere"
    );
}

/// A symbolic-link member would be followed out of the install root when the
/// tree is copied into place, so the installer refuses it whatever it targets.
#[test]
fn a_zip_source_with_a_symlink_member_is_refused() {
    for target in ["/proc/self/environ", "../../outside", "bin/backend"] {
        let member = format!("{PLUGIN_DIR_NAME}/env");
        let (_staging, result) = install_zip(&[ZipMember::Symlink(&member, target)]);
        let error = result.expect_err("a symlink member must refuse the install");
        assert!(
            error.contains("env") && error.contains("symbolic link"),
            "the refusal must name the link member and why (target {target}): {error}"
        );
    }
}
