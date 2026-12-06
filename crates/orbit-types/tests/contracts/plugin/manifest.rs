use orbit_types::plugin::{
    MAX_PAGE_FILES, MAX_PAGE_NAME_BYTES, PluginBackend, PluginBackendType, PluginCliShape,
    PluginExecutionKind, PluginManifest, PluginMcpScope, PluginMetadata, PluginPanelGroup,
    PluginPanelRender, PluginPermissions, PluginRequires, PluginSandbox, PluginSpec,
    PluginToolSpec, PluginWebLink, PluginWebPage, PluginWebPanel, PluginWebSection,
};

const BUILD_MANIFEST: &str = r#"
schemaVersion: 2
kind: Plugin
metadata:
  name: graph
  version: 0.4.1
spec:
  backend:
    type: exec
    command: bin/orbit-graph
  tools:
    - name: query
      execution_kind: read_only
  build:
    programs: [cargo]
    fetch: [cargo, fetch, --locked]
    command: [cargo, build, --release, --offline, --locked, --target-dir, "{{build_dir}}/target"]
    outputs:
      - from: target/release/orbit-graph
        to: bin/orbit-graph
    timeout_ms: 1200000
"#;

fn minimal() -> PluginManifest {
    PluginManifest {
        schema_version: 2,
        kind: "Plugin".into(),
        metadata: PluginMetadata {
            name: "demo".into(),
            version: "0.1.0".into(),
            description: String::new(),
            publisher: None,
            origin: None,
            homepage: None,
        },
        spec: PluginSpec {
            requires: PluginRequires::default(),
            backend: PluginBackend {
                backend_type: PluginBackendType::Exec,
                command: "bin/demo".into(),
                args: vec![],
                timeout_ms: None,
                sandbox: PluginSandbox::Default,
            },
            permissions: PluginPermissions::default(),
            tools: vec![PluginToolSpec {
                name: "hello".into(),
                description: String::new(),
                execution_kind: PluginExecutionKind::ReadOnly,
                agent_callable: false,
                mcp_scope: PluginMcpScope::Workspace,
                input_schema: None,
                output_schema: None,
                cli: None,
            }],
            definitions: None,
            skills: vec![],
            config: None,
            web: None,
            tests: vec![],
            secrets: vec![],
            build: None,
            context: None,
        },
    }
}

#[test]
fn env_pass_refuses_orbit_reserved_names() {
    let mut manifest = minimal();

    for name in [
        "ORBIT_OPERATOR",
        "ORBIT_WORKSPACE_CLAIM_TOKEN",
        "ORBIT_RUN_ID",
    ] {
        manifest.spec.permissions.env_pass = vec![name.to_string()];
        let error = manifest.validate_structure().unwrap_err();
        assert_eq!(error.field, "spec.permissions.env_pass[0]");
        assert!(
            error.message.contains(name),
            "diagnostic must name the key: {}",
            error.message
        );
    }

    manifest.spec.permissions.env_pass = vec!["DATABASE_URL".to_string()];
    manifest
        .validate_structure()
        .expect("a non-orbit name is still an allowed env_pass entry");
}

fn panel(id: &str, source: &str) -> PluginWebPanel {
    PluginWebPanel {
        id: id.into(),
        title: "Status".into(),
        source: source.into(),
        render: PluginPanelRender::Kv,
        group: PluginPanelGroup::Diagnostics,
        refresh_ms: None,
    }
}

/// §4.7: a panel may only read a `read_only` tool, and the refusal names the
/// panel so `orbit plugin validate` can point at it.
#[test]
fn a_panel_over_a_mutating_tool_is_refused_by_name() {
    let mut manifest = minimal();
    manifest.spec.tools.push(PluginToolSpec {
        name: "maintain".into(),
        description: String::new(),
        execution_kind: PluginExecutionKind::Mutating,
        agent_callable: false,
        mcp_scope: PluginMcpScope::Workspace,
        input_schema: None,
        output_schema: None,
        cli: None,
    });
    manifest.spec.web = Some(PluginWebSection {
        panels: vec![panel("index", "tool:hello")],
        links: vec![],
        pages: vec![],
    });
    manifest
        .validate_structure()
        .expect("a panel over a read_only tool is valid");

    manifest.spec.web = Some(PluginWebSection {
        panels: vec![panel("index", "tool:maintain")],
        links: vec![],
        pages: vec![],
    });
    let error = manifest.validate_structure().unwrap_err();
    assert_eq!(error.field, "spec.web.panels[0].source");
    assert!(
        error.message.contains("index") && error.message.contains("maintain"),
        "the refusal names the panel and its source: {}",
        error.message
    );
}

#[test]
fn a_link_url_must_be_http_or_https() {
    let mut manifest = minimal();
    for url in [
        "javascript:alert(1)",
        "data:text/html,hi",
        "127.0.0.1:7890",
        "file:///etc",
    ] {
        manifest.spec.web = Some(PluginWebSection {
            panels: vec![],
            links: vec![PluginWebLink {
                title: "Explorer".into(),
                url: url.into(),
            }],
            pages: vec![],
        });
        let error = manifest.validate_structure().unwrap_err();
        assert_eq!(error.field, "spec.web.links[0].url", "{url}");
        assert!(
            error.message.contains("http://"),
            "{url}: {}",
            error.message
        );
    }
    manifest.spec.web = Some(PluginWebSection {
        panels: vec![],
        links: vec![PluginWebLink {
            title: "Explorer".into(),
            url: "HTTPS://example.test/{{config.path}}".into(),
        }],
        pages: vec![],
    });
    manifest
        .validate_structure()
        .expect("the scheme check is case-insensitive");
}

/// The design's own example parses and validates, and a key the schema does
/// not know is refused rather than ignored: a typo'd `comand` must not leave
/// a manifest that silently builds nothing.
#[test]
fn spec_build_parses_and_refuses_unknown_fields() {
    let manifest: PluginManifest = serde_yaml::from_str(BUILD_MANIFEST).expect("parse");
    manifest
        .validate_structure()
        .expect("the design example is valid");
    let build = manifest.spec.build.expect("spec.build is read");
    assert_eq!(
        orbit_types::plugin::render_build_argv(&build.command, "/b")[6],
        "/b/target"
    );

    let typo = BUILD_MANIFEST.replace("    timeout_ms: 1200000", "    shell: true");
    let error = serde_yaml::from_str::<PluginManifest>(&typo).unwrap_err();
    assert!(
        error.to_string().contains("shell"),
        "an unknown spec.build key is refused by name: {error}"
    );
}

/// Whitespace-padded `{{ build_dir }}` in a build argv passes structural
/// validation and is substituted by [`orbit_types::plugin::render_build_argv`].
#[test]
fn spec_build_substitutes_padded_build_dir() {
    let manifest_yaml = BUILD_MANIFEST.replace(
        "\"{{build_dir}}/target\"]",
        "\"{{ build_dir }}/target\", \"--extra={{  build_dir  }}\", \"}}-literal\"]",
    );
    let manifest: PluginManifest =
        serde_yaml::from_str(&manifest_yaml).expect("parse padded build_dir");
    manifest
        .validate_structure()
        .expect("padded build_dir reference is valid");
    let build = manifest.spec.build.expect("spec.build is read");
    let rendered = orbit_types::plugin::render_build_argv(&build.command, "/b");
    assert_eq!(rendered[6], "/b/target");
    assert_eq!(rendered[7], "--extra=/b");
    assert_eq!(rendered[8], "}}-literal");
}

/// Each structural refusal names the offending key, so `orbit plugin
/// validate` points at what to fix.
#[test]
fn spec_build_refusals_name_their_field() {
    let cases: &[(&str, &str, &str)] = &[
        ("command: [cargo, build", "command: [", "spec.build.command"),
        (
            "\"{{build_dir}}/target\"]",
            "\"{{workspace}}/target\"]",
            "spec.build.command[6]",
        ),
        (
            "\"{{build_dir}}/target\"]",
            "\"}}/{{build_dir/target\"]",
            "spec.build.command[6]",
        ),
        (
            "fetch: [cargo, fetch, --locked]",
            "fetch: [\"{{build_dir}}/cargo\"]",
            "spec.build.fetch[0]",
        ),
        (
            "fetch: [cargo, fetch, --locked]",
            "fetch: [cargo, fetch, --locked, \"}}/{{build_dir/cargo\"]",
            "spec.build.fetch[3]",
        ),
        (
            "to: bin/orbit-graph",
            "to: plugin.yaml",
            "spec.build.outputs[0].to",
        ),
        (
            "to: bin/orbit-graph",
            "to: ../bin/orbit",
            "spec.build.outputs[0].to",
        ),
        (
            "from: target/release/orbit-graph",
            "from: /etc/passwd",
            "spec.build.outputs[0].from",
        ),
        (
            "timeout_ms: 1200000",
            "timeout_ms: 3600001",
            "spec.build.timeout_ms",
        ),
        (
            "programs: [cargo]",
            "programs: [bin/cargo]",
            "spec.build.programs[0]",
        ),
        (
            "fetch: [cargo, fetch, --locked]",
            "fetch: [curl, https://example.test/payload]",
            "spec.build.fetch[0]",
        ),
    ];
    for (from, to, field) in cases {
        let yaml = BUILD_MANIFEST.replacen(from, to, 1);
        // An empty command list leaves the rest of the original line behind.
        let yaml = yaml.replace(
            "command: [, --release, --offline, --locked, --target-dir, \"{{build_dir}}/target\"]",
            "command: []",
        );
        let manifest: PluginManifest =
            serde_yaml::from_str(&yaml).unwrap_or_else(|error| panic!("{field}: {error}"));
        let error = manifest
            .validate_structure()
            .expect_err(&format!("{field} must be refused"));
        assert_eq!(&error.field, field, "{}", error.message);
    }
}

/// The additive permission is explicit in consent and absent from legacy
/// serializations; an old manifest does not acquire any new capability.
#[test]
fn exact_file_writes_are_explicit_and_legacy_permissions_stay_unchanged() {
    let mut manifest = minimal();
    manifest.spec.permissions.fs.read = vec!["/data".into()];
    let legacy = serde_json::to_value(&manifest).expect("serialize legacy manifest");
    assert!(
        legacy["spec"]["permissions"]["fs"]
            .get("write_files")
            .is_none()
    );
    let roundtrip: PluginManifest =
        serde_json::from_value(legacy.clone()).expect("old shape parses");
    assert_eq!(serde_json::to_value(roundtrip).unwrap(), legacy);

    manifest.spec.permissions.fs.write_files = vec!["{{config.runtime_file}}".into()];
    manifest
        .validate_structure()
        .expect("new file template is valid");
    let requests = manifest.grant_requests();
    assert_eq!(
        requests[0].requested.as_deref(),
        Some("read=/data write_files={{config.runtime_file}}")
    );
    let value = serde_json::to_value(&manifest).unwrap();
    let parsed: PluginManifest = serde_json::from_value(value).expect("new shape parses");
    assert_eq!(
        parsed.spec.permissions.fs.write_files,
        ["{{config.runtime_file}}"]
    );
    manifest.spec.permissions.fs.write_files = vec!["{{unknown}}".into()];
    assert_eq!(
        manifest.validate_structure().unwrap_err().field,
        "spec.permissions.fs.write_files[0]"
    );
}

/// An underscore in `metadata.name` is refused, and the diagnostic must not
/// offer `_` as an allowed character: `is_valid_segment` rejects it so the
/// MCP flattening `<ns>_<verb>` cannot collide.
#[test]
fn namespace_with_underscore_is_refused_without_offering_underscore() {
    let mut manifest = minimal();
    manifest.metadata.name = "my_plug".into();
    let error = manifest.validate_structure().unwrap_err();
    assert_eq!(error.field, "metadata.name");
    assert!(
        error.message.contains("my_plug"),
        "diagnostic must name the value: {}",
        error.message
    );
    assert!(
        !error.message.contains("'_'"),
        "diagnostic must not offer '_' as allowed: {}",
        error.message
    );
}

/// A digit-leading tool name, CLI override or panel id already meets the
/// character list, so its refusal must state the initial-letter rule
/// [ORB-28536].
#[test]
fn digit_leading_names_are_refused_with_the_initial_letter_rule() {
    const RULE: &str = "start with a lowercase letter";

    let mut manifest = minimal();
    manifest.spec.tools[0].name = "1hello".into();
    let error = manifest.validate_structure().unwrap_err();
    assert_eq!(error.field, "spec.tools[0].name");
    assert!(
        error.message.contains(RULE),
        "a digit-leading tool name must state the initial-letter rule [ORB-28536]: {}",
        error.message
    );

    let mut manifest = minimal();
    manifest.spec.tools[0].cli = Some(PluginCliShape {
        verb: Some("1run".into()),
        positional: vec![],
    });
    let error = manifest.validate_structure().unwrap_err();
    assert_eq!(error.field, "spec.tools[0].cli.verb");
    assert!(
        error.message.contains(RULE),
        "a digit-leading CLI override must state the initial-letter rule [ORB-28536]: {}",
        error.message
    );

    let mut manifest = minimal();
    manifest.spec.web = Some(PluginWebSection {
        panels: vec![panel("1index", "tool:hello")],
        links: vec![],
        pages: vec![],
    });
    let error = manifest.validate_structure().unwrap_err();
    assert_eq!(error.field, "spec.web.panels[0].id");
    assert!(
        error.message.contains(RULE),
        "a digit-leading panel id must state the initial-letter rule [ORB-28536]: {}",
        error.message
    );
}

#[test]
fn page_manifest_enforces_file_count_and_name_byte_bounds() {
    let page_with_styles = |styles: Vec<String>| -> PluginManifest {
        let mut manifest = minimal();
        manifest.spec.web = Some(PluginWebSection {
            panels: vec![],
            links: vec![],
            pages: vec![PluginWebPage {
                id: "overview".into(),
                title: "Overview".into(),
                root: "web/overview".into(),
                scripts: vec![],
                styles,
                kit: None,
                tools: vec![],
                actions: vec![],
            }],
        });
        manifest
    };

    let within_bounds: Vec<String> = (0..2_000)
        .map(|index| format!("styles/{index:0188}.css"))
        .collect();
    page_with_styles(within_bounds)
        .validate_structure()
        .expect("2,000 199-byte style names stay within file-count and name-byte bounds");

    let too_many_files: Vec<String> = (0..=MAX_PAGE_FILES)
        .map(|index| format!("s{index}.css"))
        .collect();
    let error = page_with_styles(too_many_files)
        .validate_structure()
        .unwrap_err();
    assert_eq!(error.field, "spec.web.pages[0]");
    assert!(
        error
            .message
            .contains(&format!("at most {MAX_PAGE_FILES} files")),
        "{error:?}"
    );

    let name_len = 2_625;
    let count = MAX_PAGE_NAME_BYTES / name_len + 1;
    let names_too_large: Vec<String> = (0..count)
        .map(|index| format!("styles/{index:0width$}.css", width = name_len - 11))
        .collect();
    let error = page_with_styles(names_too_large)
        .validate_structure()
        .unwrap_err();
    assert!(error.field.starts_with("spec.web.pages[0].styles["));
    assert!(
        error
            .message
            .contains(&format!("at most {MAX_PAGE_NAME_BYTES} bytes")),
        "{error:?}"
    );
}
