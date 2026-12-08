---
type: design
summary: "Reference: every place Orbit runs gh, calls the GitHub API, reads a GitHub token variable or runs a network git command, with the route each takes today and under the design"
last_validated: 2026-12-07
---

# Reference: GitHub call sites

Every production site where Orbit runs `gh`, calls GitHub over HTTP, reads `GH_TOKEN` or
`GITHUB_TOKEN`, or runs a network `git` command, read at `397e90c18d` (agent-main, 2026-12-07).
Test fixtures are excluded. The inventory combines tracked-source searches for executable and
argument forms, API hosts and credential names with reads of the request builders and spawns.
The routes describe source behavior at this revision.

## Lanes and routes

| Lane | Built by | Environment today | Route under the design |
|---|---|---|---|
| L1 engine delivery (`vcs/operations/*`) | `build_vcs_request`, `crates/orbit-engine/src/executor/automation/vcs/operations/process.rs:212` | cleared to `gh_environment` | `GH_TOKEN` from the provider |
| L2 engine sweeps (CI failure, security) | `github_host::run_gh_process`, `crates/orbit-engine/src/executor/automation/github_host.rs:64` | cleared to `gh_environment` | `GH_TOKEN` from the provider |
| L3 host forge (`GhTaskPrForge`) | `gh_exec_request`, `crates/orbit-tools/src/gh_request.rs:18` | inherits the whole parent environment | cleared; `GH_TOKEN` from the provider |
| L4 `github.*` tools, brokered to the host | `gh_exec_request` | inherits | cleared; `GH_TOKEN` from the provider |
| L5 auto-task sources | `Command::new`, `crates/orbit-core/src/app/automation/source/command.rs:282` | inherits, no `env_clear` | moves to `gh_exec_request`; `GH_TOKEN` from the provider |
| Quota probes | `crates/orbit-tools/src/github_quota/request.rs:178-265` | the guarded request's environment; pins `gh auth token` | keyed by installation id in `github_app` mode; no `gh auth token`; the rate-limit read uses a lease |
| G1 engine `git` | `git_request`, `crates/orbit-engine/src/executor/automation/vcs/git/command.rs:327` | baseline plus `SSH_AUTH_SOCK`; no GitHub variable | git credential configuration from the provider |
| G2 `orbit-common` `git` | `git_command`, `crates/orbit-common/src/fs/git.rs:486` | inherits minus `GIT_DIR` and `GIT_CONFIG*`; no `push` | git credential configuration from the provider |
| G3 forge refresh `git` | `crates/orbit-runtime/src/host/forge/refresh.rs:296` | inherits | git credential configuration from the provider |
| G4 task publication `git` | `GitRunner`, `crates/orbit-store/src/migrate/task/git.rs:95` | inherits; global and system config nulled; `GIT_ASKPASS` or SSH only | git credential configuration from the provider, passed in by the caller |
| G5 auto-task source `git` | `crates/orbit-core/src/app/automation/source/revision.rs:189` | inherits | git credential configuration from the provider |
| G6 plugin source `git` | `crates/orbit-tools/src/plugin/source.rs:355` | baseline only | unchanged: never given the App's token |
| Managed direct HTTP | App identity, JWT mint and endpoint-specific HTTP calls | No equivalent authenticated client in workspace operations | Broker JWT for App endpoints, installation bearer for managed REST |
| Update HTTP | `crates/orbit-cmd/src/update/source.rs:69`, `desktop/src/update/release.rs:144` | Anonymous releases and asset downloads | Anonymous, outside installation scope |

The quota chokepoint is `orbit_tools::github_quota::run_gh_request`
(`crates/orbit-tools/src/github_quota/admission.rs:254`). It admits a request and runs it; it
does not build the environment. Spawns that admit first and then spawn themselves:
`run_vcs_process_within` (`vcs/operations/process.rs:293`), the run-log readers
(`crates/orbit-tools/src/builtin/github/logs/stream.rs:87`, `:262`, `logs/fallback.rs:240`) and
L5. `github.auth.status` (`crates/orbit-tools/src/builtin/github/auth.rs:17`) spawns with no
admission.

## Call sites

Each table inherits its lane's proposed route above. In the tables, `gh_env` is the cleared `gh_environment` and `Inherit` is the whole parent
environment. A quota class is in brackets. Paths starting `...` continue the directory of the row
above.

### orbit-engine (L1: private VCS operations, `vcs::operations::run`, entered via `HostEnvironment::run_private_vcs_operation`, Core impl `crates/orbit-core/src/adapter/engine_host/runtime_host/host/private_vcs.rs:10`)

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
| .../vcs/operations/pr/edit_body.rs:22 | `gh pr edit <n> --body` | execute | gh_env | PR body refresh |
| .../vcs/operations/pr/labels.rs:47 | `gh label create <label>` | execute_with_transient_retry | gh_env | task-derived labels |
| .../vcs/operations/pr/labels.rs:85 | `gh pr edit <n> --add-label ...` | execute_with_transient_retry | gh_env | task-derived labels |
| .../vcs/operations/pr/ready.rs:22 | `gh pr ready <n>` | execute | gh_env | draft recovery |
| .../vcs/operations/pr/mutations.rs:32 | `gh pr close <n> --comment` (pr.close) | execute | gh_env | superseded PR close |
| .../vcs/operations/pr/mutations.rs:68 | `gh api repos/{owner}/{repo}/pulls/{n}/update-branch --method PUT -f expected_head_sha=` (pr.update_branch) | execute | gh_env | base refresh |
| .../vcs/operations/pr/merge.rs:94 | `gh pr merge <sel> --squash|--rebase|--merge [--subject --body] [--auto]` | execute | gh_env | pr.merge (non-reviewed path) |
| .../vcs/operations/pr/merge.rs:166 | `gh api repos/{owner}/{repo}/pulls/{n}/merge --method PUT -f sha= -f merge_method= ...` | `run_vcs_process` | gh_env | pr.merge reviewed (completion landing; audited in Core `audited_private_vcs_merge`) |
| .../vcs/operations/pr/retrigger.rs:32 | `gh pr view <n> --json state,isDraft,headRefOid` | execute_with_transient_retry | gh_env | pr.retrigger_checks |
| .../vcs/operations/pr/retrigger.rs:71 | `gh api repos/{owner}/{repo}/actions/runs?head_sha=..&per_page=1` | execute_with_transient_retry | gh_env | pr.retrigger_checks |
| .../vcs/operations/pr/retrigger.rs:133 / :143 | `gh pr close <n>` then `gh pr reopen <n>` | execute | gh_env | pr.retrigger_checks |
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
| .../vcs/remote_probe.rs:128 | `git ls-remote --heads <direct url>` | `remote_ref_output` -> git_request | same | pre-push probe |
| .../vcs/git/fetch.rs:192, :201, :208, :435 | `git fetch origin <spec>`, `git ls-remote --heads origin` | `git_run` | same | base sync (worktree setup, freshness) |
| .../vcs/git/command.rs:614 | `git ls-remote --get-url` (local resolution only) | git_request | n/a | insteadOf target check |
| .../vcs/checks/base_update.rs:128,138,150,158,291,320,329 | `git fetch origin ...`, `git ls-remote` | git_success / git_output | same | base update checks |
| .../vcs/interrupted_review.rs:306; candidate_resume/apply.rs:358; candidate_resume/source_repair.rs:73; claim/published.rs:34; pr/source_identity.rs:175; pr/infrastructure.rs:94; pr/head_lag.rs:200; freshness/divergence.rs:104; worktree/rescue.rs:287 | `git fetch` / `git ls-remote origin` | engine git helpers | same | resume/claim/landing/rescue |
| crates/orbit-engine/src/executor/automation/ci/query.rs:376, :407 | `git ls-remote --heads origin`, `git fetch --no-tags --quiet origin <shas>` | git_output / git_success | same | CI sweep ref proof |
| crates/orbit-engine/src/activity_job/cli_runner/inspection/checkout.rs:180 | `git fetch` from the local common dir (file protocol) - **not network** | orbit-common git | n/a | inspection checkout |

### orbit-runtime (L3 forge, `crates/orbit-runtime/src/host/forge/`) - all `gh_exec_request` => **Inherit**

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
| .../forge/mod.rs:658 | `gh api user --jq .login` | task_forge_gh_request | Inherit | **identity**: `authenticated_login` |
| .../forge/mod.rs:679 | `gh pr close <n> --comment` | task_forge_gh_request | Inherit | PR closure |
| .../forge/rerun.rs:46-49 | `gh run list --commit <sha> --limit 100 --json ...` | task_forge_gh_request | Inherit | blocked-task check rerun |
| .../forge/rerun.rs:113-115 | `gh run rerun <id> --failed` | task_forge_gh_request | Inherit | blocked-task check rerun |
| .../forge/refresh.rs:252-255 | `gh api repos/{owner}/{repo}/pulls/{n}/update-branch --method PUT` | `run_gh_request` direct | Inherit | resident refresh |
| .../forge/review_delivery.rs:145, :182 (spawn :291) | `gh api graphql` review delivery (statusCheckRollup head+base); `gh api repos/{repo}/activity?ref=...` | `run_gh_request` [**Agent**] | Inherit | delivery attention (`app/run/delivery_attention/query.rs:190`) |
| .../forge/refresh.rs:158, :180, :216 (runner :296) | `git ls-remote --heads origin`, `git fetch origin base`, `git fetch origin head` | local `run_git` = `ExecRequest{program:"git", environment_mode: Inherit}` + `run_process` | Inherit (full env incl. GH_TOKEN for helpers; no GIT_TERMINAL_PROMPT) | resident PR refresh |

### orbit-tools (L4 `github.*` tools; registered `crates/orbit-tools/src/builtin/github/common.rs:145-151`; brokered from sandboxes `crates/orbit-runtime/src/host/plugin/broker/mod.rs:41-47`)

| file:line | what runs | helper | token path | feature |
|---|---|---|---|---|
| crates/orbit-tools/src/builtin/github/auth.rs:17 (req :40) | `gh auth status` | **`orbit_exec::run_process` direct (bypasses run_gh_request)** | Inherit | `github.auth.status` tool; also called by Core attention `app/attention/provider_source.rs:111` |
| crates/orbit-tools/src/builtin/github/pr_list.rs:41 | `gh pr list ...` | gh_tool! -> run_gh_request [Agent or Background] | Inherit | `github.pr.list` |
| crates/orbit-tools/src/builtin/github/run/list.rs:132 | `gh run list ...` | gh_tool! -> run_gh_request | Inherit | `github.run.list` (attention provider_source.rs:123,141) |
| crates/orbit-tools/src/builtin/github/run/view.rs:30 | `gh run view <id> --json ...` | gh_tool! -> run_gh_request | Inherit | `github.run.view` |
| crates/orbit-tools/src/builtin/github/run/logs.rs:115; logs/selection.rs:285-296 (run log), :161-185 (job log / api); spawns logs/stream.rs:87, :262; logs/fallback.rs:240 | `gh run view --log*`, `gh api --method GET repos/{r}/actions/jobs/{id}/logs`, `.../actions/jobs/{id}`, `.../actions/runs/{id}` | `read_run_log_guarded` + `quota_admission` (common.rs:45) -> `admit_gh_request_within_budget`; spawn by `run_process_streaming_stdout` / `run_process_kill_at_once` | Inherit | `github.run.logs` |
| crates/orbit-tools/src/github_quota/request.rs:178-185 | **`gh auth token --hostname github.com`** | `authenticated_core_request` -> `run_process` | env of the guarded request (gh_env for L1) | quota record keying (pins token into probe env, :190-194) |
| crates/orbit-tools/src/github_quota/request.rs:203-265 | `gh api rate_limit` | `read_rate_limit` -> `run_process` | same env as guarded request | quota guard refresh (all lanes) |

Request builders only (no spawn) used by L2/L3/L5: `builtin/github/task_prs.rs` (:32 open PRs, :51 merged, :70 view, :86 branch PR, :110 blockers graphql, :138 review_delivery graphql, :168 repo activity, :196 rules/branches, :218 `api user`, :228 close, :244 run list, :262 rerun), `landing.rs` (:11 repo view merge methods, :30 `pulls/{n}/merge`, :62 `update-branch`, :78 `repos/{r}/commits/{sha}/pulls`), `dependabot_alerts.rs` (:13-92), `repo.rs:7`, `run/jobs.rs:19`, `run/annotations.rs:23` (`check-runs/{job}/annotations`). All call `gh_exec_request` (Inherit) and the L2 caller overwrites env with gh_env.

Plugin source git (not GitHub-specific): `crates/orbit-tools/src/plugin/source.rs:214` `git clone --depth 1`, :259 `git fetch --depth 1 -- <url> <commit>`; runner :355-395 uses `allowlisted_child_env(env,&[],&[])` (baseline only) + `GIT_TERMINAL_PROMPT=0`, `GIT_PROTOCOL_FROM_USER=0`, `-c protocol.allow=never -c protocol.https.allow=always -c protocol.ssh.allow=always`. Token: none; only global credential.helper via HOME, no SSH_AUTH_SOCK. Feature: `orbit plugin install git+...`.

### orbit-core

| file:line | what runs | helper | token path | feature |
|---|---|---|---|---|
| crates/orbit-core/src/app/automation/source/observe.rs:18-22 | `gh api repos/{r}/commits/{sha}/pulls?per_page=100` | `Source::command` -> `capture` (command.rs:148) -> admission `admit_gh_request` (:199, request built by `gh_quota_request` :483) -> `Command::new("gh")` (:282) | **inherited process env** (no env_clear) | auto-task source observation |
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

### Token names and indirect inputs

| Site | Reads or forwards | Proposed route |
|---|---|---|
| `crates/orbit-engine/src/executor/automation/vcs/git/command.rs:34,284` | Allowlisted GitHub token and config names for L1/L2. `github_host.rs` and `ci/mod.rs` use/re-export it. | All managed `gh` lanes use the provider. |
| `crates/orbit-tools/src/github_quota/request.rs:92-198` | Reads GH/GITHUB and enterprise variants for the fingerprint, supplies the host token to probes. `account.rs`, `guard.rs`, `consumer.rs`, and `admission.rs` consume the account/request. | Stable App installation key. Provider leases for actual probes. |
| `crates/orbit-agent/src/providers/copilot/copilot_runtime.rs:21`, `crates/orbit-tools/src/plugin/build/env.rs:26` | Filter token names out of Copilot and plugin build environments. | Deny App credentials. |
| `crates/orbit-common/src/env_vars.rs:109`, `crates/orbit-config/assets/default-config.toml` | Token-name constants and an environment allowlist example. | No credential read by these declarations. |
| `crates/orbit-engine/src/executor/automation/vcs/operations/workflow_read.rs:59,136`, `workflow_dependency.rs:397` | Inspect workflow syntax and credential expressions as data. | Recognize the Actions token; never run the parsed fragment with the Orbit App's credential. |
| `crates/orbit-core/src/app/attention/source/stalled_review.rs:81`, `crates/orbit-cli/src/command/init/agent_detect.rs` | Suggest `gh pr view` to a human or print GitHub CLI setup guidance. | Keep manual credentials separate. Route managed diagnostics through the forge and `github.*` tools. |

### Orbit release and installer HTTP

| file:line | what runs | helper | token path | feature |
|---|---|---|---|---|
| crates/orbit-cmd/src/update/source.rs:69-120 | `GET https://api.github.com/repos/{repo}/releases/latest` and asset downloads via github.com | `reqwest::blocking::Client` (user agent only) | **none** (unauthenticated) | `orbit update` |
| desktop/src/update/release.rs:144,217,257 | Public release list and asset downloads | reqwest | None | Desktop update |
| npm/scripts/install-binary.js:83,139,405 | Public release download; API fallback for release assets | Node HTTPS | Caller-provided `GITHUB_TOKEN` then `GH_TOKEN` on fallback, stripped on cross-origin redirect | npm installation |

No other direct HTTP to GitHub exists in crates/: `api.github.com` appears only in the above plus string constants used to parse URLs (`vcs/operations/prerequisite/evidence.rs:244`, `ci/rerun.rs:164`, `builtin/github/logs/stream.rs:310`). No `uploads.github.com`, no `Authorization`/`Bearer` header construction, no `x-access-token` in Rust source.

## Identity and commit authorship today

- The host forge identity lookup is `gh api user --jq .login`
  (`crates/orbit-tools/src/builtin/github/task_prs.rs:218`), run by
  `GhTaskPrForge::authenticated_login` (`crates/orbit-runtime/src/host/forge/mod.rs:657`).
- It feeds `delivery_authors` (`crates/orbit-core/src/app/task/pr_closure.rs:409`; the config key
  `pr.delivery_authors` overrides it), which drives pull-request closure, external-merge
  settlement and repair adoption.
- No code runs `gh pr review`. GitHub's `reviewDecision` is read and gates landing
  (`crates/orbit-engine/src/executor/automation/vcs/landing/wait_gate.rs:73`).
- Managed implementation identity uses: `orbit[<model>] <<role>@orbit.invalid>`
  (`crates/orbit-engine/src/executor/automation/vcs/commit/author.rs`), set through
  `GIT_AUTHOR_*` and `GIT_COMMITTER_*`. There is no sign-off and no commit signing.

## Failure classification today

- `PrivateVcsFailureClass` (`crates/orbit-common/src/error/kinds.rs:538`) has transient and
  other variants only. No auth, permission or not-found class exists.
- `credentials_unavailable` (`vcs/operations/process.rs:365`) labels missing credentials by
  matching text. Rate limits are typed by `read_throttle` (`crates/orbit-tools/src/gh_request.rs:38`).
- "Resource not accessible by integration" is mapped to no class. Ad hoc text mappers exist in
  `vcs/operations/ci/rerun.rs:573`, `dependabot/query.rs:163` and
  `crates/orbit-runtime/src/host/forge/mod.rs:719`.
- The readers that need Checks read: the GraphQL status rollup and required-check queries
  (`vcs/operations/pr/status_rollup.rs`, `pr/queries.rs:401`, `builtin/github/task_prs.rs:110`,
  `:138`, `prerequisite/snapshot.rs:224`) and the REST check-run, check-suite, status and
  annotation reads (`check_annotations.rs:182`, `prerequisite/snapshot.rs:351`, `:365`,
  `prerequisite/evidence.rs:208`, `failed_workflow.rs:213`, `emission.rs:411`,
  `ci/query.rs:362`, `builtin/github/run/annotations.rs:23`).
- `orbit doctor` has no GitHub auth check. Its one adjacent row, `forge-remote`
  (`crates/orbit-core/src/app/doctor/workspace.rs:84`), checks only that a remote names a host.

## Scripts, CI and shipped skills

| Site | GitHub access | Proposed route |
|---|---|---|
| `scripts/check-workflow-action-pins.sh:22` | curl REST for tag/commit pin checks, optional `GITHUB_TOKEN` | CI token via standard input, anonymous if absent. |
| `scripts/ci-await-jobs.py:123`, `scripts/ci-change-scope.sh:53` | `gh api` for polling jobs and reading PR/changed paths | CI's own token from the runner. |
| `scripts/ci-p90.py:88,115,121`, `scripts/release-check.sh:169` | `gh run list/view`, `gh release list` | The invoking user's GitHub CLI credentials, or the runner token in CI. |
| `scripts/compiler-cache.sh`, `scripts/bench-compiler-cache.sh`, `scripts/build-bundled-bwrap.sh` | Public GitHub release assets | Anonymous HTTPS. The compiler-cache API URL is a comment. |
| `.github/workflows/{ci,desktop,website-check}.yml` | `gh api` reads PR state; `ci.yml` also calls CI helpers | `github.token` in runner environment. |
| `.github/workflows/{ci-cache-seed,ci-macos,codeql}.yml` | Runner credentials for CI helpers | `github.token`; no Orbit lease. `coverage.yml` and `msrv.yml` also refer to Actions token settings. |
| `.github/workflows/release.yml:187,596` | `gh release view/download/upload`, release action and package publishing | GitHub Actions and release-specific secrets. |
| `.github/workflows/publish-mcp-registry.yml:30,170` | Direct bearer HTTP for repository publication and organization membership | GitHub Actions token and registry-specific PAT. |
| `crates/orbit-core/assets/{activities/collect_ci_evidence,jobs/ci_failure_sweep_pipeline}.yaml` | Describe/invoke the CI sweep | L2 and G1 through the typed activity, no separate shell spawn. |

For skill commands, `plugin/skills/` and `crates/orbit-core/assets/skills/` are the published
and bundled copies. Direct examples execute with the shell user's credentials. When the task
is already managed by Orbit, update the examples to prefer the authorized brokered tools.
The skills never receive an App lease.

| Skill reference under `references/` | GitHub command or setting |
|---|---|
| `orbit-orchestrate/loop-stalled-prs.md`, `recovery-settle-rescued-task.md` | Human PR inspection, reconciliation or merge lookup via `gh pr` and `gh api` |
| `orbit-orchestrate/run-debugging-hosted-checks.md`, `workflows-ci-log-evidence.md` | `gh run` diagnostics or Orbit GitHub run tools (L4) |
| `orbit-setup/configuration-execution.md`, `configuration-pull-requests.md`, `workspace-tuning-policy.md` | `GH_TOKEN` forwarding and GitHub CLI examples |
| `orbit-setup/plugins-backends.md`, `providers.md` | Manual release lookup and provider-specific GitHub setup |
| `orbit-setup/publication-bind.md` | Manual `GIT_ASKPASS` bridge calls `gh auth token`. Managed App-mode publication uses G4 instead. |
| `orbit/task-authoring-create.md` | Operator `gh auth login/status` instructions |

At implementation, re-run the footprint search from the new base and add a request-builder
coverage check. The staging pilot validates the actual host's current credential helper and
remotes, GitHub's API compatibility with an installation token, and the scopes and identity
used by the new lanes.

## Task References

- ORB-33794 — design configurable GitHub auth: gh (default) or a GitHub App.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
