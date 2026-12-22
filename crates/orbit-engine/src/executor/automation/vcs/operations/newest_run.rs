//! Which reported runs of one check still stand on a head commit.
//!
//! A second workflow run on the same head reports its checks beside the first
//! run's, so a rollup can carry a failure and a later pass of one check. Every
//! reader that judges a head's checks applies this one rule first.

use chrono::{DateTime, FixedOffset};
use serde_json::Value;

/// The workflow and app a check suite belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::executor::automation::vcs) struct CheckIdentity {
    workflow: Option<u64>,
    app_id: u64,
}

impl CheckIdentity {
    /// Read a GraphQL `checkSuite`. An explicit `null` workflow run is a check
    /// no workflow produced; an absent field is an unknown identity.
    pub(in crate::executor::automation::vcs) fn parse(suite: &Value) -> Option<Self> {
        let workflow = match suite.get("workflowRun")? {
            Value::Null => None,
            run => Some(run.pointer("/workflow/databaseId")?.as_u64()?),
        };
        Some(Self {
            workflow,
            app_id: suite.pointer("/app/databaseId")?.as_u64()?,
        })
    }
}

/// One reported check run. An unread field stays `None`, and replaces nothing.
struct CheckRun<'a> {
    name: &'a str,
    required: Option<bool>,
    identity: Option<CheckIdentity>,
    event: Option<&'a str>,
    suite: Option<u64>,
    started_at: Option<DateTime<FixedOffset>>,
    completed: bool,
    succeeded: bool,
}

impl<'a> CheckRun<'a> {
    fn parse(context: &'a Value) -> Option<Self> {
        let suite = &context["checkSuite"];
        let conclusion = context["conclusion"].as_str();
        let completed = context["status"] == "COMPLETED" && conclusion.is_some();
        Some(Self {
            name: reported(&context["name"])?,
            required: context["isRequired"].as_bool(),
            identity: CheckIdentity::parse(suite),
            event: reported(&suite["workflowRun"]["event"]),
            suite: suite["databaseId"].as_u64(),
            started_at: start_time(&context["startedAt"]),
            completed,
            succeeded: completed && conclusion == Some("SUCCESS"),
        })
    }

    /// Read a REST check run. It names no workflow or event, so
    /// `workflow_runs`, the head's Actions run listing, supplies the run
    /// behind its suite.
    fn parse_rest(check: &'a Value, workflow_runs: &'a [Value]) -> Option<Self> {
        let suite = check["check_suite"]["id"].as_u64();
        let workflow_run = workflow_runs
            .iter()
            .find(|run| suite.is_some() && run["check_suite_id"].as_u64() == suite);
        let conclusion = check["conclusion"].as_str();
        let completed = check["status"] == "completed" && conclusion.is_some();
        Some(Self {
            name: reported(&check["name"])?,
            required: None,
            identity: workflow_run
                .and_then(|run| run["workflow_id"].as_u64())
                .zip(check["app"]["id"].as_u64())
                .map(|(workflow, app_id)| CheckIdentity {
                    workflow: Some(workflow),
                    app_id,
                }),
            event: workflow_run.and_then(|run| reported(&run["event"])),
            suite,
            started_at: start_time(&check["started_at"]),
            completed,
            succeeded: completed && conclusion == Some("success"),
        })
    }
}

fn reported(value: &Value) -> Option<&str> {
    value
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn start_time(started_at: &Value) -> Option<DateTime<FixedOffset>> {
    DateTime::parse_from_rfc3339(started_at.as_str()?).ok()
}

/// The contexts of one head commit's rollup that still stand, in order.
///
/// A completed check run is dropped only when a later run of the same check
/// in another check suite is the newest one and concluded `SUCCESS`. Runs are
/// the same check when name, app, workflow, `isRequired` answer and the event
/// that triggered the workflow all match: a pass for a `push` says nothing
/// about a failure for a `pull_request`.
///
/// Nothing is dropped unless every run of that name has a known app and
/// workflow, and every run of that check has an event, a suite and a start
/// time. The newest must also start strictly after each run of the other
/// suites. A newest run that is pending, failed, skipped, neutral or cancelled
/// replaces nothing. Jobs that share a name inside one suite are siblings, not
/// reruns, and never replace each other.
///
/// GitHub does not say which merge commit a run tested, so this cannot compare
/// tested revisions. A later `pull_request` run on the same head normally
/// tested the same base or a newer one. It may have tested another base when
/// two pull requests share the head, or when the base branch was changed.
///
/// `contexts` are GraphQL rollup nodes with `startedAt` and `checkSuite`
/// (`databaseId`, `app`, `workflowRun` with its `event` and `workflow`). One
/// without them always stands.
pub fn newest_check_runs(contexts: &[Value]) -> Vec<&Value> {
    standing(
        contexts,
        &contexts.iter().map(CheckRun::parse).collect::<Vec<_>>(),
    )
}

/// [`newest_check_runs`] over a commit's REST check runs, with the workflow
/// and event its complete `workflow_runs` listing reports. When the listing
/// does not name a check's suite, every run of that name stands.
pub(super) fn newest_rest_check_runs<'a>(
    checks: &'a [Value],
    workflow_runs: &[Value],
) -> Vec<&'a Value> {
    let runs: Vec<_> = checks
        .iter()
        .map(|check| CheckRun::parse_rest(check, workflow_runs))
        .collect();
    standing(checks, &runs)
}

fn standing<'a>(reported: &'a [Value], runs: &[Option<CheckRun<'_>>]) -> Vec<&'a Value> {
    reported
        .iter()
        .zip(runs)
        .filter(|(_, run)| !run.as_ref().is_some_and(|run| superseded(run, runs)))
        .map(|(value, _)| value)
        .collect()
}

fn superseded(run: &CheckRun<'_>, runs: &[Option<CheckRun<'_>>]) -> bool {
    let mut same_check = Vec::new();
    for other in runs.iter().flatten().filter(|other| other.name == run.name) {
        if other.identity.is_none() {
            return false;
        }
        if other.identity != run.identity || other.required != run.required {
            continue;
        }
        let (Some(event), Some(suite), Some(started_at)) =
            (other.event, other.suite, other.started_at)
        else {
            return false;
        };
        if Some(event) == run.event {
            same_check.push((suite, started_at, other.succeeded));
        }
    }
    let Some(&(newest_suite, newest_start, succeeded)) = same_check
        .iter()
        .max_by_key(|(_, started_at, _)| *started_at)
    else {
        return false;
    };
    run.completed
        && succeeded
        && run.suite != Some(newest_suite)
        && same_check
            .iter()
            .all(|(suite, started_at, _)| *suite == newest_suite || *started_at < newest_start)
}
