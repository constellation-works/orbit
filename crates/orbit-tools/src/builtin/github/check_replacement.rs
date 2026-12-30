//! Exact-head evidence for superseding a skipped or neutral check run.

use chrono::{DateTime, FixedOffset};
use orbit_exec::ExecRequest;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

use super::task_prs::commit_workflow_runs_api;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Conclusion {
    Inconclusive,
    Success,
    Other,
}

struct CheckRun<'a> {
    id: u64,
    name: &'a str,
    app: u64,
    suite: u64,
    start: Option<DateTime<FixedOffset>>,
    conclusion: Conclusion,
}

impl<'a> CheckRun<'a> {
    fn parse(row: &'a Value, head: &str) -> Option<Self> {
        if row.get("head_sha")?.as_str()? != head {
            return None;
        }
        Some(Self {
            id: id(row.get("id")?)?,
            name: text(row.get("name")?)?,
            app: id(row.pointer("/app/id")?)?,
            suite: id(row.pointer("/check_suite/id")?)?,
            start: row["started_at"]
                .as_str()
                .and_then(|text| DateTime::parse_from_rfc3339(text).ok()),
            conclusion: conclusion(row.get("status")?.as_str()?, row["conclusion"].as_str()),
        })
    }

    fn read_history(head: &str, document: &'a Value) -> Option<Vec<Self>> {
        if !orbit_types::plugin::is_full_commit_id(head) {
            return None;
        }
        let mut ids = HashSet::new();
        complete_list(document, "check_runs")?
            .iter()
            .map(|row| {
                let run = Self::parse(row, head)?;
                ids.insert(run.id).then_some(run)
            })
            .collect()
    }

    fn later_success<'runs>(
        runs: &'runs [Self],
        skipped_id: u64,
        name: &str,
        app: u64,
    ) -> Option<(&'runs Self, &'runs Self)> {
        let skipped = runs.iter().find(|check| check.id == skipped_id)?;
        if skipped.conclusion != Conclusion::Inconclusive
            || skipped.name != name
            || skipped.app != app
        {
            return None;
        }
        let mut newest = skipped;
        let mut tied = false;
        for run in runs {
            if run.id == skipped_id || run.name != skipped.name || run.app != skipped.app {
                continue;
            }
            if run.conclusion == Conclusion::Other {
                return None;
            }
            match run.start.as_ref()?.cmp(newest.start.as_ref()?) {
                std::cmp::Ordering::Greater => {
                    newest = run;
                    tied = false;
                }
                std::cmp::Ordering::Equal => tied = true,
                std::cmp::Ordering::Less => {}
            }
        }
        if tied || newest.conclusion != Conclusion::Success {
            return None;
        }
        Some((skipped, newest))
    }
}

struct WorkflowRun<'a> {
    id: u64,
    workflow_id: u64,
    path: &'a str,
}

/// Complete, single-page Check Runs and Actions workflow evidence for an exact head.
/// Use it only to prove that a skipped result has been superseded by a success.
pub struct CheckRunEvidence<'a> {
    head: &'a str,
    checks: Vec<CheckRun<'a>>,
    workflows: HashMap<u64, WorkflowRun<'a>>,
}

impl<'a> CheckRunEvidence<'a> {
    /// Parse the two bounded responses. An incomplete list, a row from another
    /// head, or a duplicate identity cannot prove a replacement.
    pub fn from_responses(head: &'a str, checks: &'a Value, workflows: &'a Value) -> Option<Self> {
        Self::with_checks(head, CheckRun::read_history(head, checks)?, workflows)
    }

    fn with_checks(head: &'a str, checks: Vec<CheckRun<'a>>, workflows: &'a Value) -> Option<Self> {
        let mut by_suite = HashMap::new();
        for row in complete_list(workflows, "workflow_runs")? {
            if row.get("head_sha")?.as_str()? != head {
                return None;
            }
            let suite = id(row.get("check_suite_id")?)?;
            let path = text(row.get("path")?)?;
            let file = path.strip_prefix(".github/workflows/")?;
            if file.contains('/')
                || file.contains("..")
                || !(file.ends_with(".yml") || file.ends_with(".yaml"))
            {
                return None;
            }
            let run = WorkflowRun {
                id: id(row.get("id")?)?,
                workflow_id: id(row.get("workflow_id")?)?,
                path,
            };
            if by_suite.insert(suite, run).is_some() {
                return None;
            }
        }
        Some(Self {
            head,
            checks,
            workflows: by_suite,
        })
    }

    /// Whether another observation of a REST check row can be set aside.
    /// A changed check identity or a non-skip in either read keeps its effect.
    pub fn supersedes_rest_row(&self, row: &Value) -> bool {
        let Some(skipped) = CheckRun::parse(row, self.head) else {
            return false;
        };
        skipped.conclusion == Conclusion::Inconclusive
            && self
                .later_success(skipped.id, skipped.name, skipped.app)
                .is_some()
    }

    fn later_success(
        &self,
        skipped_id: u64,
        name: &str,
        app: u64,
    ) -> Option<(&CheckRun<'_>, &WorkflowRun<'_>)> {
        let (skipped, newest) = CheckRun::later_success(&self.checks, skipped_id, name, app)?;
        let old_workflow = self.workflows.get(&skipped.suite)?;
        for run in self
            .checks
            .iter()
            .filter(|run| run.name == name && run.app == app)
        {
            self.workflows.get(&run.suite)?;
        }
        let workflow = self.workflows.get(&newest.suite)?;
        (workflow.path == old_workflow.path).then_some((newest, workflow))
    }
}

fn conclusion(status: &str, result: Option<&str>) -> Conclusion {
    if !status.eq_ignore_ascii_case("completed") {
        return Conclusion::Other;
    }
    match result {
        Some(value) if value.eq_ignore_ascii_case("success") => Conclusion::Success,
        Some(value)
            if value.eq_ignore_ascii_case("skipped") || value.eq_ignore_ascii_case("neutral") =>
        {
            Conclusion::Inconclusive
        }
        _ => Conclusion::Other,
    }
}

fn id(value: &Value) -> Option<u64> {
    value.as_u64().filter(|id| *id > 0)
}

fn text(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.trim().is_empty())
}

fn complete_list<'a>(value: &'a Value, key: &str) -> Option<&'a [Value]> {
    let rows = value.get(key)?.as_array()?;
    (rows.len() <= 100 && value.get("total_count")?.as_u64()? == rows.len() as u64)
        .then_some(rows.as_slice())
}

fn inconclusive_rollup_check(row: &Value) -> bool {
    row["__typename"] == "CheckRun"
        && row["status"].as_str().is_some_and(|status| {
            conclusion(status, row["conclusion"].as_str()) == Conclusion::Inconclusive
        })
}

/// Request a bounded page of a commit's check history. The reducer checks
/// completeness against `total_count` before using any of its rows.
pub fn exact_head_check_history(head: &str) -> Option<ExecRequest> {
    orbit_types::plugin::is_full_commit_id(head).then(|| {
        super::gh_exec_request(
            vec![
                "api".into(),
                format!(
                    "repos/{{owner}}/{{repo}}/commits/{head}/check-runs?filter=all&per_page=100"
                ),
            ],
            None,
            crate::TIMEOUT_DEFAULT_MS,
        )
    })
}

/// Reconcile the required or owed skipped runs in a head-verified GitHub rollup.
/// The caller identifies those contexts from its current policy. Both reads
/// must fit one complete page. Read workflows only after a candidate success
/// has survived the check history. A read gap leaves the inconclusive row intact.
pub fn reconcile_skipped_checks(
    head: &str,
    contexts: &[Value],
    applies: impl Fn(&Value) -> bool,
    mut read: impl FnMut(ExecRequest) -> Option<Value>,
) -> Option<Vec<Value>> {
    let candidates: Vec<_> = contexts
        .iter()
        .enumerate()
        .filter(|(_, row)| inconclusive_rollup_check(row) && applies(row))
        .filter_map(|(index, row)| {
            Some((
                index,
                id(row.get("databaseId")?)?,
                text(row.get("name")?)?.to_owned(),
                id(row.pointer("/checkSuite/app/databaseId")?)?,
            ))
        })
        .collect();
    if candidates.is_empty() {
        return None;
    }
    let checks = read(exact_head_check_history(head)?)?;
    let runs = CheckRun::read_history(head, &checks)?;
    if !candidates.iter().any(|(_, skipped, name, app)| {
        CheckRun::later_success(&runs, *skipped, name, *app).is_some()
    }) {
        return None;
    }
    let workflows = read(commit_workflow_runs_api(head, 1).ok()?)?;
    let evidence = CheckRunEvidence::with_checks(head, runs, &workflows)?;

    let mut reconciled = None;
    for (index, skipped, name, app) in candidates {
        let Some((run, workflow)) = evidence.later_success(skipped, &name, app) else {
            continue;
        };
        let row = &mut reconciled.get_or_insert_with(|| contexts.to_vec())[index];
        row["databaseId"] = json!(run.id);
        row["status"] = json!("COMPLETED");
        row["conclusion"] = json!("SUCCESS");
        let workflow_name = row
            .pointer("/checkSuite/workflowRun/workflow/name")
            .cloned();
        row["checkSuite"]["databaseId"] = json!(run.suite);
        row["checkSuite"]["workflowRun"] = json!({
            "databaseId": workflow.id,
            "workflow": {"databaseId": workflow.workflow_id, "name": workflow_name},
        });
    }
    reconciled
}
