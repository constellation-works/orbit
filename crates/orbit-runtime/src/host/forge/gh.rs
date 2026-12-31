use super::parse::*;
use super::*;

/// GitHub through the `gh` CLI, run in the workspace checkout so `gh`
/// resolves the repository from its remotes. The argv lives in
/// `orbit_tools::github_cli`.
#[derive(Debug, Clone)]
pub struct GhTaskPrForge {
    env: orbit_common::Env,
    pub(super) review_deliveries: review_delivery::ReviewDeliveryCache,
}

impl GhTaskPrForge {
    pub fn new(env: &orbit_common::Env) -> Self {
        Self {
            env: env.clone(),
            review_deliveries: review_delivery::ReviewDeliveryCache::shared(),
        }
    }
}

impl TaskPrForge for GhTaskPrForge {
    fn hosted_bubblewrap_tests(
        &self,
        repo_root: &Path,
        number: u64,
        head: &str,
        final_pass: bool,
    ) -> Result<Option<orbit_types::workflow::ObservedEvidence>, OrbitError> {
        bubblewrap_coverage::read(&self.env, repo_root, number, head, final_pass)
    }

    fn base_ci_runs(
        &self,
        repo_root: &Path,
        merge_commit: &str,
        landing_branch: &str,
    ) -> Result<Option<Vec<BaseCiRun>>, OrbitError> {
        merged_check::history::read_base_ci_runs(&self.env, repo_root, merge_commit, landing_branch)
            .map(Some)
    }

    fn review_delivery(
        &self,
        repo_root: &Path,
        number: u64,
        deadline: std::time::Instant,
    ) -> Result<Option<ReviewDelivery>, OrbitError> {
        self.review_deliveries
            .read(&self.env, repo_root, number, deadline)
    }

    fn cached_review_delivery(&self, repo_root: &Path, number: u64) -> Option<ReviewDelivery> {
        self.review_deliveries.cached(repo_root, number)
    }

    fn fresh_review_delivery(&self, repo_root: &Path, number: u64) -> Option<ReviewDelivery> {
        self.review_deliveries.fresh(repo_root, number)
    }

    fn base_branch_checks(
        &self,
        repo_root: &Path,
        branch: &str,
        deadline: std::time::Instant,
    ) -> Result<Option<BaseBranchChecks>, OrbitError> {
        review_delivery::read_base_branch_checks(&self.env, repo_root, branch, deadline)
    }

    fn base_branch_history(
        &self,
        repo_root: &Path,
        branch: &str,
        deadline: std::time::Instant,
    ) -> Result<Option<Vec<BaseCommitChecks>>, OrbitError> {
        review_delivery::read_base_branch_history(&self.env, repo_root, branch, deadline)
    }

    fn lease_pull_request(
        &self,
        repo_root: &Path,
        binding: &str,
    ) -> Result<Option<LeasePullRequest>, OrbitError> {
        let entry = if let Some(number) = binding.strip_prefix('#') {
            let number = number.parse::<u64>().map_err(|_| {
                OrbitError::InvalidInput("lease PR binding must be #<number>".into())
            })?;
            view_pull_request(&self.env, repo_root, number)?
        } else {
            let stdout = task_forge_gh_request(
                &self.env,
                orbit_tools::github_cli::bound_branch_pull_request_request(binding),
                repo_root,
                "gh pr list",
            )?;
            let entries = orbit_tools::github_cli::parse_gh_json(&stdout, "gh pr list")?;
            let entries = entries.as_array().ok_or_else(|| {
                OrbitError::Execution("gh pr list did not return an array".into())
            })?;
            let Some(entry) = entries.first() else {
                return Ok(None);
            };
            entry.clone()
        };
        let state = entry
            .get("state")
            .and_then(Value::as_str)
            .filter(|state| {
                ["open", "closed", "merged"]
                    .iter()
                    .any(|known| state.eq_ignore_ascii_case(known))
            })
            .ok_or_else(|| {
                OrbitError::Execution("lease PR lookup returned no valid state".into())
            })?;
        Ok(Some(LeasePullRequest {
            number: entry.get("number").and_then(Value::as_u64).ok_or_else(|| {
                OrbitError::Execution("lease PR lookup returned no number".into())
            })?,
            base_branch: entry
                .get("baseRefName")
                .and_then(Value::as_str)
                .ok_or_else(|| OrbitError::Execution("lease PR lookup returned no base".into()))?
                .into(),
            merged: state.eq_ignore_ascii_case("merged"),
        }))
    }

    fn open_pull_requests(&self, repo_root: &Path) -> Result<Vec<ForgePullRequest>, OrbitError> {
        let stdout = task_forge_gh_request(
            &self.env,
            orbit_tools::github_cli::open_pull_requests_request(),
            repo_root,
            "gh pr list",
        )?;
        let entries = orbit_tools::github_cli::parse_gh_json(&stdout, "gh pr list")?;
        let entries = entries.as_array().ok_or_else(|| {
            OrbitError::Execution("gh pr list did not return an array".to_string())
        })?;
        Ok(entries.iter().filter_map(pull_request_from_json).collect())
    }

    fn open_pull_request(
        &self,
        repo_root: &Path,
        number: u64,
    ) -> Result<Option<ForgePullRequest>, OrbitError> {
        let entry = view_pull_request(&self.env, repo_root, number)?;
        if !has_state(&entry, "open") {
            return Ok(None);
        }
        pull_request_from_json(&entry).map(Some).ok_or_else(|| {
            OrbitError::Execution(format!(
                "gh pr view #{number} did not report its number, head branch and author"
            ))
        })
    }

    fn open_pull_request_url(
        &self,
        repo_root: &Path,
        number: u64,
    ) -> Result<Option<String>, OrbitError> {
        let entry = view_pull_request(&self.env, repo_root, number)?;
        Ok(
            (has_state(&entry, "open") && entry["number"].as_u64() == Some(number))
                .then(|| entry["url"].as_str().map(str::to_owned))
                .flatten(),
        )
    }

    fn pull_request_identity(
        &self,
        repo_root: &Path,
        number: u64,
    ) -> Result<Option<PullRequestIdentity>, OrbitError> {
        let entry = view_pull_request(&self.env, repo_root, number)?;
        let merged = has_state(&entry, "merged");
        if !merged && !has_state(&entry, "open") {
            return Ok(None);
        }
        pull_request_identity_from_json(&entry, merged)
            .filter(|identity| identity.number == number)
            .map(Some)
            .ok_or_else(|| {
                OrbitError::Execution(format!(
                    "gh pr view #{number} did not report its matching number, URL, head and base"
                ))
            })
    }

    fn merged_pull_requests(&self, repo_root: &Path) -> Result<Vec<MergedPullRequest>, OrbitError> {
        let stdout = task_forge_gh_request(
            &self.env,
            orbit_tools::github_cli::merged_pull_requests_request(),
            repo_root,
            "gh pr list",
        )?;
        let entries = orbit_tools::github_cli::parse_gh_json(&stdout, "gh pr list")?;
        let entries = entries.as_array().ok_or_else(|| {
            OrbitError::Execution("gh pr list did not return an array".to_string())
        })?;
        Ok(entries
            .iter()
            .filter_map(merged_pull_request_from_json)
            .collect())
    }

    fn merged_pull_request(
        &self,
        repo_root: &Path,
        number: u64,
    ) -> Result<Option<MergedPullRequest>, OrbitError> {
        let entry = view_pull_request(&self.env, repo_root, number)?;
        if !has_state(&entry, "merged") {
            return Ok(None);
        }
        merged_pull_request_from_json(&entry)
            .filter(|merged| merged.pull.number == number)
            .map(Some)
            .ok_or_else(|| {
                OrbitError::Execution(format!(
                    "gh pr view #{number} did not report matching identity and complete merge evidence"
                ))
            })
    }

    fn pull_request_blockers(
        &self,
        repo_root: &Path,
        number: u64,
    ) -> Result<Option<PullRequestBlockers>, OrbitError> {
        let Some((_, blockers)) = known_mergeability_blockers(&self.env, repo_root, number)? else {
            return Ok(None);
        };
        Ok(Some(blockers))
    }

    fn handoff_landing_pull_request(
        &self,
        repo_root: &Path,
        number: u64,
    ) -> Result<Option<HandoffLandingPullRequest>, OrbitError> {
        let Some((pull, blockers)) = known_mergeability_blockers(&self.env, repo_root, number)?
        else {
            return Ok(None);
        };
        let base_branch = pull
            .get("baseRefName")
            .and_then(Value::as_str)
            .filter(|base| !base.is_empty())
            .ok_or_else(|| unreadable_pull_request_blockers(number))?
            .to_string();
        let draft = pull
            .get("isDraft")
            .and_then(Value::as_bool)
            .ok_or_else(|| unreadable_pull_request_blockers(number))?;
        Ok(Some(HandoffLandingPullRequest {
            blockers,
            base_branch,
            draft,
        }))
    }

    fn pull_request_required_checks(
        &self,
        repo_root: &Path,
        number: u64,
    ) -> Result<Option<PullRequestBlockers>, OrbitError> {
        let Some(pull) = open_pull_request_document(&self.env, repo_root, number)? else {
            return Ok(None);
        };
        let mut blockers = pull_request_blockers_from_json(number, &pull).ok_or_else(|| {
            OrbitError::Execution(format!(
                "gh api graphql did not report the author, head and complete required \
                 checks of pull request #{number}"
            ))
        })?;
        populate_requires_status_checks(&self.env, repo_root, &pull, &mut blockers);
        Ok(Some(blockers))
    }

    fn merged_pull_request_checks(
        &self,
        repo_root: &Path,
        merge: &MergedPullRequest,
    ) -> Result<Option<PullRequestBlockers>, OrbitError> {
        merged_check::read_merged_pull_request_checks(&self.env, repo_root, merge)
    }

    /// Waits up to 120 seconds for in-progress workflows on the head, then
    /// reruns failed jobs. A run on another head is never touched.
    fn rerun_failed_checks(
        &self,
        repo_root: &Path,
        number: u64,
        head_sha: &str,
    ) -> Result<CheckRerunOutcome, OrbitError> {
        rerun::rerun_failed_head_workflows(&self.env, repo_root, number, head_sha)
    }

    fn merge_pull_request(
        &self,
        repo_root: &Path,
        number: u64,
        head_sha: &str,
        message: &MergeMessage,
    ) -> Result<PullRequestMergeOutcome, OrbitError> {
        if !matches!(head_sha.len(), 40 | 64) || !head_sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(PullRequestMergeOutcome::NotSent {
                reason: format!("merging pull request #{number} requires its exact head commit"),
            });
        }
        let methods = task_forge_gh_request_as(
            &self.env,
            FORGE_MUTATION_QUOTA_CALLER,
            orbit_tools::github_cli::repository_merge_methods_request(),
            repo_root,
            "gh repo view",
        )
        .and_then(|stdout| orbit_tools::github_cli::parse_gh_json(&stdout, "gh repo view"));
        let methods = match methods {
            Ok(methods) => methods,
            Err(error) => {
                return Ok(PullRequestMergeOutcome::NotSent {
                    reason: error.to_string(),
                });
            }
        };
        let Some(method) = [
            ("squashMergeAllowed", "squash"),
            ("rebaseMergeAllowed", "rebase"),
            ("mergeCommitAllowed", "merge"),
        ]
        .into_iter()
        .find_map(|(field, method)| {
            (methods.get(field).and_then(Value::as_bool) == Some(true)).then_some(method)
        }) else {
            return Ok(PullRequestMergeOutcome::Refused {
                reason: "the repository permits no merge method".to_string(),
            });
        };
        let mut request = orbit_tools::github_cli::merge_pull_request_at_head_request(
            number, head_sha, method, message,
        );
        request.current_dir = Some(repo_root.to_string_lossy().into_owned());
        let result = orbit_tools::github_quota::run_gh_request(
            &self.env,
            FORGE_MUTATION_QUOTA_CALLER,
            &request,
        )?;
        if !result.success {
            // This text is returned to an agent's call.
            let stderr =
                orbit_common::security::redaction::redact_all_and_home(result.stderr.trim());
            if orbit_engine::is_base_modified_merge_refusal(&result) {
                return Ok(PullRequestMergeOutcome::BaseModified { reason: stderr });
            }
            if !result.timed_out
                && let Some(reason) = forge_refusal_reason(&stderr)
            {
                return Ok(PullRequestMergeOutcome::Refused { reason });
            }
            return Err(OrbitError::Execution(format!(
                "gh api merge of pull request #{number} failed: {stderr}"
            )));
        }
        let answer = orbit_tools::github_cli::parse_gh_json(&result.stdout, "gh api merge")?;
        match answer.get("sha").and_then(Value::as_str) {
            Some(merge_commit) if answer.get("merged").and_then(Value::as_bool) == Some(true) => {
                Ok(PullRequestMergeOutcome::Merged {
                    merge_commit: merge_commit.to_string(),
                })
            }
            _ => Err(OrbitError::Execution(format!(
                "gh api merge of pull request #{number} did not confirm a merge"
            ))),
        }
    }

    fn update_pull_request_branch(
        &self,
        repo_root: &Path,
        number: u64,
        head_branch: &str,
        base_branch: &str,
        expected_head_sha: &str,
    ) -> Result<PullRequestRefreshOutcome, OrbitError> {
        refresh::update_pull_request_branch_with_gh(
            &self.env,
            repo_root,
            number,
            head_branch,
            base_branch,
            expected_head_sha,
        )
    }

    fn authenticated_login(&self, repo_root: &Path) -> Result<String, OrbitError> {
        let stdout = task_forge_gh_request(
            &self.env,
            orbit_tools::github_cli::authenticated_login_request(),
            repo_root,
            "gh api user",
        )?;
        let login = stdout.trim();
        if login.is_empty() {
            return Err(OrbitError::Execution(
                "gh api user returned no login".to_string(),
            ));
        }
        Ok(login.to_string())
    }

    fn close_pull_request(
        &self,
        repo_root: &Path,
        number: u64,
        comment: &str,
    ) -> Result<(), OrbitError> {
        task_forge_gh_request(
            &self.env,
            orbit_tools::github_cli::close_pull_request_request(number, comment),
            repo_root,
            "gh pr close",
        )
        .map(|_| ())
    }

    fn add_pull_request_label(
        &self,
        repo_root: &Path,
        number: u64,
        label: &str,
    ) -> Result<(), OrbitError> {
        task_forge_gh_request(
            &self.env,
            orbit_tools::github_cli::add_pull_request_label_request(number, label),
            repo_root,
            "PR label add",
        )
        .map(|_| ())
    }

    fn remove_pull_request_label(
        &self,
        repo_root: &Path,
        number: u64,
        label: &str,
    ) -> Result<(), OrbitError> {
        match task_forge_gh_request(
            &self.env,
            orbit_tools::github_cli::remove_pull_request_label_request(number, label)?,
            repo_root,
            "PR label remove",
        ) {
            Err(error) if error.to_string().contains("(HTTP 404)") => Ok(()),
            answer => answer.map(|_| ()),
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    fn with_env(&self, env: &orbit_common::Env) -> Option<Arc<dyn TaskPrForge>> {
        Some(Arc::new(Self {
            env: env.clone(),
            review_deliveries: self.review_deliveries.clone(),
        }))
    }
}

pub(super) fn view_pull_request(
    env: &orbit_common::Env,
    repo_root: &Path,
    number: u64,
) -> Result<Value, OrbitError> {
    let stdout = task_forge_gh_request(
        env,
        orbit_tools::github_cli::view_pull_request_request(number),
        repo_root,
        "gh pr view",
    )?;
    orbit_tools::github_cli::parse_gh_json(&stdout, "gh pr view")
}

/// Whether a failed `gh api` call's stderr is the forge's own rejection of the
/// request: an HTTP 4xx, which `gh` reports as `gh: <reason> (HTTP 405)`. A
/// timed-out request or rate limit, a server error and a transport failure
/// leave the outcome unknown or say nothing about the request. GitHub reports
/// primary and secondary rate limits as HTTP 403 as well as 429, so a
/// diagnostic [`orbit_tools::gh_request::read_throttle`] types as a throttle
/// is never a refusal, whatever its status.
pub(super) fn forge_refused_request(stderr: &str) -> bool {
    if orbit_tools::gh_request::read_throttle(stderr).is_some() {
        return false;
    }
    stderr
        .rsplit_once("(HTTP ")
        .and_then(|(_, status)| status.split_once(')'))
        .and_then(|(status, _)| status.parse::<u16>().ok())
        .is_some_and(|status| (400..500).contains(&status) && !matches!(status, 408 | 429))
}

/// The reason a forge refusal reports, or `None` when [`forge_refused_request`]
/// does not read `stderr` as one. A credential or permission refusal is typed
/// by `orbit_tools::github_auth::refusal` and says so, naming the permissions
/// Orbit needs.
pub(super) fn forge_refusal_reason(stderr: &str) -> Option<String> {
    use orbit_tools::github_auth::refusal::{GithubRefusal, classify_github_refusal};
    if !forge_refused_request(stderr) {
        return None;
    }
    Some(match classify_github_refusal(stderr) {
        Some(GithubRefusal::Permission) => format!(
            "{}: {stderr}",
            orbit_tools::github_auth::permission::permission_failure_hint()
        ),
        Some(GithubRefusal::Credential) => {
            format!("GitHub refused the host's credential; run `gh auth status`: {stderr}")
        }
        None => stderr.to_string(),
    })
}

/// Run one forge `gh` request in `repo_root` under the host's GitHub quota
/// guard. A local refusal or GitHub's authenticated rate limit stays typed,
/// so a caller can wait for the reset; nothing runs on a local refusal.
pub(super) fn task_forge_gh_request(
    env: &orbit_common::Env,
    request: ExecRequest,
    repo_root: &Path,
    label: &str,
) -> Result<String, OrbitError> {
    task_forge_gh_request_as(env, FORGE_QUOTA_CALLER, request, repo_root, label)
}

/// [`task_forge_gh_request`] spending as `caller`.
pub(super) fn task_forge_gh_request_as(
    env: &orbit_common::Env,
    caller: orbit_tools::github_quota::GithubCaller,
    mut request: ExecRequest,
    repo_root: &Path,
    label: &str,
) -> Result<String, OrbitError> {
    request.current_dir = Some(repo_root.to_string_lossy().into_owned());
    let result = orbit_tools::github_quota::run_gh_request(env, caller, &request)?;
    orbit_tools::github_cli::check_gh_read_result(&result, label)?;
    Ok(result.stdout)
}
