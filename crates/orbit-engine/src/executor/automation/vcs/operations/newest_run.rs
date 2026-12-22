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

/// What makes two check runs on one head runs of the same check. The
/// `isRequired` answer is part of it, so a run the forge does not require
/// never replaces one it does.
#[derive(PartialEq, Eq)]
struct SameCheck<'a> {
    name: &'a str,
    required: Option<bool>,
    identity: CheckIdentity,
}

struct CheckRun<'a> {
    check: SameCheck<'a>,
    suite: Option<u64>,
    started_at: Option<DateTime<FixedOffset>>,
    completed: bool,
    succeeded: bool,
}

impl<'a> CheckRun<'a> {
    fn parse(context: &'a Value) -> Option<Self> {
        let field = |name: &str| context.get(name).and_then(Value::as_str);
        let suite = context.get("checkSuite")?;
        let completed = field("status") == Some("COMPLETED") && field("conclusion").is_some();
        Some(Self {
            check: SameCheck {
                name: field("name")
                    .map(str::trim)
                    .filter(|name| !name.is_empty())?,
                required: context.get("isRequired").and_then(Value::as_bool),
                identity: CheckIdentity::parse(suite)?,
            },
            suite: suite.get("databaseId").and_then(Value::as_u64),
            started_at: field("startedAt").and_then(start_time),
            completed,
            succeeded: completed && field("conclusion") == Some("SUCCESS"),
        })
    }

    /// Read a REST check run. It names no workflow, so `workflow_runs`, the
    /// head's Actions run listing, supplies the one behind its suite.
    fn parse_rest(check: &'a Value, workflow_runs: &[Value]) -> Option<Self> {
        let field = |name: &str| check.get(name).and_then(Value::as_str);
        let suite = check.pointer("/check_suite/id").and_then(Value::as_u64)?;
        let workflow = workflow_runs
            .iter()
            .find(|run| run.get("check_suite_id").and_then(Value::as_u64) == Some(suite))?
            .get("workflow_id")?
            .as_u64()?;
        let completed = field("status") == Some("completed") && field("conclusion").is_some();
        Some(Self {
            check: SameCheck {
                name: field("name")
                    .map(str::trim)
                    .filter(|name| !name.is_empty())?,
                required: None,
                identity: CheckIdentity {
                    workflow: Some(workflow),
                    app_id: check.pointer("/app/id")?.as_u64()?,
                },
            },
            suite: Some(suite),
            started_at: field("started_at").and_then(start_time),
            completed,
            succeeded: completed && field("conclusion") == Some("success"),
        })
    }
}

fn start_time(started_at: &str) -> Option<DateTime<FixedOffset>> {
    DateTime::parse_from_rfc3339(started_at).ok()
}

/// The contexts of one head commit's rollup that still stand, in order.
///
/// A completed check run is dropped only when a later run of the same check
/// (same name, app and workflow) in another check suite is the newest one and
/// concluded `SUCCESS`. Every run of that check must carry a suite and a start
/// time, and the newest must start strictly after each run of the other
/// suites; otherwise the runs are not ordered and all of them stand. A newest
/// run that is pending, failed, skipped, neutral or cancelled replaces
/// nothing. Jobs that share a name inside one suite are siblings, not reruns,
/// and never replace each other.
///
/// `contexts` are GraphQL rollup nodes with `startedAt` and `checkSuite`
/// (`databaseId`, `app`, `workflowRun`). One without them always stands.
pub fn newest_check_runs(contexts: &[Value]) -> Vec<&Value> {
    standing(
        contexts,
        &contexts.iter().map(CheckRun::parse).collect::<Vec<_>>(),
    )
}

/// [`newest_check_runs`] over a commit's REST check runs, with the workflow
/// identities its `workflow_runs` listing reports. A check whose suite the
/// listing does not name always stands.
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
    for other in runs
        .iter()
        .flatten()
        .filter(|other| other.check == run.check)
    {
        let (Some(suite), Some(started_at)) = (other.suite, other.started_at) else {
            return false;
        };
        same_check.push((suite, started_at, other.succeeded));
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
