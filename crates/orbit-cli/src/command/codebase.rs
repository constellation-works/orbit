//! The codebase analytics CLI, derived from the codebase operation registry.
//!
//! All verbs call the read-only `orbit.codebase.*` tools, so `--json` is the
//! payload the dashboard's Codebase view reads. What is left here is the text
//! rendering: each ranking's leading rows and the regression breakdowns for
//! `analytics`, one path's standings with the tasks behind every count for
//! `show`, and co-change measures for `related`.

use clap::Args;
use orbit_common::governance::codebase::CodebaseVerb;
use orbit_core::Core;
use orbit_core::app::codebase::{self, Command, Input};
use serde_json::Value;
use std::fmt::Write as _;

use super::operation_args::Invocation;
use crate::command::{CommandOut, ExecuteCore, Payload};
use crate::output::common::payload::Block;
use crate::output::common::table::{Column, Table};

/// Rows of each ranking the text view shows; `--json` carries every row the
/// payload ranks.
const TEXT_ROWS: usize = 10;

/// The dimensions a regression is broken down and filtered by.
const REGRESSION_DIMENSIONS: [&str; 4] = ["nature", "escape", "layer", "detected_by"];

/// The path rankings in the dashboard's order.
const PATH_RANKINGS: &[Ranking] = &[
    Ranking {
        key: "regressions",
        label: "Regressions",
        numerator: "done tasks a later task regressed with a recorded site under it",
        denominator: "done tasks that declared it or were sited there",
    },
    Ranking {
        key: "footprint_misses",
        label: "Footprint misses",
        numerator: "tasks that widened onto it mid-run",
        denominator: "tasks that declared it",
    },
    Ranking {
        key: "blocked",
        label: "Blocked by a run",
        numerator: "tasks a run failure blocked",
        denominator: "tasks that declared it",
    },
    Ranking {
        key: "rejected",
        label: "Rejected after a run",
        numerator: "tasks rejected after a run",
        denominator: "tasks with a run that declared it",
    },
    Ranking {
        key: "lock_contention",
        label: "Lock contention",
        numerator: "requesters refused a lock on it",
        denominator: "requesters that reserved or were refused it",
    },
];

/// A path ranking as the text views name it.
struct Ranking {
    key: &'static str,
    label: &'static str,
    /// What the numerator counts.
    numerator: &'static str,
    /// What the denominator counts.
    denominator: &'static str,
}

#[derive(Args)]
#[command(about = orbit_common::governance::codebase::CODEBASE.cli_about)]
pub struct CodebaseCommand {
    #[command(subcommand)]
    pub command: Invocation<CodebaseVerb>,
}

impl ExecuteCore for CodebaseCommand {
    fn execute(self, core: &Core) -> CommandOut {
        let Invocation { spec, input } = self.command;
        let value =
            codebase::exec(core, Command::Operation(spec.verb, Input::new(input)))?.into_value()?;
        let blocks = match spec.verb {
            CodebaseVerb::Analytics => analytics_blocks(&value),
            CodebaseVerb::Show => show_blocks(&value),
            CodebaseVerb::Related => related_blocks(&value),
        };
        Ok(Payload::blocks(value, blocks).into())
    }
}

fn analytics_blocks(value: &Value) -> Vec<Block> {
    let mut blocks = vec![Block::prose(selection_line(value))];

    let overlap = &value["overlap"];
    blocks.push(Block::prose(format!(
        "\nIn several rankings: {} of {} ranked paths",
        rows(overlap).len(),
        count(&overlap["ranked_paths"]),
    )));
    let mut table = Table::new(vec![
        Column::new("PATH").path(),
        Column::new("RANKINGS"),
        Column::new("TOP RATE").number(),
    ])
    .empty_message("no path is in more than one ranking");
    for row in rows(overlap).iter().take(TEXT_ROWS) {
        let rankings = row["rankings"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(ranking_label)
            .collect::<Vec<_>>()
            .join(", ");
        table.add_row(vec![marked_path(row), rankings, percent(&row["top_rate"])]);
    }
    blocks.push(Block::table(table));

    for ranking in PATH_RANKINGS {
        let section = &value[ranking.key];
        let ranked = rows(section);
        blocks.push(Block::prose(format!(
            "\n{}: {} ÷ {} ({} below minimum support)\n{}",
            ranking.label,
            ranking.numerator,
            ranking.denominator,
            count(&section["below_support"]),
            coverage_line(&section["coverage"], ranked.len().saturating_sub(TEXT_ROWS),),
        )));
        let mut table = rate_table("PATH");
        for (index, row) in ranked.iter().take(TEXT_ROWS).enumerate() {
            table.add_row(rate_row(index, marked_path(row), row));
        }
        blocks.push(Block::table(table));
        if ranking.key == "regressions" {
            blocks.extend(regression_blocks(section));
        }
    }

    let coupling = &value["change_coupling"];
    let ranked_coupling = rows(coupling);
    blocks.push(Block::prose(format!(
        "\nChange coupling: reserved together ÷ reserved either ({} pairs below minimum support)\n{}",
        count(&coupling["below_support"]),
        coverage_line(
            &coupling["coverage"],
            ranked_coupling.len().saturating_sub(TEXT_ROWS),
        ),
    )));
    let mut table = Table::new(vec![
        Column::new("#").number(),
        Column::new("PATHS").path_pair(),
        Column::new("ABSENT MEMBER").fixed().keep_when_uniform(true),
        Column::new("RATE").number(),
        Column::new("COUNT").number(),
    ])
    .empty_message("nothing reaches the minimum support in this window");
    for (index, row) in ranked_coupling.iter().take(TEXT_ROWS).enumerate() {
        let paths: Vec<&str> = row["paths"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let is_absent = |path: &str| {
            row["absent_paths_at_head"]
                .as_array()
                .is_some_and(|missing| missing.iter().any(|item| item.as_str() == Some(path)))
        };
        let first_absent = paths.first().is_some_and(|path| is_absent(path));
        let second_absent = paths.get(1).is_some_and(|path| is_absent(path));
        let absent_member = match (first_absent, second_absent) {
            (false, false) => "NONE",
            (true, false) => "FIRST",
            (false, true) => "SECOND",
            (true, true) => "BOTH",
        };
        let paths = paths
            .into_iter()
            .map(|path| {
                if is_absent(path) {
                    format!("{path} [absent at HEAD]")
                } else {
                    path.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join(" <-> ");
        table.add_row(vec![
            (index + 1).to_string(),
            paths,
            absent_member.to_string(),
            percent(&row["rate"]),
            fraction(row),
        ]);
    }
    blocks.push(Block::table(table));

    blocks.push(Block::prose(format!(
        "\nShowing up to {TEXT_ROWS} rows per ranking; --json carries up to {} and the \
         regression cross-tabs. Follow a path to its tasks with `orbit codebase show <path>`.",
        count(&value["row_limit"]),
    )));
    if value["rollup"] == "file" {
        blocks.push(Block::prose("Paths marked absent at HEAD are missing from the checkout; use --rollup dir for directory history."));
    }
    blocks
}

/// The regression links of the window by nature, escape, fix layer and
/// detector, and the regressed tasks' crew and complexity rates.
fn regression_blocks(section: &Value) -> Vec<Block> {
    let mut out = format!(
        "\nRegression links: {} of {} match the filter, on {} regressed tasks",
        count(&section["matching_links"]),
        count(&section["links"]),
        count(&section["regressed"]),
    );
    for dimension in REGRESSION_DIMENSIONS {
        let values: Vec<String> = section["breakdowns"][dimension]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|entry| entry["links"].as_u64().unwrap_or(0) > 0)
            .map(|entry| format!("{} {}", text(&entry["value"]), count(&entry["links"])))
            .collect();
        let values = if values.is_empty() {
            "none".to_string()
        } else {
            values.join(", ")
        };
        let _ = write!(out, "\n  {dimension}: {values}");
    }
    let unsited = &section["unsited"];
    let _ = write!(
        out,
        "\n  attributed by: {} · {} regressed tasks ({} links) have no recorded sites and are \
         not attributed to paths",
        text(&section["attribution"]),
        count(&unsited["tasks"]),
        count(&unsited["links"]),
    );
    let mut blocks = vec![Block::prose(out)];
    for (slice, heading) in [("crew", "CREW"), ("complexity", "COMPLEXITY")] {
        let rates = &section[format!("by_{slice}")];
        blocks.push(Block::prose(format!(
            "\nRegressed done tasks by {slice} ({} below minimum support)\n{}",
            count(&rates["below_support"]),
            coverage_line(&rates["coverage"], 0),
        )));
        let mut table = rate_table(heading);
        for (index, row) in rows(rates).iter().enumerate() {
            table.add_row(rate_row(index, text(&row[slice]), row));
        }
        blocks.push(Block::table(table));
    }
    blocks
}

fn show_blocks(value: &Value) -> Vec<Block> {
    let rankings = &value["rankings"];
    let mut blocks = vec![Block::text(format!(
        "{}\n{}",
        marked_path(value),
        selection_line(value)
    ))];
    if value["absent_at_head"] == true {
        blocks.push(Block::prose(
            "Path absent at HEAD; use --rollup dir for directory history.",
        ));
    }

    let mut table = Table::new(vec![
        Column::new("RANKING").fixed(),
        Column::new("RANK").fixed(),
        Column::new("RATE").number(),
        Column::new("COUNT").number(),
    ]);
    for ranking in PATH_RANKINGS {
        let row = &rankings[ranking.key];
        if row.is_null() {
            table.add_row(vec![
                ranking.label.to_string(),
                "-".into(),
                "-".into(),
                "-".into(),
            ]);
            continue;
        }
        let rank = match row["rank"].as_u64() {
            Some(rank) => format!("#{rank}"),
            None if row["below_support"] == true => "below support".into(),
            None => "-".into(),
        };
        table.add_row(vec![
            ranking.label.to_string(),
            rank,
            percent(&row["rate"]),
            fraction(row),
        ]);
    }
    blocks.push(Block::table(table));

    let mut out = String::new();
    for ranking in PATH_RANKINGS {
        let row = &rankings[ranking.key];
        if ranking.key == "lock_contention" {
            let contenders = strings(&row["contenders"]);
            if !contenders.is_empty() {
                let _ = writeln!(
                    out,
                    "\n{}: {} ({})\n  {}",
                    ranking.label,
                    ranking.numerator,
                    contenders.len(),
                    contenders.join(", ")
                );
            }
            continue;
        }
        write_tasks(&mut out, ranking.label, ranking.numerator, &row["tasks"]);
        if ranking.key == "regressions" && !row.is_null() {
            write_sites(&mut out, row);
        }
        if ranking.key == "blocked" {
            write_tasks(
                &mut out,
                ranking.label,
                "tasks blocked with no cause found",
                &row["unclassified_tasks"],
            );
        }
    }

    let coupling = &rankings["change_coupling"];
    let pairs = coupling["pairs"].as_array().cloned().unwrap_or_default();
    let _ = writeln!(
        out,
        "\nChange coupling: {} pairs at minimum support (reserved {} times)",
        pairs.len(),
        count(&coupling["reservations"]),
    );
    let path = text(&value["path"]);
    for pair in &pairs {
        let other = strings(&pair["paths"])
            .into_iter()
            .find(|candidate| *candidate != path)
            .unwrap_or_default();
        let label = if strings(&pair["absent_paths_at_head"]).contains(&other) {
            format!("{other} [absent at HEAD]")
        } else {
            other
        };
        let _ = writeln!(
            out,
            "  #{} {label}  {} ({})",
            count(&pair["rank"]),
            percent(&pair["rate"]),
            fraction(pair),
        );
        let requesters = strings(&pair["requesters"]);
        if !requesters.is_empty() {
            let _ = writeln!(out, "    reserved together by {}", requesters.join(", "));
        }
    }
    blocks.push(Block::text(out));
    blocks
}

/// One ranking's numerator tasks, newest first, one per line; nothing when
/// there are none.
fn write_tasks(out: &mut String, label: &str, numerator: &str, tasks: &Value) {
    let tasks = tasks.as_array().cloned().unwrap_or_default();
    if tasks.is_empty() {
        return;
    }
    let _ = writeln!(out, "\n{label}: {numerator} ({})", tasks.len());
    for task in &tasks {
        let at = text(&task["at"]);
        let day = at.get(..10).unwrap_or(&at);
        let _ = write!(
            out,
            "  {}  {day}  {}",
            text(&task["task_id"]),
            text(&task["title"])
        );
        let regressions = strings(&task["regression_tasks"]);
        if !regressions.is_empty() {
            let _ = write!(out, "  (regressed by {})", regressions.join(", "));
        }
        out.push('\n');
        let sites = strings(&task["sites"]);
        if !sites.is_empty() {
            let _ = writeln!(out, "      sites: {}", sites.join(", "));
        }
        for link in task["regressions"].as_array().into_iter().flatten() {
            let _ = writeln!(
                out,
                "      {}  nature {} · escape {} · severity {} ({}) · layer {} ({}) · detected by {}",
                text(&link["task_id"]),
                text(&link["nature"]),
                text(&link["escape"]),
                text(&link["severity"]),
                text(&link["severity_source"]),
                text(&link["layer"]),
                text(&link["layer_source"]),
                text(&link["detected_by"]),
            );
        }
    }
}

/// The recorded sites under a path, most regressed tasks first, each with
/// the regressed tasks and regression tasks naming it; else how many
/// regressed tasks declared the path without recording a site.
fn write_sites(out: &mut String, row: &Value) {
    let sites = row["sites"].as_array().cloned().unwrap_or_default();
    if sites.is_empty() {
        let _ = writeln!(
            out,
            "\nRegression sites: none recorded under this path; {} regressed tasks that \
             declared it have no recorded sites",
            count(&row["unsited"]["tasks"]),
        );
        return;
    }
    let _ = writeln!(out, "\nRegression sites ({})", sites.len());
    for site in &sites {
        let name = match site["scope"].as_str() {
            Some("symbol") => format!("{} ({})", text(&site["symbol"]), text(&site["kind"])),
            Some("dir") => format!("whole directory {}", text(&site["path"])),
            _ => format!("whole file {}", text(&site["path"])),
        };
        let _ = writeln!(
            out,
            "  {name}  {} regressed tasks · {} links\n    regressed {} · by {}",
            count(&site["tasks"]),
            count(&site["links"]),
            strings(&site["regressed_tasks"]).join(", "),
            strings(&site["regression_tasks"]).join(", "),
        );
    }
}

/// A figure's coverage in one line: the records it counts of its population,
/// what it left out and why, and the groups this view does not list — the
/// payload's omitted groups plus `text_omitted`, the payload rows past the
/// ones this text view shows.
fn coverage_line(coverage: &Value, text_omitted: usize) -> String {
    let reasons = |counts: &Value| -> Vec<String> {
        counts
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(_, count)| count.as_u64().unwrap_or(0) > 0)
            .map(|(reason, value)| format!("{} {}", count(value), reason.replace('_', " ")))
            .collect()
    };
    let mut line = format!(
        "  covers {} of {} {}s",
        count(&coverage["counted"]),
        count(&coverage["population"]),
        text(&coverage["unit"]).replace('_', " "),
    );
    let excluded = reasons(&coverage["excluded"]).join(", ");
    if !excluded.is_empty() {
        let _ = write!(line, " (left out: {excluded})");
    }
    let mut omitted = reasons(&coverage["groups_omitted"]);
    let mut not_listed: u64 = coverage["groups_omitted"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(_, value)| value.as_u64())
        .sum();
    if text_omitted > 0 {
        not_listed += text_omitted as u64;
        omitted.push(format!(
            "{text_omitted} past the {TEXT_ROWS}-row text limit"
        ));
    }
    if not_listed > 0 {
        let _ = write!(
            line,
            " · {} groups found, {not_listed} not listed: {}",
            count(&coverage["groups"]),
            omitted.join(", "),
        );
    }
    if coverage["groups_overlap"] == true {
        line.push_str(" · groups overlap, so they do not add up to a total");
    }
    line
}

fn selection_line(value: &Value) -> String {
    let mut line = format!(
        "window {} · minimum support {} · grouped by {} · {} tasks scanned · computed {}",
        text(&value["window"]),
        count(&value["min_support"]),
        text(&value["rollup"]),
        count(&value["tasks_scanned"]),
        text(&value["computed_at"]),
    );
    let filters: Vec<String> = REGRESSION_DIMENSIONS
        .iter()
        .filter_map(|dimension| {
            let value = value["regression_filter"][dimension].as_str()?;
            Some(format!("{dimension} {value}"))
        })
        .collect();
    if !filters.is_empty() {
        let _ = write!(line, "\nregressions filtered to {}", filters.join(", "));
    }
    line
}

fn rate_table(subject: &str) -> Table {
    Table::new(vec![
        Column::new("#").number(),
        Column::new(subject).path(),
        Column::new("RATE").number(),
        Column::new("COUNT").number(),
    ])
    .empty_message("nothing reaches the minimum support in this window")
}

fn rate_row(index: usize, subject: String, row: &Value) -> Vec<String> {
    vec![
        (index + 1).to_string(),
        subject,
        percent(&row["rate"]),
        fraction(row),
    ]
}

fn ranking_label(key: &str) -> String {
    PATH_RANKINGS
        .iter()
        .find(|ranking| ranking.key == key)
        .map_or(key, |ranking| ranking.label)
        .to_string()
}

fn rows(section: &Value) -> Vec<Value> {
    section["rows"].as_array().cloned().unwrap_or_default()
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}

fn marked_path(row: &Value) -> String {
    let path = text(&row["path"]);
    if row["absent_at_head"] == true {
        format!("{path} [absent at HEAD]")
    } else {
        path
    }
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

fn count(value: &Value) -> String {
    value.as_u64().unwrap_or(0).to_string()
}

fn fraction(row: &Value) -> String {
    format!(
        "{}/{}",
        count(&row["numerator"]),
        count(&row["denominator"])
    )
}

/// A rate as the dashboard shows it: whole percent, one decimal under 10%.
fn percent(rate: &Value) -> String {
    let rate = rate.as_f64().unwrap_or(0.0) * 100.0;
    if rate > 0.0 && rate < 10.0 {
        format!("{rate:.1}%")
    } else {
        format!("{rate:.0}%")
    }
}

/// Why no partner is listed, from the payload's typed empty reason.
fn related_empty_message(value: &Value) -> String {
    let reason = &value["empty_reason"];
    let path = text(&value["path"]);
    match reason["kind"].as_str() {
        Some("no_landed_change") => {
            format!("no attributable landed task in this window changed {path}")
        }
        Some("path_below_minimum") => format!(
            "{path} changed in {} landed task{} in this window, fewer than the minimum of {} \
             shared tasks, so no partner can qualify; rerun with --min-support {}",
            count(&reason["path_support"]),
            if reason["path_support"] == 1 { "" } else { "s" },
            count(&reason["min_support"]),
            count(&reason["path_support"])
        ),
        Some("no_partner") => format!(
            "every landed task in this window changed {path} alone ({} tasks)",
            count(&reason["path_support"])
        ),
        Some("partners_below_minimum") => format!(
            "{} partners share at most {} landed tasks with {path}, below the minimum of {}; \
             rerun with --min-support {}",
            count(&reason["partners"]),
            count(&reason["max_shared"]),
            count(&reason["min_support"]),
            count(&reason["max_shared"])
        ),
        _ => "no partners reach minimum shared support".into(),
    }
}

fn related_blocks(value: &Value) -> Vec<Block> {
    let mut table = Table::new(vec![
        Column::new("PATH").path(),
        Column::new("JACCARD").number(),
        Column::new("CONDITIONAL").number(),
        Column::new("SHARED").number(),
        Column::new("RESERVATION").number(),
        Column::new("MISSES").number(),
    ])
    .empty_message(related_empty_message(value));
    for row in value["rows"].as_array().into_iter().flatten() {
        table.add_row(vec![
            text(&row["path"]),
            percent(&row["jaccard"]),
            percent(&row["conditional_rate"]),
            count(&row["support"]["both"]),
            if row["reservation_coupling"].is_null() {
                "—".into()
            } else {
                percent(&row["reservation_coupling"]["rate"])
            },
            count(&row["footprint_miss_count"]),
        ]);
    }
    vec![
        Block::text(format!(
            "{}\n{}\n{} bulk tasks excluded; {} done tasks without a recorded landing\n{}",
            text(&value["path"]),
            selection_line(value),
            count(&value["excluded_large"]),
            count(&value["unavailable_landed_tasks"]),
            coverage_line(&value["coverage"], 0)
        )),
        Block::table(table),
    ]
}
