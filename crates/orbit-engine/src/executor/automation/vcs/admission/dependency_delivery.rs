//! Does a done dependency's work actually exist in the base this run will be
//! cut from?
//!
//! Lifecycle admission (`admit_task_for_workflow_as_system`, orbit-core) only
//! asks whether a dependency reached `done`. F2026-07-038 showed that is half
//! the question: ORB-10201 was admitted with dependency ORB-10203 done, but
//! its worktree was cut from `agent-main` at `0a7f7676`, which does not
//! contain ORB-10203's commit `76ded2c9` — the dependency branch existed
//! locally and remotely and had simply never merged. The run therefore started
//! from the exact stale content its dependency had already corrected, and
//! nothing in the pipeline noticed.
//!
//! Readiness means both halves: lifecycle completion *and* delivery into the
//! effective base. This module answers the second one from local Git history
//! alone — no GitHub API — so a PR-backed dependency and a locally committed
//! one are verified the same way, and the check works in a repo with no remote
//! at all.

use orbit_common::{DependencyNotDelivered, OrbitError};
use orbit_types::task::{TaskStatus, archived_task_completed_before_archive};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::refusal::dependency_lookup_failed;
use crate::context::{RunLifecycle, RuntimeHostRunSettings, VcsEnvironment};
use crate::executor::automation::vcs::commit::delivery_marker::{
    commits_matching, commits_matching_ids,
};
use crate::executor::automation::vcs::git::{BaseSyncMode, git_output, normalize_base_branch};

/// How many delivery commits to name per undelivered dependency. Enough to
/// identify the branch to land; the message stays readable.
const MAX_EVIDENCE_COMMITS: usize = 3;

/// Whether `setup_worktree` enforces dependency delivery.
///
/// `Enforce` is the default. `Ignore` exists for the case the marker rule
/// cannot see: a dependency whose work was delivered under some *other*
/// commit message (reworked, folded into a sibling task) while its original
/// branch still exists. Such a dependency would otherwise block every
/// dependent run with no way forward.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum DependencyDeliveryMode {
    Enforce,
    Ignore,
}

/// One dependency that lifecycle-completed but whose delivery commits are not
/// reachable from the base.
#[derive(Debug)]
struct UndeliveredDependency {
    task_id: String,
    dependency_id: String,
    commits: Vec<String>,
}

/// The completed prerequisites whose delivery markers are absent from a
/// pinned admission base. A second search for these ids can find delivery
/// commits on other refs, using the same evidence as worktree setup.
pub struct DependencyDeliveryScan {
    base_ref: String,
    base_sha: String,
    missing: BTreeSet<String>,
}

impl DependencyDeliveryScan {
    /// Find completed prerequisites that have no delivery marker on the base.
    /// As in the individual check, an unresolved base supplies no evidence.
    pub fn read(
        process_env: &dyn VcsEnvironment,
        repo_root: &Path,
        base_ref: String,
        mut ids: BTreeSet<String>,
    ) -> Result<Option<Self>, OrbitError> {
        let Some(base_sha) = resolve_admission_base(process_env, repo_root, &base_ref) else {
            return Ok(None);
        };
        let reached = commits_matching_ids(process_env, repo_root, &ids, &[&base_sha], 1)?;
        ids.retain(|id| !reached.contains_key(id));
        Ok(Some(Self {
            base_ref,
            base_sha,
            missing: ids,
        }))
    }

    /// Fully qualified ref a delivery in this mode would cut from.
    pub fn base_ref(base: &str, sync_mode: BaseSyncMode) -> Option<String> {
        let branch = normalize_base_branch(base).ok()?;
        Some(match sync_mode {
            BaseSyncMode::Local => format!("refs/heads/{branch}"),
            BaseSyncMode::Remote => format!("refs/remotes/origin/{branch}"),
        })
    }

    /// The revision pinned for this scan.
    pub fn base_sha(&self) -> &str {
        &self.base_sha
    }

    /// Whether the verdict also depends on refs other than the base.
    pub fn needs_other_refs(&self) -> bool {
        !self.missing.is_empty()
    }

    /// Collect evidence for missing deliveries that exist on other refs.
    /// A prerequisite whose marker does not exist anywhere is not withheld.
    pub fn read_other_refs(
        self,
        process_env: &dyn VcsEnvironment,
        repo_root: &Path,
    ) -> Result<DependencyDeliveryEvidence, OrbitError> {
        let elsewhere = commits_matching_ids(
            process_env,
            repo_root,
            &self.missing,
            &["--all"],
            MAX_EVIDENCE_COMMITS,
        )?;
        Ok(DependencyDeliveryEvidence {
            base_ref: self.base_ref,
            elsewhere,
        })
    }
}

/// One admission pass's Git evidence, reusable while its base and any refs
/// the scan depended on are unchanged.
pub struct DependencyDeliveryEvidence {
    base_ref: String,
    elsewhere: BTreeMap<String, Vec<String>>,
}

impl DependencyDeliveryEvidence {
    /// The same wait detail worktree setup gives for these prerequisites.
    pub fn hold_detail(&self, task_id: &str, dependencies: &[String]) -> Option<String> {
        let mut inspected = BTreeSet::new();
        let undelivered = dependencies
            .iter()
            .filter(|id| inspected.insert(id.as_str()))
            .filter_map(|id| {
                Some(UndeliveredDependency {
                    task_id: task_id.to_string(),
                    dependency_id: id.clone(),
                    commits: self.elsewhere.get(id)?.clone(),
                })
            })
            .collect::<Vec<_>>();
        (!undelivered.is_empty()).then(|| undelivered_detail(&self.base_ref, &undelivered))
    }
}

pub(super) fn dependency_delivery_mode_from_input(
    input: &Value,
) -> Result<DependencyDeliveryMode, OrbitError> {
    match input
        .as_object()
        .and_then(|map| map.get("dependency_delivery"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        None | Some("enforce") => Ok(DependencyDeliveryMode::Enforce),
        Some("ignore") => Ok(DependencyDeliveryMode::Ignore),
        Some(other) => Err(OrbitError::InvalidInput(format!(
            "input.dependency_delivery must be 'enforce' or 'ignore', got '{other}'"
        ))),
    }
}

/// Refuse the run when any done dependency of `task_ids` is undelivered into
/// `base_sha`.
///
/// Call this *before* the worktree exists and before admission flips the task
/// to `in-progress`: a refusal should leave no directory, no branch, and no
/// status change behind.
///
/// `base_sha` is the commit pinned by the caller (ADR-0251, L-0113), never a
/// ref name — re-resolving `origin/<base>` here would ask about a base
/// different from the one the worktree is created at. `base_ref` is carried
/// only to name the base in the diagnostic.
pub(super) fn ensure_dependencies_delivered_into_base<
    H: RunLifecycle + RuntimeHostRunSettings + ?Sized,
>(
    host: &H,
    process_env: &dyn VcsEnvironment,
    repo_root: &Path,
    task_ids: &[String],
    base_ref: &str,
    base_sha: &str,
) -> Result<(), OrbitError> {
    let in_scope = task_ids
        .iter()
        .map(String::as_str)
        .collect::<BTreeSet<&str>>();
    let mut inspected = BTreeSet::new();
    let mut undelivered = Vec::new();

    for task_id in task_ids {
        let task = host.get_task(task_id)?;
        for dependency_id in task.dependencies() {
            // A dependency shipping in this same run delivers itself.
            if in_scope.contains(dependency_id.as_str()) || !inspected.insert(dependency_id.clone())
            {
                continue;
            }
            // A dependency may be owned by another workspace on this
            // machine; read it through its registered owner, the way
            // `resolved_dependencies` does, not workspace-locally.
            let Some(dependency) = host
                .get_dependency_task(&dependency_id)
                .map_err(|error| dependency_lookup_failed(&dependency_id, error))?
            else {
                // A dangling dependency belongs to the lifecycle gate, not to
                // us: there is no completed work to look for.
                continue;
            };
            // An archived dependency counts as completed when it reached
            // `done` before the archive, exactly as admission counts it.
            let completed = dependency.status.satisfies_dependency()
                || (dependency.status == TaskStatus::Archived
                    && archived_task_completed_before_archive(
                        &host
                            .get_dependency_history(&dependency_id)
                            .map_err(|error| dependency_lookup_failed(&dependency_id, error))?
                            .unwrap_or_default(),
                    ));
            if !completed {
                continue;
            }
            if let Some(commits) =
                undelivered_commits(process_env, repo_root, &dependency_id, base_sha)?
            {
                undelivered.push(UndeliveredDependency {
                    task_id: task_id.clone(),
                    dependency_id,
                    commits,
                });
            }
        }
    }

    match undelivered.first() {
        None => Ok(()),
        // The first offender names the refusal; `detail` carries every one of
        // them, so a bundle blocked by three dependencies reports all three.
        Some(first) => Err(OrbitError::DependencyNotDelivered(Box::new(
            DependencyNotDelivered {
                task_id: first.task_id.clone(),
                dependency_id: first.dependency_id.clone(),
                base_ref: base_ref.to_string(),
                base_sha: base_sha.to_string(),
                detail: undelivered_detail(base_ref, &undelivered),
            },
        ))),
    }
}

/// The read-only form of `ensure_dependencies_delivered_into_base` for backlog
/// selection: the first done dependency of `task_id` whose commits exist only
/// on other refs than `base`, or `None` when every dependency is delivered.
///
/// `base` is a branch name, read as the local branch for [`BaseSyncMode::Local`]
/// and as the remote-tracking ref otherwise. Nothing is fetched here: the
/// caller decides whether to refresh a stale tracking ref and ask again. A base
/// that does not resolve yields `None`, because selection must not guess and
/// `worktree_setup` stays the gate that refuses.
pub fn undelivered_dependency_for_admission<H: RunLifecycle + RuntimeHostRunSettings + ?Sized>(
    host: &H,
    process_env: &dyn VcsEnvironment,
    repo_root: &Path,
    task_id: &str,
    base: &str,
    sync_mode: BaseSyncMode,
) -> Result<Option<DependencyNotDelivered>, OrbitError> {
    let Some(base_ref) = DependencyDeliveryScan::base_ref(base, sync_mode) else {
        return Ok(None);
    };
    let Some(base_sha) = resolve_admission_base(process_env, repo_root, &base_ref) else {
        return Ok(None);
    };
    match ensure_dependencies_delivered_into_base(
        host,
        process_env,
        repo_root,
        &[task_id.to_string()],
        &base_ref,
        &base_sha,
    ) {
        Err(OrbitError::DependencyNotDelivered(detail)) => Ok(Some(*detail)),
        result => result.map(|()| None),
    }
}

fn resolve_admission_base(
    process_env: &dyn VcsEnvironment,
    repo_root: &Path,
    base_ref: &str,
) -> Option<String> {
    git_output(
        process_env,
        repo_root,
        &["rev-parse", "--verify", &format!("{base_ref}^{{commit}}")],
    )
    .ok()
}

/// `Some(commits)` when the repository holds delivery commits for
/// `dependency_id` and none of them reached `base_sha`; `None` when the
/// dependency is delivered, or when the repository holds no commit for it at
/// all.
///
/// The delivery marker is the task id in the commit subject — every Orbit
/// commit message carries `[ORB-…]` (see `vcs::commit::message`), and the
/// marker survives merge, squash, and rebase, so the check is "is *a message
/// match* reachable from the base", not "is a particular sha reachable". The
/// matching rule itself lives in `vcs::commit::delivery_marker`, shared with the
/// base-obsolescence gate.
///
/// No evidence anywhere means no refusal: a dependency completed without a
/// commit in this repository (docs handled elsewhere, a side-effect-only task,
/// work delivered from another workspace) is indistinguishable from one that
/// never needed a commit, and blocking on that would be a guess.
fn undelivered_commits(
    process_env: &dyn VcsEnvironment,
    repo_root: &Path,
    dependency_id: &str,
    base_sha: &str,
) -> Result<Option<Vec<String>>, OrbitError> {
    let marker = format!("[{dependency_id}]");
    if !commits_matching(process_env, repo_root, &marker, &[base_sha], Some(1))?.is_empty() {
        return Ok(None);
    }

    let elsewhere = commits_matching(
        process_env,
        repo_root,
        &marker,
        &["--all"],
        Some(MAX_EVIDENCE_COMMITS),
    )?;
    Ok((!elsewhere.is_empty()).then_some(elsewhere))
}

fn undelivered_detail(base_ref: &str, undelivered: &[UndeliveredDependency]) -> String {
    let findings = undelivered
        .iter()
        .map(|entry| {
            format!(
                "'{}' (required by '{}') has commit(s) {} on other refs",
                entry.dependency_id,
                entry.task_id,
                entry.commits.join(", ")
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    let mut dependents = undelivered
        .iter()
        .map(|entry| entry.task_id.as_str())
        .collect::<Vec<_>>();
    dependents.sort_unstable();
    dependents.dedup();
    format!(
        "{findings}; merge the dependency work into '{base_ref}' (or wait for its PR to land) and \
         re-dispatch, or, if it was delivered under a different commit, re-ship with \
         `orbit run ship {} --ignore-dependency-delivery`",
        dependents.join(" ")
    )
}
