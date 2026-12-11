//! Hosted Linux test evidence from the CI workflow on the proposed head.

use orbit_common::{Env, OrbitError};
use orbit_tools::github_cli::{gh_exec_request, parse_gh_json};
use orbit_types::plugin::is_full_commit_id;
use orbit_types::workflow::{ObservedEvidence, PostHandoffEvidence, is_nextest_identity};
use serde::Deserialize;
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

use super::task_forge_gh_request;

const MAX_MANIFEST_BYTES: u64 = 512 * 1024;

#[derive(Deserialize)]
struct Manifest {
    schema_version: u32,
    run_id: u64,
    attempt: u64,
    head: String,
    tests: Vec<String>,
}

pub(super) fn read(
    env: &Env,
    repo_root: &Path,
    number: u64,
    head: &str,
) -> Result<Option<ObservedEvidence>, OrbitError> {
    if !is_full_commit_id(head) {
        return Ok(None);
    }
    let endpoint = format!(
        "repos/{{owner}}/{{repo}}/actions/workflows/ci.yml/runs?head_sha={head}&event=pull_request"
    );
    let request = gh_exec_request(vec!["api".into(), endpoint], None, 15_000);
    let answer = task_forge_gh_request(env, request, repo_root, "gh api CI workflow runs")?;
    let runs = parse_gh_json(&answer, "gh api CI workflow runs")?;
    let Some(run) = runs["workflow_runs"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|run| {
            run["head_sha"].as_str() == Some(head)
                && run["event"].as_str() == Some("pull_request")
                && run["pull_requests"].as_array().is_some_and(|pulls| {
                    pulls
                        .iter()
                        .any(|pull| pull["number"].as_u64() == Some(number))
                })
        })
    else {
        return Ok(None);
    };
    if run["conclusion"].as_str() != Some("success") || run["status"].as_str() != Some("completed")
    {
        return Ok(None);
    }
    let (Some(run_id), Some(attempt)) = (run["id"].as_u64(), run["run_attempt"].as_u64()) else {
        return Ok(None);
    };
    let prefix = format!("orbit-bubblewrap-coverage-v1-{attempt}-");
    let scratch = tempfile::tempdir()?;
    let request = gh_exec_request(
        vec![
            "run".into(),
            "download".into(),
            run_id.to_string(),
            "--pattern".into(),
            format!("{prefix}*"),
            "--dir".into(),
            scratch.path().to_string_lossy().into_owned(),
        ],
        None,
        45_000,
    );
    task_forge_gh_request(
        env,
        request,
        repo_root,
        "gh run download Linux test execution",
    )?;
    let mut tests = BTreeSet::new();
    for entry in fs::read_dir(scratch.path())? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() || !entry.file_name().to_string_lossy().starts_with(&prefix)
        {
            continue;
        }
        let path = entry.path().join("coverage.json");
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
            && manifest.attempt == attempt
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
