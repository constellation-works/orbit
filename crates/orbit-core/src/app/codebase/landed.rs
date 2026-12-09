//! Local landed diffs, attributed only through host delivery evidence.

use chrono::{DateTime, Utc};
use orbit_types::task::{TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::LandingObservationStatus;
use orbit_types::workflow::handoff::{ExternalMergeSettlementEvidence, LandingCompletedNote};
use std::collections::{BTreeMap, BTreeSet};

use crate::OrbitRuntime;
use crate::app::run::CodebaseDeliveryScan;
use crate::app::task::EXTERNAL_MERGE_SETTLED_EVENT;
use crate::app::task::pull_request_delivery;
use crate::runtime::Base;

#[derive(Debug, Clone)]
pub(super) struct Landed {
    pub(super) at: DateTime<Utc>,
    pub(super) commit: String,
    pub(super) paths: BTreeSet<String>,
}

/// Reuse the repository, each commit diff and the delivery lookups during one
/// workspace scan.
pub(super) struct Scanner {
    repo: Option<git2::Repository>,
    paths: BTreeMap<String, Option<BTreeSet<String>>>,
    delivery: CodebaseDeliveryScan,
}

impl Scanner {
    pub(super) fn new(runtime: &Base) -> Self {
        Self {
            repo: git2::Repository::open(&runtime.paths().repo_root).ok(),
            paths: BTreeMap::new(),
            delivery: CodebaseDeliveryScan::default(),
        }
    }

    /// A notice is about this base only when its local ref actually contains
    /// the landed commit. Missing objects or refs cannot establish that fact.
    pub(super) fn base_contains(&self, base: &str, commit: &str) -> bool {
        let Some(repo) = &self.repo else {
            return false;
        };
        let Ok(base) = repo
            .revparse_single(base)
            .and_then(|object| object.peel_to_commit())
        else {
            return false;
        };
        let Ok(commit) = git2::Oid::from_str(commit) else {
            return false;
        };
        base.id() == commit || repo.graph_descendant_of(base.id(), commit).unwrap_or(false)
    }

    /// The files `commit` changed, diffed at most once per scan. `None`
    /// when the repository, the commit or its objects are missing: never
    /// fetched by a read-only analytics request, and counted separately from
    /// an empty diff. A later fetch can supply them, so the caller keeps no
    /// `None` as final.
    pub(super) fn changed_paths(&mut self, commit: &str) -> Option<BTreeSet<String>> {
        self.paths
            .entry(commit.to_string())
            .or_insert_with(|| changed_paths(self.repo.as_ref()?, commit))
            .clone()
    }

    /// For a done task without a landing receipt, the landed diff its
    /// delivery run observed as merged. Only a window-scoped related scan
    /// asks, so nothing it returns is stored with the task.
    pub(super) fn observe(&mut self, runtime: &OrbitRuntime, id: &str) -> Option<Landed> {
        let delivery =
            crate::app::run::observe_codebase_task_delivery(runtime, id, &self.delivery).ok()?;
        if delivery.landing.status != LandingObservationStatus::Merged {
            return None;
        }
        let commit = delivery
            .landing
            .landed_commit
            .or(delivery.commit.head_sha)?;
        let at = delivery.landing.observed_at?;
        let paths = self.changed_paths(&commit)?;
        Some(Landed { at, commit, paths })
    }
}

/// The verified landing receipt in task history, without touching delivery runs
/// or Git. Its timestamp also excludes old receipts from unavailable counts.
///
/// An owner `landing_completed` event wins. Otherwise the latest transition
/// into done with verified merge evidence: an `external_merge_settled`
/// settlement (its typed [`ExternalMergeSettlementEvidence`] decision, or its
/// legacy note when no decision is recorded) or the ordinary owner PR
/// completion (`delivered by pull request #N merged as <sha>`). The
/// transition's time is the landing time.
pub(super) fn receipt(history: &[TaskHistoryEntry]) -> Option<(String, DateTime<Utc>)> {
    landing_completed(history).or_else(|| {
        history.iter().rev().find_map(|entry| {
            if entry.to_status != Some(TaskStatus::Done) {
                return None;
            }
            if entry.event == EXTERNAL_MERGE_SETTLED_EVENT {
                let evidence = ExternalMergeSettlementEvidence::from_history_entry(entry)?;
                return Some((evidence.merge_commit, entry.at));
            }
            let note = entry.note.as_deref()?;
            let commit = pull_request_delivery(note)?.1;
            Some((commit.to_string(), entry.at))
        })
    })
}

fn landing_completed(history: &[TaskHistoryEntry]) -> Option<(String, DateTime<Utc>)> {
    // Owner landings have no local delivery run; their completion event is
    // written only after the owner verifies the provider or target ref.
    history.iter().rev().find_map(|entry| {
        let note = LandingCompletedNote::from_history_entry(entry)?;
        Some((note.landed_commit()?.to_string(), entry.at))
    })
}

fn changed_paths(repo: &git2::Repository, commit: &str) -> Option<BTreeSet<String>> {
    let _span = tracing::trace_span!(
        target: "orbit.core.codebase",
        "codebase_landed_diff",
        commit = %commit,
    )
    .entered();
    let landed = repo.find_commit(git2::Oid::from_str(commit).ok()?).ok()?;
    let tree = landed.tree().ok()?;
    let parent = if landed.parent_count() == 0 {
        None
    } else {
        Some(landed.parent(0).ok()?.tree().ok()?)
    };
    let diff = repo
        .diff_tree_to_tree(parent.as_ref(), Some(&tree), None)
        .ok()?;
    let paths = diff
        .deltas()
        .flat_map(|delta| {
            [
                delta.old_file().path().map(ToOwned::to_owned),
                delta.new_file().path().map(ToOwned::to_owned),
            ]
        })
        .flatten()
        .map(|path| path.to_str().map(str::to_owned))
        .collect::<Option<BTreeSet<_>>>()?;
    Some(paths)
}
