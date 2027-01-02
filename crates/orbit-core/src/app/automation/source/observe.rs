//! Paged observation of a delivery branch and its provider identities.

use chrono::{DateTime, Utc};
use orbit_automation::{AutomationError, DeferredReason};
use orbit_types::workflow::automation::*;
use serde_json::Value;
use std::collections::BTreeMap;
use std::time::Duration;

use super::{ObservationLimits, Source};
use crate::app::automation::group_provider_deliveries;
use crate::app::automation::provider_association;

impl<'a> Source<'a> {
    pub(crate) fn observe(
        &self,
        branch: &str,
        state: &AutomationState,
    ) -> Result<SourcePage, AutomationError> {
        self.observe_with_lookup(branch, state, &|repository, sha| {
            self.commit_pull_requests(repository, sha)
        })
    }

    /// Query the provider for pull requests associated with `sha` in `repository`.
    pub(super) fn commit_pull_requests(
        &self,
        repository: &str,
        sha: &str,
    ) -> Result<String, AutomationError> {
        let request = orbit_tools::github_cli::commit_pull_requests_request(repository, sha)?;
        self.command(
            "gh",
            &request.args.iter().map(String::as_str).collect::<Vec<_>>(),
        )
    }

    pub(crate) fn observe_with_lookup(
        &self,
        branch: &str,
        state: &AutomationState,
        lookup: &dyn Fn(&str, &str) -> Result<String, AutomationError>,
    ) -> Result<SourcePage, AutomationError> {
        self.observe_with_limits(
            branch,
            state,
            lookup,
            ObservationLimits {
                commits: 200,
                lookups: 10,
            },
            None,
            true,
        )
    }

    pub(super) fn observe_with_limits(
        &self,
        branch: &str,
        state: &AutomationState,
        lookup: &dyn Fn(&str, &str) -> Result<String, AutomationError>,
        limits: ObservationLimits,
        head_override: Option<SourceRevision>,
        respect_backoff: bool,
    ) -> Result<SourcePage, AutomationError> {
        let (repository, configured_head) = self.head(branch)?;
        let head = head_override.unwrap_or(configured_head);

        if repository != state.repository {
            return Err(AutomationError::Deferred(DeferredReason::RepositoryChanged));
        }

        if !matches!(
            self.is_ancestor(&state.observed.commit, &head.commit),
            Ok(true)
        ) {
            return Err(AutomationError::Deferred(DeferredReason::HistoryDiverged));
        }

        let range = format!("{}..{}", state.observed.commit, head.commit);

        // Count uses bounded output and the same command deadline. Select the oldest
        // page by first-parent distance; reverse+max-count alone selects the newest.
        let count = self
            .git(&["rev-list", "--first-parent", "--count", &range])?
            .parse::<usize>()
            .map_err(|_| AutomationError::Deferred(DeferredReason::SourceCountInvalid))?;

        let through = if count > limits.commits {
            self.revision(&format!("{}~{}", head.commit, count - limits.commits))?
        } else {
            head
        };

        let page_range = format!("{}..{}", state.observed.commit, through.commit);
        let max_count = format!("--max-count={}", limits.commits);
        let commits = self
            .git(&[
                "rev-list",
                "--first-parent",
                "--reverse",
                &max_count,
                &page_range,
            ])?
            .lines()
            .map(str::to_owned)
            .collect::<Vec<_>>();

        let mut unresolved = BTreeMap::new();
        let mut associations = state.associations.clone();
        let mut lookup_retries = state.lookup_retries.clone();

        // Filter before budgeting so recorded identities and commits in
        // backoff cannot starve eligible unresolved commits of retries.
        let eligible = |sha: &&String| {
            !associations.contains_key(*sha)
                && (!respect_backoff || lookup_due(state.lookup_retries.get(*sha), self.now))
        };
        let old = state.unresolved.keys().filter(eligible).collect::<Vec<_>>();
        let offset = (state.generation as usize) % old.len().max(1);
        let candidates = commits
            .iter()
            .filter(eligible)
            .take(limits.lookups)
            .chain(
                old.iter()
                    .cycle()
                    .skip(offset)
                    .take(old.len().min(limits.lookups))
                    .copied(),
            )
            .cloned()
            .collect::<Vec<_>>();

        for sha in &candidates {
            if self.elapsed() > Duration::from_secs(20) {
                break;
            }

            // Without a provider-visible repository there is no identity to ask for.
            if repository.starts_with("git:") {
                unresolved.insert(sha.clone(), "delivery_owner_evidence_pending".into());
                continue;
            }

            let attempts = lookup_retries
                .get(sha)
                .map_or(1, |retry| retry.attempts.saturating_add(1));
            lookup_retries.insert(
                sha.clone(),
                AssociationLookupRetry {
                    last_checked_at: self.now,
                    attempts,
                },
            );
            let response = if let Some(cache) = self.cache {
                cache.lookup(&repository, branch, sha, || lookup(&repository, sha))
            } else {
                lookup(&repository, sha)
            };
            let raw = match response {
                Ok(raw) => raw,
                Err(error) => {
                    tracing::warn!(%sha, %error, "delivery identity lookup unavailable");
                    unresolved.insert(sha.clone(), "evidence_unavailable".into());
                    continue;
                }
            };

            let prs: Value = serde_json::from_str(&raw).map_err(|e| {
                AutomationError::Deferred(DeferredReason::ProviderResponseDecode(e.into()))
            })?;

            // Exactly one merged pull request into this branch is an identity;
            // several are ambiguous and none simply leaves the commit unresolved.
            let matching = prs
                .as_array()
                .ok_or_else(|| AutomationError::Deferred(DeferredReason::ProviderResponseInvalid))?
                .iter()
                .filter(|pr| {
                    pr["merged_at"].is_string()
                        && pr["base"]["ref"].as_str() == Some(branch)
                        && pr["base"]["repo"]["full_name"]
                            .as_str()
                            .is_some_and(|name| name.eq_ignore_ascii_case(&repository))
                })
                .collect::<Vec<_>>();

            let association = match matching.as_slice() {
                [] => None,
                [pr] => Some(provider_association(pr, &repository, branch)?),
                _ => {
                    unresolved.insert(sha.clone(), "provider_identity_ambiguous".into());
                    continue;
                }
            };

            associations.insert(sha.clone(), association);
            lookup_retries.remove(sha);
            unresolved.insert(sha.clone(), "landing_span_pending".into());
        }

        let deliveries =
            group_provider_deliveries(self, state, &repository, branch, &commits, &associations)?;

        for sha in &commits {
            if !deliveries
                .iter()
                .any(|delivery| delivery.commits.contains(sha))
            {
                unresolved
                    .entry(sha.clone())
                    .or_insert_with(|| "evidence_pending".into());
            }
        }

        Ok(SourcePage {
            from: state.observed.clone(),
            through,
            commits,
            deliveries,
            associations,
            lookup_retries,
            unresolved,
            exclusions: Default::default(),
            delivery_paths: Default::default(),
            complete: count <= limits.commits,
        })
    }

    /// Promote confirmed-unattributed landed commits (manual commits with no
    /// PR and no direct-landing intent, or local `git:` repos without a
    /// provider) into canonical `commit:` deliveries so scoped security review
    /// classifies and covers every commit without waiting on a later PR.
    pub(crate) fn promote_unattributed_commits(
        &self,
        branch: &str,
        state: &AutomationState,
        page: &mut SourcePage,
    ) -> Result<(), AutomationError> {
        let local_repo = state.repository.starts_with("git:");
        let all_commits = state
            .pending_commits
            .iter()
            .chain(page.commits.iter())
            .cloned()
            .collect::<Vec<_>>();

        for sha in all_commits {
            if page.deliveries.len() >= 50 {
                break;
            }
            let already_covered = state
                .pending
                .iter()
                .chain(&state.waived)
                .chain(state.excluded.iter().map(|item| &item.delivery))
                .chain(&page.deliveries)
                .any(|delivery| delivery.commits.iter().any(|commit| commit == &sha));
            if already_covered {
                continue;
            }
            let confirmed_no_pr = local_repo || matches!(page.associations.get(&sha), Some(None));
            if !confirmed_no_pr {
                continue;
            }

            let before = self.revision(&format!("{sha}^1"))?;
            let after = self.revision(&sha)?;
            if before.tree == after.tree {
                page.unresolved.remove(&sha);
                continue;
            }

            let landed_at = self
                .git(&["show", "-s", "--format=%ct", &sha])
                .ok()
                .and_then(|raw| raw.trim().parse::<i64>().ok())
                .and_then(|ts| DateTime::from_timestamp(ts, 0))
                .unwrap_or(self.now);

            let key = format!("commit:{}:{branch}:{sha}", state.repository);
            let reference = format!("git:{}:{branch}@{sha}", state.repository);
            let evidence_digest = orbit_automation::delivery::digest(
                &serde_json::to_vec(&(&key, &before, &after, &sha))
                    .map_err(|error| AutomationError::Evidence(error.to_string()))?,
            );

            page.unresolved.remove(&sha);
            page.deliveries.push(Delivery {
                key,
                repository: state.repository.clone(),
                branch: branch.to_string(),
                before,
                after,
                commits: vec![sha],
                task_ids: vec![],
                unattributed: Some(UNATTRIBUTED_MANUAL_COMMIT.into()),
                evidence_reference: reference,
                evidence_digest,
                landed_at,
            });
        }

        Ok(())
    }

    /// Extract `--no-renames` changed paths for every delivery on `page` so
    /// renames expose both old and new paths to the risk classifier.
    pub(crate) fn populate_delivery_paths(
        &self,
        page: &mut SourcePage,
    ) -> Result<(), AutomationError> {
        for delivery in &page.deliveries {
            if page.delivery_paths.contains_key(&delivery.key) {
                continue;
            }
            let paths = self.delivery_paths(delivery)?;
            page.delivery_paths.insert(delivery.key.clone(), paths);
        }
        Ok(())
    }

    /// Every `--no-renames` changed path for `delivery`'s `before..after` diff.
    pub(super) fn delivery_paths(
        &self,
        delivery: &Delivery,
    ) -> Result<Vec<String>, AutomationError> {
        self.git_matching_paths(
            &[
                "diff",
                "--name-only",
                "--no-renames",
                "-z",
                &delivery.before.commit,
                &delivery.after.commit,
                "--",
            ],
            |_| true,
        )
    }
}

/// Missing identities retry after one minute, then five, then thirty.
fn lookup_due(retry: Option<&AssociationLookupRetry>, now: DateTime<Utc>) -> bool {
    let Some(retry) = retry else {
        return true;
    };
    let minutes = match retry.attempts {
        0 | 1 => 1,
        2 => 5,
        _ => 30,
    };
    now.signed_duration_since(retry.last_checked_at) >= chrono::Duration::minutes(minutes)
}
