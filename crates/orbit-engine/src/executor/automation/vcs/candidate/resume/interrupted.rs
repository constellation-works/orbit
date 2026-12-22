//! Locate the preserved repair on the exact candidate being resumed.

use orbit_common::OrbitError;
use std::path::Path;

use crate::context::VcsEnvironment;
use crate::executor::automation::vcs::commit::is_partial_repair_message;
use crate::executor::automation::vcs::git::{
    git_command_success, git_output, git_output_raw, git_run,
};
use crate::executor::automation::vcs::operations::valid_candidate_ref;

/// The repair commit an interrupted review of `source_run_id` kept on
/// `candidate_head`: `repair_commit` when known, else what `repair_ref`
/// names here or, fetched once, on `origin`. `Err` says why there is none
/// to apply: it is missing, or it is not that run's partial repair whose
/// sole parent is the candidate head.
pub(super) fn locate_review_repair(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    candidate_head: &str,
    source_run_id: &str,
    repair_ref: &str,
    repair_commit: Option<&str>,
) -> Result<Result<String, String>, OrbitError> {
    if !valid_candidate_ref(repair_ref) {
        return Ok(Err(format!("'{repair_ref}' is not a candidate ref")));
    }
    let resolve = |spec: &str| -> Result<Option<String>, OrbitError> {
        let object = format!("{spec}^{{commit}}");
        if !git_command_success(process_env, workspace_path, &["cat-file", "-e", &object])? {
            return Ok(None);
        }
        Ok(Some(git_output(
            process_env,
            workspace_path,
            &["rev-parse", "--verify", &object],
        )?))
    };
    let local = match repair_commit {
        Some(commit) => resolve(commit)?,
        None => resolve(repair_ref)?,
    };
    let commit = match local {
        Some(commit) => commit,
        None => {
            let refspec = format!("+{repair_ref}:{repair_ref}");
            let _ = git_run(
                process_env,
                workspace_path,
                &["fetch", "--no-tags", "origin", &refspec],
            )?;
            match resolve(repair_commit.unwrap_or(repair_ref))? {
                Some(commit) => commit,
                None => {
                    return Ok(Err(format!(
                        "the reviewer's repair at '{repair_ref}' is not in this repository or on \
                         origin"
                    )));
                }
            }
        }
    };
    let lineage = git_output(
        process_env,
        workspace_path,
        &["rev-list", "--parents", "-n", "1", &commit],
    )?;
    let parents = lineage.split_whitespace().skip(1).collect::<Vec<_>>();
    if parents != [candidate_head] {
        return Ok(Err(format!(
            "repair {commit} at '{repair_ref}' is not a single commit on candidate \
             {candidate_head}"
        )));
    }
    let message = git_output_raw(
        process_env,
        workspace_path,
        &["log", "-1", "--format=%B", "--end-of-options", &commit],
    )?;
    let ours = is_partial_repair_message(&message, Some(source_run_id));
    if !ours {
        return Ok(Err(format!(
            "repair {commit} at '{repair_ref}' is not the partial repair of run '{source_run_id}'"
        )));
    }
    Ok(Ok(commit))
}
