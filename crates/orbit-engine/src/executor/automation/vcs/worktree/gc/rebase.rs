//! Preserve an interrupted rebase as a self-contained Git recovery commit.

use orbit_common::OrbitError;
use orbit_types::workflow::JobRun;
use std::path::Path;

use super::autostash;
use super::leftovers::worker_may_be_alive;
use super::paths::{branch_name, removal_bytes};
use super::rescue::delete_run_branch;
use super::state_file::{self, OBJECT_ID_LIMIT};
use super::sweep::{WorktreeGcOptions, WorktreeGcReport};
use crate::context::VcsEnvironment;
use crate::executor::automation::vcs::git::{
    git_output, git_output_with_env, git_run_bytes, git_run_bytes_with_env, git_success,
    with_scratch_index, working_tree_snapshot,
};
use crate::executor::automation::vcs::worktree::cleanup::remove_worktree;
use crate::executor::automation::vcs::worktree::rescue::{
    WorktreeGcRecovery, rescue_candidate_ref,
};

#[derive(PartialEq, Eq)]
struct Snapshot {
    head: String,
    tip: String,
    working_tree: String,
    index: Vec<u8>,
}

fn snapshot(env: &dyn VcsEnvironment, path: &Path, branch: &str) -> Result<Snapshot, String> {
    let read = |args: &[&str]| git_output(env, path, args).map_err(|e| e.to_string());
    if branch_name(env, path).map_err(|e| e.to_string())? != (branch.to_string(), true) {
        return Err("rebase branch or state changed".into());
    }
    let head = read(&["rev-parse", "--verify", "HEAD^{commit}"])?;
    let tip = read(&[
        "rev-parse",
        "--verify",
        &format!("refs/heads/{branch}^{{commit}}"),
    ])?;
    let admin = autostash::admin_dir(env, path).map_err(|e| e.to_string())?;
    let rebase_dir = ["rebase-merge", "rebase-apply"]
        .into_iter()
        .map(|name| admin.join(name))
        .find(|dir| {
            std::fs::symlink_metadata(dir.join("head-name"))
                .is_ok_and(|metadata| metadata.is_file())
        })
        .ok_or_else(|| "rebase metadata disappeared".to_string())?;
    let original = state_file::read(&rebase_dir.join("orig-head"), OBJECT_ID_LIMIT)
        .map_err(|error| format!("cannot read rebase original head: {error}"))?
        .ok_or_else(|| "rebase original head disappeared".to_string())?;
    if original.trim() != tip {
        return Err("rebase original head differs from the run branch tip".into());
    }
    let index = git_run_bytes(env, path, &["ls-files", "--stage", "-z"], None)
        .map_err(|e| e.to_string())?;
    if !index.success || index.timed_out {
        return Err(format!("cannot read index: {}", index.stderr));
    }
    // A scratch index starts at HEAD, so it can miss the working version of
    // a force-added ignored path present only in the real index. Keep the
    // checkout instead of preserving just that path's staged version.
    let ignored_index = git_run_bytes(
        env,
        path,
        &[
            "ls-files",
            "--cached",
            "--ignored",
            "--exclude-standard",
            "-z",
        ],
        None,
    )
    .map_err(|e| e.to_string())?;
    if !ignored_index.success || ignored_index.timed_out || !ignored_index.stdout.is_empty() {
        return Err("cannot safely snapshot ignored paths in the index".into());
    }
    let working_tree = working_tree_snapshot(env, path, None).map_err(|e| e.to_string())?;
    // A gitlink cannot capture a nested repository's own uncommitted content.
    let entries = read(&["ls-tree", "-r", &working_tree])?;
    if entries.lines().any(|line| line.starts_with("160000 "))
        || index
            .stdout
            .split(|b| *b == 0)
            .any(|entry| entry.starts_with(b"160000 "))
    {
        return Err("nested repositories cannot be preserved by a rebase recovery".into());
    }
    Ok(Snapshot {
        head,
        tip,
        working_tree,
        index: index.stdout,
    })
}

/// Write one tree for each index stage, including stage zero. Each tree's
/// paths and modes retain the exact blobs; its position in the recovery
/// commit identifies the stage. NUL-delimited records preserve Git paths.
fn stage_tree(
    env: &dyn VcsEnvironment,
    path: &Path,
    index: &[u8],
    stage: u8,
) -> Result<String, OrbitError> {
    let mut entries = Vec::new();
    for record in index.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        let tab = record
            .iter()
            .position(|b| *b == b'\t')
            .ok_or_else(|| OrbitError::Execution("invalid index record".into()))?;
        let header = &record[..tab];
        let split = header
            .iter()
            .rposition(|b| *b == b' ')
            .ok_or_else(|| OrbitError::Execution("invalid index stage".into()))?;
        if header.get(split + 1..) == Some(&[b'0' + stage][..]) {
            entries.extend_from_slice(&header[..split]);
            entries.push(b'\t');
            entries.extend_from_slice(&record[tab + 1..]);
            entries.push(0);
        }
    }
    with_scratch_index(env, path, |scratch| {
        git_output_with_env(env, path, &["read-tree", "--empty"], scratch)?;
        if !entries.is_empty() {
            let output = git_run_bytes_with_env(
                env,
                path,
                &["update-index", "-z", "--index-info"],
                Some(&entries),
                scratch,
            )?;
            if !output.success || output.timed_out {
                return Err(OrbitError::Execution(format!(
                    "cannot preserve index stage: {}",
                    output.stderr
                )));
            }
        }
        git_output_with_env(env, path, &["write-tree"], scratch)
    })
}

fn commit(
    env: &dyn VcsEnvironment,
    path: &Path,
    tree: &str,
    parents: &[String],
    message: &str,
) -> Result<String, OrbitError> {
    let mut args = vec![
        "-c",
        "user.name=Orbit worktree GC",
        "-c",
        "user.email=orbit-gc@invalid",
        "-c",
        "commit.gpgsign=false",
        "commit-tree",
        tree,
    ];
    for parent in parents {
        args.extend(["-p", parent]);
    }
    args.extend(["-m", message]);
    git_output(env, path, &args)
}

pub(super) fn rescue_rebase_worktree(
    env: &dyn VcsEnvironment,
    repo: &Path,
    path: &Path,
    run: &JobRun,
    branch: &str,
    options: &WorktreeGcOptions,
    mut report: WorktreeGcReport,
) -> Result<WorktreeGcReport, OrbitError> {
    if worker_may_be_alive(run) {
        report.action = "skipped:worker_alive".into();
        return Ok(report);
    }
    let retain = |mut report: WorktreeGcReport, reason: String| {
        report.action = "skipped:dirty_rescue_candidate".into();
        report.bytes_reclaimed = 0;
        report.detail = Some(reason);
        Ok(report)
    };
    let before = match snapshot(env, path, branch) {
        Ok(value) => value,
        Err(reason) => return retain(report, format!("rebase recovery refused: {reason}")),
    };
    let put_aside = match autostash::commits(env, path) {
        Ok(value) => value,
        Err(reason) => {
            report.action = autostash::UNSAVED_ACTION.into();
            report.detail = Some(reason);
            return Ok(report);
        }
    };
    let ref_prefix = match rescue_candidate_ref(&run.run_id) {
        Ok(value) => value,
        Err(error) => return retain(report, error.to_string()),
    };
    if before.head == before.tip {
        return retain(
            report,
            "rebase HEAD equals its branch tip; recovery parent roles would be ambiguous".into(),
        );
    }
    let mut stages = Vec::new();
    for stage in 0..4 {
        match stage_tree(env, path, &before.index, stage) {
            Ok(tree) => stages.push(tree),
            Err(error) => return retain(report, format!("cannot preserve index: {error}")),
        }
    }
    report.bytes_reclaimed = removal_bytes(path, options)?;
    if !options.delete {
        report.action = "would_remove".into();
        return Ok(report);
    }
    // Parents 1 and 2 preserve detached HEAD and the original branch tip;
    // parents 3–6 carry index stages 0–3. The main tree is the working tree.
    let mut parents = vec![before.head.clone(), before.tip.clone()];
    for (stage, tree) in stages.iter().enumerate() {
        match commit(
            env,
            repo,
            tree,
            &[],
            &format!("Orbit rebase recovery index stage {stage}"),
        ) {
            Ok(value) => parents.push(value),
            Err(error) => return retain(report, format!("cannot preserve index: {error}")),
        }
    }
    // Parents from 7 carry the edits `rebase --autostash` put aside, each as
    // the stash commit Git made of them.
    parents.extend(put_aside.iter().cloned());
    let message = format!(
        concat!(
            "Orbit interrupted rebase recovery\n\nRun: {}\nBranch: {}\n",
            "Tree: working files; parents 1-2: detached HEAD and original branch; ",
            "parents 3-6: index stages 0-3; parents 7 and up, if present: autostashed edits."
        ),
        run.run_id, branch
    );
    let saved = match commit(env, repo, &before.working_tree, &parents, &message) {
        Ok(value) => value,
        Err(error) => return retain(report, format!("cannot create rebase recovery: {error}")),
    };
    let run_name = ref_prefix.trim_start_matches("refs/orbit/rescue/");
    let reference = format!("refs/orbit/rebase-recovery/{run_name}-{saved}");
    if let Err(error) = git_success(env, repo, &["update-ref", &reference, &saved]) {
        return retain(report, format!("cannot retain rebase recovery: {error}"));
    }
    if git_output(
        env,
        repo,
        &["rev-parse", "--verify", &format!("{reference}^{{commit}}")],
    )
    .ok()
    .as_deref()
        != Some(saved.as_str())
    {
        return retain(report, "cannot verify rebase recovery ref".into());
    }
    report.recovery = Some(WorktreeGcRecovery {
        source: "rebase_ref".into(),
        location: reference,
        commit: saved,
    });
    match snapshot(env, path, branch) {
        Ok(current)
            if current == before && autostash::commits(env, path).as_ref() == Ok(&put_aside) => {}
        _ => {
            return retain(
                report,
                "the rebase changed while its recovery was being preserved".into(),
            );
        }
    }
    remove_worktree(env, repo, path, None, true)?;
    report.action = delete_run_branch(env, repo, branch, Some(&before.tip));
    Ok(report)
}
