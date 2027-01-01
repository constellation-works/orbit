//! Interactive prompt that chooses, by name, which seeded crew is the default
//! crew during `orbit init`.
//!
//! Every option comes from the [`ConfigSeed`] the detection step built, so a
//! prompt can only name a crew the seeded file defines and enables: crews of
//! an undetected provider are seeded `enabled = false` and are not offered. Recommendations are
//! the seed's own — the same ones `--non-interactive` writes — so answering
//! every prompt with Enter produces exactly the non-interactive file.

use orbit_config::ConfigSeed;
use orbit_types::identity::Crew;
use std::collections::BTreeMap;
use std::io::{self, Write};

use super::agent_detect::DetectedAgents;
use super::prompt_stdin;
use crate::output::common::sink;

const AGENT_FAMILY_LABELS: [&str; 7] = [
    "Claude CLI",
    "Codex CLI",
    "Antigravity CLI",
    "Gemini CLI",
    "Grok CLI",
    "Copilot CLI",
    "Muse Code CLI",
];

pub struct StdinPrompter;

impl StdinPrompter {
    pub fn message(&mut self, text: &str) -> io::Result<()> {
        let stderr = sink::stderr();
        let mut out = stderr.lock();
        writeln!(out, "{text}")?;
        Ok(())
    }

    pub fn prompt(&mut self, prompt: &str) -> io::Result<String> {
        let stderr = sink::stderr();
        let mut out = stderr.lock();
        prompt_stdin::read_trimmed_line(prompt, &mut out)
            .map_err(|error| prompt_stdin::with_remedy(error, prompt_stdin::PROMPT_REMEDY))
    }
}

/// Choose the seeded crew written as `workflow.default_crew`. Returns `None`
/// when the seed enables no crews, in which case there is nothing to choose
/// and no prompt runs.
pub fn collect_default_crew(
    detected: &DetectedAgents,
    seed: &ConfigSeed,
    prompter: &mut StdinPrompter,
) -> io::Result<Option<String>> {
    let crews = seed.enabled_crews();
    let Some(recommended) = seed.recommended_default_crew() else {
        prompter.message(&no_crew_text(detected))?;
        return Ok(None);
    };
    let recommended_crew = crews.get(recommended).ok_or_else(|| {
        io::Error::other(format!("recommended crew `{recommended}` is not seeded"))
    })?;
    prompter.message(&intro_text(detected, recommended_crew))?;
    if yes_by_default(&prompter.prompt("Use this default crew? [Y/n]: ")?) {
        return Ok(Some(recommended.to_string()));
    }

    // The recommendation leads the list so an empty answer keeps it.
    let options = std::iter::once(recommended)
        .chain(
            crews
                .keys()
                .map(String::as_str)
                .filter(|name| *name != recommended),
        )
        .map(|name| name.to_string())
        .collect::<Vec<_>>();
    prompter.message(&format_crew_options(
        "Choose the default crew:",
        &options,
        &crews,
    ))?;
    choose_crew(options, "Choice [1]: ", prompter).map(Some)
}

/// Read a 1-based choice from `options` until one is valid; an empty answer
/// takes the first entry.
fn choose_crew(
    mut options: Vec<String>,
    prompt: &str,
    prompter: &mut StdinPrompter,
) -> io::Result<String> {
    let last = options.len();
    loop {
        let choice = prompter.prompt(prompt)?;
        let choice = choice.trim();
        let selected = if choice.is_empty() {
            Some(0)
        } else {
            choice.parse::<usize>().ok().and_then(|n| n.checked_sub(1))
        };
        if let Some(index) = selected.filter(|index| *index < options.len()) {
            return Ok(options.swap_remove(index));
        }
        prompter.message(&format!("Please enter 1-{last}."))?;
    }
}

fn format_crew_options(
    heading: &str,
    options: &[String],
    crews: &BTreeMap<String, Crew>,
) -> String {
    let mut lines = vec![heading.to_string(), String::new()];
    for (index, name) in options.iter().enumerate() {
        let line = crews
            .get(name)
            .map(crew_line)
            .unwrap_or_else(|| name.to_string());
        lines.push(format!("  {:>2}. {line}", index + 1));
    }
    lines.join("\n")
}

/// `name  provider  model`, padded so the columns line up in a list.
fn crew_line(crew: &Crew) -> String {
    format!(
        "{:<12} {:<12} {}",
        crew.name, crew.assignment.provider, crew.assignment.model
    )
}

fn yes_by_default(input: &str) -> bool {
    let trimmed = input.trim();
    trimmed.is_empty() || trimmed.eq_ignore_ascii_case("y") || trimmed.eq_ignore_ascii_case("yes")
}

fn agent_families(detected: &DetectedAgents) -> impl Iterator<Item = (&'static str, bool)> {
    AGENT_FAMILY_LABELS.into_iter().zip([
        detected.claude_cli,
        detected.codex_cli,
        detected.antigravity_cli,
        detected.gemini_cli,
        detected.grok_cli,
        detected.copilot_cli,
        detected.muse_cli,
    ])
}

fn intro_text(detected: &DetectedAgents, recommended: &Crew) -> String {
    format!(
        "Orbit routes every activity through one crew assignment. An activity input may select a different named crew; otherwise it uses the run's resolved crew.\n\nDetected agents:\n{}\n\nRecommended default crew:\n  {}",
        detection_lines(detected),
        crew_line(recommended)
    )
}

fn no_crew_text(detected: &DetectedAgents) -> String {
    format!(
        "Detected agents:\n{}\n\nNo agent CLI Orbit ships a crew for was found, so config.toml lists every built-in crew with `enabled = false` and dispatch refuses them. Once an agent CLI is installed, enable its crews with `orbit config set crews.<name>.enabled true` and point workflow.default_crew at an enabled crew.",
        detection_lines(detected)
    )
}

fn detection_lines(detected: &DetectedAgents) -> String {
    agent_families(detected)
        .map(|(label, found)| {
            let status = if found { "found" } else { "not found" };
            format!("  {label:<18} {status}")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The detected-agents block `orbit init` prints. Test builds only; production
/// callers keep the formatter private.
#[cfg(test)]
pub(super) fn detected_agent_lines(detected: &DetectedAgents) -> String {
    detection_lines(detected)
}
