//! The short human doctor report. The full and machine views keep the original rows.

use orbit_core::app::doctor::{WorkspaceDoctorResult, WorkspaceDoctorStatus};
use std::fmt::Write;

use crate::output::common::wrap::display_width;

const MAX_FINDING_WIDTH: usize = 100;

pub(super) fn short_report(rows: &[WorkspaceDoctorResult], deferred: &[&str]) -> String {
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
        "artifacts-auto-tasks" => {
            let (summary, _) = row.message.split_once(" — ")?;
            Some(summary.to_string())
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
            Some(format!(
                "{count} task relations or dependencies point to missing tasks"
            ))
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
        "automation-consumers" => "An automated reviewer needs attention",
        "build-budget" => "A drain can start more work than this host can build",
        "config" => "Check the workspace or host configuration",
        "database" => "The database needs attention",
        "disk-space" => "This host is low on storage",
        "env-pass" | "validation-env" => "Check the worker environment",
        "git-protection" => "A Git operation was blocked",
        "github-auth" => "Check GitHub access for this workspace",
        "orphan-task-stores" => "Some task stores have no registered workspace",
        "provider" | "provider-auth" | "provider-limits" => "Check the provider setup",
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

#[cfg(test)]
mod tests {
    use super::*;
    use orbit_core::app::doctor::doctor_report_probes;

    fn warning(name: &str, message: String, fix: Option<&str>) -> WorkspaceDoctorResult {
        WorkspaceDoctorResult {
            check_name: name.to_string(),
            status: WorkspaceDoctorStatus::Warning,
            message,
            remediation: fix.map(str::to_string),
            call: None,
            duration_ms: 0,
        }
    }

    #[test]
    fn report_fits_each_registered_probe_and_requires_a_warning_next_step() {
        for probe in doctor_report_probes() {
            let message = "long detail without a short sentence ".repeat(20);
            let mut row = warning(probe.name, message, None);
            assert_eq!(
                short_report(std::slice::from_ref(&row), &[]),
                "orbit doctor: 1 check fine"
            );
            row.remediation = Some("Inspect the check and correct the named setting.".to_string());
            let report = short_report(&[row], &[]);
            let mut lines = report.lines().filter(|line| line.starts_with("  "));
            let line = lines.next().expect("finding line");
            assert!(
                line.contains(probe.name) && display_width(line) <= 100,
                "{line}"
            );
            assert!(lines.next().is_none(), "{report}");
            assert!(report.contains("orbit doctor --check <name>"), "{report}");
        }
    }

    #[test]
    fn report_groups_actions_and_counts_deferred_checks() {
        let repair = warning(
            "workspace-convergence",
            "5 of 14 registered workspace(s) have pending managed-artifact changes: a, b, c".into(),
            Some("Run `orbit workspace sync --all` on this host."),
        );
        let build = warning(
            "build-budget",
            "run: Drain concurrency 17 exceeds host build slots 15. Change ORBIT_BUILD_SLOTS."
                .into(),
            Some("Lower the drain concurrency."),
        );
        let report = short_report(&[build, repair], &["store-retention"]);
        assert!(report.starts_with("orbit doctor: 2 findings, 0 checks fine\n"));
        assert!(
            report
                .lines()
                .last()
                .expect("footer")
                .ends_with("1 check not run (store-retention, use --deep)")
        );
        assert!(report.contains("Orbit can repair these\n  workspace-convergence"));
        assert!(report.contains("5 workspaces still use older copies of Orbit's files"));
        assert!(report.contains("These need you\n  build-budget"));
        assert!(report.contains("the drain may run 17 tasks, but this host can build 15 at once"));
    }

    #[test]
    fn healthy_report_is_a_single_line_with_or_without_deferred_checks() {
        let row = warning(
            "github-auth",
            "Remote write access is unconfirmed".into(),
            None,
        );
        assert_eq!(
            short_report(std::slice::from_ref(&row), &["store-retention"]),
            "orbit doctor: 1 check fine    1 check not run (store-retention, use --deep)"
        );
    }
}
