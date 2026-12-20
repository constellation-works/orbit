#![allow(missing_docs)]

use std::sync::Arc;

use crate::template::{TemplateContext, render};

fn error_of(template: &str, ctx: &TemplateContext) -> String {
    render(template, ctx).unwrap_err().to_string()
}

#[test]
fn item_without_bound_item_names_item_namespace_and_token() {
    let ctx = TemplateContext::default();
    for token in ["item", "item.x"] {
        let template = format!("{{{{{token}}}}}");
        let message = error_of(&template, &ctx);
        assert!(message.contains("no item is bound"), "{token}: {message}");
        assert!(
            message.contains(&format!("'{token}'")),
            "{token}: {message}"
        );
        assert!(
            !message.contains("requires an object input"),
            "{token}: {message}"
        );
    }
}

#[test]
fn missing_item_key_names_item_namespace_and_full_token() {
    let ctx = TemplateContext {
        item: Some(serde_json::json!({ "id": 1 })),
        ..TemplateContext::default()
    };
    let message = error_of("{{item.missing}}", &ctx);
    assert!(
        message.contains("missing item value for 'item.missing'"),
        "{message}"
    );
}

#[test]
fn missing_steps_key_names_steps_namespace_and_full_token() {
    let mut ctx = TemplateContext::default();
    Arc::make_mut(&mut ctx.steps).insert(
        "plan".to_string(),
        serde_json::json!({ "output": { "other": 1 } }),
    );
    let message = error_of("{{steps.plan.output.x}}", &ctx);
    assert!(
        message.contains("missing steps value for 'steps.plan.output.x'"),
        "{message}"
    );
}

#[test]
fn missing_input_key_names_input_namespace_and_full_token() {
    let ctx = TemplateContext::default();
    let message = error_of("{{input.foo}}", &ctx);
    assert!(
        message.contains("missing input value for 'input.foo'"),
        "{message}"
    );
}

#[test]
fn bound_item_and_step_values_still_render() {
    let mut ctx = TemplateContext {
        item: Some(serde_json::json!({ "id": "a" })),
        ..TemplateContext::default()
    };
    Arc::make_mut(&mut ctx.steps).insert(
        "plan".to_string(),
        serde_json::json!({ "output": { "x": "done" } }),
    );
    assert_eq!(render("{{item.id}}", &ctx).unwrap(), "a");
    assert_eq!(render("{{steps.plan.output.x}}", &ctx).unwrap(), "done");

    let scalar_ctx = TemplateContext {
        item: Some(serde_json::json!("value")),
        ..TemplateContext::default()
    };
    assert_eq!(render("{{item}}", &scalar_ctx).unwrap(), "value");
}
