//! Hermetic forge and interrupted-completion fixture builders for PR-close
//! skip settlement scenarios.

use orbit_core::adapter::command::ToolEntryPoint;
use orbit_core::app::task::{
    self, ExternalMergeSettlement, MERGE_SETTLEMENT_REFUSED_EVENT, MergeSettlementRefusal,
};
use orbit_core::runtime::task_pr_forge::GhTaskPrForge;
use orbit_store::contract::TaskArtifactUpdateParams;
use orbit_types::task::{ArtifactWriter, ExternalRef, TaskArtifact};
use orbit_types::tool::{McpCapability, ToolSessionContext};
use orbit_types::workflow::automation::SourceRevision;
use orbit_types::workflow::{
    REVIEW_CONTRACT_VERSION, REVIEW_GATE_ARTIFACT, ReviewAttempt, ReviewAttemptState, ReviewBudget,
    ReviewCertificate, ReviewConsumption, ReviewEvidenceKind, ReviewEvidenceRequirement,
    ReviewLedger, ReviewVerdict, ReviewerIdentity,
};
use std::os::unix::fs::PermissionsExt;

use super::completion_wait::reserve_for_completion;
use super::*;

pub(super) const SCRIBE_1337_PR: u64 = 1337;

pub(super) const SCRIBE_1337_MERGE: &str = "1111111111111111111111111111111111111337";

pub(super) const SCRIBE_1337_MERGED_AT: &str = "2026-12-18T06:37:14Z";

pub(super) const SCRIBE_1337_PRE_RUN: u64 = 50241400001;

pub(super) const SCRIBE_1337_CLOSE_RUN: u64 = 50241445746;

pub(super) const SCRIBE_1343_PR: u64 = 1343;

pub(super) const SCRIBE_1343_MERGE: &str = "2222222222222222222222222222222222221343";

pub(super) const SCRIBE_1343_MERGED_AT: &str = "2026-12-18T07:12:15Z";

pub(super) const SCRIBE_1343_PRE_RUN: u64 = 50246100001;

pub(super) const SCRIBE_1343_CLOSE_RUN: u64 = 50246148264;

pub(super) const SCRIBE_1343_EVIDENCE_RUN: u64 = 50246128738;

pub(super) const ACTIONS_APP_ID: u64 = 15368;

pub(super) const CI_WORKFLOW_ID: u64 = 101;

pub(super) const TEST_EVIDENCE_WORKFLOW_ID: u64 = 202;

pub(super) struct HermeticForgeFiles {
    pub(super) merged_prs: PathBuf,
    pub(super) pr_view: PathBuf,
    pub(super) graphql: PathBuf,
    pub(super) rules: PathBuf,
    pub(super) rules_fail: PathBuf,
    pub(super) actions_runs: PathBuf,
}

impl HermeticForgeFiles {
    pub(super) fn write_all(&self, merged: &Value, graphql: &Value, rules: &Value, runs: &Value) {
        std::fs::write(&self.merged_prs, json!([merged]).to_string()).unwrap();
        std::fs::write(&self.pr_view, merged.to_string()).unwrap();
        std::fs::write(&self.graphql, graphql.to_string()).unwrap();
        std::fs::write(&self.rules, rules.to_string()).unwrap();
        let _ = std::fs::remove_file(&self.rules_fail);
        std::fs::write(&self.actions_runs, runs.to_string()).unwrap();
    }
}

pub(super) struct RollupRunSpec<'a> {
    pub(super) id: u64,
    pub(super) name: &'a str,
    pub(super) status: &'a str,
    pub(super) conclusion: &'a str,
    pub(super) started_at: &'a str,
    pub(super) completed_at: &'a str,
    pub(super) suite_id: u64,
    pub(super) app_id: u64,
    pub(super) workflow_run_id: u64,
    pub(super) workflow_id: u64,
}

pub(super) struct WorkflowRunSpec<'a> {
    pub(super) id: u64,
    pub(super) workflow_id: u64,
    pub(super) check_suite_id: u64,
    pub(super) event: &'a str,
    pub(super) run_attempt: u64,
    pub(super) status: &'a str,
    pub(super) conclusion: &'a str,
    pub(super) created_at: &'a str,
    pub(super) updated_at: &'a str,
}

pub(super) struct InterruptedFixture {
    pub(super) f: Fixture,
    pub(super) runtime: Run,
    pub(super) forge_impl: Arc<dyn TaskPrForge>,
    pub(super) reservation: String,
    pub(super) forge: HermeticForgeFiles,
    pub(super) pr_number: u64,
    pub(super) pr_url: String,
    pub(super) head_sha: String,
    pub(super) merge_commit: String,
    pub(super) merged_at: String,
}

impl InterruptedFixture {
    /// A reviewed PR whose merged head is a refreshed successor of the
    /// published head. The successor is a real commit in the hermetic repo, so
    /// the review certificate and check seeds name an object the landing
    /// checkout holds.
    pub(super) fn setup(pr_number: u64, merge_commit: &str, merged_at: &str) -> Self {
        Self::setup_inner(pr_number, true, merge_commit, merged_at)
    }

    pub(super) fn setup_unreviewed(pr_number: u64, merge_commit: &str, merged_at: &str) -> Self {
        Self::setup_inner(pr_number, false, merge_commit, merged_at)
    }

    fn setup_inner(pr_number: u64, reviewed: bool, merge_commit: &str, merged_at: &str) -> Self {
        let (mut f, _) = completion::fixture_with_auto_fix(false);
        let pr_str = pr_number.to_string();
        let pr_url = format!("https://github.com/owner/repository/pull/{pr_number}");
        let head_sha = if reviewed {
            refreshed_successor(&f)
        } else {
            f.head.clone()
        };

        f.source.pid = Some(999_999_999);
        f.source.pid_start_time = None;
        f.source.started_at = Some(Utc::now() - chrono::Duration::minutes(2));
        published_owner::save_run(&f, &f.source);

        let mut state = orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
            .unwrap()
            .unwrap();
        state.completion_deadlines.clear();
        state.completion_deadlines.insert(pr_str.clone(), u64::MAX);
        state.pipeline["pr_open"]["pr_number"] = json!(pr_str);
        state.pipeline["pr_open"]["pr_url"] = json!(pr_url);
        state.record_step(
            7,
            JobRunState::Success,
            Some(state.pipeline["pr_open"].clone()),
            None,
        );
        orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &state)
            .unwrap();

        f.replace_refs(vec![
            ExternalRef::github_pr_with_url(pr_str.clone(), Some(pr_url.as_str())).unwrap(),
        ]);

        let bin_dir = f._root.path().join("forge-bin");
        let data_dir = f._root.path().join("forge-data");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&data_dir).unwrap();
        let forge = HermeticForgeFiles {
            merged_prs: data_dir.join("merged-prs.json"),
            pr_view: data_dir.join("pr-view.json"),
            graphql: data_dir.join("graphql.json"),
            rules: data_dir.join("rules.json"),
            rules_fail: data_dir.join("rules-fail"),
            actions_runs: data_dir.join("actions-runs.json"),
        };
        install_fake_gh(&bin_dir.join("gh"), &forge);

        let env = orbit_common::Env::from_vars([
            (
                "PATH".to_string(),
                format!("{}:/usr/bin:/bin", bin_dir.display()),
            ),
            ("HOME".to_string(), f._root.path().display().to_string()),
            ("GH_TOKEN".to_string(), "hermetic-test-token".to_string()),
        ]);
        let forge_impl: Arc<dyn TaskPrForge> = Arc::new(GhTaskPrForge::new(&env));
        let runtime =
            orbit_core::runtime::with_task_pr_forge(f.runtime.clone(), forge_impl.clone());
        if reviewed {
            record_review_certificate(&runtime, &f, &head_sha, None);
        }
        let reservation = reserve_for_completion(&runtime, &f.source.run_id);

        Self {
            f,
            runtime,
            forge_impl,
            reservation,
            forge,
            pr_number,
            pr_url,
            head_sha,
            merge_commit: merge_commit.to_string(),
            merged_at: merged_at.to_string(),
        }
    }

    /// The operator's `settle-merged`, on a steady source clock.
    pub(super) fn settle(&self) -> Result<ExternalMergeSettlement, OrbitError> {
        with_steady_source_clock(|| {
            task::settle_externally_merged_task(&self.runtime, &self.f.task)
        })
    }

    /// The owner sweep, on a steady source clock.
    pub(super) fn sweep(&self) -> Result<Vec<ExternalMergeSettlement>, OrbitError> {
        with_steady_source_clock(|| task::settle_externally_merged_tasks(&self.runtime))
    }

    pub(super) fn merged_pr_json(&self) -> Value {
        json!({
            "number": self.pr_number,
            "headRefName": self.f.branch,
            "body": format!("Delivers {}.", self.f.task),
            "author": {"login": "orbit-bot"},
            "url": self.pr_url,
            "state": "MERGED",
            "baseRefName": "main",
            "headRefOid": self.head_sha,
            "mergeCommit": {"oid": self.merge_commit},
            "mergedAt": self.merged_at,
        })
    }

    pub(super) fn ruleset_json(&self, contexts: &[(&str, Option<u64>)]) -> Value {
        let checks: Vec<Value> = contexts
            .iter()
            .map(|(context, app)| json!({"context": context, "integration_id": app}))
            .collect();
        json!([{
            "type": "required_status_checks",
            "parameters": {"required_status_checks": checks}
        }])
    }

    pub(super) fn classic_checks(&self, contexts: &[(&str, Option<u64>)]) -> Value {
        let checks: Vec<Value> = contexts
            .iter()
            .map(|(context, app)| match app {
                Some(id) => json!({"context": context, "app": {"databaseId": id}}),
                None => json!({"context": context, "app": null}),
            })
            .collect();
        json!({"requiredStatusChecks": checks})
    }

    pub(super) fn graphql_doc(
        &self,
        classic: Value,
        rollup_nodes: Vec<Value>,
        suite_nodes: Vec<Value>,
    ) -> Value {
        json!({
            "data": {
                "repository": {
                    "pullRequest": {
                        "state": "MERGED",
                        "url": self.pr_url,
                        "body": format!("Delivers {}.", self.f.task),
                        "author": {"login": "orbit-bot"},
                        "headRefName": self.f.branch,
                        "headRefOid": self.head_sha,
                        "baseRefName": "main",
                        "mergedAt": self.merged_at,
                        "mergeCommit": {"oid": self.merge_commit},
                        "baseRef": {"branchProtectionRule": classic},
                        "commits": {
                            "nodes": [{
                                "commit": {
                                    "oid": self.head_sha,
                                    "statusCheckRollup": {
                                        "contexts": {
                                            "pageInfo": {"hasNextPage": false},
                                            "nodes": rollup_nodes,
                                        }
                                    },
                                    "checkSuites": {
                                        "pageInfo": {"hasNextPage": false},
                                        "nodes": suite_nodes,
                                    }
                                }
                            }]
                        }
                    }
                }
            }
        })
    }

    pub(super) fn workflow_run_json(&self, spec: &WorkflowRunSpec<'_>) -> Value {
        json!({
            "id": spec.id,
            "workflow_id": spec.workflow_id,
            "check_suite_id": spec.check_suite_id,
            "head_sha": self.head_sha,
            "head_branch": self.f.branch,
            "event": spec.event,
            "run_attempt": spec.run_attempt,
            "status": spec.status,
            "conclusion": spec.conclusion,
            "created_at": spec.created_at,
            "run_started_at": spec.created_at,
            "updated_at": spec.updated_at,
            "pull_requests": [{
                "number": self.pr_number,
                "head": {"sha": self.head_sha, "ref": self.f.branch},
                "base": {"ref": "main"},
            }]
        })
    }

    pub(super) fn seed_1337_valid(&self) {
        let required = [
            ("Ubuntu", Some(ACTIONS_APP_ID)),
            ("macOS", Some(ACTIONS_APP_ID)),
        ];
        let rollup = vec![
            rollup_check_run(&RollupRunSpec {
                id: 7001,
                name: "Ubuntu",
                status: "COMPLETED",
                conclusion: "SKIPPED",
                started_at: "2026-12-18T06:37:17Z",
                completed_at: "2026-12-18T06:37:17Z",
                suite_id: 9002,
                app_id: ACTIONS_APP_ID,
                workflow_run_id: SCRIBE_1337_CLOSE_RUN,
                workflow_id: CI_WORKFLOW_ID,
            }),
            rollup_check_run(&RollupRunSpec {
                id: 7002,
                name: "macOS",
                status: "COMPLETED",
                conclusion: "SKIPPED",
                started_at: "2026-12-18T06:37:17Z",
                completed_at: "2026-12-18T06:37:17Z",
                suite_id: 9002,
                app_id: ACTIONS_APP_ID,
                workflow_run_id: SCRIBE_1337_CLOSE_RUN,
                workflow_id: CI_WORKFLOW_ID,
            }),
        ];
        let suites = vec![
            check_suite(
                9001,
                "2026-12-18T06:30:00Z",
                "COMPLETED",
                "SUCCESS",
                ACTIONS_APP_ID,
                Some((SCRIBE_1337_PRE_RUN, CI_WORKFLOW_ID, "CI")),
                vec![
                    suite_check_run(
                        6001,
                        "Ubuntu",
                        "COMPLETED",
                        "SUCCESS",
                        "2026-12-18T06:30:05Z",
                        "2026-12-18T06:36:50Z",
                        true,
                    ),
                    suite_check_run(
                        6002,
                        "macOS",
                        "COMPLETED",
                        "SUCCESS",
                        "2026-12-18T06:30:05Z",
                        "2026-12-18T06:37:02Z",
                        true,
                    ),
                ],
            ),
            check_suite(
                9002,
                "2026-12-18T06:37:17Z",
                "COMPLETED",
                "SKIPPED",
                ACTIONS_APP_ID,
                Some((SCRIBE_1337_CLOSE_RUN, CI_WORKFLOW_ID, "CI")),
                vec![
                    suite_check_run(
                        7001,
                        "Ubuntu",
                        "COMPLETED",
                        "SKIPPED",
                        "2026-12-18T06:37:17Z",
                        "2026-12-18T06:37:17Z",
                        true,
                    ),
                    suite_check_run(
                        7002,
                        "macOS",
                        "COMPLETED",
                        "SKIPPED",
                        "2026-12-18T06:37:17Z",
                        "2026-12-18T06:37:17Z",
                        true,
                    ),
                ],
            ),
        ];
        let runs = json!({
            "total_count": 2,
            "workflow_runs": [
                self.workflow_run_json(&WorkflowRunSpec {
                    id: SCRIBE_1337_PRE_RUN,
                    workflow_id: CI_WORKFLOW_ID,
                    check_suite_id: 9001,
                    event: "pull_request",
                    run_attempt: 1,
                    status: "completed",
                    conclusion: "success",
                    created_at: "2026-12-18T06:30:00Z",
                    updated_at: "2026-12-18T06:37:02Z",
                }),
                self.workflow_run_json(&WorkflowRunSpec {
                    id: SCRIBE_1337_CLOSE_RUN,
                    workflow_id: CI_WORKFLOW_ID,
                    check_suite_id: 9002,
                    event: "pull_request",
                    run_attempt: 1,
                    status: "completed",
                    conclusion: "skipped",
                    created_at: "2026-12-18T06:37:17Z",
                    updated_at: "2026-12-18T06:37:18Z",
                }),
            ]
        });
        let graphql = self.graphql_doc(self.classic_checks(&required), rollup, suites);
        self.forge.write_all(
            &self.merged_pr_json(),
            &graphql,
            &self.ruleset_json(&required),
            &runs,
        );
    }

    pub(super) fn seed_1343(&self, macos_pre_conclusion: &str, include_failed_evidence_run: bool) {
        let required = [
            ("Ubuntu", Some(ACTIONS_APP_ID)),
            ("macOS", Some(ACTIONS_APP_ID)),
        ];
        let rollup = vec![
            rollup_check_run(&RollupRunSpec {
                id: 8001,
                name: "Ubuntu",
                status: "COMPLETED",
                conclusion: "SKIPPED",
                started_at: "2026-12-18T07:12:18Z",
                completed_at: "2026-12-18T07:12:18Z",
                suite_id: 9102,
                app_id: ACTIONS_APP_ID,
                workflow_run_id: SCRIBE_1343_CLOSE_RUN,
                workflow_id: CI_WORKFLOW_ID,
            }),
            rollup_check_run(&RollupRunSpec {
                id: 8002,
                name: "macOS",
                status: "COMPLETED",
                conclusion: "SKIPPED",
                started_at: "2026-12-18T07:12:18Z",
                completed_at: "2026-12-18T07:12:18Z",
                suite_id: 9102,
                app_id: ACTIONS_APP_ID,
                workflow_run_id: SCRIBE_1343_CLOSE_RUN,
                workflow_id: CI_WORKFLOW_ID,
            }),
        ];
        let mut suites = vec![
            check_suite(
                9101,
                "2026-12-18T07:05:00Z",
                "COMPLETED",
                "SUCCESS",
                ACTIONS_APP_ID,
                Some((SCRIBE_1343_PRE_RUN, CI_WORKFLOW_ID, "CI")),
                vec![
                    suite_check_run(
                        7101,
                        "Ubuntu",
                        "COMPLETED",
                        "SUCCESS",
                        "2026-12-18T07:05:05Z",
                        "2026-12-18T07:11:40Z",
                        true,
                    ),
                    suite_check_run(
                        7102,
                        "macOS",
                        "COMPLETED",
                        macos_pre_conclusion,
                        "2026-12-18T07:05:05Z",
                        "2026-12-18T07:05:06Z",
                        true,
                    ),
                ],
            ),
            check_suite(
                9102,
                "2026-12-18T07:12:18Z",
                "COMPLETED",
                "SKIPPED",
                ACTIONS_APP_ID,
                Some((SCRIBE_1343_CLOSE_RUN, CI_WORKFLOW_ID, "CI")),
                vec![
                    suite_check_run(
                        8001,
                        "Ubuntu",
                        "COMPLETED",
                        "SKIPPED",
                        "2026-12-18T07:12:18Z",
                        "2026-12-18T07:12:18Z",
                        true,
                    ),
                    suite_check_run(
                        8002,
                        "macOS",
                        "COMPLETED",
                        "SKIPPED",
                        "2026-12-18T07:12:18Z",
                        "2026-12-18T07:12:18Z",
                        true,
                    ),
                ],
            ),
        ];
        let mut run_list = vec![
            self.workflow_run_json(&WorkflowRunSpec {
                id: SCRIBE_1343_PRE_RUN,
                workflow_id: CI_WORKFLOW_ID,
                check_suite_id: 9101,
                event: "pull_request",
                run_attempt: 1,
                status: "completed",
                conclusion: "success",
                created_at: "2026-12-18T07:05:00Z",
                updated_at: "2026-12-18T07:11:40Z",
            }),
            self.workflow_run_json(&WorkflowRunSpec {
                id: SCRIBE_1343_CLOSE_RUN,
                workflow_id: CI_WORKFLOW_ID,
                check_suite_id: 9102,
                event: "pull_request",
                run_attempt: 1,
                status: "completed",
                conclusion: "skipped",
                created_at: "2026-12-18T07:12:18Z",
                updated_at: "2026-12-18T07:12:19Z",
            }),
        ];
        if include_failed_evidence_run {
            suites.push(check_suite(
                9103,
                "2026-12-18T07:11:00Z",
                "COMPLETED",
                "FAILURE",
                ACTIONS_APP_ID,
                Some((
                    SCRIBE_1343_EVIDENCE_RUN,
                    TEST_EVIDENCE_WORKFLOW_ID,
                    "Test evidence",
                )),
                vec![suite_check_run(
                    8101,
                    "Test evidence",
                    "COMPLETED",
                    "FAILURE",
                    "2026-12-18T07:11:05Z",
                    "2026-12-18T07:12:24Z",
                    false,
                )],
            ));
            run_list.push(self.workflow_run_json(&WorkflowRunSpec {
                id: SCRIBE_1343_EVIDENCE_RUN,
                workflow_id: TEST_EVIDENCE_WORKFLOW_ID,
                check_suite_id: 9103,
                event: "pull_request",
                run_attempt: 1,
                status: "completed",
                conclusion: "failure",
                created_at: "2026-12-18T07:11:00Z",
                updated_at: "2026-12-18T07:12:24Z",
            }));
        }
        let runs = json!({"total_count": run_list.len(), "workflow_runs": run_list});
        let graphql = self.graphql_doc(self.classic_checks(&required), rollup, suites);
        self.forge.write_all(
            &self.merged_pr_json(),
            &graphql,
            &self.ruleset_json(&required),
            &runs,
        );
    }

    pub(super) fn refusal_entries(&self) -> Vec<MergeSettlementRefusal> {
        task::get_task_history(self.runtime.stored(), &self.f.task)
            .unwrap()
            .into_iter()
            .filter(|entry| entry.event == MERGE_SETTLEMENT_REFUSED_EVENT)
            .map(|entry| {
                serde_json::from_str::<MergeSettlementRefusal>(
                    entry.note.as_deref().expect("refusal note"),
                )
                .expect("valid MergeSettlementRefusal JSON")
            })
            .collect()
    }

    pub(super) fn query_refusal_attention(&self) -> Value {
        let session = ToolSessionContext {
            effective_capabilities: [McpCapability::Operator].into(),
            ..Default::default()
        };
        orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
            &self.runtime,
            "orbit.attention",
            json!({"kind": "merge_settlement_refused", "task": self.f.task}),
            None,
            None,
            ToolEntryPoint::Mcp,
            session,
        )
        .unwrap()
        .value
    }
}

/// Run `operation` on a source clock that does not advance. Review proof reads
/// git under a wall-clock budget that a loaded test host can overrun, and these
/// scenarios assert verdicts, not that budget.
pub(super) fn with_steady_source_clock<T>(operation: impl FnOnce() -> T) -> T {
    let now = std::time::Instant::now();
    orbit_core::test_support::with_delivery_source_clock(move || now, operation)
}

fn install_fake_gh(gh_path: &Path, forge: &HermeticForgeFiles) {
    let script = format!(
        r#"#!/bin/sh
case "$1 $2" in
  'pr list')
    case "$*" in
      *'--state merged'*) cat '{merged_prs}' ;;
      *) printf '[]\n' ;;
    esac
    ;;
  'pr view')
    cat '{pr_view}'
    ;;
  'api graphql')
    cat '{graphql}'
    ;;
  'api repos/'*)
    case "$2" in
      *'/protection'*)
        echo 'gh: Branch not protected (HTTP 404)' >&2
        exit 1
        ;;
      *'/rules/branches/'*)
        if [ -f '{rules_fail}' ]; then
          echo 'gh: branch rules unavailable (HTTP 500)' >&2
          exit 1
        fi
        cat '{rules}'
        ;;
      *'/actions/runs?'*)
        case "$2" in
          *'&page='*)
            printf '{{"total_count":5,"workflow_runs":[]}}\n'
            ;;
          *)
            cat '{actions_runs}'
            ;;
        esac
        ;;
      *)
        echo "unexpected gh api path: $2" >&2
        exit 99
        ;;
    esac
    ;;
  'api user')
    printf 'orbit-bot\n'
    ;;
  'api rate_limit')
    printf '{{"resources":{{"core":{{"limit":5000,"remaining":5000,"reset":9999999999}},"graphql":{{"limit":5000,"remaining":5000,"reset":9999999999}}}}}}\n'
    ;;
  *)
    echo "unexpected gh invocation: $*" >&2
    exit 99
    ;;
esac
"#,
        merged_prs = forge.merged_prs.display(),
        pr_view = forge.pr_view.display(),
        graphql = forge.graphql.display(),
        rules = forge.rules.display(),
        rules_fail = forge.rules_fail.display(),
        actions_runs = forge.actions_runs.display(),
    );
    std::fs::write(gh_path, script).unwrap();
    std::fs::set_permissions(gh_path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

pub(super) fn rollup_check_run(spec: &RollupRunSpec<'_>) -> Value {
    json!({
        "__typename": "CheckRun",
        "databaseId": spec.id,
        "name": spec.name,
        "status": spec.status,
        "conclusion": spec.conclusion,
        "startedAt": spec.started_at,
        "completedAt": spec.completed_at,
        "isRequired": true,
        "checkSuite": {
            "databaseId": spec.suite_id,
            "app": {"databaseId": spec.app_id},
            "workflowRun": {
                "databaseId": spec.workflow_run_id,
                "workflow": {"databaseId": spec.workflow_id, "name": "CI"}
            }
        }
    })
}

pub(super) fn check_suite(
    id: u64,
    created_at: &str,
    status: &str,
    conclusion: &str,
    app_id: u64,
    workflow_run: Option<(u64, u64, &str)>,
    runs: Vec<Value>,
) -> Value {
    let wf_run = workflow_run.map(|(run_id, wf_id, name)| {
        json!({
            "databaseId": run_id,
            "workflow": {"databaseId": wf_id, "name": name}
        })
    });
    json!({
        "databaseId": id,
        "createdAt": created_at,
        "updatedAt": created_at,
        "status": status,
        "conclusion": conclusion,
        "app": {"databaseId": app_id},
        "workflowRun": wf_run,
        "checkRuns": {
            "pageInfo": {"hasNextPage": false},
            "nodes": runs,
        }
    })
}

pub(super) fn suite_check_run(
    id: u64,
    name: &str,
    status: &str,
    conclusion: &str,
    started_at: &str,
    completed_at: &str,
    is_required: bool,
) -> Value {
    json!({
        "databaseId": id,
        "name": name,
        "status": status,
        "conclusion": conclusion,
        "startedAt": started_at,
        "completedAt": completed_at,
        "isRequired": is_required,
    })
}

pub(super) fn mutate_json(path: &Path, edit: impl FnOnce(&mut Value)) {
    let mut value: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    edit(&mut value);
    std::fs::write(path, value.to_string()).unwrap();
}

/// A commit on the published head's tree, one step after it: the refreshed
/// head a merged PR carries when GitHub reports a head other than the
/// published one.
fn refreshed_successor(f: &Fixture) -> String {
    let tree = git(&f.repo, &["rev-parse", &format!("{}^{{tree}}", f.head)]);
    git(
        &f.repo,
        &["commit-tree", &tree, "-p", &f.head, "-m", "refreshed head"],
    )
}

pub(super) fn record_review_certificate(
    rt: &Run,
    f: &Fixture,
    head_sha: &str,
    owed_hosted_check: Option<&str>,
) {
    let task_record = task::get_task(rt.stored(), &f.task).unwrap();
    let ws = rt.base().workspace_id().unwrap();
    let digest = orbit_automation::review::combined_task_meaning_digest(&[(
        f.task.clone(),
        orbit_automation::review::task_meaning_digest(&task_record).unwrap(),
    )])
    .unwrap();
    let base_tree = git(&f.repo, &["rev-parse", &format!("{}^{{tree}}", f.base)]);
    let head_tree = git(&f.repo, &["rev-parse", &format!("{head_sha}^{{tree}}")]);
    let owner_owed_evidence = owed_hosted_check
        .map(|name| {
            vec![ReviewEvidenceRequirement {
                kind: ReviewEvidenceKind::HostedCi,
                name: name.to_string(),
                command: "make ci".to_string(),
                artifact: "hosted.json".to_string(),
                os: None,
                hosted_check: Some(name.to_string()),
            }]
        })
        .unwrap_or_default();
    let cert = ReviewCertificate {
        schema_version: REVIEW_CONTRACT_VERSION,
        attempt_id: format!("rev-attempt-{}-{head_sha}", f.task),
        lineage_key: format!("{ws}/{}/main/{}", f.task, f.source.run_id),
        task_ids: vec![f.task.clone()],
        task_meaning_digest: digest,
        repository: "owner/repository".to_string(),
        base: SourceRevision {
            commit: f.base.clone(),
            tree: base_tree,
        },
        reviewed_candidate: SourceRevision {
            commit: head_sha.to_string(),
            tree: head_tree.clone(),
        },
        final_candidate: SourceRevision {
            commit: head_sha.to_string(),
            tree: head_tree,
        },
        implementation_commits: Vec::new(),
        repair_commits: Vec::new(),
        verdict: ReviewVerdict::Accept,
        assurance: None,
        findings: Vec::new(),
        validation: Vec::new(),
        required_validation_commands: None,
        baseline_commands: Vec::new(),
        validation_complete: true,
        retained_obligations: Vec::new(),
        retired_validation: Vec::new(),
        validation_scope: Vec::new(),
        reviewer: ReviewerIdentity {
            crew: "sol".to_string(),
            provider: "codex".to_string(),
            model: "test".to_string(),
            reasoning_effort: None,
            implementer_model: None,
            same_model_as_implementer: false,
        },
        consumed: ReviewConsumption { seconds: 1 },
        budget: ReviewBudget { minutes: 10 },
        escalation: None,
        selectors_widened: Vec::new(),
        evidence_carried: None,
        baseline_red: Vec::new(),
        host_overrides: Vec::new(),
        known_red: Vec::new(),
        host_evidence: Vec::new(),
        owed_evidence: Vec::new(),
        owner_owed_evidence,
        host_validation: Vec::new(),
        resumed_hold_attempt: None,
        issued_at: Utc::now(),
    };
    // The settled attempt the certificate names is the ledger row the review
    // gate reads back before it accepts a replacement review.
    let mut ledger = ReviewLedger::new(
        &cert.lineage_key,
        cert.task_ids.clone(),
        cert.budget,
        Utc::now(),
    );
    ledger.attempts.push(ReviewAttempt {
        attempt_id: cert.attempt_id.clone(),
        index: 1,
        run_id: f.source.run_id.clone(),
        task_meaning_digest: cert.task_meaning_digest.clone(),
        candidate: cert.reviewed_candidate.clone(),
        started_at: Utc::now(),
        state: ReviewAttemptState::Settled {
            verdict: cert.verdict,
        },
        elapsed_seconds: Some(1),
        released_at: None,
        reviewer_seconds: 1,
        reviewer_running: None,
    });
    rt.stored()
        .sqlite_store()
        .unwrap()
        .write(|tx| {
            tx.review().put_ledger(&ws, None, &mut ledger, Utc::now())?;
            orbit_core::test_support::review_ledger::record_certificate(tx, &ws, &cert)
        })
        .unwrap();
    let artifact =
        TaskArtifact::from_text(REVIEW_GATE_ARTIFACT, serde_json::to_string(&cert).unwrap());
    rt.stored()
        .stores()
        .task_artifacts()
        .upsert_task_artifacts(
            &f.task,
            TaskArtifactUpdateParams {
                actor: "system".into(),
                writer: Some(ArtifactWriter::System),
                upsert_artifacts: vec![artifact],
                ..Default::default()
            },
        )
        .unwrap();
}
