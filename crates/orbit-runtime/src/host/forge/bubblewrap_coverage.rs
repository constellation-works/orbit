//! Hosted Linux test evidence from the CI workflow on the proposed head.

use orbit_common::{EnvSnapshot, OrbitError};
use orbit_tools::github_cli::{gh_exec_request, parse_gh_json};
use orbit_types::plugin::is_full_commit_id;
use orbit_types::workflow::{ObservedEvidence, PostHandoffEvidence, is_nextest_identity};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

#[cfg(test)]
use super::tests::bubblewrap_coverage as gh;
#[cfg(not(test))]
use crate::host::forge as gh;

const ARTIFACT_PREFIX: &str = "orbit-bubblewrap-coverage-v1-";

const MAX_JOB_PAGES: usize = 10;

const MAX_MANIFEST_BYTES: u64 = 512 * 1024;

#[derive(Deserialize)]
struct Manifest {
    schema_version: u32,
    run_id: u64,
    attempt: u64,
    head: String,
    tests: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ShardExecution {
    Valid(u64),
    Invalid,
}

pub(super) fn read(
    env: &EnvSnapshot,
    repo_root: &Path,
    number: u64,
    head: &str,
    final_pass: bool,
) -> Result<Option<ObservedEvidence>, OrbitError> {
    if !is_full_commit_id(head) {
        return Ok(None);
    }
    let caller = if final_pass {
        orbit_tools::github_quota::GithubCaller::DeliveryMutation
    } else {
        orbit_tools::github_quota::GithubCaller::Delivery
    };
    let endpoint = format!(
        "repos/{{owner}}/{{repo}}/actions/workflows/ci.yml/runs?head_sha={head}&event=pull_request"
    );
    let request = gh_exec_request(vec!["api".into(), endpoint], None, 15_000);
    let answer =
        gh::task_forge_gh_request_as(env, caller, request, repo_root, "gh api CI workflow runs")?;
    let runs = parse_gh_json(&answer, "gh api CI workflow runs")?;
    let Some(run) = runs["workflow_runs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|run| {
            run["id"].as_u64().is_some()
                && run["head_sha"].as_str() == Some(head)
                && run["event"].as_str() == Some("pull_request")
                && run["pull_requests"].as_array().is_some_and(|pulls| {
                    pulls
                        .iter()
                        .any(|pull| pull["number"].as_u64() == Some(number))
                })
        })
        .max_by_key(|run| run["id"].as_u64().unwrap_or(0))
    else {
        return Ok(None);
    };
    if run["conclusion"].as_str() != Some("success") || run["status"].as_str() != Some("completed")
    {
        return Ok(None);
    }
    let (Some(run_id), Some(attempt)) = (
        run["id"].as_u64(),
        run["run_attempt"].as_u64().filter(|&attempt| attempt >= 1),
    ) else {
        return Ok(None);
    };
    let Some(effective_shards) =
        read_effective_shards(env, repo_root, run_id, attempt, head, caller)?
    else {
        return Ok(None);
    };
    if !effective_shards
        .values()
        .any(|state| matches!(state, ShardExecution::Valid(_)))
    {
        return Ok(None);
    }
    let scratch = tempfile::tempdir()?;
    let request = gh_exec_request(
        vec![
            "run".into(),
            "download".into(),
            run_id.to_string(),
            "--pattern".into(),
            format!("{ARTIFACT_PREFIX}*"),
            "--dir".into(),
            scratch.path().to_string_lossy().into_owned(),
        ],
        None,
        45_000,
    );
    gh::task_forge_gh_request_as(
        env,
        caller,
        request,
        repo_root,
        "gh run download Linux test execution",
    )?;
    let mut candidates = Vec::new();
    let mut max_dir_attempt: BTreeMap<String, u64> = BTreeMap::new();
    for entry in fs::read_dir(scratch.path())? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let Some((dir_attempt, shard)) = name.to_str().and_then(parse_artifact_dir) else {
            continue;
        };
        let shard = shard.to_string();
        max_dir_attempt
            .entry(shard.clone())
            .and_modify(|highest| *highest = (*highest).max(dir_attempt))
            .or_insert(dir_attempt);
        candidates.push((entry.path(), dir_attempt, shard));
    }
    let mut tests = BTreeSet::new();
    for (dir_path, dir_attempt, shard) in candidates {
        let Some(&ShardExecution::Valid(effective_attempt)) = effective_shards.get(&shard) else {
            continue;
        };
        if dir_attempt != effective_attempt
            || max_dir_attempt.get(&shard) != Some(&effective_attempt)
        {
            continue;
        }
        let path = dir_path.join("coverage.json");
        if !fs::symlink_metadata(&path)
            .is_ok_and(|metadata| metadata.is_file() && metadata.len() <= MAX_MANIFEST_BYTES)
        {
            continue;
        }
        let mut bytes = Vec::new();
        File::open(path)?
            .take(MAX_MANIFEST_BYTES + 1)
            .read_to_end(&mut bytes)?;
        let Ok(manifest) = serde_json::from_slice::<Manifest>(&bytes) else {
            continue;
        };
        if manifest.schema_version == 1
            && manifest.head == head
            && manifest.run_id == run_id
            && manifest.attempt == effective_attempt
        {
            tests.extend(
                manifest
                    .tests
                    .into_iter()
                    .filter(|test| is_nextest_identity(test)),
            );
        }
    }
    if tests.is_empty() {
        return Ok(None);
    }
    let mut evidence = ObservedEvidence::new(
        PostHandoffEvidence::BubblewrapTests,
        format!(
            "pull request #{number} hosted Linux CI run {run_id} attempt {attempt} passed on head {head}"
        ),
    );
    evidence.bubblewrap_tests = tests.into_iter().collect();
    Ok(Some(evidence))
}

/// Resolve the latest still-effective execution attempt for each Linux test
/// shard from the workflow run's `filter=latest` jobs listing.
fn read_effective_shards(
    env: &EnvSnapshot,
    repo_root: &Path,
    run_id: u64,
    run_attempt: u64,
    head: &str,
    caller: orbit_tools::github_quota::GithubCaller,
) -> Result<Option<BTreeMap<String, ShardExecution>>, OrbitError> {
    let mut jobs = Vec::new();
    let mut expected_total: Option<u64> = None;
    let mut complete = false;
    for page in 1..=MAX_JOB_PAGES {
        let endpoint = if page == 1 {
            format!(
                "repos/{{owner}}/{{repo}}/actions/runs/{run_id}/jobs?filter=latest&per_page=100"
            )
        } else {
            format!(
                "repos/{{owner}}/{{repo}}/actions/runs/{run_id}/jobs?filter=latest&per_page=100&page={page}"
            )
        };
        let request = gh_exec_request(vec!["api".into(), endpoint], None, 15_000);
        let answer = gh::task_forge_gh_request_as(
            env,
            caller,
            request,
            repo_root,
            "gh api CI workflow jobs",
        )?;
        let payload = parse_gh_json(&answer, "gh api CI workflow jobs")?;
        let Some(page_jobs) = payload["jobs"].as_array() else {
            return Ok(None);
        };
        if let Some(total) = payload["total_count"].as_u64() {
            if let Some(prev_total) = expected_total {
                if prev_total != total {
                    return Ok(None);
                }
            } else {
                expected_total = Some(total);
            }
        }
        jobs.extend(page_jobs.iter().cloned());
        if expected_total.is_some_and(|total| jobs.len() as u64 >= total)
            || (expected_total.is_none() && page_jobs.len() < 100)
            || page_jobs.is_empty()
        {
            complete = true;
            break;
        }
    }
    if !complete || expected_total.is_some_and(|total| jobs.len() as u64 != total) {
        return Ok(None);
    }
    let mut shards = BTreeMap::new();
    for job in jobs {
        let Some(shard) = job["name"].as_str().and_then(shard_from_job_name) else {
            continue;
        };
        let valid_attempt = (job["run_id"].as_u64() == Some(run_id)
            && job["head_sha"].as_str() == Some(head)
            && job["status"].as_str() == Some("completed")
            && job["conclusion"].as_str() == Some("success"))
        .then(|| {
            job["run_attempt"]
                .as_u64()
                .filter(|&job_attempt| (1..=run_attempt).contains(&job_attempt))
        })
        .flatten();
        shards
            .entry(shard)
            .and_modify(|existing| *existing = ShardExecution::Invalid)
            .or_insert_with(|| match valid_attempt {
                Some(job_attempt) => ShardExecution::Valid(job_attempt),
                None => ShardExecution::Invalid,
            });
    }
    Ok(Some(shards))
}

/// Map a CI shard job display name to its `SHARD` artifact suffix.
fn shard_from_job_name(name: &str) -> Option<String> {
    if name == "Test extra partition" {
        return Some("extra".to_string());
    }
    if let Some(rest) = name.strip_prefix("Test shard ")
        && let Some((shard, total)) = rest.split_once('/')
        && !shard.is_empty()
        && !total.is_empty()
        && shard.bytes().all(|b| b.is_ascii_digit())
        && total.bytes().all(|b| b.is_ascii_digit())
    {
        return Some(shard.to_string());
    }
    if let Some(partition) = name.strip_prefix("Test partition ")
        && !partition.is_empty()
        && partition.bytes().all(|b| b.is_ascii_digit())
    {
        return Some(format!("partition-{partition}"));
    }
    None
}

/// Parse `<attempt>-<shard>` from an `orbit-bubblewrap-coverage-v1-` directory name.
fn parse_artifact_dir(name: &str) -> Option<(u64, &str)> {
    let rest = name.strip_prefix(ARTIFACT_PREFIX)?;
    let (attempt_str, shard) = rest.split_once('-')?;
    if shard.is_empty()
        || attempt_str.is_empty()
        || !attempt_str.bytes().all(|b| b.is_ascii_digit())
        || attempt_str.starts_with('0')
    {
        return None;
    }
    let attempt = attempt_str.parse::<u64>().ok()?;
    Some((attempt, shard))
}
