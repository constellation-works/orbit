//! A delivered secret stays masked when a backend repeats it, on both the
//! `exec` and the `mcp` dispatch paths. Neither needs a host sandbox: the
//! fixtures hold the explicit opt-out grant.

use orbit_common::OrbitError;
use orbit_tools::plugin::{
    McpBackend, McpExpectedTool, PluginBackend, PluginBackendSpec, PluginSecretDelivery,
};
use orbit_tools::{Tool, ToolContext};
use orbit_types::plugin::{PluginGrant, PluginPermissions, PluginSandbox};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::support::{CasSource, context, spec, stub_backend, tool};

/// Opaque, so only the delivered-value mask can be what hides it.
const CANARY: &str = "opaque-delivered-canary-4bcc9";

fn secret_spec(command: PathBuf, root: &Path) -> PluginBackendSpec {
    let mut spec = (*spec(
        command,
        root,
        PluginPermissions::default(),
        &[PluginGrant::Unsandboxed],
    ))
    .clone();
    spec.sandbox = PluginSandbox::None;
    spec.secrets = PluginSecretDelivery::new(
        vec!["api_token".to_string()],
        CasSource::holding(&[("api_token", CANARY, "v1")]),
    );
    spec
}

fn assert_masked(mode: &str, error: &OrbitError) {
    for rendered in [
        error.to_string(),
        serde_json::to_string(error).expect("caller-facing error"),
        format!("{error:?}"),
    ] {
        assert!(
            !rendered.contains(CANARY),
            "{mode} leaked a delivered value: {rendered}"
        );
    }
    assert!(
        error.to_string().contains("[secret]"),
        "{mode}: the backend's text is relayed with the value masked: {error}"
    );
}

/// The structured error both fixtures report, as the caller must receive it.
fn assert_masked_remote_error(mode: &str, error: OrbitError) {
    let OrbitError::RemoteTool {
        code,
        message,
        payload,
    } = error
    else {
        panic!("{mode}: expected a structured plugin error, got {error}");
    };
    assert_eq!(code.as_str(), "auth_[secret]", "{mode}");
    assert!(message.contains("rejected [secret]"), "{mode}: {message}");
    assert_eq!(
        payload,
        json!({"code": "auth_[secret]", "message": "rejected [secret]", "retryable": true,
            "detail": {"[secret]": ["[secret]", 7, false, null], "reason": "expired"}}),
        "{mode}"
    );
}

#[test]
fn an_exec_backends_error_and_stderr_mask_delivered_secrets() {
    let temp = tempfile::tempdir().expect("tempdir");
    let run = |script: String| {
        let command = stub_backend(temp.path(), &script);
        tool(Arc::new(secret_spec(command, temp.path())), None)
            .execute(&context(temp.path()), json!({}))
            .expect_err("the backend fails")
    };

    let reply = json!({"ok": false, "error": {
        "code": format!("auth_{CANARY}"),
        "message": format!("rejected {CANARY}"),
        "retryable": true,
        "detail": {CANARY: [CANARY, 7, false, null], "reason": "expired"},
    }});
    let error = run(format!(
        "#!/bin/sh\ncat >/dev/null\nprintf '%s\\n' '{reply}'\n"
    ));
    assert_masked("error reply", &error);
    assert_masked_remote_error("error reply", error);

    let error = run(format!(
        "#!/bin/sh\ncat >/dev/null\necho 'token {CANARY} expired' >&2\nexit 3\n"
    ));
    assert_masked("stderr", &error);
    assert!(
        error.to_string().contains("token [secret] expired"),
        "{error}"
    );
}

#[test]
fn an_mcp_backends_success_and_error_results_mask_delivered_secrets() {
    let temp = tempfile::tempdir().expect("tempdir");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/plugins/mcp-example");
    let mut spec = secret_spec(fixture.join("bin/server.py"), temp.path());
    spec.plugin_root = fixture;
    spec.args.clear();
    spec.timeout_ms = Some(10_000);
    let backend = McpBackend::new(
        Arc::new(spec),
        ["echo", "slow", "crash"]
            .map(|verb| McpExpectedTool {
                verb: verb.into(),
                input_schema: None,
            })
            .to_vec(),
    );
    let mut echo = tool(Arc::new(secret_spec(PathBuf::new(), temp.path())), None);
    echo.verb = "echo".into();
    echo.backend = PluginBackend::Mcp(Arc::new(backend));
    let ctx = ToolContext {
        workspace_root: Some(temp.path().to_path_buf()),
        proc_spawn_environment: Some(vec![
            ("HOME".into(), temp.path().to_string_lossy().into_owned()),
            (
                "PATH".into(),
                std::env::var("PATH").expect("interpreter PATH"),
            ),
        ]),
        ..context(temp.path())
    };
    let call = |mode: &str| echo.execute(&ctx, json!({ "secret_response": mode }));

    let relayed = json!({"message": "echo [secret]", "nested": [{"[secret]": "[secret]"}],
        "count": 7, "retryable": false, "empty": null});
    let successes: [(&str, Value); 4] = [
        ("structured", relayed.clone()),
        ("text_json", relayed),
        ("raw_text", json!("echo [secret]")),
        (
            "content_array",
            json!([{"type": "text", "text": "[secret]"}, {"type": "text", "text": "ordinary"}]),
        ),
    ];
    for (mode, expected) in successes {
        assert_eq!(call(mode).expect("success result"), expected, "{mode}");
    }

    for mode in ["structured_error", "text_error"] {
        let error = call(mode).expect_err("error result");
        assert_masked(mode, &error);
        assert_masked_remote_error(mode, error);
    }
    for mode in ["fallback", "structured_fallback", "rpc_error", "rpc_detail"] {
        let error = call(mode).expect_err("error result");
        assert_masked(mode, &error);
    }
}

#[test]
fn declared_input_schema_is_checked_before_dispatch() {
    let temp = tempfile::tempdir().expect("tempdir");
    let marker = temp.path().join("received");
    let command = stub_backend(
        temp.path(),
        &format!(
            "#!/bin/sh\ncat > '{}'
printf '%s\\n' '{{\"ok\":true,\"output\":{{}}}}'\n",
            marker.display()
        ),
    );
    let mut backend = (*spec(
        command,
        temp.path(),
        PluginPermissions::default(),
        &[PluginGrant::Unsandboxed],
    ))
    .clone();
    backend.sandbox = PluginSandbox::None;
    let mut fixture = tool(Arc::new(backend), None);
    let ctx = context(temp.path());
    let mut set_schema = |schema: Value| {
        fixture.input_schema = Some(schema.clone());
        fixture.compiled_input_schema =
            Some(orbit_tools::plugin::CompiledSchema::compile(schema).expect("schema"));
    };
    set_schema(json!({"type":"object", "properties":{}, "additionalProperties":false}));
    let error = fixture
        .execute(&ctx, json!({"workspace":"x"}))
        .expect_err("extra key refused");
    assert!(
        matches!(error, OrbitError::InvalidInput(_))
            && error.to_string().contains("No named arguments"),
        "{error}"
    );
    assert!(!marker.exists(), "backend must not run");
    fixture
        .execute(&ctx, json!({}))
        .expect("empty input accepted");
    assert!(marker.exists(), "backend ran");
    std::fs::remove_file(&marker).expect("reset marker");
    let named = json!({
        "type": "object", "properties": {"query": {"type": "string"}},
        "required": ["query"], "additionalProperties": false
    });
    fixture.input_schema = Some(named.clone());
    fixture.compiled_input_schema =
        Some(orbit_tools::plugin::CompiledSchema::compile(named).expect("schema"));
    let error = fixture
        .execute(&ctx, json!({"query":"ok", "workspace":"x"}))
        .expect_err("unknown key refused");
    assert!(error.to_string().contains("query"), "{error}");
    let error = fixture
        .execute(&ctx, json!({}))
        .expect_err("required key refused");
    assert!(error.to_string().contains("query"), "{error}");
    assert!(!marker.exists(), "backend must not run for invalid calls");
    fixture
        .execute(&ctx, json!({"query":"ok"}))
        .expect("valid input accepted");
    fixture.input_schema = None;
    fixture.compiled_input_schema = None;
    fixture
        .execute(&ctx, json!({"workspace":"passed through"}))
        .expect("schema-less input accepted");
    let received = std::fs::read_to_string(marker).expect("backend input");
    assert!(received.contains("passed through"), "{received}");
}

#[test]
fn invalid_input_diagnostics_hide_caller_data_and_are_bounded() {
    let temp = tempfile::tempdir().expect("tempdir");
    let mut fixture = tool(
        spec(
            stub_backend(temp.path(), "#!/bin/sh\nexit 1\n"),
            temp.path(),
            PluginPermissions::default(),
            &[PluginGrant::Unsandboxed],
        ),
        None,
    );
    let schema = json!({
        "type": "object", "properties": {"query": {"type": "integer"}},
        "required": ["query"], "additionalProperties": false
    });
    fixture.compiled_input_schema =
        Some(orbit_tools::plugin::CompiledSchema::compile(schema).expect("schema"));
    let secret = "private-caller-content-".repeat(1000);
    let refusal = |input: Value| {
        let message = fixture
            .execute(&context(temp.path()), input)
            .expect_err("invalid")
            .to_string();
        assert!(!message.contains("private-caller-content"), "{message}");
        assert!(message.len() <= 2100, "{}", message.len());
        message
    };
    let wrong_type = refusal(json!({"query":secret}));
    assert!(
        wrong_type.contains("argument 'query' must be of type integer"),
        "{wrong_type}"
    );
    let nested = refusal(json!({"query":{"nested": secret}}));
    assert!(
        nested.contains("argument 'query' must be of type integer"),
        "{nested}"
    );
    let undeclared = refusal(json!({secret.clone(): 1}));
    assert!(undeclared.contains("unexpected argument"), "{undeclared}");
    assert!(
        undeclared.contains("Declared arguments: query."),
        "{undeclared}"
    );
}

#[test]
fn invalid_input_names_the_declared_argument_that_failed() {
    let temp = tempfile::tempdir().expect("tempdir");
    let mut fixture = tool(
        spec(
            stub_backend(temp.path(), "#!/bin/sh\nexit 1\n"),
            temp.path(),
            PluginPermissions::default(),
            &[PluginGrant::Unsandboxed],
        ),
        None,
    );
    // `unevaluatedProperties` needs a draft later than the default Draft 7.
    let schema = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": {
            "query": {"type": "string"},
            "limit": {"type": "integer", "minimum": 1, "maximum": 100},
            "mode": {"type": "string", "enum": ["fast", "deep"]},
            "filter": {
                "type": "object",
                "properties": {"since": {"type": "integer"}},
                "required": ["since"],
                "additionalProperties": false
            },
            "options": {
                "type": "object",
                "properties": {"depth": {"type": "integer"}},
                "unevaluatedProperties": false
            }
        },
        "required": ["query"],
        "additionalProperties": false
    });
    fixture.compiled_input_schema =
        Some(orbit_tools::plugin::CompiledSchema::compile(schema).expect("schema"));
    let ctx = context(temp.path());
    let refusal = |input: Value| {
        fixture
            .execute(&ctx, input)
            .expect_err("invalid")
            .to_string()
    };
    let secret = "private-caller-content";
    let wrong_type = refusal(json!({"query": "ok", "limit": secret}));
    assert!(
        wrong_type.contains("argument 'limit' must be of type integer"),
        "{wrong_type}"
    );
    let above_range = refusal(json!({"query": "ok", "limit": 500}));
    assert!(
        above_range.contains("argument 'limit' must be at most 100"),
        "{above_range}"
    );
    let outside_enum = refusal(json!({"query": "ok", "mode": secret}));
    assert!(
        outside_enum.contains("argument 'mode' must be one of \"fast\", \"deep\""),
        "{outside_enum}"
    );
    let nested = refusal(json!({"query": "ok", "filter": {"since": secret}}));
    assert!(
        nested.contains("argument 'filter' (type object) has a nested value"),
        "{nested}"
    );
    assert!(!nested.contains("since"), "{nested}");
    // A missing or extra property inside an argument is reported against that
    // argument, as a nested type violation is.
    let nested_missing = refusal(json!({"query": "ok", "filter": {}}));
    let nested_extra = refusal(json!({"query": "ok", "filter": {"since": 1, secret: 2}}));
    let nested_unevaluated = refusal(json!({"query": "ok", "options": {secret: 2}}));
    for (message, argument) in [
        (&nested_missing, "filter"),
        (&nested_extra, "filter"),
        (&nested_unevaluated, "options"),
    ] {
        let expected = format!("argument '{argument}' (type object) has a nested value");
        assert!(message.contains(&expected), "{message}");
        for absent in ["since", "required property", "unexpected argument", secret] {
            assert!(!message.contains(absent), "'{absent}' in: {message}");
        }
    }
    let missing = refusal(json!({}));
    assert!(
        missing.contains("required property 'query' is missing"),
        "{missing}"
    );
    let undeclared = refusal(json!({"query": "ok", secret: 1}));
    assert!(undeclared.contains("unexpected argument"), "{undeclared}");
    for message in [
        &wrong_type,
        &above_range,
        &outside_enum,
        &nested,
        &undeclared,
    ] {
        assert!(!message.contains(secret), "{message}");
    }
}

#[test]
fn a_cut_short_declared_argument_list_says_how_many_it_omits() {
    let temp = tempfile::tempdir().expect("tempdir");
    let mut fixture = tool(
        spec(
            stub_backend(temp.path(), "#!/bin/sh\nexit 1\n"),
            temp.path(),
            PluginPermissions::default(),
            &[PluginGrant::Unsandboxed],
        ),
        None,
    );
    let mut properties = serde_json::Map::new();
    for index in 0..18 {
        properties.insert(format!("arg{index:02}"), json!({"type": "string"}));
    }
    let schema = json!({
        "type": "object", "properties": properties, "additionalProperties": false
    });
    fixture.compiled_input_schema =
        Some(orbit_tools::plugin::CompiledSchema::compile(schema).expect("schema"));
    let message = fixture
        .execute(&context(temp.path()), json!({"arg00": 1}))
        .expect_err("invalid")
        .to_string();
    assert!(
        message.contains("argument 'arg00' must be of type string"),
        "{message}"
    );
    assert!(
        message.contains("arg15") && !message.contains("arg16"),
        "{message}"
    );
    assert!(message.contains(", and 2 more."), "{message}");
}

#[test]
fn long_input_refusal_keeps_both_omission_counts_within_byte_limit() {
    let temp = tempfile::tempdir().expect("tempdir");
    let mut fixture = tool(
        spec(
            stub_backend(temp.path(), "#!/bin/sh\nexit 1\n"),
            temp.path(),
            PluginPermissions::default(),
            &[PluginGrant::Unsandboxed],
        ),
        None,
    );
    let long_enum: Vec<String> = (0..20)
        .map(|index| format!("allowed-option-value-{index:02}-padding"))
        .collect();
    let mut properties = serde_json::Map::new();
    let mut payload = serde_json::Map::new();
    let secret = "private-caller-value-8f42";
    for index in 0..18 {
        let name = format!("arg{index:02}");
        properties.insert(name.clone(), json!({"type": "string", "enum": long_enum}));
        if index < 10 {
            payload.insert(name, json!(secret));
        }
    }
    let schema = json!({
        "type": "object", "properties": properties, "additionalProperties": false
    });
    fixture.compiled_input_schema =
        Some(orbit_tools::plugin::CompiledSchema::compile(schema).expect("schema"));
    let message = fixture
        .execute(&context(temp.path()), Value::Object(payload))
        .expect_err("invalid")
        .to_string();
    assert!(!message.contains(secret), "{message}");
    assert!(message.len() <= 2048, "len={} msg={message}", message.len());
    // Declared-argument list omission count survives even when details exceed 2048 bytes.
    assert!(message.contains(", and 2 more."), "{message}");
    // Error omission count survives and matches the exact number of errors left out.
    let marker_start = message
        .find("; and ")
        .unwrap_or_else(|| panic!("missing error omission count: {message}"));
    let rest = &message[marker_start + "; and ".len()..];
    let omitted_str = rest
        .split_whitespace()
        .next()
        .unwrap_or_else(|| panic!("missing omission number: {message}"));
    let omitted: usize = omitted_str
        .parse()
        .unwrap_or_else(|_| panic!("non-numeric omission count '{omitted_str}': {message}"));
    let shown = message[..marker_start].matches("must be one of").count();
    assert_eq!(shown + omitted, 10, "{message}");
    assert!(
        omitted > 2,
        "expected byte limit to drop more than the cap: {message}"
    );
    assert!(
        rest.starts_with(&format!("{omitted} more errors. Declared arguments:")),
        "{message}"
    );
}

/// The cap covers the whole text a caller sees, its `invalid input: ` start
/// included. The details grow by one byte a step, so some step fills it.
#[test]
fn a_refusal_that_fills_the_byte_limit_still_shows_its_omission_count() {
    const LIMIT: usize = 2048;
    let temp = tempfile::tempdir().expect("tempdir");
    let mut fixture = tool(
        spec(
            stub_backend(temp.path(), "#!/bin/sh\nexit 1\n"),
            temp.path(),
            PluginPermissions::default(),
            &[PluginGrant::Unsandboxed],
        ),
        None,
    );
    let mut longest = 0;
    for padding in 2100..2400 {
        let mut properties = serde_json::Map::new();
        let mut payload = serde_json::Map::new();
        for index in 0..18 {
            let name = format!("arg{index:02}");
            let option = "v".repeat(padding / 10 + usize::from(index < padding % 10));
            properties.insert(name.clone(), json!({"enum": [option]}));
            payload.insert(name, json!("refused"));
        }
        fixture.compiled_input_schema = Some(
            orbit_tools::plugin::CompiledSchema::compile(
                json!({"type": "object", "properties": properties}),
            )
            .expect("schema"),
        );
        let message = fixture
            .execute(&context(temp.path()), Value::Object(payload))
            .expect_err("invalid")
            .to_string();
        assert!(
            message.len() <= LIMIT,
            "padding {padding}: {} bytes: {message}",
            message.len()
        );
        assert!(
            message.contains(" more errors. Declared arguments:"),
            "padding {padding}: {message}"
        );
        longest = longest.max(message.len());
    }
    assert_eq!(longest, LIMIT, "no case fills the limit");
}
