//! The short human doctor report. The full and machine views keep the original rows.

use orbit_core::app::doctor::{WorkspaceDoctorResult, WorkspaceDoctorStatus};
use std::fmt::Write;

use crate::output::common::wrap::display_width;

const MAX_FINDING_WIDTH: usize = 100;

pub(crate) fn short_report(rows: &[WorkspaceDoctorResult], deferred: &[&str]) -> String {
    let findings = [WorkspaceDoctorStatus::Error, WorkspaceDoctorStatus::Warning]
        .into_iter()
        .flat_map(|status| rows.iter().filter(move |row| row.status == status))
        .filter(|row| {
            row.status == WorkspaceDoctorStatus::Error
                || row.call.is_some()
                || row
                    .remediation
                    .as_deref()
                    .is_some_and(|fix| !fix.trim().is_empty())
        });
    let (repairable, needs_you): (Vec<_>, Vec<_>) = findings.partition(|row| {
        row.call.is_some()
            || (row.check_name == "workspace-convergence"
                && row
                    .remediation
                    .as_deref()
                    .is_some_and(|fix| fix.starts_with("Run `orbit workspace sync --all`")))
    });
    let count = repairable.len() + needs_you.len();
    let fine = rows.len() - count;
    let mut text = if count == 0 && fine == 1 {
        "orbit doctor: 1 check fine".to_string()
    } else if count == 0 {
        format!("orbit doctor: all {fine} checks fine")
    } else {
        let plural = if count == 1 { "" } else { "s" };
        format!("orbit doctor: {count} finding{plural}, {fine} checks fine")
    };
    if count > 0 {
        for (heading, group) in [
            ("Orbit can repair these", repairable),
            ("These need you", needs_you),
        ] {
            if group.is_empty() {
                continue;
            }
            let _ = write!(text, "\n\n{heading}");
            for row in group {
                let _ = write!(text, "\n{}", finding_line(row));
            }
        }
        text.push_str("\n\nDetails: orbit doctor --check <name>    All checks: orbit doctor --all");
    }
    if !deferred.is_empty() {
        let count = deferred.len();
        let plural = if count == 1 { "" } else { "s" };
        let names = deferred.join(", ");
        let _ = write!(
            text,
            "    {count} check{plural} not run ({names}, use --deep)"
        );
    }
    text
}

fn finding_line(row: &WorkspaceDoctorResult) -> String {
    let name = &row.check_name;
    let name = if display_width(name) <= 48
        && name.chars().count() <= 48
        && !name.chars().any(char::is_control)
    {
        name
    } else {
        "See --all"
    };
    let prefix = format!("  {name:<23} ");
    let available = MAX_FINDING_WIDTH - display_width(&prefix);
    let fits = |message: &str| {
        !message.is_empty()
            && !message.chars().any(char::is_control)
            && message.chars().count() <= available
            && display_width(message) <= available
    };
    let summary = match summarized_message(row) {
        Some(summary) if fits(&summary) => summary,
        _ => {
            let first = row.message.lines().next().unwrap_or_default().trim();
            let sentence = first.split_once(". ").map(|(sentence, _)| sentence);
            match (fits(first), sentence.filter(|sentence| fits(sentence))) {
                (true, _) if row.message.trim() == first => first.to_string(),
                (_, Some(sentence)) => sentence.to_string(),
                _ => fallback(&row.check_name, row.status).to_string(),
            }
        }
    };
    format!("{prefix}{summary}")
}

fn summarized_message(row: &WorkspaceDoctorResult) -> Option<String> {
    match row.check_name.as_str() {
        "workspace-convergence" => {
            let (pending, _) = row.message.split_once(" of ")?;
            let pending: u64 = pending.parse().ok()?;
            let noun = if pending == 1 {
                "workspace still uses"
            } else {
                "workspaces still use"
            };
            Some(format!("{pending} {noun} older copies of Orbit's files"))
        }
        "routine-freshness" => {
            let (first, _) = row.message.split_once(", older than ")?;
            Some(first.trim_start_matches("routine ").replace('\'', ""))
        }
        check if check.starts_with("artifacts-") => {
            let (summary, _) = row.message.split_once(" — ")?;
            Some(summary.to_string())
        }
        check if check.starts_with("provider-limits") => {
            let summary = row
                .message
                .split_once(": ")
                .map(|(head, _)| head)
                .or_else(|| row.message.split_once("; ").map(|(head, _)| head))?;
            Some(summary.trim().to_string())
        }
        "pull-gates" => {
            let (summary, _) = row.message.split_once(": ")?;
            Some(summary.trim().to_string())
        }
        "clock-unit" if row.message.contains("Two installs; the clock can drift") => {
            Some("clock unit runs a different orbit binary; the clock can drift".to_string())
        }
        "build-budget" => {
            let (_, detail) = row.message.split_once(": Drain concurrency ")?;
            let (concurrency, slots) = detail.split_once(" exceeds host build slots ")?;
            let (slots, _) = slots.split_once(". ")?;
            let concurrency: u64 = concurrency.parse().ok()?;
            let slots: u64 = slots.parse().ok()?;
            Some(format!(
                "the drain may run {concurrency} tasks, but this host can build {slots} at once"
            ))
        }
        "task-relations" => {
            let (count, _) = row.message.split_once(" unresolved relation/dependency")?;
            let count: u64 = count.parse().ok()?;
            let line = if count == 1 {
                "1 task relation or dependency points to a missing task".to_string()
            } else {
                format!("{count} task relations or dependencies point to missing tasks")
            };
            Some(line)
        }
        "store-retention" => {
            let (size, _) = row.message.strip_prefix("host store ")?.split_once(" (")?;
            Some(format!("the host store has {size}"))
        }
        _ => None,
    }
}

fn fallback(check: &str, status: WorkspaceDoctorStatus) -> &'static str {
    match check {
        check if check.starts_with("artifacts-") => "Some Orbit-managed files need attention",
        "automation-consumers" => "An automated reviewer needs attention",
        "build-budget" => "A drain can start more work than this host can build",
        "claude-worker-token" => "Check Claude worker credentials and execution.env.pass",
        "clock-unit" => "Check the Orbit scheduler clock unit",
        "config" => "Check the workspace or host configuration",
        "database" => "The database needs attention",
        "disk-space" => "This host is low on storage",
        "env-pass" | "validation-env" => "Check the worker environment",
        "git-protection" => "A Git operation was blocked",
        "github-auth" => "Check GitHub access for this workspace",
        "orphan-task-stores" => "Some task stores have no registered workspace",
        check if check.starts_with("provider") => "Check the provider setup",
        "pull-gates" => "Replica validation gates differ from the owner's",
        "retired-config-keys" => "Replace configuration keys that no longer work",
        "routine-freshness" => "An enabled routine is overdue",
        "runtime" => "Orbit could not open the workspace",
        "search-index" => "The search index needs attention",
        "store-retention" => "Review the host store and retention settings",
        "workspace-convergence" => "Some workspaces need their Orbit files checked",
        _ if status == WorkspaceDoctorStatus::Error => "This check failed",
        _ => "Review this check",
    }
}
