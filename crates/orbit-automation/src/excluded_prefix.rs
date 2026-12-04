//! Shared covered-prefix eligibility predicates and retirement projection.

use orbit_types::workflow::automation::{AutomationState, SourceRevision};
use std::collections::HashSet;

/// Retire the longest eligible excluded prefix in `state`, advancing `covered`
/// to the first matching closing exclusion's `after` revision in exclusion order.
pub(crate) fn retire_longest(state: &AutomationState) -> Option<AutomationState> {
    if state.active.is_some() {
        return None;
    }

    let pending = pending_commit_set(state);
    let mut end = 0;
    for sha in &state.pending_commits {
        if !commit_eligible(state, sha, &pending) {
            break;
        }
        end += 1;
    }

    while end > 0 {
        let prefix = &state.pending_commits[..end];
        if !has_split_exclusion(state, prefix)
            && let Some(covered) = closing_exclusions(state, prefix).next()
        {
            return Some(project_retirement(state, end, covered.clone()));
        }
        end -= 1;
    }

    None
}

/// Validate a proposed retirement of `end` leading commits to `covered`, and
/// derive the resulting checkpoint state from `state` when eligible.
pub(crate) fn retire_proposed(
    state: &AutomationState,
    end: usize,
    covered: &SourceRevision,
) -> Option<AutomationState> {
    if state.active.is_some() || end == 0 || end > state.pending_commits.len() {
        return None;
    }

    let prefix = &state.pending_commits[..end];
    let pending = pending_commit_set(state);
    if !prefix
        .iter()
        .all(|sha| commit_eligible(state, sha, &pending))
        || has_split_exclusion(state, prefix)
        || !closing_exclusions(state, prefix).any(|candidate| candidate == covered)
    {
        return None;
    }

    Some(project_retirement(state, end, covered.clone()))
}

fn closing_exclusions<'a>(
    state: &'a AutomationState,
    prefix: &'a [String],
) -> impl Iterator<Item = &'a SourceRevision> + 'a {
    let last = prefix.last().map(String::as_str);
    state
        .excluded
        .iter()
        .filter(move |excluded| {
            last == Some(excluded.delivery.after.commit.as_str())
                && excluded
                    .delivery
                    .commits
                    .iter()
                    .all(|sha| prefix.contains(sha))
        })
        .map(|excluded| &excluded.delivery.after)
}

fn commit_eligible(state: &AutomationState, sha: &str, pending: &HashSet<&str>) -> bool {
    !state.unresolved.contains_key(sha)
        && !pending.contains(sha)
        && state
            .excluded
            .iter()
            .any(|excluded| excluded.delivery.commits.iter().any(|commit| commit == sha))
}

fn has_split_exclusion(state: &AutomationState, prefix: &[String]) -> bool {
    state.excluded.iter().any(|excluded| {
        let hits = excluded
            .delivery
            .commits
            .iter()
            .any(|sha| prefix.contains(sha));
        let whole = excluded
            .delivery
            .commits
            .iter()
            .all(|sha| prefix.contains(sha));
        hits && !whole
    })
}

fn pending_commit_set(state: &AutomationState) -> HashSet<&str> {
    state
        .pending
        .iter()
        .flat_map(|delivery| delivery.commits.iter().map(String::as_str))
        .collect()
}

fn project_retirement(
    state: &AutomationState,
    end: usize,
    covered: SourceRevision,
) -> AutomationState {
    let prefix = &state.pending_commits[..end];
    let mut next = state.clone();
    next.covered = covered;
    next.pending_commits = state.pending_commits[end..].to_vec();
    next.excluded.retain(|excluded| {
        !excluded
            .delivery
            .commits
            .iter()
            .all(|sha| prefix.contains(sha))
    });
    next.unresolved
        .retain(|sha, _| !prefix.iter().any(|commit| commit == sha));
    next.associations
        .retain(|sha, _| !prefix.iter().any(|commit| commit == sha));
    next.lookup_retries
        .retain(|sha, _| !prefix.iter().any(|commit| commit == sha));
    next
}
