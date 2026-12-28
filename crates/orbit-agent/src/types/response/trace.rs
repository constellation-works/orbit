use orbit_types::telemetry::InvocationTrace;
use serde_json::Value;
use std::collections::BTreeMap;

use super::tool_calls::extract_tool_calls;
use super::usage::{sum_usage, top_level_model_usage_since_last_result};

pub(super) fn extract_invocation_trace(documents: &[Value], duration_ms: u64) -> InvocationTrace {
    let usage = sum_usage(documents);
    let tool_calls = extract_tool_calls(documents);
    InvocationTrace {
        usage,
        tool_calls,
        // The caller knows whether the capture it parsed was cut short.
        tool_calls_incomplete: false,
        duration_ms,
        provider_model: extract_provider_model(documents),
        provider_cost_usd: extract_provider_cost_usd(documents),
        long_prompt_requests: None,
    }
}

fn extract_provider_model(documents: &[Value]) -> Option<String> {
    let since_last_maps: Vec<_> = documents
        .iter()
        .filter_map(top_level_model_usage_since_last_result)
        .collect();
    if !since_last_maps.is_empty() {
        return select_claude_model_across(&since_last_maps);
    }

    documents.iter().rev().find_map(|document| {
        let object = document.as_object()?;

        if let Some(model_usage) = object.get("modelUsage").and_then(Value::as_object) {
            return select_claude_model_across(&[model_usage]);
        }

        object
            .get("stats")
            .and_then(Value::as_object)
            .and_then(|stats| stats.get("models"))
            .and_then(Value::as_object)
            .and_then(select_single_model)
    })
}

fn select_claude_model_across(maps: &[&serde_json::Map<String, Value>]) -> Option<String> {
    let mut costs: BTreeMap<&str, Option<f64>> = BTreeMap::new();
    for map in maps {
        for (model, usage) in *map {
            let cost = usage
                .as_object()
                .and_then(|fields| fields.get("costUSD"))
                .and_then(Value::as_f64);
            costs
                .entry(model.as_str())
                .and_modify(|total| {
                    *total = match (*total, cost) {
                        (Some(acc), Some(add)) => Some(acc + add),
                        _ => None,
                    };
                })
                .or_insert(cost);
        }
    }
    if costs.len() == 1 {
        let model = costs.keys().next()?.trim();
        return (!model.is_empty()).then(|| model.to_string());
    }

    let ranked = costs
        .into_iter()
        .map(|(model, cost)| Some((model, cost?)))
        .collect::<Option<Vec<_>>>()?;
    let mut ranked = ranked.into_iter();
    let (best_model, best_cost) = ranked.next()?;
    let mut tied = false;
    let (best_model, _) = ranked.fold((best_model, best_cost), |best, candidate| {
        if candidate.1 > best.1 {
            tied = false;
            candidate
        } else {
            if candidate.1 == best.1 {
                tied = true;
            }
            best
        }
    });

    (!tied).then(|| best_model.to_string())
}

fn select_single_model(models: &serde_json::Map<String, Value>) -> Option<String> {
    let mut keys = models.keys();
    let model = keys.next()?.trim();
    (keys.next().is_none() && !model.is_empty()).then(|| model.to_string())
}

fn extract_provider_cost_usd(documents: &[Value]) -> Option<f64> {
    let mut saw_since_last = false;
    let mut total_cost = 0.0_f64;
    let mut cost_complete = true;
    for since_last in documents
        .iter()
        .filter_map(top_level_model_usage_since_last_result)
    {
        saw_since_last = true;
        for entry in since_last.values() {
            if let Some(cost) = entry
                .as_object()
                .and_then(|fields| fields.get("costUSD"))
                .and_then(Value::as_f64)
            {
                total_cost += cost;
            } else {
                cost_complete = false;
            }
        }
    }
    if saw_since_last {
        return cost_complete.then_some(total_cost);
    }

    documents.iter().rev().find_map(|document| {
        document
            .as_object()?
            .get("total_cost_usd")
            .and_then(Value::as_f64)
    })
}
