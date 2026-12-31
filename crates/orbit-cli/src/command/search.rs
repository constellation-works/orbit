//! Search query arguments derive from the operation spec; reindex remains local maintenance.

use clap::{ArgMatches, Args, Command, FromArgMatches, Subcommand};
use orbit_common::OrbitError;
use orbit_common::governance::operation::OperationVerb;
use orbit_common::governance::search::SearchVerb;
use orbit_core::Core;
use orbit_core::app::search::SearchRequestProfile;
use orbit_core::app::search::{self, Command as SearchAppCommand, Input, Outcome};
use orbit_types::plugin::escape_terminal_control;
use serde_json::Value;

use super::operation_args::{Invocation, augment_operation_args, input_from_matches};
use crate::command::{Block, CommandOut, ExecuteCore, Payload};
use crate::output::common::table;

pub struct SearchCommand {
    pub query: Invocation<SearchVerb>,
    pub command: Option<SearchSubcommand>,
}

impl SearchCommand {
    pub fn audit_subcommand(&self) -> String {
        let mode = if self.command.is_some() {
            "reindex".to_string()
        } else {
            self.query.audit_subcommand()
        };
        let kind = self
            .query
            .input
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("all");
        format!("{mode}:{kind}")
    }
}

impl Args for SearchCommand {
    fn augment_args(cmd: Command) -> Command {
        let cmd = augment_operation_args(cmd.next_display_order(Some(1)), SearchVerb::Query.spec())
            .subcommand_precedence_over_arg(true)
            .arg_required_else_help(true)
            .mut_arg("query", |arg| arg.value_name("query"));
        SearchSubcommand::augment_subcommands(cmd)
    }

    fn augment_args_for_update(cmd: Command) -> Command {
        Self::augment_args(cmd)
    }
}

impl FromArgMatches for SearchCommand {
    fn from_arg_matches(matches: &ArgMatches) -> Result<Self, clap::Error> {
        let spec = SearchVerb::Query.spec();
        let command = if matches.subcommand().is_some() {
            for name in [
                "kind",
                "limit",
                "tag",
                "exclude_tag",
                "all",
                "status",
                "scope",
                "origin",
                "applies_to",
                "offset",
            ] {
                if matches.value_source(name) == Some(clap::parser::ValueSource::CommandLine) {
                    return Err(clap::Error::raw(
                        clap::error::ErrorKind::ArgumentConflict,
                        format!(
                            "--{} cannot be used with search reindex",
                            name.replace('_', "-")
                        ),
                    ));
                }
            }
            Some(SearchSubcommand::from_arg_matches(matches)?)
        } else {
            None
        };
        Ok(Self {
            query: Invocation {
                spec,
                input: input_from_matches(spec, matches),
            },
            command,
        })
    }

    fn update_from_arg_matches(&mut self, matches: &ArgMatches) -> Result<(), clap::Error> {
        *self = Self::from_arg_matches(matches)?;
        Ok(())
    }
}

impl ExecuteCore for SearchCommand {
    fn execute(self, core: &Core) -> CommandOut {
        let Invocation { spec, input } = self.query;
        if matches!(self.command, Some(SearchSubcommand::Reindex)) {
            if input.contains_key("query")
                || input.contains_key("workspaces")
                || input.contains_key("all_workspaces")
            {
                return Err(OrbitError::InvalidInput(
                    "search reindex only applies to the current workspace and takes no query"
                        .into(),
                ));
            }
            let Outcome::Reindexed(stats) =
                search::exec(core, SearchAppCommand::Reindex(Input::new(input)))?
            else {
                return Err(OrbitError::Execution(
                    "search reindex answered without index stats".into(),
                ));
            };
            return Ok(Payload::detail(
                serde_json::json!(stats),
                format!("Indexed {} chunks from {} tasks", stats.chunks, stats.tasks),
            )
            .into());
        }
        SearchRequestProfile::NounCli
            .require_nonempty_query(input.get("query").and_then(Value::as_str))?;
        let value = search::exec(
            core,
            SearchAppCommand::Operation(spec.verb, Input::new(input)),
        )?
        .into_value()?;
        match spec.verb {
            SearchVerb::Query => render(value),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum SearchSubcommand {
    /// Rebuild the task search index from the task store.
    Reindex,
}

fn render(mut value: Value) -> CommandOut {
    let results = value["results"]
        .as_array()
        .ok_or_else(|| OrbitError::Execution("search response missing results".into()))?
        .clone();
    if let Some(notes) = value.get_mut("notes").and_then(Value::as_array_mut) {
        for note in notes.iter_mut() {
            if let Some(text) = note.as_str() {
                let rewritten = search::default_status_filter_note_for_cli(text);
                if matches!(rewritten, std::borrow::Cow::Owned(_)) {
                    *note = Value::String(rewritten.into_owned());
                }
            }
        }
    }
    // Every note is already in the document. A terminal also reads it on
    // stderr, ahead of the table, as does `ndjson`, whose records are the
    // hits alone; `json` does not repeat it.
    let mut blocks: Vec<Block> = value["notes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|note| Block::terminal_notice(format!("note: {}", escape_terminal_control(note))))
        .collect();
    blocks.push(Block::table(search_table(&results)));
    Ok(Payload::blocks(value, blocks).with_records(results).into())
}

fn search_table(results: &[Value]) -> table::Table {
    use crate::output::common::table::{Column, Table};
    // A federated query labels every hit; a single-workspace one labels none,
    // so the column appears exactly when it carries information [ORB-11027].
    let federated = results.iter().any(|hit| hit.get("workspace").is_some());
    // Each task hit names its detail command (`orbit task show`).
    let mut columns = vec![Column::new("KIND").fixed(), Column::new("SOURCE").fixed()];
    if federated {
        columns.push(Column::new("WORKSPACE").fixed());
    }
    // Partial task hits carry term counts. Show MATCH only when a result
    // has detail to display.
    let has_match = results.iter().any(|hit| !match_text(hit).is_empty());
    columns.extend([Column::new("ID/PATH").path(), Column::new("TITLE/SUMMARY")]);
    if has_match {
        columns.push(Column::new("MATCH").fixed());
    }
    let mut table = Table::new(columns).empty_message("no results matching the query");
    for hit in results {
        let mut row = vec![field(hit, "kind"), field(hit, "source")];
        if federated {
            row.push(
                hit["workspace"]["name"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
            );
        }
        row.extend([
            hit.get("canonical_id")
                .or_else(|| hit.get("id"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            hit.get("title")
                .or_else(|| hit.get("summary"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        ]);
        if has_match {
            row.push(match_text(hit));
        }
        table.add_row(row);
    }
    table
}

fn field(hit: &Value, key: &str) -> String {
    hit[key].as_str().unwrap_or_default().to_string()
}

fn match_text(hit: &Value) -> String {
    hit["matched_by"]
        .as_array()
        .map(|matched| {
            matched
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default()
}
