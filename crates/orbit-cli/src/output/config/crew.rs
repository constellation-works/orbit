use orbit_config::{ConfigValueSourceKind, EffectiveConfigValue};
use serde_json::Value as JsonValue;
use std::collections::BTreeMap;
use std::fmt::Write as _;

use super::text::{ConfigShow, HEADING_WIDTH, NO_VALUE, SectionRows, render_value};

struct CrewRow {
    name: String,
    /// `true` / `false`: every crew row carries its effective enabled state.
    enabled: String,
    layer: String,
    provider: String,
    model: String,
    effort: String,
    tags: String,
    description: String,
    /// `env` entries (`NAME` / `NAME=SOURCE`, names only), empty when none.
    env: String,
    /// Which `workflow.*` keys point at this crew.
    annotation: String,
}

impl CrewRow {
    fn cells(&self) -> [String; 7] {
        [
            self.name.clone(),
            self.enabled.clone(),
            self.layer.clone(),
            self.provider.clone(),
            self.model.clone(),
            self.effort.clone(),
            self.tags.clone(),
        ]
    }
}

/// The `Crew purposes:` block `orbit config show` prints.
pub(super) fn crew_purposes_text(view: &JsonValue) -> String {
    let mut text = String::from("\nCrew purposes:\n");
    for row in view.as_array().into_iter().flatten() {
        let field = |name: &str| row[name].as_str().unwrap_or("-");
        let pool = row["pool"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(JsonValue::as_str)
            .collect::<Vec<_>>()
            .join(", ");
        let line = if row["configured"].as_bool() == Some(true) {
            format!("{pool} ({}, {})", field("key"), field("source"))
        } else if field("resolved_from") == field("key") {
            format!("none ({} is empty or unset)", field("key"))
        } else if row["source"].is_null() {
            format!("unset; falls back to {}", field("resolved_from"))
        } else if pool.is_empty() {
            format!(
                "unset; falls back to {} (empty, so workflow.default_crew)",
                field("resolved_from")
            )
        } else {
            format!(
                "unset; falls back to {} [{pool}] ({})",
                field("resolved_from"),
                field("source")
            )
        };
        text.push_str(&format!("  {}: {line}\n", field("purpose")));
    }
    text
}

pub(super) fn write_crews(
    out: &mut ConfigShow,
    values: &[EffectiveConfigValue],
    section: &SectionRows,
) {
    let crews = crew_table(values);
    if crews.is_empty() {
        let _ = writeln!(
            out,
            "{:<HEADING_WIDTH$} {} — none defined",
            section.section.title(),
            section.section.blurb()
        );
        return;
    }
    let layers = crews
        .iter()
        .map(|crew| crew.layer.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    let origin = if layers.len() == 1 {
        layers
            .iter()
            .next()
            .map(|layer| format!("all from {layer}"))
            .unwrap_or_default()
    } else {
        format!(
            "from {}",
            layers.into_iter().collect::<Vec<_>>().join(" and ")
        )
    };
    // Disabled crews stay listed; the heading says how many dispatch refuses.
    let disabled = crews.iter().filter(|crew| crew.enabled == "false").count();
    let disabled = if disabled == 0 {
        String::new()
    } else {
        format!(" ({disabled} disabled)")
    };
    let _ = writeln!(
        out,
        "{:<HEADING_WIDTH$} {} defined{disabled}, {origin}",
        section.section.title(),
        crews.len()
    );

    let columns: [&str; 7] = [
        "NAME", "ENABLED", "FROM", "PROVIDER", "MODEL", "EFFORT", "TAGS",
    ];
    let mut widths = columns.map(|column| column.chars().count());
    for crew in &crews {
        for (index, cell) in crew.cells().iter().enumerate() {
            widths[index] = widths[index].max(cell.chars().count());
        }
    }
    let write_cells = |out: &mut ConfigShow, cells: &[String; 7], trailing: &str| {
        let mut line = String::new();
        for (index, cell) in cells.iter().enumerate() {
            let _ = write!(line, "  {:<width$}", cell, width = widths[index]);
        }
        if let Some(trailing) = trailing.strip_prefix("  ") {
            let _ = write!(out, "{line}  ");
            out.mark_trailing_column();
            let _ = writeln!(out, "{trailing}");
        } else {
            let _ = writeln!(out, "{}", line.trim_end());
        }
    };
    write_cells(out, &columns.map(str::to_string), "  DESCRIPTION");
    for crew in &crews {
        let mut trailing = String::new();
        if !crew.description.is_empty() {
            let _ = write!(trailing, "  {}", crew.description);
        }
        if !crew.env.is_empty() {
            let _ = write!(trailing, "  env {}", crew.env);
        }
        if !crew.annotation.is_empty() {
            let _ = write!(trailing, "  ← {}", crew.annotation);
        }
        write_cells(out, &crew.cells(), &trailing);
    }
}

/// One row per crew, folded from the per-field `crews.<name>.<field>` values.
fn crew_table(values: &[EffectiveConfigValue]) -> Vec<CrewRow> {
    let referenced = |key: &str| {
        values
            .iter()
            .find(|entry| entry.key == key)
            .and_then(|entry| entry.value.as_str().map(str::to_string))
    };
    let default_crew = referenced("workflow.default_crew");

    let mut fields: BTreeMap<String, BTreeMap<String, (String, ConfigValueSourceKind)>> =
        BTreeMap::new();
    for entry in values {
        let Some(rest) = entry.key.strip_prefix("crews.") else {
            continue;
        };
        let Some((name, field)) = rest.rsplit_once('.') else {
            continue;
        };
        fields.entry(name.to_string()).or_default().insert(
            field.to_string(),
            (render_value(&entry.value), entry.source.kind()),
        );
    }

    fields
        .into_iter()
        .map(|(name, crew)| {
            let cell = |field: &str| {
                crew.get(field)
                    .map(|(value, _)| value.clone())
                    // An empty list is nothing configured, not a value of "[]".
                    .filter(|value| value != "[]")
                    .unwrap_or_else(|| NO_VALUE.to_string())
            };
            // Every crew has built-in projections for the fields it omits, so
            // only the layers that actually define a field are provenance.
            let mut layers = crew
                .values()
                .map(|(_, kind)| kind.label())
                .filter(|label| *label != ConfigValueSourceKind::BuiltIn.label())
                .collect::<Vec<_>>();
            layers.sort_unstable();
            layers.dedup();
            if layers.is_empty() {
                layers.push(ConfigValueSourceKind::BuiltIn.label());
            }
            let mut annotation = Vec::new();
            if default_crew.as_deref() == Some(name.as_str()) {
                annotation.push("workflow.default_crew");
            }
            // A human crew has no provider or model: it names an operator.
            let human = crew
                .get("kind")
                .is_some_and(|(kind, _)| kind == orbit_types::identity::HUMAN_CREW_KIND);
            if human {
                annotation.push("human crew: operator work, never dispatched");
            }
            CrewRow {
                name,
                enabled: cell("enabled"),
                layer: layers.join("+"),
                provider: if human {
                    orbit_types::identity::HUMAN_CREW_KIND.to_string()
                } else {
                    cell("provider")
                },
                model: cell("model"),
                effort: cell("effort"),
                tags: cell("tags"),
                description: crew
                    .get("description")
                    .map(|(value, _)| value.clone())
                    .filter(|value| value != NO_VALUE)
                    .unwrap_or_default(),
                env: crew
                    .get("env")
                    .map(|(value, _)| value.clone())
                    .unwrap_or_default(),
                annotation: annotation.join(", "),
            }
        })
        .collect()
}
