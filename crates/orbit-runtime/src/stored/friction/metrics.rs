//! Friction family and rate metrics for the stats projection.

use chrono::{Datelike, TimeZone, Utc};
use orbit_common::OrbitError;
use orbit_store::contract::FrictionCounts;
use orbit_types::identity::{
    all_agent_families, infer_agent_family_from_model, normalize_optional_attribution_label,
};
use orbit_types::task::{Task, TaskStatus};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

use super::WorkspaceFrictions;

impl WorkspaceFrictions {
    /// The `orbit.friction.stats` projection, computed entirely from SQL
    /// aggregates plus the caller's task attribution.
    pub fn stats(&self, tasks: &[Task]) -> Result<Value, OrbitError> {
        let tasks_done = completed_tasks_by_family(tasks);
        self.stats_with_family_counts(&tasks_done)
    }

    /// The `orbit.friction.stats` projection using pre-aggregated completed
    /// task counts per agent family, so cached stats refreshes do not re-scan
    /// every completed task envelope.
    pub fn stats_with_family_counts(
        &self,
        tasks_done: &BTreeMap<String, u64>,
    ) -> Result<Value, OrbitError> {
        let (month_start, next_month_start) = current_month()?;
        let snapshot = self.store.read()?;
        let records = snapshot.friction();
        Ok(render_stats(
            FrictionCounts {
                by_status: records.counts_by_status(&self.workspace_id)?,
                resolved_this_month: records.resolved_in_window(
                    &self.workspace_id,
                    month_start,
                    next_month_start,
                )?,
                by_model: records.counts_by_model(&self.workspace_id)?,
                by_tag_and_model: records.counts_by_tag_and_model(&self.workspace_id)?,
            },
            Some(tasks_done),
        ))
    }
}

/// Current UTC resolution window.
pub fn current_month() -> Result<(chrono::DateTime<Utc>, chrono::DateTime<Utc>), OrbitError> {
    let now = Utc::now();
    let month_start = Utc
        .with_ymd_and_hms(now.year(), now.month(), 1, 0, 0, 0)
        .single()
        .ok_or_else(|| OrbitError::Store("compute current friction month".to_string()))?;
    let (next_year, next_month) = if now.month() == 12 {
        (now.year() + 1, 1)
    } else {
        (now.year(), now.month() + 1)
    };
    let next_month_start = Utc
        .with_ymd_and_hms(next_year, next_month, 1, 0, 0, 0)
        .single()
        .ok_or_else(|| OrbitError::Store("compute next friction month".to_string()))?;

    Ok((month_start, next_month_start))
}

/// Format legacy or shared aggregate inputs. A missing denominator yields counts only.
pub fn render_stats(counts: FrictionCounts, tasks_done: Option<&BTreeMap<String, u64>>) -> Value {
    let FrictionCounts {
        by_status,
        resolved_this_month,
        by_model,
        by_tag_and_model,
    } = counts;
    let mut frictions_by_family: BTreeMap<String, u64> = BTreeMap::new();
    let mut families = BTreeSet::new();
    for entry in &by_model {
        let family = friction_family_key(&entry.model);
        families.insert(family.clone());
        *frictions_by_family.entry(family).or_insert(0) += entry.count;
    }
    let mut frictions_by_tag_family: BTreeMap<String, BTreeMap<String, u64>> = BTreeMap::new();
    for (tag, model, count) in by_tag_and_model {
        let family = friction_family_key(&model);
        families.insert(family.clone());
        *frictions_by_tag_family
            .entry(tag)
            .or_default()
            .entry(family)
            .or_insert(0) += count;
    }
    if let Some(tasks_done) = tasks_done {
        families.extend(tasks_done.keys().cloned());
    }
    families.extend(known_family_keys());

    let mut by_family = serde_json::Map::new();
    for family in &families {
        let frictions = frictions_by_family.get(family).copied().unwrap_or(0);
        by_family.insert(family.clone(), rate_row(frictions, tasks_done, family));
    }

    let mut by_tag = serde_json::Map::new();
    for (tag, by_family_counts) in frictions_by_tag_family {
        let mut tag_map = serde_json::Map::new();
        for family in &families {
            let frictions = by_family_counts.get(family).copied().unwrap_or(0);
            tag_map.insert(family.clone(), rate_row(frictions, tasks_done, family));
        }
        by_tag.insert(tag, Value::Object(tag_map));
    }

    json!({
        "total": by_status.values().sum::<u64>(),
        "open": by_status.get("open").copied().unwrap_or(0),
        "triaged": by_status.get("triaged").copied().unwrap_or(0),
        "resolved": by_status.get("resolved").copied().unwrap_or(0),
        "resolved_this_month": resolved_this_month,
        "by_family": Value::Object(by_family),
        "by_tag": Value::Object(by_tag),
    })
}

/// Aggregate completed (`Done` / `Archived`) task counts by normalized agent family.
pub fn completed_tasks_by_family(tasks: &[Task]) -> BTreeMap<String, u64> {
    let mut counts = BTreeMap::new();
    for task in tasks {
        if !matches!(task.status, TaskStatus::Done | TaskStatus::Archived) {
            continue;
        }
        let Some(model) = normalize_optional_attribution_label(
            task.implemented_by.as_deref(),
            task.implemented_by.as_deref(),
        ) else {
            continue;
        };
        *counts.entry(friction_family_key(&model)).or_insert(0) += 1;
    }
    counts
}

fn friction_family_key(value: &str) -> String {
    let normalized = normalize_optional_attribution_label(Some(value), None).unwrap_or_default();
    infer_agent_family_from_model(&normalized).unwrap_or(normalized)
}

fn known_family_keys() -> impl Iterator<Item = String> {
    all_agent_families()
        .into_iter()
        .map(|family| family.to_string())
}

fn rate_row(frictions: u64, denominator: Option<&BTreeMap<String, u64>>, family: &str) -> Value {
    let Some(denominator) = denominator else {
        return json!({ "frictions": frictions });
    };
    let tasks_done = denominator.get(family).copied().unwrap_or(0);
    let rate = if tasks_done == 0 {
        json!("n/a")
    } else {
        let raw = (frictions as f64) * 10.0 / (tasks_done as f64);
        json!((raw * 10.0).round() / 10.0)
    };
    json!({
        "frictions": frictions,
        "tasks_done": tasks_done,
        "frictions_per_10_tasks": rate,
    })
}
