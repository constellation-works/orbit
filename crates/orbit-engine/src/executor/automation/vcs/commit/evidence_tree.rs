//! Writing evidence files as Git objects, outside any branch or index.

use orbit_common::OrbitError;
use std::collections::BTreeMap;
use std::path::Path;

use crate::context::VcsEnvironment;
use crate::executor::automation::vcs::git::git_run_bytes;

/// Write `files` as blobs and return the tree holding exactly each at its
/// relative path (`screenshots/<file>`).
pub(in crate::executor::automation::vcs) fn write_evidence_tree(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    files: &[(String, &[u8])],
) -> Result<String, OrbitError> {
    let mut entries: BTreeMap<String, Vec<(String, &[u8])>> = BTreeMap::new();
    let mut blobs = String::new();
    for (path, content) in files {
        match path.split_once('/') {
            Some((directory, rest)) => entries
                .entry(directory.to_string())
                .or_default()
                .push((rest.to_string(), content)),
            None => {
                let blob = git_stdin(
                    process_env,
                    workspace_path,
                    &["hash-object", "-w", "--stdin"],
                    content,
                )?;
                blobs.push_str(&format!("100644 blob {blob}\t{path}\n"));
            }
        }
    }
    for (directory, children) in entries {
        let tree = write_evidence_tree(process_env, workspace_path, &children)?;
        blobs.push_str(&format!("040000 tree {tree}\t{directory}\n"));
    }
    git_stdin(process_env, workspace_path, &["mktree"], blobs.as_bytes())
}

/// Run a local object-writing Git command over `stdin`; its trimmed output.
fn git_stdin(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    args: &[&str],
    stdin: &[u8],
) -> Result<String, OrbitError> {
    let outcome = git_run_bytes(process_env, workspace_path, args, Some(stdin))?;
    if !outcome.success || outcome.timed_out {
        return Err(OrbitError::Execution(format!(
            "pr_open: git {} failed writing the screenshot evidence tree: {}",
            args.join(" "),
            outcome.stderr.trim()
        )));
    }
    Ok(String::from_utf8_lossy(&outcome.stdout).trim().to_string())
}
