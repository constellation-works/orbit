//! Read-only identity checks for pull request reuse and supersession.

use orbit_common::OrbitError;
use orbit_types::workflow::ConventionTemplate;
use std::path::Path;

use super::{PullRequestStatus, ReadView};
use crate::context::pr_observation::StatusQuery;

/// A prior pull request can be closed only while open on its original branch.
pub(in crate::executor::automation::vcs) enum Prior {
    NotOpen(String),
    OtherBranch(String),
    Matching,
}

/// Deliveries matching a task's branch, body and author, in listing order.
/// The count includes every result, even entries excluded by those checks.
pub(in crate::executor::automation::vcs) struct EarlierDeliveries<'a> {
    pub(in crate::executor::automation::vcs) matches: Vec<(String, &'a str)>,
    pub(in crate::executor::automation::vcs) limit: usize,
    pub(in crate::executor::automation::vcs) returned: usize,
    pub(in crate::executor::automation::vcs) limit_reached: bool,
}

impl ReadView<'_> {
    pub(in crate::executor::automation::vcs) fn numbered(
        &self,
        workspace_path: &Path,
        selector: &str,
    ) -> Result<(String, Option<String>, PullRequestStatus), OrbitError> {
        let pull_request = self.view(workspace_path, selector)?;
        let pr_number = pull_request.number_selector.clone().ok_or_else(|| {
            OrbitError::Execution(
                "private automation VCS PR view did not return a PR number".to_string(),
            )
        })?;
        Ok((pr_number, pull_request.url.clone(), pull_request))
    }

    pub(in crate::executor::automation::vcs) fn find_by_head(
        &self,
        workspace_path: &Path,
        head: &str,
        expected_base: &str,
    ) -> Result<Option<(String, Option<String>, PullRequestStatus)>, OrbitError> {
        let pull_requests = self.list(workspace_path, head)?;
        let mut matching_pr_number = None;
        let mut matching_list_base = None;
        for pull_request in pull_requests {
            let listed_head = pull_request.head_branch.as_deref().ok_or_else(|| {
                OrbitError::Execution(
                    "private automation VCS PR list returned a pull request without headRefName"
                        .to_string(),
                )
            })?;
            if listed_head != head {
                continue;
            }
            let pr_number = pull_request.number.ok_or_else(|| {
                OrbitError::Execution(
                    "private automation VCS PR list returned a matching pull request without a number"
                        .to_string(),
                )
            })?;
            if matching_pr_number.replace(pr_number).is_some() {
                return Err(OrbitError::Execution(format!(
                    "private automation VCS PR list returned multiple open pull requests for head branch '{head}'"
                )));
            }
            matching_list_base = pull_request.base_branch;
        }

        let Some(pr_number) = matching_pr_number else {
            return Ok(None);
        };
        let (pr_number, pr_url, pull_request) = self.numbered(workspace_path, &pr_number)?;
        match pull_request
            .head_branch
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            Some(live_head) if live_head == head => {}
            Some(live_head) => {
                return Err(OrbitError::Execution(format!(
                    "pr reuse refused: pull request #{pr_number} reports head '{live_head}' but \
                     this handoff prepared head '{head}'; no second pull request was created"
                )));
            }
            None => {
                return Err(OrbitError::Execution(format!(
                    "pr reuse refused: pull request #{pr_number} did not report headRefName, so \
                     its live head cannot be confirmed against prepared head '{head}'"
                )));
            }
        }
        // Both provider reads must agree with the prepared base: a list/view
        // disagreement is a retarget race, not a match.
        if let Some(list_base) = matching_list_base.as_deref() {
            ensure_live_base(&pr_number, Some(list_base), expected_base)?;
        }
        ensure_live_base(
            &pr_number,
            pull_request.base_branch.as_deref(),
            expected_base,
        )?;
        Ok(Some((pr_number, pr_url, pull_request)))
    }

    pub(in crate::executor::automation::vcs) fn prior(
        &self,
        workspace: &Path,
        number: &str,
        expected_branch: &str,
    ) -> Result<Prior, OrbitError> {
        let pr = self.status(StatusQuery {
            workspace,
            number,
            deadline_ms: None,
            owed_hosted_checks: &[],
            final_pass: false,
        })?;
        let state = pr.state.unwrap_or_default();
        if !state.eq_ignore_ascii_case("open") {
            return Ok(Prior::NotOpen(state));
        }
        let head = pr.exact_head_branch.unwrap_or_default();
        if expected_branch.is_empty() || head != expected_branch {
            return Ok(Prior::OtherBranch(head));
        }
        Ok(Prior::Matching)
    }

    pub(in crate::executor::automation::vcs) fn earlier_deliveries<'a>(
        &self,
        workspace: &Path,
        kept: &str,
        authors: &[String],
        branch_name: &ConventionTemplate,
        task_ids: impl Iterator<Item = &'a str> + Clone,
    ) -> Result<EarlierDeliveries<'a>, OrbitError> {
        let (listed, limit, limit_reached) = self.list_open(workspace)?;
        let returned = listed.len();
        let kept_author = listed
            .iter()
            .find(|pr| pr.number.as_deref() == Some(kept))
            .and_then(|pr| pr.author.as_deref());
        let matches = listed
            .iter()
            .filter_map(|pr| {
                let number = pr.number.as_deref()?;
                let branch = pr.head_branch.as_deref()?;
                let author = pr.author.as_deref()?;
                let authored = if authors.is_empty() {
                    kept_author.is_some_and(|name| name.eq_ignore_ascii_case(author))
                } else {
                    authors.iter().any(|name| name.eq_ignore_ascii_case(author))
                };
                if number == kept || !authored {
                    return None;
                }
                let body = pr.body.as_deref().unwrap_or_default();
                let task_id = task_ids.clone().find(|id| {
                    orbit_types::task::names_task_delivery_pull_request(
                        branch_name,
                        branch,
                        body,
                        id,
                    )
                })?;
                Some((number.to_owned(), task_id))
            })
            .collect();
        Ok(EarlierDeliveries {
            matches,
            limit,
            returned,
            limit_reached,
        })
    }
}

/// Refuse reuse when the live PR does not target the prepared base.
///
/// An absent `baseRefName` is unknown, not a match: reusing it would report
/// the requested base for a PR whose actual base was never read.
fn ensure_live_base(
    pr_number: &str,
    live_base: Option<&str>,
    expected_base: &str,
) -> Result<(), OrbitError> {
    let expected = expected_base
        .trim()
        .strip_prefix("origin/")
        .unwrap_or(expected_base.trim());
    let Some(live) = live_base.map(str::trim).filter(|value| !value.is_empty()) else {
        return Err(OrbitError::Execution(format!(
            "pr reuse refused: pull request #{pr_number} did not report baseRefName, so its \
             live base cannot be confirmed against prepared base '{expected}'; restore the \
             pull request's base metadata before retrying"
        )));
    };
    if live != expected {
        return Err(OrbitError::Execution(format!(
            "pr reuse refused: pull request #{pr_number} targets base '{live}' but this \
             handoff prepared base '{expected}'; restore the pull request's base to \
             '{expected}' or close it before retrying — no second pull request was created"
        )));
    }
    Ok(())
}
