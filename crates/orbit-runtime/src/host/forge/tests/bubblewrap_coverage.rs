//! Regression checks at the public `TaskPrForge::hosted_bubblewrap_tests`
//! boundary for partial reruns (`--failed`), superseded shard results,
//! skipped/failed effective executions, and head mismatches.

use orbit_common::{EnvSnapshot, OrbitError};
use orbit_exec::ExecRequest;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use crate::host::forge::{GhTaskPrForge, TaskPrForge};

const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";

const OTHER_HEAD: &str = "fedcba9876543210fedcba9876543210fedcba98";

const PR_NUMBER: u64 = 42;

const RUN_ID: u64 = 700;

#[derive(Default)]
struct FakeGh {
    runs: Value,
    job_pages: Vec<Value>,
    artifacts: BTreeMap<String, Value>,
    downloads: usize,
    guard: bool,
    callers: Vec<orbit_tools::github_quota::GithubCaller>,
}

thread_local! {
    static GH: RefCell<Option<FakeGh>> = const { RefCell::new(None) };
}

struct Fixture;

impl Fixture {
    fn install(runs: Value, job_pages: Vec<Value>, artifacts: BTreeMap<String, Value>) -> Self {
        GH.with_borrow_mut(|gh| {
            assert!(gh.is_none());
            *gh = Some(FakeGh {
                runs,
                job_pages,
                artifacts,
                downloads: 0,
                guard: false,
                callers: Vec::new(),
            });
        });
        Self
    }

    fn downloads(&self) -> usize {
        GH.with_borrow(|gh| gh.as_ref().expect("fake gh installed").downloads)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        GH.with_borrow_mut(|gh| *gh = None);
    }
}

// Crate visibility lets the sibling source module bind this test-only double.
pub(crate) fn task_forge_gh_request_as(
    env: &EnvSnapshot,
    caller: orbit_tools::github_quota::GithubCaller,
    request: ExecRequest,
    repo_root: &Path,
    _label: &str,
) -> Result<String, OrbitError> {
    GH.with_borrow_mut(|gh| {
        let gh = gh
            .as_mut()
            .expect("real gh is forbidden in forge unit tests");
        gh.callers.push(caller);
        if gh.guard {
            crate::host::forge::task_forge_gh_request_as(
                env,
                caller,
                request.clone(),
                repo_root,
                "fixture",
            )?;
        }
        let args: Vec<&str> = request.args.iter().map(String::as_str).collect();
        match args.as_slice() {
            ["api", endpoint] if endpoint.contains("/actions/workflows/ci.yml/runs?") => {
                Ok(gh.runs.to_string())
            }
            ["api", endpoint]
                if endpoint.starts_with(&format!(
                    "repos/{{owner}}/{{repo}}/actions/runs/{RUN_ID}/jobs?"
                )) =>
            {
                assert!(endpoint.contains("filter=latest"), "{endpoint}");
                let page = endpoint
                    .split('&')
                    .find_map(|part| part.strip_prefix("page="))
                    .and_then(|value| value.parse::<usize>().ok())
                    .unwrap_or(1);
                Ok(gh
                    .job_pages
                    .get(page - 1)
                    .cloned()
                    .unwrap_or_else(|| json!({"total_count": 0, "jobs": []}))
                    .to_string())
            }
            ["run", "download", id, "--pattern", pattern, "--dir", dir] => {
                assert_eq!(*id, RUN_ID.to_string());
                gh.downloads += 1;
                let prefix = pattern.strip_suffix('*').unwrap_or(pattern);
                let out_dir = Path::new(dir);
                let mut matched = 0usize;
                for (name, manifest) in &gh.artifacts {
                    if name.starts_with(prefix) {
                        matched += 1;
                        let artifact_dir = out_dir.join(name);
                        fs::create_dir_all(&artifact_dir).unwrap();
                        fs::write(artifact_dir.join("coverage.json"), manifest.to_string())
                            .unwrap();
                    }
                }
                if matched == 0 {
                    return Err(OrbitError::Execution(
                        "no artifact matches any of the names or patterns provided".into(),
                    ));
                }
                Ok(String::new())
            }
            other => panic!("unexpected gh request: {other:?}"),
        }
    })
}

fn green_run(run_id: u64, attempt: u64) -> Value {
    json!({
        "workflow_runs": [{
            "id": run_id,
            "run_attempt": attempt,
            "head_sha": HEAD,
            "event": "pull_request",
            "status": "completed",
            "conclusion": "success",
            "pull_requests": [{"number": PR_NUMBER}],
        }]
    })
}

fn job(name: &str, run_attempt: u64, conclusion: &str, head_sha: &str) -> Value {
    json!({
        "run_id": RUN_ID,
        "run_attempt": run_attempt,
        "head_sha": head_sha,
        "status": "completed",
        "conclusion": conclusion,
        "name": name,
    })
}

fn manifest(attempt: u64, head: &str, tests: &[&str]) -> Value {
    json!({
        "schema_version": 1,
        "run_id": RUN_ID,
        "attempt": attempt,
        "head": head,
        "tests": tests,
    })
}

#[test]
fn retains_earlier_still_effective_shard_passes_across_failed_job_reruns() {
    let artifacts = BTreeMap::from([
        (
            "orbit-bubblewrap-coverage-v1-1-1".into(),
            manifest(1, HEAD, &["orbit-exec::sandbox linux_sandbox::shard_one"]),
        ),
        (
            "orbit-bubblewrap-coverage-v1-2-2".into(),
            manifest(2, HEAD, &["orbit-exec::sandbox linux_sandbox::shard_two"]),
        ),
        (
            "orbit-bubblewrap-coverage-v1-1-partition-2".into(),
            manifest(
                1,
                HEAD,
                &["orbit-core::runtime admission_audit::plugin_build::partition_two"],
            ),
        ),
        (
            "orbit-bubblewrap-coverage-v1-1-extra".into(),
            manifest(1, HEAD, &["orbit-exec::sandbox linux_sandbox::extra"]),
        ),
    ]);
    let jobs = vec![json!({
        "total_count": 5,
        "jobs": [
            job("Test shard 1/3", 1, "success", HEAD),
            job("Test shard 2/3", 2, "success", HEAD),
            job("Test partition 2", 1, "success", HEAD),
            job("Test extra partition", 1, "success", HEAD),
            job("Check / Clippy / Test", 2, "success", HEAD),
        ]
    })];
    let fixture = Fixture::install(green_run(RUN_ID, 2), jobs, artifacts);

    let evidence = GhTaskPrForge::new(&EnvSnapshot::capture())
        .hosted_bubblewrap_tests(Path::new("."), PR_NUMBER, HEAD, false)
        .expect("partial rerun coverage lookup succeeds")
        .expect("retains still-effective shard passes from earlier attempt");

    assert_eq!(fixture.downloads(), 1);
    assert_eq!(
        evidence.bubblewrap_tests,
        vec![
            "orbit-core::runtime admission_audit::plugin_build::partition_two",
            "orbit-exec::sandbox linux_sandbox::extra",
            "orbit-exec::sandbox linux_sandbox::shard_one",
            "orbit-exec::sandbox linux_sandbox::shard_two",
        ]
    );
}

#[test]
fn excludes_superseded_failed_skipped_and_other_head_shard_coverage() {
    let artifacts = BTreeMap::from([
        // Shard 1 was rerun in attempt 2; attempt 1's test was superseded.
        (
            "orbit-bubblewrap-coverage-v1-1-1".into(),
            manifest(1, HEAD, &["orbit-exec::sandbox linux_sandbox::superseded"]),
        ),
        (
            "orbit-bubblewrap-coverage-v1-2-1".into(),
            manifest(
                2,
                HEAD,
                &["orbit-exec::sandbox linux_sandbox::effective_now"],
            ),
        ),
        // Shard 2 uploaded before a later gate failed; effective job failed.
        (
            "orbit-bubblewrap-coverage-v1-1-2".into(),
            manifest(1, HEAD, &["orbit-exec::sandbox linux_sandbox::failed_job"]),
        ),
        // Shard 3 passed attempt 1, then attempt 2 skipped it.
        (
            "orbit-bubblewrap-coverage-v1-1-3".into(),
            manifest(1, HEAD, &["orbit-exec::sandbox linux_sandbox::skipped_job"]),
        ),
        // Shard extra job reports another head SHA.
        (
            "orbit-bubblewrap-coverage-v1-1-extra".into(),
            manifest(
                1,
                HEAD,
                &["orbit-exec::sandbox linux_sandbox::other_job_head"],
            ),
        ),
        // Shard partition-2 manifest reports another head SHA.
        (
            "orbit-bubblewrap-coverage-v1-1-partition-2".into(),
            manifest(
                1,
                OTHER_HEAD,
                &["orbit-exec::sandbox linux_sandbox::other_manifest_head"],
            ),
        ),
        // Shard partition-6 job is at attempt 1, while a newer attempt 2 artifact also exists.
        (
            "orbit-bubblewrap-coverage-v1-1-partition-6".into(),
            manifest(
                1,
                HEAD,
                &["orbit-exec::sandbox linux_sandbox::stale_job_view"],
            ),
        ),
        (
            "orbit-bubblewrap-coverage-v1-2-partition-6".into(),
            manifest(
                2,
                HEAD,
                &["orbit-exec::sandbox linux_sandbox::unlisted_attempt"],
            ),
        ),
    ]);
    let jobs = vec![json!({
        "total_count": 6,
        "jobs": [
            job("Test shard 1/3", 2, "success", HEAD),
            job("Test shard 2/3", 1, "failure", HEAD),
            job("Test shard 3/3", 2, "skipped", HEAD),
            job("Test extra partition", 1, "success", OTHER_HEAD),
            job("Test partition 2", 1, "success", HEAD),
            job("Test partition 6", 1, "success", HEAD),
        ]
    })];
    let _fixture = Fixture::install(green_run(RUN_ID, 2), jobs, artifacts);

    let evidence = GhTaskPrForge::new(&EnvSnapshot::capture())
        .hosted_bubblewrap_tests(Path::new("."), PR_NUMBER, HEAD, false)
        .expect("coverage lookup succeeds")
        .expect("only the valid non-superseded shard pass remains");

    assert_eq!(
        evidence.bubblewrap_tests,
        vec!["orbit-exec::sandbox linux_sandbox::effective_now"]
    );
}

#[test]
fn returns_none_when_only_skipped_or_failed_shards_exist_without_downloading() {
    let artifacts = BTreeMap::from([(
        "orbit-bubblewrap-coverage-v1-1-1".into(),
        manifest(1, HEAD, &["orbit-exec::sandbox linux_sandbox::skipped_job"]),
    )]);
    let jobs = vec![json!({
        "total_count": 2,
        "jobs": [
            job("Test shard 1/3", 2, "skipped", HEAD),
            job("Test shard 2/3", 1, "failure", HEAD),
        ]
    })];
    let fixture = Fixture::install(green_run(RUN_ID, 2), jobs, artifacts);

    let evidence = GhTaskPrForge::new(&EnvSnapshot::capture())
        .hosted_bubblewrap_tests(Path::new("."), PR_NUMBER, HEAD, false)
        .expect("skipped run returns Ok(None)");

    assert!(evidence.is_none());
    assert_eq!(fixture.downloads(), 0);
}

#[test]
fn paginates_latest_jobs_and_rejects_incomplete_job_listings() {
    let artifacts = BTreeMap::from([
        (
            "orbit-bubblewrap-coverage-v1-1-1".into(),
            manifest(1, HEAD, &["orbit-exec::sandbox linux_sandbox::shard_one"]),
        ),
        (
            "orbit-bubblewrap-coverage-v1-2-2".into(),
            manifest(2, HEAD, &["orbit-exec::sandbox linux_sandbox::shard_two"]),
        ),
    ]);
    let jobs = vec![
        json!({
            "total_count": 2,
            "jobs": [job("Test shard 1/3", 1, "success", HEAD)]
        }),
        json!({
            "total_count": 2,
            "jobs": [job("Test shard 2/3", 2, "success", HEAD)]
        }),
    ];
    let _fixture = Fixture::install(green_run(RUN_ID, 2), jobs, artifacts);

    let evidence = GhTaskPrForge::new(&EnvSnapshot::capture())
        .hosted_bubblewrap_tests(Path::new("."), PR_NUMBER, HEAD, false)
        .expect("paginated job listing succeeds")
        .expect("collects passes from both pages");
    assert_eq!(
        evidence.bubblewrap_tests,
        vec![
            "orbit-exec::sandbox linux_sandbox::shard_one",
            "orbit-exec::sandbox linux_sandbox::shard_two",
        ]
    );

    drop(_fixture);
    let incomplete = vec![json!({
        "total_count": 2,
        "jobs": [job("Test shard 1/3", 1, "success", HEAD)]
    })];
    let fixture = Fixture::install(
        green_run(RUN_ID, 1),
        incomplete,
        BTreeMap::from([(
            "orbit-bubblewrap-coverage-v1-1-1".into(),
            manifest(1, HEAD, &["orbit-exec::sandbox linux_sandbox::shard_one"]),
        )]),
    );

    let evidence = GhTaskPrForge::new(&EnvSnapshot::capture())
        .hosted_bubblewrap_tests(Path::new("."), PR_NUMBER, HEAD, false)
        .expect("incomplete listing fails closed");
    assert!(evidence.is_none());
    assert_eq!(fixture.downloads(), 0);
}

#[test]
fn evidence_reads_spend_the_reserve_only_for_the_final_pass() {
    use orbit_tools::github_quota::{
        self, GithubCaller, GithubQuotaPolicy, GithubQuotaStore, ObservedQuota, RateLimitAnswer,
    };
    use std::time::{SystemTime, UNIX_EPOCH};

    for (remaining, final_pass, succeeds) in
        [(99, false, false), (99, true, true), (0, true, false)]
    {
        let scratch = tempfile::tempdir().unwrap();
        let records = tempfile::tempdir().unwrap();
        let _gh = github_quota::FixtureGh::create(scratch.path(), false).unwrap();
        let env = EnvSnapshot::from_vars([
            (
                "PATH",
                format!("{}:/usr/bin:/bin", scratch.path().display()),
            ),
            ("HOME", scratch.path().display().to_string()),
        ]);
        let request = orbit_tools::github_cli::gh_exec_request(
            vec![
                "api".into(),
                format!(
                    "repos/{{owner}}/{{repo}}/actions/workflows/ci.yml/runs?head_sha={HEAD}&event=pull_request"
                ),
            ],
            None,
            15_000,
        );
        let request = orbit_tools::github_auth::bind_gh_environment(&env, &request).unwrap();
        let account = github_quota::request_account_key(&env, &request);
        let store = GithubQuotaStore::new(records.path().to_path_buf());
        let policy = GithubQuotaPolicy::default();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        store.refresh_if_due(&policy, &account, now, &|| {
            RateLimitAnswer::Known(BTreeMap::from([(
                github_quota::RESOURCE_CORE.to_string(),
                ObservedQuota {
                    limit: 5000,
                    remaining,
                    reset_epoch_seconds: now + 600,
                },
            )]))
        });
        let fixture = Fixture::install(
            green_run(RUN_ID, 1),
            vec![json!({"total_count": 1, "jobs": [job("Test shard 1/3", 1, "success", HEAD)]})],
            BTreeMap::from([(
                "orbit-bubblewrap-coverage-v1-1-1".into(),
                manifest(1, HEAD, &["orbit-engine example::test"]),
            )]),
        );
        GH.with_borrow_mut(|gh| gh.as_mut().unwrap().guard = true);
        let result = github_quota::with_scoped_guard(store, policy, || {
            GhTaskPrForge::new(&env).hosted_bubblewrap_tests(
                scratch.path(),
                PR_NUMBER,
                HEAD,
                final_pass,
            )
        });
        assert_eq!(
            result.as_ref().is_ok_and(Option::is_some),
            succeeds,
            "remaining={remaining}, final_pass={final_pass}, result={result:?}"
        );
        let callers = GH.with_borrow(|gh| gh.as_ref().unwrap().callers.clone());
        assert!(callers.iter().all(|caller| *caller
            == if final_pass {
                GithubCaller::DeliveryMutation
            } else {
                GithubCaller::Delivery
            }));
        assert_eq!(fixture.downloads(), usize::from(succeeds));
        if succeeds {
            assert_eq!(callers.len(), 3);
        }
    }
}

#[test]
fn rejects_full_last_jobs_page_without_a_total_count() {
    let first = job("Test shard 1/3", 1, "success", HEAD);
    let mut jobs = vec![job("unrelated", 1, "success", HEAD); 100];
    jobs[0] = first;
    let mut pages = vec![json!({"jobs": jobs})];
    pages.extend((1..10).map(|_| json!({"jobs": vec![job("unrelated", 1, "success", HEAD); 100]})));
    let fixture = Fixture::install(
        green_run(RUN_ID, 1),
        pages,
        BTreeMap::from([(
            "orbit-bubblewrap-coverage-v1-1-1".into(),
            manifest(1, HEAD, &["orbit-exec::sandbox linux_sandbox::shard_one"]),
        )]),
    );
    let evidence = GhTaskPrForge::new(&EnvSnapshot::capture())
        .hosted_bubblewrap_tests(Path::new("."), PR_NUMBER, HEAD, false)
        .unwrap();
    assert!(evidence.is_none());
    assert_eq!(fixture.downloads(), 0);
}
