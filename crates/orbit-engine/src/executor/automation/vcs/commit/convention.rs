//! Render a workspace's delivery conventions for one task: the placeholder
//! values PR titles and bodies and commit messages share, and the commit
//! subject budget. Templates were parsed when the configuration loaded, so
//! rendering never meets an unknown placeholder.
//!
//! This lower module owns the shared task projections
//! (`render_acceptance_criteria`, `meaningful_execution_summary`,
//! `task_url`); PR rendering, commit admission and handoff admission
//! consume them from here. It must not depend on PR rendering.

use orbit_types::task::{Task, TaskType};
use orbit_types::workflow::{
    COMMIT_SUBJECT_BUDGET, CommitType, ConventionTemplate, Placeholder, shorten_at_word,
};

use crate::context::PrConfig;

/// The values one task supplies to a text template. `freshness` is the
/// finished list, known only when a pull request is opened; elsewhere
/// `{{freshness}}` is empty.
pub(in crate::executor::automation::vcs) struct TaskValues<'a> {
    pub(in crate::executor::automation::vcs) task: &'a Task,
    pub(in crate::executor::automation::vcs) pr_config: &'a PrConfig,
    pub(in crate::executor::automation::vcs) freshness: Option<&'a str>,
}

impl TaskValues<'_> {
    pub(in crate::executor::automation::vcs) fn value(&self, placeholder: &Placeholder) -> String {
        let task = self.task;
        match placeholder {
            Placeholder::TaskId => task.id.clone(),
            Placeholder::Title => task.title.trim().to_string(),
            Placeholder::Type => conventional_commit_type(task.task_type).to_string(),
            // A task held for a person keeps its own text off the forge.
            Placeholder::Description | Placeholder::AcceptanceCriteria
                if self.pr_config.conventions.withholds_task_text(&task.tags) =>
            {
                String::new()
            }
            Placeholder::Description => task.description.clone(),
            Placeholder::AcceptanceCriteria => {
                render_acceptance_criteria(&task.acceptance_criteria)
            }
            Placeholder::ExecutionSummary => meaningful_execution_summary(&task.execution_summary)
                .unwrap_or_default()
                .to_string(),
            Placeholder::Validation => "- Not reported".to_string(),
            Placeholder::Freshness => self
                .freshness
                .filter(|_| self.pr_config.conventions.freshness_section)
                .unwrap_or_default()
                .to_string(),
            Placeholder::TaskUrl => task_url(task, self.pr_config).unwrap_or_default(),
            Placeholder::ExternalRef(system) => task
                .external_refs
                .iter()
                .find(|external_ref| external_ref.system.eq_ignore_ascii_case(system))
                .map(|external_ref| external_ref.id.clone())
                .unwrap_or_default(),
            // Branch-only placeholders never parse into a text template.
            Placeholder::Prefix | Placeholder::Hash => String::new(),
        }
    }

    pub(in crate::executor::automation::vcs) fn render(
        &self,
        template: &ConventionTemplate,
    ) -> String {
        template.render(|placeholder| self.value(placeholder))
    }

    /// Render a one-line subject or title: whitespace, newlines included,
    /// collapses to single spaces.
    pub(in crate::executor::automation::vcs) fn render_line(
        &self,
        template: &ConventionTemplate,
    ) -> String {
        single_line(&self.render(template))
    }

    /// Render a commit subject within [`COMMIT_SUBJECT_BUDGET`] characters,
    /// leaving room for ` (#<pr_number>)` when one is given. The title is cut
    /// at a word boundary, never with an ellipsis, so the template's own text
    /// (the task marker included) survives. A subject still over budget is
    /// returned as rendered; the caller's grammar check then refuses it. The
    /// flag says whether the title was shortened, so the caller can keep it
    /// in the body.
    pub(in crate::executor::automation::vcs) fn render_subject(
        &self,
        template: &ConventionTemplate,
        pr_number: Option<u64>,
    ) -> (String, bool) {
        let budget = COMMIT_SUBJECT_BUDGET.saturating_sub(
            pr_number
                .map(|number| format!(" (#{number})").chars().count())
                .unwrap_or(0),
        );
        let subject = self.render_line(template);
        if subject.chars().count() <= budget || !template.uses(&Placeholder::Title) {
            return (subject, false);
        }
        let without_title = single_line(&template.render(|placeholder| {
            if *placeholder == Placeholder::Title {
                String::new()
            } else {
                self.value(placeholder)
            }
        }));
        let room = budget.saturating_sub(without_title.chars().count());
        let (title, _) = shorten_at_word(&single_line(self.task.title.trim()), room);
        let candidate = single_line(&template.render(|placeholder| {
            if *placeholder == Placeholder::Title {
                title.clone()
            } else {
                self.value(placeholder)
            }
        }));
        (candidate, true)
    }
}

pub(in crate::executor::automation::vcs) fn conventional_commit_type(
    task_type: TaskType,
) -> &'static str {
    CommitType::for_task_type(task_type).as_str()
}

pub(in crate::executor::automation::vcs) fn single_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(in crate::executor::automation::vcs) fn render_acceptance_criteria(
    criteria: &[String],
) -> String {
    criteria
        .iter()
        .map(|criterion| format!("- {criterion}"))
        .collect::<Vec<_>>()
        .join("\n")
}

pub(in crate::executor::automation::vcs) fn meaningful_execution_summary(
    summary: &str,
) -> Option<&str> {
    let trimmed = summary.trim();
    if trimmed.is_empty() || is_placeholder_execution_summary(trimmed) {
        None
    } else {
        Some(trimmed)
    }
}

fn is_placeholder_execution_summary(summary: &str) -> bool {
    let normalized = summary
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let lower = normalized.to_ascii_lowercase();
    let stripped = lower.trim_matches(|c: char| c.is_ascii_punctuation() || c.is_whitespace());
    stripped.is_empty()
        || matches!(
            stripped,
            "todo"
                | "tbd"
                | "n/a"
                | "na"
                | "none"
                | "placeholder"
                | "execution summary"
                | "summary"
                | "no execution summary"
                | "no summary provided"
                | "no execution summary provided"
                | "to be authored by executing agent at start time"
        )
}

pub(in crate::executor::automation::vcs) fn task_url(
    task: &Task,
    pr_config: &PrConfig,
) -> Option<String> {
    pr_config
        .task_url_template
        .as_ref()
        .map(|template| template.replace("{task_id}", &task.id))
}
