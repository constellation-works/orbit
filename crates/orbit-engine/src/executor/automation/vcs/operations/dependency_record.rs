//! Bounded dependency-only evidence from a trusted source checkout.

use orbit_common::OrbitError;
use orbit_types::workflow::{CiDependencyEvidenceField, CiDependencyEvidenceRecord};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::Path;

use super::input::{number, same, text};
use super::workflow_api::{api, unreadable};
use super::workflow_snapshot::Snapshot;
use crate::context::VcsEnvironment;
use crate::executor::automation::ci::log_signature::{LineKind, classify_log_lines, log_payload};
use crate::executor::automation::vcs::operations::completion_deadline::Deadline;
use crate::executor::automation::vcs::operations::read_cache::contents_endpoint;

/// The run a dependency record is authenticated against: its deadline,
/// trusted checkout, pull request snapshot, failed jobs and accepted base.
pub(super) struct DependencyRun<'a> {
    pub(super) process_env: &'a dyn VcsEnvironment,
    pub(super) deadline: Deadline,
    pub(super) workspace: &'a Path,
    pub(super) snapshot: &'a Snapshot,
    pub(super) run: &'a Value,
    pub(super) failed: &'a [Value],
    pub(super) accepted: &'a str,
}

/// Authentication binds the run, the failed job and its workflow source to
/// one log.
pub(super) fn authenticate_dependency_record(
    dependency_run: DependencyRun<'_>,
    job: &Value,
    workflow_path: &str,
    source: &str,
    log: &str,
) -> Result<Value, OrbitError> {
    let DependencyRun {
        process_env,
        deadline,
        workspace,
        snapshot,
        run,
        failed,
        accepted,
    } = dependency_run;
    let records = classify_log_lines(log)
        .into_iter()
        .filter(|(kind, _)| {
            !matches!(
                kind,
                LineKind::RunCommand
                    | LineKind::CommandBody
                    | LineKind::ParamDump
                    | LineKind::EndGroup
            )
        })
        .filter_map(|(_, line)| {
            orbit_tools::github_cli::strip_ansi_sequences(log_payload(line))
                .strip_prefix("orbit-dependency-evidence:")
                .map(str::to_owned)
        })
        .map(|record| {
            if record.len() > 8192 {
                Err(unreadable("oversized dependency record"))
            } else {
                CiDependencyEvidenceRecord::parse(&record)
                    .map_err(|_| unreadable("dependency JSON"))
            }
        })
        .collect::<Result<Vec<_>, _>>()?;
    let [record]: [_; 1] = records
        .try_into()
        .map_err(|_| unreadable("missing or ambiguous dependency record"))?;
    if !record.is_dependency_failure_v1() {
        return Err(unreadable("legacy dependency record"));
    }
    same_record_field(
        &record.repository,
        &json!(snapshot.repository),
        "dependency repository",
    )?;
    same_record_field(&record.run_id, &run["id"], "dependency run")?;
    same_record_field(
        &record.run_attempt,
        &run["run_attempt"],
        "dependency attempt",
    )?;
    same_record_field(&record.head_sha, &run["head_sha"], "dependency head")?;
    same_record_field(&record.source.job_id, &job["id"], "dependency source job")?;
    same_record_field(
        &record.source.job_name,
        &job["name"],
        "dependency source name",
    )?;
    let steps = job["steps"]
        .as_array()
        .ok_or_else(|| unreadable("dependency steps"))?;
    let bad = steps
        .iter()
        .filter(|step| step["conclusion"] == "failure")
        .collect::<Vec<_>>();
    let [step] = bad.as_slice() else {
        return Err(unreadable("independent waiter failure"));
    };
    same_record_field(
        &record.source.step_name,
        &step["name"],
        "dependency step name",
    )?;
    same_record_field(
        &record.source.step_number,
        &step["number"],
        "dependency step number",
    )?;
    // Other failed steps or unknown results were already vetoed by the adapter.
    let workflow: Value =
        serde_yaml::from_str(source).map_err(|_| unreadable("dependency workflow"))?;
    let key = record
        .source
        .job_key
        .as_deref()
        .filter(|key| !key.is_empty())
        .ok_or_else(|| unreadable("job_key"))?;
    let source_job = &workflow["jobs"][key];
    if super::workflow_dependency::job_names(key, source_job)?
        != vec![text(job, "name", unreadable)?.to_string()]
    {
        return Err(unreadable("dependency source workflow job"));
    }
    let source_steps = source_job["steps"]
        .as_array()
        .ok_or_else(|| unreadable("dependency source steps"))?;
    let matching = source_steps
        .iter()
        .filter(|candidate| candidate["name"] == step["name"])
        .collect::<Vec<_>>();
    let [producer] = matching.as_slice() else {
        return Err(unreadable("ambiguous producer step"));
    };
    same(
        &producer["env"]["ORBIT_DEPENDENCY_JOB_NAME"],
        &job["name"],
        "producer job binding",
        unreadable,
    )?;
    same(
        &producer["env"]["ORBIT_DEPENDENCY_STEP"],
        &step["name"],
        "producer step binding",
        unreadable,
    )?;
    let helper = text(&producer["env"], "ORBIT_DEPENDENCY_PRODUCER", unreadable)?;
    if helper
        .split('/')
        .any(|part| part.is_empty() || part == "." || part == "..")
        || !helper
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b))
    {
        return Err(unreadable("producer helper path"));
    }
    let checkouts = source_steps
        .iter()
        .take_while(|candidate| candidate["name"] != step["name"])
        .filter(|candidate| {
            candidate["uses"]
                .as_str()
                .is_some_and(|uses| uses.starts_with("actions/checkout@"))
                && candidate["with"]["ref"]
                    == "${{ github.event.pull_request.base.sha || github.sha }}"
                && candidate["with"].get("sparse-checkout").is_none()
                && candidate["with"].get("submodules").is_none()
                && candidate["with"].get("lfs").is_none()
                && candidate["with"]["persist-credentials"] == false
        })
        .collect::<Vec<_>>();
    let checkout = checkouts
        .iter()
        .find(|checkout| checkout["with"]["path"] == producer["working-directory"])
        .ok_or_else(|| unreadable("producer requires a complete trusted source checkout"))?;
    if !checkout["uses"]
        .as_str()
        .and_then(|uses| uses.split_once('@'))
        .is_some_and(|(_, sha)| super::input::valid_expected_remote_sha(Some(sha)))
    {
        return Err(unreadable("producer checkout action is not immutable"));
    }
    if checkout.get("env").is_some()
        || checkout["with"]
            .get("repository")
            .is_some_and(|repository| {
                repository != "${{ github.repository }}"
                    && repository != &json!(snapshot.repository)
            })
    {
        return Err(unreadable("producer checkout source override"));
    }
    let checkout_path = text(&checkout["with"], "path", unreadable)?;
    if !checkout_path
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"/._-".contains(&byte))
        || checkout_path.starts_with('/')
        || checkout_path
            .split('/')
            .any(|part| part == ".." || part.is_empty())
    {
        return Err(unreadable("producer checkout escapes its source root"));
    }
    // The trusted workspace owns interpreter/import/tool isolation, rather
    // than the generic adapter attempting to interpret a command language.
    // Authenticate its versioned promise and the exact workflow source below.
    // An absolute shell entrypoint avoids inherited executable lookup before
    // that trusted invocation starts; its remaining semantics are workspace policy.
    let shell = text(producer, "shell", unreadable)?;
    if !shell.starts_with('/') || !shell.contains("{0}") {
        return Err(unreadable("producer requires an explicit absolute shell"));
    }
    text(producer, "run", unreadable)?;
    same(
        &producer["env"]["ORBIT_DEPENDENCY_EXECUTION"],
        &json!("isolated-source-v1"),
        "producer isolated source contract",
        unreadable,
    )?;
    same_record_field(
        &record.execution_contract,
        &producer["env"]["ORBIT_DEPENDENCY_EXECUTION"],
        "dependency execution contract",
    )?;
    same(
        &producer["env"]["ORBIT_DEPENDENCY_PRODUCER_SHA"],
        &json!("${{ github.event.pull_request.base.sha || github.sha }}"),
        "producer source revision binding",
        unreadable,
    )?;
    let execution = record
        .execution_sha
        .as_deref()
        .filter(|sha| !sha.is_empty())
        .ok_or_else(|| unreadable("execution_sha"))?;
    if !super::input::valid_expected_remote_sha(Some(execution)) {
        return Err(unreadable("workflow execution revision"));
    }
    // The source-isolation promise and invocation are authenticated by workflow
    // parity. A checkout alone cannot establish which imports/tools executed.
    // The promise trusts runner/OS integrity; it is not a sandbox attestation.
    same(
        &snapshot.pr["merge_commit_sha"],
        &json!(execution),
        "current event merge revision",
        unreadable,
    )?;
    let event_base = text(&run["pull_requests"][0]["base"], "sha", unreadable)?;
    same(
        &snapshot.pr["base"]["sha"],
        &json!(event_base),
        "event base remains current",
        unreadable,
    )?;
    same_record_field(
        &record.producer_sha,
        &json!(event_base),
        "producer source tree revision",
    )?;
    deadline.execute(
        process_env,
        "git",
        vec![
            "merge-base".into(),
            "--is-ancestor".into(),
            accepted.into(),
            event_base.into(),
        ],
        workspace,
        "trusted producer base ancestry",
    )?;
    let execution_commit = api(
        process_env,
        deadline,
        workspace,
        &format!("repos/{{owner}}/{{repo}}/git/commits/{execution}"),
    )?;
    same(
        &execution_commit["sha"],
        &json!(execution),
        "execution commit",
        unreadable,
    )?;
    let parents = execution_commit["parents"]
        .as_array()
        .ok_or_else(|| unreadable("execution parents"))?;
    if parents.len() != 2 || parents[0]["sha"] != event_base || parents[1]["sha"] != run["head_sha"]
    {
        return Err(unreadable("execution is not the event merge"));
    }
    let expected_ref = format!(
        "{}/{workflow_path}@refs/pull/{}/merge",
        snapshot.repository, snapshot.pr["number"]
    );
    same_record_field(
        &record.workflow_ref,
        &json!(expected_ref),
        "dependency workflow ref",
    )?;
    let mut helper_blob = None;
    for revision in [
        accepted,
        event_base,
        text(run, "head_sha", unreadable)?,
        execution,
    ] {
        let contents = api(
            process_env,
            deadline,
            workspace,
            &contents_endpoint(helper, revision),
        )?;
        same(&contents["path"], &json!(helper), "helper path", unreadable)?;
        same(&contents["type"], &json!("file"), "helper file", unreadable)?;
        let blob = text(&contents, "sha", unreadable)?;
        if helper_blob.as_ref().is_some_and(|prior| prior != blob) {
            return Err(unreadable("producer helper changed"));
        }
        helper_blob = Some(blob.to_string());
        let workflow_contents = api(
            process_env,
            deadline,
            workspace,
            &contents_endpoint(workflow_path, revision),
        )?;
        let original = api(
            process_env,
            deadline,
            workspace,
            &contents_endpoint(workflow_path, accepted),
        )?;
        same(
            &workflow_contents["path"],
            &json!(workflow_path),
            "execution workflow path",
            unreadable,
        )?;
        same(
            &workflow_contents["type"],
            &json!("file"),
            "execution workflow file",
            unreadable,
        )?;
        same(
            &workflow_contents["sha"],
            &original["sha"],
            "execution workflow source",
            unreadable,
        )?;
    }
    let helper_source = deadline
        .execute(
            process_env,
            "git",
            vec!["show".into(), format!("{accepted}:{helper}")],
            workspace,
            "trusted dependency helper",
        )?
        .stdout;
    let local_blob = deadline
        .execute(
            process_env,
            "git",
            vec!["rev-parse".into(), format!("{accepted}:{helper}")],
            workspace,
            "trusted dependency helper blob",
        )?
        .stdout;
    if helper_blob.as_deref() != Some(local_blob.trim()) || helper_source.len() > 64 * 1024 {
        return Err(unreadable("unavailable trusted helper source"));
    }
    let dependencies = record
        .dependencies
        .as_deref()
        .filter(|items| !items.is_empty() && items.len() <= 100)
        .ok_or_else(|| unreadable("dependency identities"))?;
    let mut ids = BTreeSet::new();
    for dependency in dependencies {
        let id = dependency
            .job_id
            .filter(|id| *id > 0)
            .ok_or_else(|| unreadable("job_id"))?;
        if id == number(job, "id", unreadable)? || !ids.insert(id) {
            return Err(unreadable("ambiguous dependency graph"));
        }
        let actual = failed
            .iter()
            .find(|job| job["id"].as_u64() == Some(id))
            .ok_or_else(|| unreadable("dependency is not a failed job of this attempt"))?;
        same_record_field(&dependency.status, &actual["status"], "dependency outcome")?;
        same_record_field(
            &dependency.conclusion,
            &actual["conclusion"],
            "dependency outcome",
        )?;
        same_record_field(&dependency.job_name, &actual["name"], "dependency name")?;
        // A step-only wait cannot prove the entire dependency failure in v1.
        if dependency.has_step_evidence {
            return Err(unreadable(
                "step-only dependency is not a job failure proof",
            ));
        }
    }
    Ok(json!({
        "job_id": job["id"],
        "dependency_ids": ids,
        "record": record.into_wire(),
        "helper_blob": helper_blob,
    }))
}

fn same_record_field<T>(
    record: &CiDependencyEvidenceField<T>,
    provider: &Value,
    label: &str,
) -> Result<(), OrbitError>
where
    Value: PartialEq<T>,
{
    if record.matches_json(provider) {
        Ok(())
    } else {
        Err(unreadable(&format!("foreign or changed {label}")))
    }
}
