use orbit_common::OrbitError;
use orbit_types::workflow::RequiredGate;
use serde_json::{Value, json};
use std::path::Path;

use super::support::{api, unreadable};
use crate::context::VcsEnvironment;
use crate::executor::automation::vcs::operations::completion_deadline::Deadline;
use crate::executor::automation::vcs::operations::input::{number, same, text};
use crate::executor::automation::vcs::operations::{MAX_WORKFLOW_SOURCE_BYTES, input, read_cache};

pub(in crate::executor::automation::vcs::operations) fn workflow(
    process_env: &dyn VcsEnvironment,
    deadline: Deadline,
    workspace: &Path,
    run: &Value,
) -> Result<(String, String, String), OrbitError> {
    let id = number(run, "workflow_id", unreadable)?;
    let workflow = api(
        process_env,
        deadline,
        workspace,
        &format!("repos/{{owner}}/{{repo}}/actions/workflows/{id}"),
    )?;
    same(&workflow["id"], &json!(id), "workflow identity", unreadable)?;
    let path = text(&workflow, "path", unreadable)?.to_string();
    let parts = path.split('/').collect::<Vec<_>>();
    if parts.len() != 3
        || parts[0] != ".github"
        || parts[1] != "workflows"
        || parts[2].is_empty()
        || parts[2].contains("..")
        || !(path.ends_with(".yml") || path.ends_with(".yaml"))
    {
        return Err(unreadable("workflow path"));
    }
    same(
        &run["path"],
        &json!(path),
        "run workflow source",
        unreadable,
    )?;
    let head = text(run, "head_sha", unreadable)?;
    let contents = read_cache::contents_at_commit(process_env, deadline, workspace, &path, head)?;
    same(
        &contents["type"],
        &json!("file"),
        "workflow file",
        unreadable,
    )?;
    same(
        &contents["path"],
        &json!(path),
        "workflow file path",
        unreadable,
    )?;
    let blob = text(&contents, "sha", unreadable)?.to_string();
    // pull_request executes the merge ref. Requiring the event base and PR
    // head to carry the identical workflow blob proves the merge cannot
    // substitute a different DAG. Changed workflow definitions hold.
    let source_base = text(&run["pull_requests"][0]["base"], "sha", unreadable)?;
    if !input::valid_expected_remote_sha(Some(source_base)) {
        return Err(unreadable("workflow event base commit"));
    }
    let base_contents =
        read_cache::contents_at_commit(process_env, deadline, workspace, &path, source_base)?;
    same(
        &base_contents["sha"],
        &json!(blob),
        "workflow event-base source",
        unreadable,
    )?;
    same(
        &base_contents["type"],
        &json!("file"),
        "workflow event-base file",
        unreadable,
    )?;
    same(
        &base_contents["path"],
        &json!(path),
        "workflow event-base path",
        unreadable,
    )?;
    let revision = format!("{head}:{path}");
    let local_blob = deadline.execute(
        process_env,
        "git",
        vec!["rev-parse".into(), revision.clone()],
        workspace,
        "workflow blob",
    )?;
    if local_blob.stdout.trim() != blob {
        return Err(unreadable("source blob differs from the run head"));
    }
    let source = deadline
        .execute(
            process_env,
            "git",
            vec!["show".into(), revision],
            workspace,
            "workflow source",
        )?
        .stdout;
    if source.len() > MAX_WORKFLOW_SOURCE_BYTES
        || contents["size"].as_u64() != Some(source.len() as u64)
    {
        return Err(unreadable("truncated workflow source"));
    }
    Ok((path, blob, source))
}

pub(super) fn gate_check_matches(gate: &RequiredGate, check: &Value) -> bool {
    check["name"].as_str() == Some(&gate.context)
        && gate
            .app_id
            .is_none_or(|app| check["app"]["id"].as_u64() == Some(app))
}

/// Presence, including unsuccessful evidence, prevents absent-workflow diagnosis.
pub(in crate::executor::automation::vcs::operations) fn gate_present(
    gate: &RequiredGate,
    checks: &[Value],
    statuses: &[Value],
) -> bool {
    checks.iter().any(|check| gate_check_matches(gate, check))
        || (gate.app_id.is_none()
            && statuses
                .iter()
                .any(|status| status["context"] == gate.context))
}

pub(in crate::executor::automation::vcs::operations) fn gate_passed(
    gate: &RequiredGate,
    checks: &[Value],
    statuses: &[Value],
    evidence: Option<&orbit_tools::github_cli::CheckRunEvidence<'_>>,
) -> bool {
    // When a context has both representations, neither may conceal a failure
    // or pending result in the other. Only explicit success pays an owed gate.
    gate_present(gate, checks, statuses)
        && checks
            .iter()
            .filter(|check| gate_check_matches(gate, check))
            .all(|check| {
                (check["status"] == "completed" && check["conclusion"] == "success")
                    || evidence.is_some_and(|evidence| evidence.supersedes_rest_row(check))
            })
        && (gate.app_id.is_some()
            || statuses
                .iter()
                .filter(|status| status["context"] == gate.context)
                .all(|status| status["state"] == "success"))
}
