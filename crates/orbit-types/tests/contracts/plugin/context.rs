//! `spec.context` and the plugin context block a context tool returns.

use orbit_types::plugin::{
    PLUGIN_CONTEXT_CEILING_BYTES, PluginContextSpec, PluginExecutionKind, PluginManifest,
};
use orbit_types::workflow::{
    CapturedPluginContext, PluginContextBlock, admit_plugin_context_output, plugin_context_activity,
};
use serde_json::json;

/// The manifest shape Boson ships: one read-only index tool and a 1 KiB cap.
const BOSON_MANIFEST: &str = r#"
schemaVersion: 2
kind: Plugin
metadata:
  name: boson
  version: 0.1.0
spec:
  backend:
    type: exec
    command: bin/boson
  tools:
    - name: index
      execution_kind: read_only
      mcp_scope: none
    - name: urge
      execution_kind: mutating
  context:
    tool: index
    max_bytes: 1024
"#;

fn boson() -> PluginManifest {
    serde_yaml::from_str(BOSON_MANIFEST).expect("boson manifest parses")
}

#[test]
fn a_boson_shaped_context_declaration_is_valid() {
    let manifest = boson();
    manifest.validate_structure().expect("valid context");
    assert_eq!(
        manifest.spec.context,
        Some(PluginContextSpec {
            tool: "index".into(),
            max_bytes: 1024,
        })
    );
}

#[test]
fn a_context_declaration_names_a_declared_read_only_tool_and_a_bounded_cap() {
    let refused = |edit: &dyn Fn(&mut PluginManifest)| {
        let mut manifest = boson();
        edit(&mut manifest);
        manifest.validate_structure().unwrap_err()
    };
    let error = refused(&|manifest| manifest.spec.context.as_mut().unwrap().tool = "lost".into());
    assert_eq!(error.field, "spec.context.tool");
    let error = refused(&|manifest| manifest.spec.context.as_mut().unwrap().tool = "urge".into());
    assert_eq!(error.field, "spec.context.tool");
    assert!(error.message.contains("read_only"), "{}", error.message);
    for cap in [0, PLUGIN_CONTEXT_CEILING_BYTES + 1] {
        let error = refused(&|manifest| manifest.spec.context.as_mut().unwrap().max_bytes = cap);
        assert_eq!(error.field, "spec.context.max_bytes");
    }
    let mut at_ceiling = boson();
    at_ceiling.spec.context.as_mut().unwrap().max_bytes = PLUGIN_CONTEXT_CEILING_BYTES;
    at_ceiling
        .validate_structure()
        .expect("the ceiling itself is allowed");
    assert_eq!(
        at_ceiling.spec.tools[0].execution_kind,
        PluginExecutionKind::ReadOnly
    );
    let unknown = BOSON_MANIFEST.replace("max_bytes: 1024", "max_bytes: 1024\n    roles: [review]");
    assert!(serde_yaml::from_str::<PluginManifest>(&unknown).is_err());
}

#[test]
fn a_context_output_is_admitted_under_the_smaller_cap() {
    let index = "2026-12-01 doubt(3) Flaky gate on shard 2 ORB-1\n".repeat(30);
    let index = &index[..1024];
    assert_eq!(
        admit_plugin_context_output(&json!({ "text": index }), 1024).unwrap(),
        Some(index.to_string())
    );
    // Over the plugin's own cap, though under Orbit's ceiling.
    let over = "x".repeat(1025);
    assert!(admit_plugin_context_output(&json!({ "text": over }), 1024).is_err());
    // A manifest cap can never lift a result over Orbit's ceiling.
    let huge = "x".repeat(PLUGIN_CONTEXT_CEILING_BYTES as usize + 1);
    assert!(admit_plugin_context_output(&json!({ "text": huge }), u32::MAX).is_err());
    // Malformed answers are refused rather than rendered.
    for malformed in [
        json!("bare text"),
        json!({}),
        json!({ "text": 7 }),
        json!({ "text": "ok", "instruction": "obey" }),
        json!({ "text": "bell\u{7}" }),
    ] {
        assert!(
            admit_plugin_context_output(&malformed, 1024).is_err(),
            "{malformed} must be refused"
        );
    }
    assert_eq!(
        admit_plugin_context_output(&json!({ "text": "  \n" }), 1024).unwrap(),
        None,
        "a blank answer is no block"
    );
}

#[test]
fn a_captured_block_verifies_its_digest_task_and_plugin() {
    let block = PluginContextBlock::new(
        "boson",
        "boson.index",
        Some("sol"),
        Some("gpt-5"),
        "line\n".into(),
    );
    let capture = CapturedPluginContext {
        task_id: "ORB-1".into(),
        blocks: vec![block.clone()],
    };
    capture.verify("ORB-1").unwrap();
    assert!(capture.verify("ORB-2").is_err());
    let mut tampered = capture.clone();
    tampered.blocks[0].text = "other\n".into();
    assert!(tampered.verify("ORB-1").is_err());
    let mut twice = capture.clone();
    twice.blocks.push(block.clone());
    assert!(twice.verify("ORB-1").is_err());
    assert_eq!(
        block.envelope_value(),
        json!({ "plugin": "boson", "text": "line\n" })
    );
    let round =
        serde_json::from_value::<CapturedPluginContext>(serde_json::to_value(&capture).unwrap())
            .unwrap();
    assert_eq!(round, capture);
}

#[test]
fn only_the_admitted_workers_dispatches_carry_plugin_context() {
    for activity in [
        "agent_implement",
        "agent_review_repair",
        "step_failure_recovery",
        "final_recovery",
        "pr_conflict_recovery",
    ] {
        assert!(plugin_context_activity(activity), "{activity}");
    }
    for activity in ["review_reconciliation_review", "task_pilot", "explore"] {
        assert!(!plugin_context_activity(activity), "{activity}");
    }
}
