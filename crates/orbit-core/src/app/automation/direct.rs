//! Authorized direct delivery intents are retained before Git mutates the branch.

use orbit_automation::delivery::digest;
use orbit_automation::{AutomationError, DeferredReason, automation_error_to_orbit};
use orbit_common::OrbitError;
use orbit_store::Store;
use orbit_types::workflow::automation::*;

use crate::app::automation::source::Source;
use crate::app::run::show_job_run;
use crate::runtime::Run;
use crate::runtime::run_input::recorded_task_ids;

pub(crate) fn record_direct_landing_intent(
    runtime: &Run,
    request: &DirectLandingRequest,
) -> Result<(), OrbitError> {
    let source = Source::new(&runtime.base().paths().repo_root, runtime.base().env());
    // Recording an intent is a local fact about the checkout's branch. The
    // delivery pass, not this write, fetches origin.
    let (repository, _) = source
        .local_head(&request.branch)
        .map_err(automation_error_to_orbit)?;
    let before = source
        .revision(&request.before_commit)
        .map_err(automation_error_to_orbit)?;
    let after = source
        .revision(&request.after_commit)
        .map_err(automation_error_to_orbit)?;

    // A landing that changed no tree is not a delivery.
    if before.tree == after.tree {
        return Ok(());
    }

    source
        .git(&["merge-base", "--is-ancestor", &before.commit, &after.commit])
        .map_err(automation_error_to_orbit)?;

    let range = format!("{}..{}", before.commit, after.commit);
    let commits = source
        .git(&["rev-list", "--first-parent", "--reverse", &range])
        .map_err(automation_error_to_orbit)?
        .lines()
        .map(str::to_owned)
        .collect::<Vec<_>>();

    let task_ids: Vec<String> = if request.task_ids.is_empty() {
        show_job_run(runtime, &request.run_id)?
            .input
            .as_ref()
            .map(recorded_task_ids)
            .unwrap_or_default()
            .into_iter()
            .map(str::to_owned)
            .collect()
    } else {
        request.task_ids.clone()
    };
    let unattributed = task_ids
        .is_empty()
        .then(|| UNATTRIBUTED_NO_LANDING_TASK.into());

    let evidence_digest =
        digest(&serde_json::to_vec(request).map_err(|e| OrbitError::InvalidInput(e.to_string()))?);

    let evidence_reference = match &request.handoff_id {
        Some(handoff_id) => format!("handoff:{handoff_id}:local-landing"),
        None => format!("run:{}:direct-landing", request.run_id),
    };

    let delivery = Delivery {
        key: delivery_key(&repository, request),
        repository,
        branch: request.branch.clone(),
        before,
        after,
        commits,
        task_ids,
        unattributed,
        evidence_reference,
        evidence_digest,
        landed_at: chrono::Utc::now(),
    };
    runtime
        .stored()
        .sqlite_store()?
        .write(|tx| record_delivery_intent(tx, &delivery))
}

/// Remove the intent [`record_direct_landing_intent`] retained for `request`,
/// whose branch never moved. An intent for other commits stays.
pub(crate) fn withdraw_direct_landing_intent(
    runtime: &Run,
    request: &DirectLandingRequest,
) -> Result<(), OrbitError> {
    let source = Source::new(&runtime.base().paths().repo_root, runtime.base().env());
    let (repository, _) = source
        .local_head(&request.branch)
        .map_err(automation_error_to_orbit)?;
    let key = delivery_key(&repository, request);
    runtime.stored().sqlite_store()?.write(|tx| {
        tx.automation()
            .delete_delivery_intent(&key, &request.after_commit)
    })
}

/// A handoff names its landing by itself, any other delivery by its run.
fn delivery_key(repository: &str, request: &DirectLandingRequest) -> String {
    let identity = request.handoff_id.as_ref().unwrap_or(&request.run_id);
    format!("direct:{repository}:{}:{identity}", request.branch)
}

pub(super) fn observe(
    source: &Source<'_>,
    store: &Store,
    state: &AutomationState,
    page: &mut SourcePage,
) -> Result<(), AutomationError> {
    // This page's commits plus a rotating slice of the still-unresolved ones.
    let mut candidates = page.commits.iter().take(100).cloned().collect::<Vec<_>>();
    let unresolved = state.unresolved.keys().collect::<Vec<_>>();

    candidates.extend(
        unresolved
            .iter()
            .cycle()
            .skip((state.generation as usize) % unresolved.len().max(1))
            .take(unresolved.len().min(100))
            .map(|sha| (*sha).clone()),
    );

    let available = state
        .pending_commits
        .iter()
        .chain(page.commits.iter())
        .collect::<Vec<_>>();

    // Check commits already claimed by deliveries on this page (such as PR
    // deliveries) before scanning candidate commits, so they are neither
    // starved behind 50 earlier direct intents nor omitted past the first
    // 100 page commits.
    let claimed = page
        .deliveries
        .iter()
        .flat_map(|delivery| delivery.commits.iter().cloned())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    lookup_intents(
        store,
        &state.repository,
        &state.branch,
        &claimed,
        |delivery| {
            if verify_delivery(source, &available, &page.through.commit, delivery)?
                && overlaps_any(&page.deliveries, delivery)
            {
                return Err(AutomationError::Deferred(
                    DeferredReason::DeliveryGroupingAmbiguous,
                ));
            }
            Ok(())
        },
    )?;

    let candidate_intents = store.read().and_then(|snapshot| {
        snapshot
            .automation()
            .delivery_intents(&state.repository, &state.branch, &candidates)
    })?;
    for delivery in candidate_intents {
        if !verify_delivery(source, &available, &page.through.commit, &delivery)? {
            continue;
        }

        // Two authorities claiming overlapping units are unresolved, never counted twice.
        if overlaps_any(&page.deliveries, &delivery) {
            return Err(AutomationError::Deferred(
                DeferredReason::DeliveryGroupingAmbiguous,
            ));
        }

        // A full page stays valid. Commits of a later intent stay unresolved
        // and are observed on a later tick.
        if page.deliveries.len() >= 50 {
            continue;
        }

        // Check every claimed commit, including a single commit with more
        // than one page of intents, before accepting this grouping.
        lookup_intents(
            store,
            &state.repository,
            &state.branch,
            &delivery.commits,
            |other| {
                if (other.key != delivery.key || other.after.commit != delivery.after.commit)
                    && verify_delivery(source, &available, &page.through.commit, other)?
                    && other
                        .commits
                        .iter()
                        .any(|sha| delivery.commits.contains(sha))
                {
                    return Err(AutomationError::Deferred(
                        DeferredReason::DeliveryGroupingAmbiguous,
                    ));
                }
                Ok(())
            },
        )?;

        for sha in &delivery.commits {
            page.unresolved.remove(sha);
        }

        page.deliveries.push(delivery);
    }

    Ok(())
}

fn lookup_intents(
    store: &Store,
    repository: &str,
    branch: &str,
    commits: &[String],
    mut check: impl FnMut(&Delivery) -> Result<(), AutomationError>,
) -> Result<(), AutomationError> {
    let snapshot = store.read()?;
    let automation = snapshot.automation();
    for chunk in commits.chunks(200) {
        let mut remaining = chunk;
        while !remaining.is_empty() {
            let (intents, scanned, truncated) =
                automation.delivery_intents_page(repository, branch, remaining)?;
            for delivery in &intents {
                check(delivery)?;
            }
            // A single commit with more than a page of intents cannot be
            // certified from this bounded scan, even if all those seen are
            // ineligible. Never persist a grouping on incomplete evidence.
            if truncated || scanned == 0 {
                return Err(AutomationError::Deferred(
                    DeferredReason::DeliveryGroupingAmbiguous,
                ));
            }
            remaining = &remaining[scanned..];
        }
    }
    Ok(())
}

fn verify_delivery(
    source: &Source<'_>,
    available: &[&String],
    through: &str,
    delivery: &Delivery,
) -> Result<bool, AutomationError> {
    if !delivery.commits.iter().all(|sha| available.contains(&sha)) {
        return Ok(false);
    }

    // An intent is not a landing: only exact, reachable source objects qualify.
    if !matches!(
        source.is_ancestor(&delivery.after.commit, through),
        Ok(true)
    ) {
        return Ok(false);
    }

    if source.revision(&delivery.before.commit)? != delivery.before
        || source.revision(&delivery.after.commit)? != delivery.after
    {
        return Ok(false);
    }

    let range = format!("{}..{}", delivery.before.commit, delivery.after.commit);
    let actual = source
        .git(&["rev-list", "--first-parent", "--reverse", &range])?
        .lines()
        .map(str::to_owned)
        .collect::<Vec<_>>();

    Ok(actual == delivery.commits)
}

fn overlaps_any(existing: &[Delivery], candidate: &Delivery) -> bool {
    existing.iter().any(|other| {
        other
            .commits
            .iter()
            .any(|sha| candidate.commits.contains(sha))
    })
}

fn record_delivery_intent(tx: &orbit_store::Tx<'_>, delivery: &Delivery) -> Result<(), OrbitError> {
    if delivery.commits.is_empty() || delivery.commits.len() > 5000 {
        return Err(OrbitError::InvalidInput(
            "direct delivery membership must contain 1..=5000 commits".into(),
        ));
    }
    let automation = tx.automation();
    if let Some(old) = automation.delivery_intent(delivery)? {
        if old.before != delivery.before
            || old.after != delivery.after
            || old.commits != delivery.commits
        {
            return Err(OrbitError::InvalidInput(
                "direct delivery identity changed".into(),
            ));
        }
        return Ok(());
    }
    automation.insert_delivery_intent(delivery)
}
