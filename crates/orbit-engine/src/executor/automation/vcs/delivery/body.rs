use orbit_common::OrbitError;
use orbit_common::text::floor_char_boundary;
use orbit_types::task::Task;
use orbit_types::workflow::{
    ConventionTemplate, KnownRedValidation, SCREENSHOTS_SECTION, TemplateSurface,
};
use std::collections::BTreeMap;

use super::screenshots::Screenshots;
use crate::context::PrConfig;
use crate::executor::automation::vcs::candidate::{BranchFreshness, render_freshness_list};
use crate::executor::automation::vcs::commit::attribution::orchestration_trailer;
use crate::executor::automation::vcs::commit::convention::{
    TaskValues, meaningful_execution_summary, render_acceptance_criteria, task_url,
};
use crate::executor::automation::vcs::commit::forge_text;

pub(super) const GITHUB_PR_BODY_BYTE_LIMIT: usize = 65_536;

/// Setting key named when a body template read at delivery time is refused.
pub(super) const BODY_TEMPLATE_KEY: &str = "pr.body_template";

/// Note published under a required section the implementer left unfilled;
/// the pull request opens as a draft so the heading never stands empty.
pub(super) const MISSING_SECTION_NOTE: &str = "> **Missing required section.** The implementer \
     did not fill this section, so Orbit opened this pull request as a draft.";

/// Stands where the description and acceptance criteria would, for a task
/// whose tags keep them on its record.
const WITHHELD_TEXT_NOTE: &str = "The description and acceptance criteria are on the task.";

/// What a single-task body is rendered from beyond the task: the body
/// template's text, when one applies, the agent-filled sections the
/// implement step wrote (heading name to Markdown), and the screenshot
/// section.
#[derive(Default)]
pub(super) struct BodyInputs<'a> {
    pub(super) template: Option<&'a str>,
    pub(super) filled: BTreeMap<String, String>,
    pub(super) screenshots: Screenshots,
}

/// A rendered body and the required sections it published without content.
pub(super) struct RenderedBody {
    pub(super) body: String,
    pub(super) missing_required: Vec<String>,
}

/// Builds the generated PR body. One-task PRs use the task-contract-first
/// layout, or the configured body template; multi-task callers intentionally
/// keep the historical batch layout until those legacy paths are retired.
pub(super) fn build_batch_pr_body(
    tasks: &[Task],
    freshness: &BranchFreshness,
    changed_files: &[&str],
    pr_config: &PrConfig,
    pr_opener_model: Option<&str>,
    inputs: &BodyInputs<'_>,
) -> Result<RenderedBody, OrbitError> {
    let conventions = &pr_config.conventions;
    let (mut body, missing_required) = if let [task] = tasks {
        let freshness_list = render_freshness_list(freshness);
        let values = TaskValues {
            task,
            pr_config,
            freshness: Some(&freshness_list),
        };
        let (body, missing) = match inputs.template {
            Some(template) => render_template_body(template, &values, inputs)?,
            None => {
                let body = build_single_task_pr_body(task, freshness, pr_config, inputs);
                append_agent_sections(body, pr_config, inputs)
            }
        };
        (body, missing)
    } else {
        (
            build_legacy_batch_pr_body(tasks, freshness, changed_files, pr_config),
            Vec::new(),
        )
    };

    if let Some(signature) =
        batch_pr_signature(tasks, pr_opener_model).filter(|_| conventions.signature)
    {
        body.push_str("\n\n");
        body.push_str(&signature);
    }
    if let Some(trailer) =
        orchestration_trailer(tasks).filter(|_| conventions.pr_orchestration_trailer)
    {
        body.push_str("\n\n");
        body.push_str(&trailer);
    }
    // A repository template need not mention the task. Readers still require
    // the id as a whole token, and the signature and orchestration trailer
    // do not carry it, so a generated comment does — independent of the
    // template text.
    if inputs.template.is_some()
        && let [task] = tasks
        && !task.id.is_empty()
    {
        if !body.is_empty() {
            body.push_str("\n\n");
        }
        body.push_str(&delivery_task_identity_footer(&task.id));
    }

    Ok(RenderedBody {
        body: bound_pr_body(body, tasks),
        missing_required,
    })
}

/// Identity comment appended to a templated delivery body. The task id is a
/// whole token, so `ORB-1` does not match `ORB-10`, and the line is short
/// enough to reserve inside GitHub's body limit.
fn delivery_task_identity_footer(task_id: &str) -> String {
    format!("<!-- orbit-delivery-task: {task_id} -->")
}

/// Split off the generated identity comment, when this body carries one, so
/// truncation and later sections cannot drop it. Only the last copy is
/// moved; a template that already contains the same comment keeps its own.
fn detach_delivery_identity(body: String, tasks: &[Task]) -> (String, String) {
    let [task] = tasks else {
        return (body, String::new());
    };
    if task.id.is_empty() {
        return (body, String::new());
    }
    let footer = delivery_task_identity_footer(&task.id);
    let Some(index) = body.rfind(&footer) else {
        return (body, String::new());
    };
    let mut end = index;
    if body[..end].ends_with("\n\n") {
        end -= 2;
    } else if body[..end].ends_with('\n') {
        end -= 1;
    }
    let mut content = String::with_capacity(body.len());
    content.push_str(&body[..end]);
    content.push_str(&body[index + footer.len()..]);
    (content.trim_end().to_string(), footer)
}

/// The ATX heading a template line opens, as `(level, name)`.
fn heading(line: &str) -> Option<(usize, &str)> {
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        return None;
    }
    let level = trimmed.chars().take_while(|c| *c == '#').count();
    if !(1..=6).contains(&level) {
        return None;
    }
    let rest = &trimmed[level..];
    if !(rest.is_empty() || rest.starts_with([' ', '\t'])) {
        return None;
    }
    let name = rest.trim().trim_end_matches('#').trim();
    Some((level, name))
}

/// Required headings still carrying Orbit's gap note in the live PR body.
/// Ignore quoted code samples, as the body renderer does for headings.
pub(super) fn missing_section_names(body: &str) -> Vec<String> {
    let mut missing = Vec::new();
    let mut section = "unnamed required section";
    let mut open_fence = None;
    for line in body.lines() {
        if let Some(fence) = open_fence {
            if forge_text::closes_fence(line, fence) {
                open_fence = None;
            }
            continue;
        }
        if let Some(fence) = forge_text::opens_fence(line) {
            open_fence = Some(fence);
            continue;
        }
        if let Some((_, name)) = heading(line) {
            section = name;
        } else if line.trim() == MISSING_SECTION_NOTE && !missing.iter().any(|name| name == section)
        {
            missing.push(section.to_string());
        }
    }
    missing
}

/// Render a body template. Each agent-filled heading keeps its heading line
/// and takes the implementer's content in place of the template text under
/// it (up to the next heading of the same or a higher level); an unfilled
/// optional section keeps the template text, and an unfilled required one
/// gets [`MISSING_SECTION_NOTE`]. Everything else renders its placeholders,
/// and an unknown placeholder is refused naming `pr.body_template`.
fn render_template_body(
    template: &str,
    values: &TaskValues<'_>,
    inputs: &BodyInputs<'_>,
) -> Result<(String, Vec<String>), OrbitError> {
    let conventions = &values.pr_config.conventions;
    let sections = conventions.agent_filled_sections();
    let mut out = String::new();
    let mut missing_required = Vec::new();
    let mut pending = String::new();
    // The level of the agent-filled heading being replaced, while its text
    // is skipped.
    let mut replacing: Option<usize> = None;
    let mut open_fence: Option<forge_text::Fence> = None;
    let mut screenshots_placed = false;
    let flush = |pending: &mut String, out: &mut String| -> Result<(), OrbitError> {
        if !pending.is_empty() {
            out.push_str(&render_text(pending, values)?);
            pending.clear();
        }
        Ok(())
    };
    for line in template.split_inclusive('\n') {
        // Fenced code, its delimiters included, is literal: a heading inside
        // it is a sample, not a section.
        let opened = match open_fence {
            Some(fence) => {
                if forge_text::closes_fence(line, fence) {
                    open_fence = None;
                }
                None
            }
            None => match forge_text::opens_fence(line) {
                Some(fence) => {
                    open_fence = Some(fence);
                    None
                }
                None => heading(line),
            },
        };
        if let Some(level) = replacing {
            match opened {
                Some((next, _)) if next <= level => replacing = None,
                _ => continue,
            }
        }
        let Some((level, name)) = opened else {
            pending.push_str(line);
            continue;
        };
        if let Some(content) = screenshot_content(&inputs.screenshots)
            .filter(|_| orbit_types::workflow::same_section_name(SCREENSHOTS_SECTION, name))
        {
            flush(&mut pending, &mut out)?;
            out.push_str(line.trim_end_matches(['\r', '\n']));
            out.push_str("\n\n");
            out.push_str(content);
            out.push_str("\n\n");
            screenshots_placed = true;
            replacing = Some(level);
            continue;
        }
        let Some(section) = sections
            .iter()
            .find(|section| orbit_types::workflow::same_section_name(section, name))
        else {
            pending.push_str(line);
            continue;
        };
        let content = filled_content(&inputs.filled, section);
        let required = conventions.is_required_section(section);
        if content.is_none() && !required {
            pending.push_str(line);
            continue;
        }
        flush(&mut pending, &mut out)?;
        out.push_str(line.trim_end_matches(['\r', '\n']));
        out.push_str("\n\n");
        match content {
            Some(content) => out.push_str(content),
            None => {
                missing_required.push(section.to_string());
                out.push_str(MISSING_SECTION_NOTE);
            }
        }
        out.push_str("\n\n");
        replacing = Some(level);
    }
    flush(&mut pending, &mut out)?;
    let mut out = out.trim_end().to_string();
    // A template without the heading gets the section after its own text.
    if !screenshots_placed && let Some(content) = screenshot_content(&inputs.screenshots) {
        out.push_str(&format!("\n\n## {SCREENSHOTS_SECTION}\n\n{content}"));
    }
    Ok((out, missing_required))
}

/// The Markdown under the screenshots heading, or `None` when the section is
/// off. An empty section is optional and carries a neutral note.
fn screenshot_content(screenshots: &Screenshots) -> Option<&str> {
    match screenshots {
        Screenshots::Off => None,
        Screenshots::Missing => Some("No screenshots attached."),
        Screenshots::Table(table) => Some(table),
    }
}

fn render_text(text: &str, values: &TaskValues<'_>) -> Result<String, OrbitError> {
    let template = ConventionTemplate::parse(BODY_TEMPLATE_KEY, text, TemplateSurface::Text)
        .map_err(|error| OrbitError::InvalidInput(format!("pr_open: {error}")))?;
    Ok(values.render(&template))
}

/// Orbit's own layout has no headings to fill, so its agent-filled sections
/// follow it in configured order; an unfilled optional section is left out,
/// as is one named like the screenshot section while Orbit renders that.
fn append_agent_sections(
    mut body: String,
    pr_config: &PrConfig,
    inputs: &BodyInputs<'_>,
) -> (String, Vec<String>) {
    let conventions = &pr_config.conventions;
    let mut missing_required = Vec::new();
    for section in conventions.agent_filled_sections() {
        if screenshot_content(&inputs.screenshots).is_some()
            && orbit_types::workflow::same_section_name(section, SCREENSHOTS_SECTION)
        {
            continue;
        }
        let content = match filled_content(&inputs.filled, section) {
            Some(content) => content,
            None if conventions.is_required_section(section) => {
                missing_required.push(section.to_string());
                MISSING_SECTION_NOTE
            }
            None => continue,
        };
        body.push_str(&format!("\n\n## {}\n\n{content}", section.trim()));
    }
    (body, missing_required)
}

fn filled_content<'a>(filled: &'a BTreeMap<String, String>, section: &str) -> Option<&'a str> {
    filled
        .iter()
        .find(|(name, _)| orbit_types::workflow::same_section_name(name, section))
        .map(|(_, content)| content.trim())
        .filter(|content| !content.is_empty())
}

/// Projects a PR body into GitHub's UTF-8 byte limit while keeping the
/// complete task artifacts as the durable source of execution detail.
/// A generated delivery-identity comment stays intact at the end.
pub(super) fn bound_pr_body(body: String, tasks: &[Task]) -> String {
    bound_pr_body_preserving_tail(body, tasks, "")
}

/// Like [`bound_pr_body`], but `tail` is kept intact at the end of the
/// bounded body: its bytes (and the delivery footer's) are reserved before
/// the body prefix is truncated. Follow-up required-field lines are
/// appended after an already-bounded body, so truncating from the end
/// would otherwise cut them straight off and report them still missing.
pub(super) fn bound_pr_body_preserving_tail(body: String, tasks: &[Task], tail: &str) -> String {
    let body = forge_text::neutralize_mentions(&body);
    let (body, footer) = detach_delivery_identity(body, tasks);
    let footer_suffix = if footer.is_empty() {
        String::new()
    } else {
        format!("\n\n{footer}")
    };
    let tail = forge_text::neutralize_mentions(tail.trim());
    let tail_block = if tail.is_empty() || body.is_empty() {
        String::new()
    } else {
        format!("\n\n{tail}")
    };
    // An appended section carries a trailing newline unless the delivery
    // footer follows it at the end of the body. Reserve the separator too,
    // even when an empty body leaves it unused.
    let trailing_newline = !tail.is_empty() && footer_suffix.is_empty();
    let tail_reserved = if tail.is_empty() {
        0
    } else {
        tail.len() + 2 + usize::from(trailing_newline)
    };
    let reserved = footer_suffix.len() + tail_reserved;
    let available = GITHUB_PR_BODY_BYTE_LIMIT.saturating_sub(reserved);
    let bounded = project_pr_body(body, tasks, available);
    let assembled = if bounded.is_empty() && !tail.is_empty() {
        format!("{tail}{footer_suffix}")
    } else if bounded.is_empty() && footer_suffix.is_empty() {
        bounded
    } else if bounded.is_empty() {
        footer
    } else {
        format!("{bounded}{tail_block}{footer_suffix}")
    };
    let assembled = if trailing_newline && !assembled.ends_with('\n') {
        format!("{assembled}\n")
    } else {
        assembled
    };
    // Only a tail that alone exceeds the limit can still overflow; the
    // projection above reserves every other suffix byte-for-byte.
    truncate_utf8(&assembled, GITHUB_PR_BODY_BYTE_LIMIT).to_string()
}

fn project_pr_body(body: String, tasks: &[Task], limit: usize) -> String {
    if body.len() <= limit {
        return body;
    }

    let task_ids = tasks
        .iter()
        .map(|task| task.id.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let durable_record = if task_ids.is_empty() {
        "the persisted Orbit task artifacts".to_string()
    } else {
        format!("the persisted Orbit task artifacts for {task_ids}")
    };
    let audit_note = format!(
        "\n\n> **Audit note:** GitHub limits PR bodies to {GITHUB_PR_BODY_BYTE_LIMIT} bytes. This projection is truncated; complete task artifacts remain the durable record in {durable_record}."
    );
    let retained_body_bytes = limit.saturating_sub(audit_note.len());

    if retained_body_bytes == 0 {
        return truncate_utf8(&audit_note, limit).to_string();
    }

    let mut prefix = truncate_utf8(&body, retained_body_bytes);
    loop {
        // Cutting an inline span can expose text that was code in the full
        // body, and cutting inside a fence or HTML comment hides the audit note
        // and any preserved tail. Keep joiners and closers inside the budget.
        let protected = forge_text::neutralize_mentions(prefix);
        let closing = closing_delimiters(&protected);
        let total = protected.len() + closing.len();
        if total <= retained_body_bytes {
            return format!("{protected}{closing}{audit_note}");
        }
        let excess = total - retained_body_bytes;
        prefix = truncate_utf8(prefix, prefix.len().saturating_sub(excess));
    }
}

/// Closing delimiters needed so text appended after a truncated prefix stays
/// outside any open HTML comment or CommonMark fenced code block.
fn closing_delimiters(text: &str) -> String {
    let mut open_fence: Option<(forge_text::Fence, char, usize)> = None;
    let mut in_comment = false;
    let mut visible_line = String::new();
    let mut rest = text;
    while !rest.is_empty() {
        if in_comment {
            if let Some(end) = rest.find("-->") {
                in_comment = false;
                rest = &rest[end + 3..];
                continue;
            }
            break;
        }

        let comment_start = rest.find("<!--");
        let line_end = rest.find('\n');
        if let Some(comment_start) = comment_start
            .filter(|comment_start| line_end.is_none_or(|line_end| *comment_start < line_end))
        {
            visible_line.push_str(&rest[..comment_start]);
            in_comment = true;
            rest = &rest[comment_start + "<!--".len()..];
            continue;
        }

        if let Some(line_end) = line_end {
            visible_line.push_str(&rest[..line_end]);
            scan_fence_line(&visible_line, &mut open_fence);
            visible_line.clear();
            rest = &rest[line_end + 1..];
        } else {
            visible_line.push_str(rest);
            rest = "";
        }
    }
    scan_fence_line(&visible_line, &mut open_fence);

    // `missing_required_pr_fields` strips `<!-- ... -->` before tracking
    // fences, so preserve the same visible line context when deciding whether
    // text after a comment can open a fence. Close comments before fences so
    // the appended audit note remains visible to that field checker.
    let mut closer = String::new();
    if in_comment {
        if !text.is_empty() && !text.ends_with('\n') {
            closer.push('\n');
        }
        closer.push_str("-->");
    }
    if let Some((_, marker, len)) = open_fence {
        if !closer.is_empty() || (!text.is_empty() && !text.ends_with('\n')) {
            closer.push('\n');
        }
        closer.extend(std::iter::repeat_n(marker, len));
    }
    closer
}

fn scan_fence_line(line: &str, open_fence: &mut Option<(forge_text::Fence, char, usize)>) {
    if let Some((fence, _, _)) = open_fence {
        if forge_text::closes_fence(line, *fence) {
            *open_fence = None;
        }
    } else if let Some(opener) = fence_opener(line) {
        *open_fence = Some(opener);
    }
}

fn fence_opener(line: &str) -> Option<(forge_text::Fence, char, usize)> {
    let fence = forge_text::opens_fence(line)?;
    let trimmed = line.trim_start_matches(' ');
    let marker = trimmed.chars().next()?;
    let len = trimmed.chars().take_while(|c| *c == marker).count();
    Some((fence, marker, len))
}

fn truncate_utf8(value: &str, max_bytes: usize) -> &str {
    &value[..floor_char_boundary(value, max_bytes)]
}

/// Orbit's single-task layout. The screenshot section follows the task
/// contract, ahead of the execution summary, so truncating a long summary
/// from the end never cuts it.
pub(super) fn build_single_task_pr_body(
    task: &Task,
    freshness: &BranchFreshness,
    pr_config: &PrConfig,
    inputs: &BodyInputs<'_>,
) -> String {
    let mut sections = vec![render_single_task_section(task, pr_config)];
    if let Some(content) = screenshot_content(&inputs.screenshots) {
        sections.push(format!("## {SCREENSHOTS_SECTION}\n\n{content}"));
    }

    if let Some(execution_summary) = meaningful_execution_summary(&task.execution_summary) {
        sections.push(render_execution_summary_section(execution_summary));
    }

    sections.push(render_validation_section());
    if pr_config.conventions.freshness_section {
        sections.push(render_branch_freshness_section(freshness));
    }
    sections.join("\n\n")
}

pub(super) fn build_legacy_batch_pr_body(
    tasks: &[Task],
    freshness: &BranchFreshness,
    changed_files: &[&str],
    pr_config: &PrConfig,
) -> String {
    let task_sections = tasks
        .iter()
        .map(|task| render_legacy_task_section(task, pr_config))
        .collect::<Vec<_>>()
        .join("\n");
    let changed_files_section = changed_files
        .iter()
        .map(|file| format!("- `{file}`"))
        .collect::<Vec<_>>()
        .join("\n");
    let freshness_section = if pr_config.conventions.freshness_section {
        format!(
            "\n\n## Branch Freshness\n- Base ref: `{}`\n- Head ref: `{}`\n- Behind base: {}\n- Ahead of base: {}",
            freshness.base_ref,
            freshness.head_ref,
            freshness.commits_behind,
            freshness.commits_ahead,
        )
    } else {
        String::new()
    };
    format!(
        "## Tasks\n{task_sections}{freshness_section}\n\n## Files Changed\n{changed_files_section}"
    )
}

pub(super) fn render_single_task_section(task: &Task, pr_config: &PrConfig) -> String {
    let line = render_single_task_line(task, pr_config);
    if pr_config.conventions.withholds_task_text(&task.tags) {
        return format!("## Task\n\n{line}\n\n{WITHHELD_TEXT_NOTE}");
    }
    let acceptance_criteria = render_acceptance_criteria(&task.acceptance_criteria);

    format!(
        "## Task\n\n{}\n\n### Description\n\n{}\n\n### Acceptance Criteria\n\n{}",
        line, task.description, acceptance_criteria
    )
}

pub(super) fn render_execution_summary_section(execution_summary: &str) -> String {
    format!(
        "## Execution Summary\n\n<details>\n<summary>Click to expand</summary>\n\n{execution_summary}\n\n</details>"
    )
}

pub(super) fn render_validation_section() -> String {
    "## Validation\n\n- Not reported".to_string()
}

/// [ORB-15375] The section naming required validation that failed only with
/// tests the base fails too, or `None` when there is none.
pub(super) fn render_known_red_section(records: &[KnownRedValidation]) -> Option<String> {
    if records.is_empty() {
        return None;
    }
    let commands = records
        .iter()
        .map(|record| {
            let failures = record
                .failure_lines()
                .into_iter()
                .map(|line| format!("  - {line}"))
                .collect::<Vec<_>>()
                .join("\n");
            format!(
                "- `{}` fails on base `{}` with the same tests:\n{failures}",
                record.command, record.base_sha
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    Some(format!(
        "## Known-red validation\n\nThese required validation failures also fail on the base, \
         so this change did not introduce them and was not held for them.\n\n{commands}"
    ))
}

pub(super) fn render_branch_freshness_section(freshness: &BranchFreshness) -> String {
    format!(
        "## Branch Freshness\n\n{}",
        render_freshness_list(freshness)
    )
}

pub(super) fn render_legacy_task_section(task: &Task, pr_config: &PrConfig) -> String {
    let line = render_task_line(task, pr_config);
    match meaningful_execution_summary(&task.execution_summary) {
        Some(execution_summary) => {
            format!(
                "{line}\n  <details><summary>Execution Summary</summary>\n\n{execution_summary}\n\n  </details>"
            )
        }
        None => line,
    }
}

pub(super) fn render_task_line(task: &Task, pr_config: &PrConfig) -> String {
    let title = task.title.trim();
    let task_ref = render_task_ref(task, pr_config);
    if title.is_empty() {
        format!("- {task_ref}")
    } else {
        format!("- {task_ref} {title}")
    }
}

pub(super) fn render_single_task_line(task: &Task, pr_config: &PrConfig) -> String {
    let title = task.title.trim();
    let task_ref = render_task_ref(task, pr_config);
    if title.is_empty() {
        task_ref
    } else {
        format!("{task_ref} — {title}")
    }
}

pub(super) fn render_task_ref(task: &Task, pr_config: &PrConfig) -> String {
    match task_url(task, pr_config) {
        Some(url) => format!("[{}]({url})", task.id),
        None => task.id.clone(),
    }
}

/// The pull request title: `pr.title_template` rendered on one line for a
/// single-task delivery, else (or when it renders blank) Orbit's default.
pub(super) fn pr_title(tasks: &[Task], pr_config: &PrConfig) -> String {
    if let ([task], Some(template)) = (tasks, pr_config.conventions.pr_title.as_ref()) {
        let title = TaskValues {
            task,
            pr_config,
            freshness: None,
        }
        .render_line(template);
        if !title.is_empty() {
            return title;
        }
    }
    default_pr_title(tasks)
}

pub(super) fn default_pr_title(tasks: &[Task]) -> String {
    let first_task = tasks.first();
    let first_title = first_task
        .map(|task| task.title.trim())
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| first_task.map(|task| task.id.as_str()).unwrap_or("Bundle"));
    if tasks.len() == 1 {
        first_title.to_string()
    } else {
        format!("[Bundle] {first_title}")
    }
}

pub(super) fn batch_pr_signature(tasks: &[Task], pr_opener_model: Option<&str>) -> Option<String> {
    let model = tasks
        .iter()
        .find_map(|task| {
            let model = task.implemented_by.as_deref()?.trim();
            (!model.is_empty()).then_some(model)
        })
        .or_else(|| {
            pr_opener_model
                .map(str::trim)
                .filter(|model| !model.is_empty())
        })?;
    Some(format!("*authored by: {model}*"))
}

/// Name flaky tests and make their passing isolated replay evidence reviewable.
/// The replay's raw output can repeat task text, so `withhold_output` leaves
/// it on the task.
pub(super) fn render_flaky_section(
    records: &[orbit_types::workflow::FlakyValidation],
    withhold_output: bool,
) -> Option<String> {
    if records.is_empty() {
        return None;
    }
    let entries = records.iter().map(|record| {
        let tests = record.failures.iter().map(|test| format!("`{}`", test.strip_prefix("test ").unwrap_or(test)))
            .collect::<Vec<_>>().join(", ");
        let evidence = if withhold_output {
            "The rerun output is on the task.".to_string()
        } else {
            const RERUN_BYTES: usize = 4096;
            let rerun_output = if record.rerun_output.len() > RERUN_BYTES {
                format!("{}…", truncate_utf8(&record.rerun_output, RERUN_BYTES - "…".len()))
            } else {
                record.rerun_output.clone()
            }.replace("```", "` ` `");
            format!(
                "<details><summary>Captured rerun evidence</summary>\n\n\
                 ```text\n{rerun_output}\n```\n\n</details>"
            )
        };
        format!(
            "- `{}` initially failed (exit {}) on `{}`: {tests}. Base `{}` passed; one serial isolated replay passed ({} executed tests).\n\n{evidence}",
            record.command,
            record.original_exit_code,
            record.tested_head,
            record.base_sha,
            record.rerun_tests_run,
        )
    }).collect::<Vec<_>>().join("\n\n");
    Some(format!("## Flaky-test validation\n\n{entries}"))
}
