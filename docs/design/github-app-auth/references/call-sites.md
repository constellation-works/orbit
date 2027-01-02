---
type: design
summary: "Reference: every place Orbit runs gh, calls the GitHub API, reads a GitHub token variable or runs a network git command, with the route each takes today and under the design"
last_validated: 2026-12-07
created_date: 2026-12-07
---

# Reference: GitHub call sites

Every production site where Orbit runs `gh`, calls GitHub over HTTP, reads `GH_TOKEN` or
`GITHUB_TOKEN`, or runs a network `git` command, read at `397e90c18d` (agent-main, 2026-12-07).
Test-only code is left out. Each listed site was opened and confirmed, except the nine named under
[Not determined](#not-determined). Nothing was run.

The tables below preserve the baseline for the design in [ORB-33794], before slice 1. [ORB-33862] moved the `gh` lanes
to a cleared environment. [ORB-37543] routes delivery through `gh_exec_request` and binds the installation through `github_auth` in App mode. Network Git remains blocked in that mode pending slice 3.

The G1 lane now builds supervised Git requests in [orbit-exec](../../../../crates/orbit-exec/src/git/mod.rs). The [core Git adapter](../../../../crates/orbit-core/src/adapter/engine_host/automation/version_control/git/mod.rs) runs authorized branch pushes. Candidate and evidence pushes use the same request builder through the private dispatcher. The baseline locations below refer to the earlier implementation.

For current L1 PR calls, the [core forge adapter](../../../../crates/orbit-core/src/adapter/engine_host/automation/version_control/forge/mod.rs) binds separate `pr::Reader`, `pr::Publisher` and `pr::Merger` capabilities. Reads and publication use the private VCS driver. Owner merges enter that driver through [the merge audit](../../../../crates/orbit-core/src/app/task/external_merge/merge_audit.rs). The [provider commands](../../../../crates/orbit-engine/src/executor/automation/vcs/operations/pr/) still use the delivery lane's authentication and quota handling.

The G1 call sites recorded below under `vcs/pr/` now live in [`vcs/delivery/`](../../../../crates/orbit-engine/src/executor/automation/vcs/delivery/). Batch branch cleanup is in `merge.rs`. The remote head checks are in `source_identity.rs`, `infrastructure.rs` and `head_lag.rs`.

## Lanes and routes

| Lane | Built by at baseline | Environment at baseline | Route under the design |
|---|---|---|---|
| L1 engine delivery (`vcs/operations/*`) | `build_vcs_request`, `crates/orbit-engine/src/executor/automation/vcs/operations/process.rs:212` | cleared to `gh_environment` | `GH_TOKEN` from the provider |
| L2 engine sweeps (CI failure, security) | `github_host::run_gh_process`, `crates/orbit-engine/src/executor/automation/github_host.rs:64` | cleared to `gh_environment` | `GH_TOKEN` from the provider |
| L3 host forge (`GhTaskPrForge`) | `gh_exec_request`, `crates/orbit-tools/src/gh_request.rs:21` | inherits the whole parent environment | cleared; `GH_TOKEN` from the provider |
| L4 `github.*` tools, brokered to the host | `gh_exec_request` | inherits | cleared; `GH_TOKEN` from the provider |
| L5 auto-task sources | `Command::new`, `crates/orbit-core/src/app/automation/source/command.rs:282` | inherits, no `env_clear` | moves to `gh_exec_request`; `GH_TOKEN` from the provider |
| Quota probes | `crates/orbit-tools/src/github_quota/request.rs:178-265` | the guarded request's environment; pins `gh auth token` | keyed by installation id in `app` mode; no `gh auth token` |
| G1 engine `git` | `git_request`, `crates/orbit-engine/src/executor/automation/vcs/git/command.rs:327` | baseline plus `SSH_AUTH_SOCK`; no GitHub variable | git credential configuration from the provider |
| G2 `orbit-common` `git` | `git_command`, `crates/orbit-common/src/fs/git/command.rs:297` | inherits minus `GIT_DIR` and `GIT_CONFIG*`; no `push` | git credential configuration from the provider |
| G3 forge refresh `git` | `crates/orbit-runtime/src/host/forge/refresh.rs:296` | inherits | git credential configuration from the provider |
| G4 task publication `git` | `GitRunner`, `crates/orbit-store/src/migrate/task/git.rs:95` | inherits; global and system config nulled; `GIT_ASKPASS` or SSH only | git credential configuration from the provider, passed in by the caller |
| G5 auto-task source `git` | `crates/orbit-core/src/app/automation/source/revision.rs:189` | inherits | git credential configuration from the provider |
| G6 plugin source `git` | `crates/orbit-tools/src/plugin/source.rs:355` | baseline only | unchanged: never given the App's token |
| Direct HTTP | `crates/orbit-cmd/src/update/source/http.rs:70` | unauthenticated | unchanged: out of scope |

The quota chokepoint is `orbit_tools::github_quota::run_gh_request`
(`crates/orbit-tools/src/github_quota/admission.rs:352`). At the baseline it admitted a request
and ran it; it did not build the environment. Today it is also the shared binding route: before
spawning it calls `bind_gh_environment_by_deadline` (`admission.rs:362`;
`crates/orbit-tools/src/github_auth/mod.rs:115`), which replaces the request template with the
bound `gh_env` when the template is unbound (`Inherit`, or an empty `ClearAndSet`), and always
in App mode, where the allowlist is dropped and `GH_HOST` plus the installation's `GH_TOKEN`
are set (see the forge note below). The admit-first helper that returns a bound request for a
caller-spawned child, `admit_gh_request_within_budget` (`admission.rs:192`), uses the same
binder. Spawns that admit first and then spawn themselves:
`run_vcs_process_within` (`vcs/operations/process.rs:293`), the run-log readers
(`crates/orbit-tools/src/builtin/github/logs/stream.rs:87`, `:262`, `logs/fallback.rs:240`) and
L5. `github.auth.status` (`crates/orbit-tools/src/builtin/github/auth.rs:17`) spawns with no
admission.

## Call sites

In the tables, `gh_env` is the cleared `gh_environment` and `Inherit` is the whole parent
environment. A quota class is in brackets. Paths starting `...` continue the directory of the row
above.

### orbit-engine (L1: private VCS operations, `vcs::operations::run`, entered via `HostEnvironment::run_private_vcs_operation`, Core dispatch `private_vcs::run_private_vcs_operation` at `crates/orbit-core/src/adapter/engine_host/runtime_host/host/private_vcs.rs:18`)

| file:line | what runs | helper | token path | feature |
|---|---|---|---|---|
| crates/orbit-engine/src/executor/automation/vcs/operations/pr/queries.rs:77 | `gh pr list --state <s> --head <h> --json number,title,headRefName,baseRefName,author` (pr.list) and `--state open --limit N --json ...body` (pr.list_open) | `execute_with_transient_retry` -> `run_vcs_process` -> `run_gh_request` [Delivery] | gh_env | pr_open lookup / superseded PR closing |
| .../vcs/operations/pr/queries.rs:116 | `gh pr view <sel> --json number,title,body,isDraft,headRefName,baseRefName,files,commits,url` (pr.view) | execute_with_transient_retry | gh_env | pr_open, review |
| .../vcs/operations/pr/queries.rs:147 | `gh repo view --json nameWithOwner` | execute_with_transient_retry | gh_env | pr.merge_capabilities |
| .../vcs/operations/pr/queries.rs:181 | `gh api graphql` (autoMergeAllowed, merge methods, branchProtectionRule.requiresLinearHistory) | execute_with_transient_retry | gh_env | pr.merge_capabilities (completion/landing) |
| .../vcs/operations/pr/queries.rs:314 / :322 | `gh pr view <sel> --json number,state,isDraft,mergedAt,mergeable,mergeStateStatus,reviewDecision,...,autoMergeRequest` (pr.status) | `Deadline::execute` (-> `run_vcs_process_within`) or execute_with_transient_retry | gh_env | completion poll, landing wait gate |
| .../vcs/operations/pr/queries.rs:401 / :408 | `gh api graphql` statusCheckRollup + `isRequired` + `checkSuites{checkRuns(filterBy...)}` (pr.required_checks) | Deadline::execute / execute_with_transient_retry | gh_env | required-check gating (Checks read) |
| .../vcs/operations/pr/status_rollup.rs:136 (via local `run_gh` :477, spawns :484/:492) | `gh api graphql` `prStatusRollup` paged statusCheckRollup; fallback REST `repos/{owner}/{repo}/commits/{head}/check-runs?filter=latest` (:265) and `.../commits/{head}/status` (:275) via `get_json` (:439) | Deadline::execute / execute_with_transient_retry | gh_env | pr.status rollup (Checks read) |
| .../vcs/operations/pr/create.rs:42 | `gh pr create --title --body --base --head [--draft] [--label] [--reviewer]` | `execute` -> run_vcs_process | gh_env | pr_open (`pr.labels`, `pr.reviewers`) |
| .../vcs/operations/pr/edit_body.rs:25 | `gh api repos/{owner}/{repo}/pulls/{n} --method PATCH --raw-field body=` | execute | gh_env | PR body refresh |
| .../vcs/operations/pr/labels.rs:48 | `gh label create <label>` | execute_with_transient_retry | gh_env | task-derived labels |
| .../vcs/operations/pr/labels.rs:89 | `gh api repos/{owner}/{repo}/issues/{n}/labels --method POST --raw-field labels[]= ...` | execute_with_transient_retry | gh_env | task-derived labels |
| .../vcs/operations/pr/ready.rs:22 | `gh pr ready <n>` | execute | gh_env | draft recovery |
| .../vcs/operations/pr/mutations.rs:32 | `gh pr close <n> --comment` (pr.close) | execute | gh_env | superseded PR close |
| .../vcs/operations/pr/mutations.rs:68 | `gh api repos/{owner}/{repo}/pulls/{n}/update-branch --method PUT -f expected_head_sha=` (pr.update_branch) | execute | gh_env | base refresh |
| .../vcs/operations/pr/merge.rs:94 | `gh pr merge <sel> --squash|--rebase|--merge [--subject --body] [--auto]` | execute | gh_env | pr.merge (non-reviewed path) |
| .../vcs/operations/pr/merge.rs:166 | `gh api repos/{owner}/{repo}/pulls/{n}/merge --method PUT -f sha= -f merge_method= ...` | `run_vcs_process` | gh_env | pr.merge reviewed (completion landing; audited in Core `audited_private_vcs_merge`) |
| .../vcs/operations/pr/retrigger.rs:32 | `gh pr view <n> --json state,isDraft,headRefOid` | execute_with_transient_retry | gh_env | pr.retrigger_checks |
| .../vcs/operations/pr/retrigger.rs:71 | `gh api repos/{owner}/{repo}/actions/runs?head_sha=..&per_page=1` | execute_with_transient_retry | gh_env | pr.retrigger_checks |
| .../vcs/operations/pr/retrigger.rs:133 / :143 | `gh pr close <n>` then `gh pr reopen <n>` | execute | gh_env | pr.retrigger_checks |
| .../vcs/operations/ci/check_run.rs:30 (via local `run_gh`) | `gh api repos/{owner}/{repo}/commits/{commit}/check-runs?filter=latest&per_page=100` `--jq` | Deadline::execute / execute_with_transient_retry | gh_env | ci.commit_check_runs (Checks read; pending-wait poll and `BaseChecksPending` wake) |
| .../vcs/operations/ci/jobs.rs:363, :465 (spawn :698) | `gh api repos/{owner}/{repo}/actions/runs ...`, `.../actions/runs/{id}/jobs` `--jq` | execute_with_transient_retry | gh_env | ci.commit_jobs |
| .../vcs/operations/ci/jobs.rs:611 (guard :636 via `github_host::clear_gh_environment`) | `gh run view <run> --job <job> --log-failed` + `gh api .../actions/jobs/{id}/logs` fallbacks | `orbit_tools::github_cli::read_run_log_guarded` + `admit_gh_request_within_budget` [Delivery] | gh_env | ci.job_log |
| .../vcs/operations/ci/rerun.rs:101, :230 (`prerequisite::api`) | `gh api .../actions/runs/{id}/attempts/{n}/jobs`, `.../contents/{path}?ref=` | `prerequisite/support.rs:17` `api` -> Deadline::execute | gh_env | ci.rerun_failed evidence |
| .../vcs/operations/ci/rerun.rs:565 | `gh run rerun <id> [--failed]` | run_vcs_process | gh_env; 401/403 -> `{"refusal":"credential_or_permission"}` (:573-579) | ci.rerun_failed |
| .../vcs/operations/check_annotations.rs:182 / :184 | `gh api repos/{owner}/{repo}`, `.../pulls/{pr}`, `.../commits/{head}/check-runs?check_name=..`, `.../check-runs/{id}/annotations`, `.../check-runs/{id}` (:196-319) | Deadline::execute / execute_with_transient_retry | gh_env | ci.check_annotations (Checks read) |
| .../vcs/operations/prerequisite/support.rs:17 (`api`) | generic `gh api <endpoint>` used by snapshot.rs:190,290,351 (`commits/{head}/check-runs`),365 (`commits/{head}/status`),398,429; evidence.rs:128,208 (`check-suites/{id}`); failed_workflow.rs:39,140,154,213 (`check-suites`); emission.rs:359,379 (`apps/github-actions`),411,549,563,643 (`rulesets/{id}`); read_cache.rs:59,85,93; prerequisite/workflow.rs:22 | Deadline::execute | gh_env | ci.prerequisite_*/ci.emission_*/ci.current_gates/ci.rerun_plan (Checks + Actions + rules reads) |
| .../vcs/operations/prerequisite/snapshot.rs:224 | `gh api graphql` (headRefOid, reviewDecision, branchProtectionRule.requiredStatusChecks{context app{databaseId slug}}) | Deadline::execute | gh_env | prerequisite snapshot |
| .../vcs/operations/failed_workflow.rs:257 | `gh run view <id>` | Deadline::execute | gh_env | failed workflow diagnosis |
| .../vcs/operations/read_reset.rs:171 | `gh api rate_limit` | Deadline::execute | gh_env | rate-limit reset read (unguarded fallback) |
| .../vcs/operations/process.rs:342-357 | `gh api rate_limit` (request built, executed by quota module) | `shared_exhausted_reset` -> `github_quota::shared_exhausted_reset` | gh_env | completion hold reset |
| .../vcs/operations/process.rs:246-264 | request template for `gh api rate_limit` probes and `gh auth token` pin | `bind_completion_core_hold` / `completion_core_capacity_restored` -> `github_quota::account` | gh_env | completion core-quota hold |
| .../vcs/operations/evidence.rs:161 | `gh repo view --json url` (repository URL) | execute_with_transient_retry | gh_env | evidence ref push |

### orbit-engine (L2: sweeps, `executor/automation/github_host.rs`)

| file:line | what runs | helper | token path | feature |
|---|---|---|---|---|
| crates/orbit-engine/src/executor/automation/github_host.rs:106-146 | `gh auth status` | `auth_status` -> `run_gh_process` (:64) -> `run_gh_request` [Background] (auth not quota-counted, `request.rs:68`) | gh_env | sweep capability probe |
| crates/orbit-engine/src/executor/automation/ci/query.rs:174 | `gh pr list --state --limit --json` | `run_gh` (github_host.rs:93) | gh_env | collect_ci_evidence (CI failure sweep) |
| .../ci/query.rs:203 | `gh pr list --head <b> --state open|closed` | run_gh | gh_env | CI sweep |
| .../ci/query.rs:223 | `gh api repos/{repo}/actions/runs/{run}/jobs` (labels) | run_gh | gh_env | CI sweep |
| .../ci/query.rs:256 | `gh repo view` | run_gh | gh_env | CI sweep |
| .../ci/query.rs:286 | `gh run list --limit N --json ...` | run_gh | gh_env | CI sweep |
| .../ci/query.rs:296 | `gh run view <id> --json ...` | run_gh | gh_env | CI sweep |
| .../ci/query.rs:325 (guard :334 `clear_gh_environment`) | `gh run view --log-failed` + `gh api .../actions/jobs/{id}/logs`, `.../actions/runs/{id}` | `read_run_log_guarded` + `admit_gh_request_within_budget` [Background] | gh_env | CI sweep log evidence |
| .../ci/query.rs:362 | `gh api repos/{repo}/check-runs/{job}/annotations` | run_gh | gh_env | CI sweep (Checks read) |
| crates/orbit-engine/src/executor/automation/dependabot/query.rs:28 | `gh auth status` | auth_status | gh_env | dependabot sweep |
| .../dependabot/query.rs:39 | `gh repo view` | run_gh | gh_env | dependabot sweep |
| .../dependabot/query.rs:56,69,82 (spawn :145) | `gh api repos/{repo}/dependabot/alerts`, `/code-scanning/alerts`, `/secret-scanning/alerts` | `run_gh_process` | gh_env; 403/404 classified at :163-176 | dependabot/code/secret scanning sweep |
| .../dependabot/query.rs:96 | `gh api repos/{repo}/secret-scanning/alerts/{n}/locations` | run_gh | gh_env | secret scanning |
| .../dependabot/query.rs:121 | `gh pr list` (dependabot PRs) | run_gh | gh_env | dependabot sweep |

### orbit-engine git network ops (all via `git_request`, `crates/orbit-engine/src/executor/automation/vcs/git/command.rs:327`)

`git_request` = `ClearAndSet(git_environment)`: baseline (HOME, LANG, LC_ALL, LOGNAME, PATH, SHELL, TERM, TMPDIR, TZ, USER) + SSH_AUTH_SOCK, LC_ALL=C, GIT_OPTIONAL_LOCKS=0 (:290-298); args prefixed `-c core.hooksPath=/dev/null -c core.fsmonitor=false -c gc.auto=0 -c diff.ignoreSubmodules=all`, `commit`/`push` get `--no-verify` (:300-323). **No GH_TOKEN / GH_CONFIG_DIR / XDG_CONFIG_HOME / GIT_ASKPASS / GIT_TERMINAL_PROMPT**; stdin is null. Credentials therefore come only from the operator's global git config (`~/.gitconfig` credential.helper, readable because HOME is passed) or ssh-agent.

| file:line | git op | helper | token path | feature |
|---|---|---|---|---|
| crates/orbit-engine/src/executor/automation/vcs/operations/push_retry.rs:221-260 (spawn via `execute_push_with_transient_retry` :548 -> run_vcs_process :570) | `git push [--force-with-lease=...] -- origin <src>` | build_vcs_request("git") -> git_request | credential.helper / ssh | push step |
| .../vcs/operations/push_retry.rs:290 | `git push origin <sha>:refs/orbit/candidates/...` | same | same | push.candidate_ref |
| .../vcs/operations/push_retry.rs:383, :405 | `git ls-remote` (remote confirmation) | same | same | push retry |
| .../vcs/operations/evidence.rs:54, :112, :141 | `git fetch`, `git push` evidence ref, `git ls-remote` | `execute` | same | push.evidence_ref |
| .../vcs/operations/emission.rs:299 | `git ls-remote` | Deadline::execute | same | ci emission proof |
| crates/orbit-engine/src/executor/automation/vcs/push.rs:603 / :817 | `git fetch <direct url> refs/heads/<b>`; `git push --quiet origin +sha:orbit-evidence/...` | `git_success` | same | push divergence / review repair preservation |
| .../vcs/review_gate.rs:492, :589 | `git push ... orbit-evidence`; `git fetch` | git_success | same | review gate |
| .../vcs/pr/merge.rs:335 | `git push origin --delete <head>` | `git_command_success` | same | legacy batch merge branch cleanup |
| .../vcs/git/remote_probe.rs:136 | `git ls-remote --heads <direct url>` | `remote_ref_output` -> git_request | same | pre-push probe |
| .../vcs/git/fetch.rs:192, :201, :208, :435 | `git fetch origin <spec>`, `git ls-remote --heads origin` | `git_run` | same | base sync (worktree setup, freshness) |
| .../vcs/git/command.rs:614 | `git ls-remote --get-url` (local resolution only) | git_request | n/a | insteadOf target check |
| .../vcs/checks/base_update.rs:128,138,150,158,291,320,329 | `git fetch origin ...`, `git ls-remote` | git_success / git_output | same | base update checks |
| .../vcs/interrupted_review.rs:306; candidate_resume/apply.rs:358; candidate_resume/source_repair.rs:73; claim/published.rs:34; pr/source_identity.rs:175; pr/infrastructure.rs:94; pr/head_lag.rs:200; freshness/divergence.rs:104; worktree/rescue.rs:287 | `git fetch` / `git ls-remote origin` | engine git helpers | same | resume/claim/landing/rescue |
| crates/orbit-engine/src/executor/automation/ci/query.rs:376, :407 | `git ls-remote --heads origin`, `git fetch --no-tags --quiet origin <shas>` | git_output / git_success | same | CI sweep ref proof |
| crates/orbit-engine/src/activity_job/cli_runner/inspection/checkout.rs:180 | `git fetch` from the local common dir (file protocol) - **not network** | orbit-common git | n/a | inspection checkout |

### orbit-runtime (L3 forge, `crates/orbit-runtime/src/host/forge/`) - all `gh_exec_request`: baseline **Inherit**; now a cleared template bound to `gh_env` at spawn (note below the table)

| file:line | what runs | helper | token path | feature |
|---|---|---|---|---|
| crates/orbit-runtime/src/host/forge/mod.rs:406 | `gh pr list --state all --head <b> --limit 1` | `task_forge_gh_request` (:737) -> `run_gh_request` [Delivery] | Inherit | lease PR |
| .../forge/mod.rs:446 | `gh pr list --state open --limit 500 --json number,headRefName,body,author` | task_forge_gh_request | Inherit | PR closure on terminal decision |
| .../forge/mod.rs:476 | `gh pr list --state merged --limit 100 ...` | task_forge_gh_request | Inherit | external merge settlement |
| .../forge/mod.rs:706 (`view_pull_request`) | `gh pr view <n> --json ...` | task_forge_gh_request | Inherit | lease/open/merged PR |
| .../forge/mod.rs:793 (`open_pull_request_document`) | `gh api graphql` pullRequest blockers (author, statusCheckRollup isRequired, branchProtectionRule) | task_forge_gh_request | Inherit | auto-fix blockers, handoff landing, required checks (Checks read) |
| .../forge/mod.rs:965 | `gh api repos/{owner}/{repo}/rules/branches/{base}?per_page=100` | task_forge_gh_request | Inherit | required-checks population |
| .../forge/mod.rs:589 | `gh repo view --json squashMergeAllowed,...` | task_forge_gh_request | Inherit | resident merge |
| .../forge/mod.rs:609-614 | `gh api repos/{owner}/{repo}/pulls/{n}/merge --method PUT -f sha=...` | `run_gh_request` direct | Inherit | resident/external merge landing (merge right) |
| crates/orbit-runtime/src/host/forge/gh.rs:353 (`GhTaskPrForge::authenticated_login`; request builder `task_prs.rs:324`) | `gh api user --jq .login` | task_forge_gh_request (`gh.rs:354`) -> `run_gh_request` | Inherit (baseline); bound `gh_env` at spawn | **identity**: `authenticated_login` |
| .../forge/mod.rs:679 | `gh pr close <n> --comment` | task_forge_gh_request | Inherit | PR closure |
| .../forge/rerun.rs:138-149 (`latest_workflows`, pages 1..=5) | `gh api repos/{owner}/{repo}/actions/runs?head_sha=<sha>&per_page=100[&page=N]` (paginated Actions REST lookup via `commit_workflow_runs_api_request`, `task_prs.rs:174-192`) | `task_forge_gh_request_as` with `FORGE_MUTATION_QUOTA_CALLER` -> `run_gh_request` [DeliveryMutation] | Inherit | blocked-task check rerun (latest run per workflow) |
| .../forge/rerun.rs:102-109 | `gh run rerun <id> --failed` | `task_forge_gh_request_as` with `FORGE_MUTATION_QUOTA_CALLER` -> `run_gh_request` [DeliveryMutation] | Inherit | blocked-task check rerun |
| .../forge/refresh.rs:280-283 | `gh api repos/{owner}/{repo}/pulls/{n}/update-branch --method PUT` | `run_gh_request` direct with `FORGE_QUOTA_CALLER` [Delivery] | Inherit | resident refresh |
| .../forge/review_delivery.rs:159-165, :174-180 (`read_delivery`; `query` :388-408) | `gh api graphql` review delivery (statusCheckRollup head+base); `gh api repos/{repo}/activity?ref=...` | `run_gh_request` [**Agent**] | Inherit | delivery attention (`app/run/task_port/delivery_attention/query.rs:190`) |
| .../forge/review_delivery.rs:316-362 (`read_base_branch_checks`) | `gh api graphql` base check rollup (`base_check_rollup_request`); `gh api repos/{owner}/{repo}/rules/branches/{base}?per_page=100` (`branch_protection_rules_request`) | `run_gh_request` via `query` with `FORGE_QUOTA_CALLER` [Delivery] | Inherit | base-branch checks read |
| .../forge/review_delivery.rs (`read_base_branch_history`) | `gh api graphql` check rollups of the base's newest commits (`base_check_history_request`); `gh api repos/{owner}/{repo}/rules/branches/{base}?per_page=100` (`branch_protection_rules_request`) | `run_gh_request` via `query` with `FORGE_QUOTA_CALLER` [Delivery] | Inherit | base-branch history read, only while the tip is not green |
| .../forge/refresh.rs:170-174, :191-205, :241-246 (runner :380-397) | `git ls-remote --heads -- origin <ref>`, `git fetch --no-tags --quiet -- origin +<ref>:<tracking>`, `git fetch --no-tags --quiet -- origin <ref>` | local `run_git` -> `orbit_common::fs::git::run_git_within` with `refresh_git_env(env, network)`; both fetches under `with_git_fetch_lock` (local `merge-base`/`merge-tree`/`rev-parse` via the same runner use `--end-of-options`) | allowlisted by `refresh_git_env`: baseline + `GH_ALLOWLIST` (incl. `GH_TOKEN`/`GITHUB_TOKEN`) + `SSH_AUTH_SOCK`/`GIT_SSH*`/`GIT_ASKPASS`; `GIT_TERMINAL_PROMPT=0` at spawn | resident PR refresh |

**Template and bound environment.** The `Inherit` column is the baseline at `397e90c18d`; it no longer describes the code. `gh_exec_request` (`crates/orbit-tools/src/gh_request.rs:21-35`) builds a request template whose environment is `ClearAndSet(Vec::new())` (`gh_request.rs:32`): cleared and empty, never the parent environment. At spawn, `run_gh_request` (`crates/orbit-tools/src/github_quota/admission.rs:352`) calls `bind_gh_environment_by_deadline` (`admission.rs:362`; `crates/orbit-tools/src/github_auth/mod.rs:115`), which replaces the template with the bound `gh_env` (`gh_environment_by_deadline`, `github_auth/mod.rs:85`): the baseline plus the `gh` allowlist outside App mode; in App mode the allowlist is dropped and `GH_HOST` and the installation's `GH_TOKEN` are set. An empty `ClearAndSet` template counts as unbound (`needs_gh_environment`, `github_auth/mod.rs:237-242`), so the forge calls in this table bind the same way whether they reach `run_gh_request` through `task_forge_gh_request` (`crates/orbit-runtime/src/host/forge/gh.rs:449-469`) or directly.

### orbit-tools (L4 `github.*` tools; registered `crates/orbit-tools/src/builtin/github/common/registration.rs:13-23`; brokered from sandboxes `crates/orbit-runtime/src/host/plugin/broker/mod.rs:41-47`)

| file:line | what runs | helper | token path | feature |
|---|---|---|---|---|
| crates/orbit-tools/src/builtin/github/auth.rs:17 (req :40) | `gh auth status` | **`orbit_exec::run_process` direct (bypasses run_gh_request)** | Inherit | `github.auth.status` tool; also called by Core attention `app/attention/provider/read.rs:541` |
| crates/orbit-tools/src/builtin/github/pr_list.rs:41 | `gh pr list ...` | gh_tool! -> run_gh_request [Agent or Background] | Inherit | `github.pr.list` |
| crates/orbit-tools/src/builtin/github/run/list.rs:132 | `gh run list ...` | gh_tool! -> run_gh_request | Inherit | `github.run.list` (attention provider/read.rs:592,673) |
| crates/orbit-tools/src/builtin/github/run/view.rs:30 | `gh run view <id> --json ...` | gh_tool! -> run_gh_request | Inherit | `github.run.view` |
| crates/orbit-tools/src/builtin/github/run/logs.rs:115; logs/selection.rs:285-296 (run log), :161-185 (job log / api); spawns logs/stream.rs:87, :262; logs/fallback.rs:240 | `gh run view --log*`, `gh api --method GET repos/{r}/actions/jobs/{id}/logs`, `.../actions/jobs/{id}`, `.../actions/runs/{id}` | `read_run_log_guarded` + `quota_admission` (common/request.rs:48) -> `admit_gh_request_within_budget`; spawn by `run_process_streaming_stdout` / `run_process_kill_at_once` | Inherit | `github.run.logs` |
| crates/orbit-tools/src/github_quota/request.rs:178-185 | **`gh auth token --hostname github.com`** | `authenticated_core_request` -> `run_process` | env of the guarded request (gh_env for L1) | quota record keying (pins token into probe env, :190-194) |
| crates/orbit-tools/src/github_quota/request.rs:203-265 | `gh api rate_limit` | `read_rate_limit` -> `run_process` | same env as guarded request | quota guard refresh (all lanes) |

Request builders only (no spawn) used by L2/L3/L5: `builtin/github/task_prs.rs` (:29 open PRs, :48 merged, :67 view, :83 branch PR, :107 blockers graphql, :137 merged PR checks graphql, :174 `commit_workflow_runs_api`, :199 review_delivery graphql, :231 base check rollup, :254 repo activity, :295 rules/branches, :311 classic protection, :324 `api user`, :334 close, :349 rerun), `landing.rs` (:11 repo view merge methods, :30 `pulls/{n}/merge`, :62 `update-branch`, :78 `repos/{r}/commits/{sha}/pulls`), `dependabot_alerts.rs` (:13-92), `repo.rs:7`, `run/jobs.rs:19`, `run/annotations.rs:23` (`check-runs/{job}/annotations`). All call `gh_exec_request` (baseline Inherit; the template is cleared and bound to `gh_env` at spawn, see the forge note). For L2 today the caller does not overwrite the environment with `gh_env`: `run_gh_process` (`crates/orbit-engine/src/executor/automation/github_host.rs:63-74`) installs the empty cleared template, `ClearAndSet(Vec::new())`, and sends it to `run_gh_request`, so the shared binder installs `gh_env` at spawn; `clear_gh_environment` (`github_host.rs:82-90`) likewise installs the empty template before admitting within budget.

Plugin source git (not GitHub-specific): `crates/orbit-tools/src/plugin/source.rs:214` `git clone --depth 1`, :259 `git fetch --depth 1 -- <url> <commit>`; runner :355-395 uses `allowlisted_child_env(env,&[],&[])` (baseline only) + `GIT_TERMINAL_PROMPT=0`, `GIT_PROTOCOL_FROM_USER=0`, `-c protocol.allow=never -c protocol.https.allow=always -c protocol.ssh.allow=always`. Token: none; only global credential.helper via HOME, no SSH_AUTH_SOCK. Feature: `orbit plugin install git+...`.

### orbit-core

| file:line | what runs | helper | token path | feature |
|---|---|---|---|---|
| crates/orbit-core/src/app/automation/source/observe.rs:18-22 | `gh api repos/{r}/commits/{sha}/pulls?per_page=100` | `Source::command` -> `capture` (command.rs:148) -> admission `admit_gh_request_by_deadline` (:276, request built by `gh_quota_request` :483) -> `Command::new("gh")` (:282) | **inherited process env** (no env_clear) | auto-task source observation |
| crates/orbit-core/src/app/automation/source/replay.rs:272-276 | same `commits/{sha}/pulls` | same | inherited | auto-task history replay |
| crates/orbit-core/src/app/automation/source/command.rs:438-446 | `gh pr view <ref> --json state,mergeCommit,url` | same | inherited | CI cover PR (auto-task) |
| crates/orbit-core/src/app/automation/source/revision.rs:189-199 | `git fetch --no-tags --no-recurse-submodules origin <spec>` | `Source::command_with` (Command::new, inherited env) + `GIT_TERMINAL_PROMPT=0` | inherited env + global helper | auto-task source fetch |
| crates/orbit-core/src/app/task/pilot/source/git.rs:123-135 | `git fetch ... origin +refs/heads/b:<private>` | `orbit_common::fs::git::run_git_within` | env.vars() minus GIT_DIR/GIT_CONFIG*; GIT_TERMINAL_PROMPT=0 | task pilot source |
| crates/orbit-core/src/app/task/pilot/source/admission.rs:44 | `git ls-remote --exit-code --heads origin` | run_git_within | same | pilot admission |
| crates/orbit-core/src/unit/admission/recovery_context.rs:271 | `git ls-remote` | run_git_within | same | admission recovery context |
| crates/orbit-core/src/app/run/resume/source_repair/observation.rs:355-370 (callers base_only_merge.rs:73,239; identity.rs:70) | `git ls-remote --exit-code origin`, `git fetch ... origin` | run_git_within(Env::capture()) | same | source repair resume |
| crates/orbit-core/src/app/task/final_recovery/verify.rs:165-180 | `git fetch --no-tags origin +refs/heads/b:...` | `orbit_common::fs::git::git_command` + `run_bounded_capped` | same | final recovery verify |
| crates/orbit-core/src/app/review/fulfilment/codeql.rs:185-200 | `git fetch` from local repo path (not network) | orbit-common git | n/a | CodeQL fulfilment |

### orbit-store

| file:line | git op | helper | token path | feature |
|---|---|---|---|---|
| crates/orbit-store/src/migrate/task/publish.rs:224 | `git fetch --force origin <branch>:<branch>` | `GitRunner` (`migrate/task/git.rs:95-180`) | inherited env (`env_clear().envs(process_env)`), **global/system git config disabled** (GIT_CONFIG_GLOBAL=/dev/null etc. :120-130), GIT_TERMINAL_PROMPT=0, GCM_INTERACTIVE=never, GIT_TRACE*/GIT_CURL_VERBOSE stripped; auth only via inherited GIT_ASKPASS or SSH (doc :11-14) | task publication |
| crates/orbit-store/src/migrate/task/publish.rs:422 | `git push` | same | same | task publication |
| crates/orbit-store/src/migrate/task/publish.rs:458 | `git ls-remote` | same | same | task publication |
| crates/orbit-store/src/migrate/task/inspect.rs:328, :342 | `git fetch`, `git clone` | same | same | publication inspection |
| crates/orbit-store/src/migrate/task/publish.rs:365-370 | GIT_AUTHOR_*/GIT_COMMITTER_* set for publication commits | GitRunner env | n/a | publication identity |

### orbit-cmd (direct HTTP)

| file:line | what runs | helper | token path | feature |
|---|---|---|---|---|
| crates/orbit-cmd/src/update/source/http.rs:44-95 | `GET https://api.github.com/repos/{repo}/releases/latest` and asset downloads via github.com | `reqwest::blocking::Client` (user agent only) | **none** (unauthenticated) | `orbit update` |

(Outside crates: `desktop/src/update/release.rs:144` unauthenticated `api.github.com/repos/.../releases`; `npm/scripts/install-binary.js:139-146` uses `GITHUB_TOKEN || GH_TOKEN` as `Bearer` only on API fallback.)

No other direct HTTP to GitHub exists in crates/: `api.github.com` appears only in the above plus string constants used to parse URLs (`vcs/operations/prerequisite/evidence.rs:244`, `ci/rerun.rs:164`, `builtin/github/logs/stream.rs:310`). No `uploads.github.com`, no `Authorization`/`Bearer` header construction, no `x-access-token` in Rust source.

## Identity and commit authorship today

- Forge author lookup (current): `GhTaskPrForge::authenticated_login`
  (`crates/orbit-runtime/src/host/forge/gh.rs:353-366`) still sends the unmodified
  `gh api user --jq .login` request (`crates/orbit-tools/src/builtin/github/task_prs.rs:324`)
  through `task_forge_gh_request` (`gh.rs:449-469`) into `run_gh_request`, so its request runs
  as the bound `gh_env` (see the forge note above).
- Doctor identity probes (independent, mode-specific): `orbit doctor`'s `github-auth` row
  (`crates/orbit-core/src/app/doctor/github_auth.rs:131-151, 193-203`) dispatches on mode. In
  personal mode `probe_github` independently calls the same `gh api user --jq .login` endpoint
  (`:199`) through its own `gh()` helper into `run_gh_request` (`:306-312`). In App mode
  `probe_app` makes no `gh api user` call; it reports the verified installation's bot login,
  `record.bot_login` from `github_auth::app::verify(env)` (`:138-151`).
- Planned forge App identity (not current code): the design records taking the acting identity
  from the provider — the login in `gh` mode, the bot login in App mode — as planned, because
  `gh api user` is refused for an installation token
  (`docs/design/github-app-auth/2_design.md:19, 262-277, 403-405`). The forge does not do this
  today; the lookup above is still the unmodified user endpoint, now bound.
- The forge lookup feeds `delivery_authors` (`crates/orbit-core/src/app/task/pr_closure.rs:417`, called at `:425`; the config key
  `pr.delivery_authors` overrides it), which drives pull-request closure, external-merge
  settlement and repair adoption.
- No code runs `gh pr review`. GitHub's `reviewDecision` is read and gates landing
  (`crates/orbit-engine/src/executor/automation/vcs/delivery/landing/wait_gate.rs:73`).
- Commit identity is `orbit[<model>] <<role>@orbit.invalid>` by default; the `commit.*_email` settings change the address and keep the `orbit[<model>]` name ([workflow identities](../../../config/12-delivery.md#identities))
  (`crates/orbit-engine/src/executor/automation/vcs/commit/author.rs`), set through
  `GIT_AUTHOR_*` and `GIT_COMMITTER_*`. There is no sign-off and no commit signing.

## Failure classification after slice 1

- [ORB-33862] added `Credential` and `Permission` to `PrivateVcsFailureClass`
  (`crates/orbit-common/src/error/kind/delivery.rs`).
- A text matcher in `vcs/operations/process.rs` labelled missing credentials. Slice 1 replaced
  it with the typed `credential` class. Rate limits are typed by `read_throttle` (`crates/orbit-tools/src/gh_request.rs:38`).
- The shared `classify_github_refusal` maps integration and personal-access-token permission
  refusals to `Permission` (`crates/orbit-tools/src/github_auth/refusal.rs`).
- The readers that need Checks read: the GraphQL status rollup and required-check queries
  (`vcs/operations/pr/status_rollup.rs`, `pr/queries.rs:401`, `builtin/github/task_prs.rs:107`,
  `:137`, `prerequisite/snapshot.rs:224`) and the REST check-run, check-suite, status and
  annotation reads (`check_annotations.rs:182`, `prerequisite/snapshot.rs:351`, `:365`,
  `prerequisite/evidence.rs:208`, `failed_workflow.rs:213`, `emission.rs:411`,
  `ci/query.rs:362`, `builtin/github/run/annotations.rs:23`).
- `orbit doctor` reports a `github-auth` row with permission probes when run by the operator
  (`crates/orbit-core/src/app/doctor/github_auth.rs`).

## Outside the crates

- **Workflows** under `.github/workflows/` use CI's built-in token; `release.yml` and
  `publish-mcp-registry.yml` also use their own repository secrets. Out of scope.
- **Scripts**: `scripts/ci/check-workflow-action-pins.sh`, `scripts/ci-await-jobs.py`,
  `scripts/ci-change-scope.sh` and `scripts/release/release-check.sh` call GitHub with the runner's or
  the developer's own token. Out of scope.
- **npm installer**: `npm/scripts/install-binary.js:139` sends `GITHUB_TOKEN` or `GH_TOKEN` as a
  bearer only on its API fallback. Out of scope.
- **Shipped skills** tell an operator or agent to run `gh` by hand: the `orbit-orchestrate`
  references on stalled pull requests, rescued tasks, hosted checks and CI log evidence, and the
  `orbit-setup` references on execution, pull requests, plugin backends, providers, publication
  and workspace tuning. They are updated with slice 4.
  `orbit-setup/references/publication-bind.md` documents a `GIT_ASKPASS` bridge that runs
  `gh auth token`; in `app` mode the provider replaces it.
- **Docs that name the token variables**: `docs/config/01-environment.md`,
  `docs/config/08-providers.md`, `docs/config/10-execution.md`,
  `docs/runbooks/RB-08-executor-onboarding.md`, `RB-15-release.md`, `RB-19-task-publication.md`,
  and the website's config reference and two how-to pages.

## Not determined

- Whether engine `git` push and fetch work today for a host that authenticates only through
  `GH_TOKEN` with `gh auth setup-git`: the engine `git` environment omits the token and
  `GH_CONFIG_DIR`. Inferred from code, not run.
- Which process environment the host broker has when it runs a `github.*` tool.
- Nine engine `git` sites were confirmed by searching for the literal argument and the module's
  import of the engine git helpers, not by reading each call: `interrupted_review.rs:306`,
  `candidate_resume/apply.rs:358`, `candidate_resume/source_repair.rs:73`,
  `claim/published.rs:34`, `pr/source_identity.rs:175`, `pr/infrastructure.rs:94`,
  `pr/head_lag.rs:200`, `freshness/divergence.rs:104`, `worktree/rescue.rs:287`.

## Task References

- [ORB-33794] — design configurable GitHub auth: gh (default) or a GitHub App.
- [ORB-33862] — build the cleared environment, refusal classes and doctor probes.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
