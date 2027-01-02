//! Real-Git host checkpoint fixture for the public source-repair scenarios.

use chrono::Utc;
use orbit_core::app::run::PipelineWaitStatus;
use orbit_core::app::run::ShipMode;
use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_core::runtime::Run;
use orbit_core::runtime::WorkspaceRuntimeBinding;
use orbit_engine::Dispatch;
use orbit_engine::RunLifecycle;
use orbit_engine::TaskAutomationUpdate;
use orbit_engine::execute_deterministic_action;
use orbit_store::contract::JobRunStepParams;
use orbit_types::task::{ExecutionLocation, ExternalRef};
use orbit_types::task::{TaskComplexity, TaskStatus};
use orbit_types::workflow::{JobRun, JobRunState, JobTargetType, PipelineState};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use tempfile::TempDir;

use crate::dispatch_admission::PressureProbe;
use crate::fixture_root::bulk_root;
use crate::fixture_template::TreeTemplate;

/// Config a fixture adds: `workflow` lines inside `[workflow]`, and `crews`
/// tables after the rest.
#[derive(Default)]
struct ConfigExtra {
    workflow: &'static str,
    crews: &'static str,
}

/// The published, rebased candidate every fixture starts from: a checkout
/// and the bare remote its origin URL is rewritten to, with the commits the
/// host's checkpoints name. It is built once per branch in a process and
/// written into each fixture's root, so a fixture repeats none of the Git
/// commands that set it up; every fixture still owns its checkout and remote.
#[derive(Clone)]
struct SourceCheckout {
    tree: Arc<TreeTemplate>,
    /// The bare remote's path in the scratch root the template was built in.
    remote: String,
    original_base: String,
    committed: String,
    base: String,
    head: String,
}

impl SourceCheckout {
    fn for_branch(branch: &str) -> Arc<Self> {
        static TEMPLATES: OnceLock<Mutex<HashMap<String, Arc<SourceCheckout>>>> = OnceLock::new();
        let mut templates = TEMPLATES.get_or_init(Default::default).lock().unwrap();
        templates
            .entry(branch.to_string())
            .or_insert_with(|| Arc::new(Self::build(branch)))
            .clone()
    }

    fn build(branch: &str) -> Self {
        let root = TempDir::new_in(bulk_root()).unwrap();
        let repo = root.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.email", "fixture@example.com"]);
        git(&repo, &["config", "user.name", "Fixture"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
        // Commit, rebase and the remote's receive-pack otherwise detach a
        // `git maintenance run --auto` that is still taking and dropping its
        // lock under `objects/` when the template is captured.
        git(&repo, &["config", "maintenance.auto", "false"]);
        std::fs::write(repo.join(".gitignore"), ".orbit/\n").unwrap();
        std::fs::write(repo.join("source.txt"), "base\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "base"]);
        let original_base = git(&repo, &["rev-parse", "HEAD"]);
        let remote = root.path().join("origin.git");
        std::fs::create_dir_all(&remote).unwrap();
        git(&remote, &["init", "--bare", "-q"]);
        git(&remote, &["config", "maintenance.auto", "false"]);
        git(
            &repo,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/owner/repository.git",
            ],
        );
        git(
            &repo,
            &[
                "config",
                &format!("url.{}.insteadOf", remote.display()),
                "https://github.com/owner/repository.git",
            ],
        );
        git(&repo, &["checkout", "-qb", branch]);
        std::fs::write(repo.join("source.txt"), "candidate needing repair\n").unwrap();
        git(&repo, &["add", "source.txt"]);
        git(&repo, &["commit", "-qm", "candidate"]);
        let committed = git(&repo, &["rev-parse", "HEAD"]);
        git(&repo, &["checkout", "-q", "main"]);
        std::fs::write(repo.join("base-advance.txt"), "new base\n").unwrap();
        git(&repo, &["add", "base-advance.txt"]);
        git(&repo, &["commit", "-qm", "advance base"]);
        let base = git(&repo, &["rev-parse", "HEAD"]);
        git(&repo, &["checkout", "-q", branch]);
        git(&repo, &["rebase", "main"]);
        let head = git(&repo, &["rev-parse", "HEAD"]);
        assert_ne!(committed, head);
        assert!(
            !crate::git_test_support::command()
                .current_dir(&repo)
                .args(["merge-base", "--is-ancestor", &committed, &head])
                .status()
                .unwrap()
                .success(),
            "real host rewrite must have no original-commit ancestry"
        );
        git(&repo, &["push", "-q", "origin", "main", branch]);
        Self {
            tree: Arc::new(TreeTemplate::capture(root.path())),
            remote: remote.display().to_string(),
            original_base,
            committed,
            base,
            head,
        }
    }

    /// Write this fixture's own `repo` and `origin.git` under `root`, with its
    /// origin URL rewritten to that remote.
    fn write(&self, root: &Path) {
        self.tree.write(root);
        let config = root.join("repo/.git/config");
        let text = std::fs::read_to_string(&config).unwrap();
        assert!(
            text.contains(&self.remote),
            "template origin rewrite names its remote"
        );
        let remote = root.join("origin.git");
        std::fs::write(
            config,
            text.replace(&self.remote, &remote.display().to_string()),
        )
        .unwrap();
    }
}

pub(super) struct Fixture {
    pub(super) _root: TempDir,
    pub(super) repo: PathBuf,
    pub(super) runtime: Run,
    pub(super) task: String,
    pub(super) source: JobRun,
    pub(super) state: PipelineState,
    pub(super) branch: String,
    pub(super) head: String,
    pub(super) base: String,
    pub(super) answer: PathBuf,
    _env: orbit_common::test_env::ScopedEnv,
}

impl Fixture {
    pub(super) fn new() -> Self {
        Self::with_policy("none")
    }

    pub(super) fn build_with_command(
        timing: &str,
        agent: bool,
        number: &str,
        refs: Vec<ExternalRef>,
        command: &str,
    ) -> Self {
        Self::build_shaped(
            timing,
            agent,
            number,
            refs,
            command,
            false,
            ConfigExtra::default(),
        )
    }

    /// `drained` takes the PR-mode, assessed shape of [`Self::drained`].
    pub(super) fn handoff(drained: bool) -> Self {
        Self::build_shaped(
            "before-landing",
            false,
            "17",
            Vec::new(),
            "test ! -f qa-inventory.txt || test -f qa-fixed.txt",
            drained,
            ConfigExtra::default(),
        )
    }

    /// A workspace whose medium complexity pool holds a Claude crew and a
    /// Codex crew, for a scenario that gates the Claude provider.
    pub(super) fn with_medium_pool() -> Self {
        Self::build_shaped(
            "none",
            false,
            "17",
            Vec::new(),
            "true",
            false,
            ConfigExtra {
                workflow: "medium_complexity_crews = [\"gated\", \"open\"]\n",
                crews: concat!(
                    "[crews.gated]\nprovider = \"claude\"\n",
                    "model = \"gated-model\"\nbackend = \"cli\"\n",
                    "[crews.open]\nprovider = \"codex\"\n",
                    "model = \"open-model\"\nbackend = \"cli\"\n",
                ),
            },
        )
    }

    pub(super) fn with_policy(timing: &str) -> Self {
        Self::build(timing, false, "17", Vec::new())
    }

    pub(super) fn publication() -> Self {
        Self::build("none", false, "4818", Vec::new())
    }

    pub(super) fn as_agent() -> Self {
        Self::build("none", true, "17", Vec::new())
    }

    pub(super) fn with_historical_pr() -> Self {
        let fixture = Self::build(
            "none",
            false,
            "4817",
            vec![ExternalRef {
                system: "github-pr".into(),
                id: "4805".into(),
                url: Some("https://github.com/owner/repository/pull/4805".into()),
            }],
        );
        // The old PR is closed; recovery must observe the authenticated current
        // publication rather than choosing a task ref by order or open status.
        std::fs::write(fixture._root.path().join("bin/gh"), format!(
            "#!/bin/sh\ncase \"$1 $2 $3\" in\n'pr view 4817') cat '{}' ;;\n'pr view 4805') echo '{{\"number\":4805,\"state\":\"CLOSED\",\"url\":\"https://github.com/owner/repository/pull/4805\"}}' ;;\n*) exit 99 ;;\nesac\n",
            fixture.answer.display()
        )).unwrap();
        fixture
    }

    fn build(timing: &str, agent: bool, number: &str, refs: Vec<ExternalRef>) -> Self {
        Self::build_with_command(timing, agent, number, refs, "true")
    }

    /// A PR-mode workspace whose task declares `source.txt` as its footprint
    /// and is assessed, so the drain's admission and readiness judge it.
    pub(super) fn drained() -> Self {
        Self::build_shaped(
            "none",
            false,
            "17",
            Vec::new(),
            "true",
            true,
            ConfigExtra::default(),
        )
    }

    fn build_shaped(
        timing: &str,
        agent: bool,
        number: &str,
        refs: Vec<ExternalRef>,
        command: &str,
        drained: bool,
        extra: ConfigExtra,
    ) -> Self {
        crate::scenarios::require_isolated_mutable_fixture("source_repair::Fixture::build_shaped");
        let ConfigExtra {
            workflow: workflow_extra,
            crews: crews_extra,
        } = extra;
        let command = serde_json::to_string(command).unwrap();
        // Receipt authentication compares the canonical checkout again after the
        // worktree is gone, when only the recorded spelling is left, so the
        // root must be spelled physically.
        let root = TempDir::new_in(bulk_root()).unwrap();
        let repo = root.path().join("repo");
        let global = root.path().join("global");
        orbit_common::test_env::harden_dir_chain(root.path(), "global/state");
        std::fs::create_dir_all(repo.join(".orbit")).unwrap();
        let review = match timing {
            "before-landing" => "timing = \"before_landing\"",
            "before-pr" => "timing = \"before_pr\"",
            _ => "timing = \"off\"",
        };
        let fixture_crew = "[crews.fixture]\nprovider = \"codex\"\nmodel = \"fixture-model\"\n";
        let config = format!(
            "{fixture_crew}[workflow]\ndefault_crew = \"fixture\"\n\
             required_validation_commands = [{command}]\n{workflow_extra}\
             [workflow.purpose_crews]\nreview = [\"fixture\"]\n[review]\n{review}\n{crews_extra}"
        );
        std::fs::write(repo.join(".orbit/config.toml"), config).unwrap();
        let jobs = global.join("resources/jobs");
        let activities = global.join("resources/activities");
        std::fs::create_dir_all(&jobs).unwrap();
        std::fs::create_dir_all(&activities).unwrap();
        for name in [
            "worktree_setup",
            "candidate_resume",
            "git_commit",
            "git_rebase",
            "pr_prepare",
            "git_push",
            "pr_open",
            "pr_complete",
            "pr_promote",
            "review_gate_settle",
            "candidate_validate",
            "pr_failure_handoff",
        ] {
            std::fs::copy(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join(format!("assets/activities/{name}.yaml")),
                activities.join(format!("{name}.yaml")),
            )
            .unwrap();
        }
        let yaml = "schemaVersion: 2\nkind: Job\nmetadata:\n  name: task_pr_pipeline\nspec:\n  state: enabled\n  task_delivery: {}\n  steps:\n    - {id: worktree, target: 'activity:worktree_setup'}\n    - {id: commit, target: 'activity:git_commit'}\n    - {id: prepare_branch, target: 'activity:pr_prepare'}\n    - {id: sync_base, target: 'activity:git_rebase'}\n    - {id: push, target: 'activity:git_push'}\n    - {id: pr_open, target: 'activity:pr_open'}\n    - {id: resume_candidate, target: 'activity:candidate_resume'}\n    - {id: complete_pr, target: 'activity:pr_complete'}\n";
        std::fs::write(jobs.join("task_pr_pipeline.yaml"), yaml).unwrap();
        crate::fixture_template::seed_store(&global);
        let runtime = orbit_core::runtime::with_automation_execution_location(
            if drained {
                orbit_core::runtime::with_host_resource_probe(
                    orbit_core::composition::from_roots_with_binding(
                        &global,
                        &repo.join(".orbit"),
                        WorkspaceRuntimeBinding {
                            logical_workspace_id: "ws_published".into(),
                            task_partition_id: "ws_published".into(),
                            owner_machine_id: None,
                            checkout_role: None,
                            repo_root: repo.clone(),
                            ship_mode: ShipMode::Pr,
                            base_branch: Some("main".into()),
                        },
                    )
                    .unwrap(),
                    PressureProbe::calm(),
                )
            } else {
                orbit_core::composition::from_roots(&global, &repo.join(".orbit")).unwrap()
            },
            Some(ExecutionLocation {
                machine_id: "hm_fixture".into(),
                machine_name: None,
            }),
        );
        let task = task::add_task(
            &runtime,
            TaskAddParams {
                external_refs: refs,
                title: "Published repair".into(),
                description: "Repair remaining compiler error".into(),
                acceptance_criteria: vec!["Continue the same PR".into()],
                plan: "Repair the observed failure".into(),
                status: Some(TaskStatus::Backlog),
                context_files: if drained {
                    vec!["file:source.txt".into()]
                } else {
                    Vec::new()
                },
                complexity: if drained {
                    TaskComplexity::Medium
                } else {
                    TaskAddParams::default().complexity
                },
                ..Default::default()
            },
        )
        .unwrap()
        .id;
        // Opening the runtime and adding the task read no Git state, so the
        // checkout can follow the task whose id names its branch.
        let branch = format!("orbit/{task}-source");
        let checkout = SourceCheckout::for_branch(&branch);
        checkout.write(root.path());
        if drained {
            // `git remote -v` reports origin after its rewrite to the bare
            // remote; PR admission needs one remote naming a forge host,
            // which nothing fetches from or pushes to.
            git(
                &repo,
                &[
                    "remote",
                    "add",
                    "forge",
                    "https://github.com/owner/forge.git",
                ],
            );
        }
        let SourceCheckout {
            original_base,
            committed,
            base,
            head,
            ..
        } = (*checkout).clone();
        let mut source = orbit_core::test_support::EngineHost::new(&runtime)
            .insert_job_run(
                "task_pr_pipeline",
                1,
                Utc::now(),
                Some(json!({"task_ids":[task],"completion":"done","auto_fix":true})),
                None,
            )
            .unwrap();
        source.state = JobRunState::Cancelled;
        source.finished_at = Some(Utc::now());
        complete_terminal_timing(&mut source);
        let mut state = PipelineState::new(
            source.run_id.clone(),
            source.job_id.clone(),
            source.input.clone().unwrap(),
        );
        for (index, id, output) in [
            (
                0,
                "worktree",
                json!({"head_ref":branch,"base_sha":original_base,"job_run_id":source.run_id}),
            ),
            (
                1,
                "commit",
                json!({"phase":"commit","decision":"performed","committed":true,"task_id":task,"job_run_id":source.run_id,"base_sha":original_base,"commit_sha":committed}),
            ),
            (
                2,
                "prepare_branch",
                json!({"phase":"prepare","base":"main","base_ref":"origin/main","base_sha":base,"head":branch,"head_sha":committed,"remote_sha":null,"sync_required":true}),
            ),
            (
                3,
                "sync_base",
                json!({"phase":"rebase","base":"main","base_ref":"origin/main","base_sha":base,"head":branch,"head_sha_before":committed,"head_sha":head,"rewritten":true,"remote_sha_before":null}),
            ),
            (
                4,
                "push",
                json!({"phase":"push","local_sha":head,"branch":branch,"remote_sha_before":null}),
            ),
            (
                5,
                "pr_open",
                json!({"phase":"pr_open","pr_number":number,"head":branch,"base":"main","base_ref":"origin/main","base_sha":base,"pr_url":format!("https://github.com/owner/repository/pull/{number}")}),
            ),
        ] {
            state.record_step(index, JobRunState::Success, Some(output.clone()), None);
            state.record_pipeline_output(id, output);
            orbit_core::test_support::EngineHost::new(&runtime)
                .complete_job_run_step(
                    &source.run_id,
                    &JobRunStepParams {
                        step_index: index as usize,
                        target_type: JobTargetType::Activity,
                        target_id: id.into(),
                        state: JobRunState::Success,
                        started_at: source.created_at,
                        finished_at: Utc::now(),
                        duration_ms: Some(1),
                        exit_code: Some(0),
                        lock_wait_ms: None,
                        agent_response_json: None,
                        error_code: None,
                        error_message: None,
                    },
                )
                .unwrap();
        }
        state.compact_for_terminal(JobRunState::Cancelled);
        runtime
            .stored()
            .sqlite_store()
            .unwrap()
            .write(|tx| {
                tx.job_run()
                    .put(&runtime.base().workspace_id().unwrap(), &source, None)
            })
            .unwrap();
        orbit_core::app::run::write_run_state(runtime.stored(), &source.run_id, &state).unwrap();
        orbit_core::test_support::EngineHost::new(&runtime)
            .apply_task_automation_update(
                &task,
                TaskAutomationUpdate {
                    status: Some(TaskStatus::Review),
                    job_run_id: Some(source.run_id.clone()),
                    external_refs: vec![ExternalRef {
                        system: "github-pr".into(),
                        id: number.into(),
                        url: Some(format!("https://github.com/owner/repository/pull/{number}")),
                    }],
                    ..Default::default()
                },
            )
            .unwrap();
        let answer = root.path().join("pr.json");
        let pr_answer = json!({
            "number": number.parse::<u64>().unwrap(),
            "state": "OPEN",
            "headRefName": branch,
            "headRefOid": head,
            "baseRefName": "main",
            "baseRefOid": base,
            "baseRef": { "target": { "oid": base } },
            "url": format!("https://github.com/owner/repository/pull/{number}"),
            "autoMergeRequest": null,
            "mergedAt": null,
            "mergeCommit": null,
            "mergeable": "MERGEABLE",
            "mergeStateStatus": "BLOCKED",
            "statusCheckRollup": [],
            "reviewDecision": "",
            "isDraft": true,
        });
        std::fs::write(&answer, pr_answer.to_string()).unwrap();
        let bin = root.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let gh = bin.join("gh");
        std::fs::write(
            &gh,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n[ \"$1 $2 $3\" = \"pr view {number}\" ] || exit 99\ncat '{}'\n",
                root.path().join("gh-calls").display(),
                answer.display()
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        )))
        .unwrap();
        let env = orbit_common::test_env::scoped([
            ("PATH", Some(path.to_str().unwrap())),
            ("ORBIT_OPERATOR", Some("1")),
            ("ORBIT_AGENT_MODEL", agent.then_some("codex")),
        ]);
        install_held_worker(root.path());
        Self {
            _root: root,
            repo,
            runtime: orbit_core::test_support::with_runtime_env(
                runtime,
                orbit_common::Env::capture(),
            ),
            task,
            source,
            state,
            branch,
            head,
            base,
            answer,
            _env: env,
        }
    }

    /// The refusal a deterministic action returns instead of a result.
    pub(super) fn action_error(&self, name: &str, input: Value) -> String {
        execute_deterministic_action(
            &self.action_host(name, &input),
            name,
            &json!({}),
            &input,
            false,
            &HashMap::new(),
            None,
        )
        .expect_err(name)
        .to_string()
    }

    fn action_host(&self, name: &str, input: &Value) -> orbit_core::test_support::EngineHost<'_> {
        let host = orbit_core::test_support::EngineHost::new(&self.runtime);
        // A resumed delivery keeps the checkout owner's job_run_id.
        // The dispatcher supplies the executing worker separately as run_id.
        if matches!(
            name,
            "git_commit"
                | "git_rebase"
                | "git_push"
                | "pr_failure_handoff"
                | "pr_open"
                | "pr_complete"
        ) && let Some(id) = input
            .get("run_id")
            .or_else(|| input.get("job_run_id"))
            .and_then(Value::as_str)
        {
            return host.with_run_id(id);
        }
        host
    }

    /// Require review before a pull request and reopen the runtime on that
    /// configuration. The store is unchanged.
    pub(super) fn require_review_before_pr(&mut self) {
        self.reconfigure(|text| text.replace("timing = \"off\"", "timing = \"before_pr\""));
    }

    /// Admit final recovery on this fixture's runtime: give it a crew pool
    /// and reopen the runtime on that configuration.
    pub(super) fn enable_final_recovery(&mut self) {
        self.reconfigure(|text| {
            text.replacen(
                "[workflow.purpose_crews]\n",
                "[workflow.purpose_crews]\nfinal_recovery = [\"fixture\"]\n",
                1,
            )
        });
    }

    /// Configure a human crew, which holds the decisions Orbit raises, and
    /// reopen the runtime on that configuration.
    pub(super) fn add_human_crew(&mut self) {
        self.reconfigure(|text| format!("{text}\n[crews.dk]\nkind = \"human\"\n"));
    }

    /// Make the fixture crew read `entry` (`NAME=SOURCE`) from the launching
    /// environment, and reopen the runtime on that configuration. A crew's
    /// `env` is read only from the global config.
    pub(super) fn set_crew_env(&mut self, entry: &str) {
        let global = self._root.path().join("global");
        std::fs::create_dir_all(&global).unwrap();
        std::fs::write(
            global.join("config.toml"),
            format!("[crews.fixture]\nenv = [\"{entry}\"]\n"),
        )
        .unwrap();
        self.reconfigure(|text| text);
    }

    /// Replace the workspace's required validation list with `commands` (a
    /// TOML array) and reopen the runtime on that configuration.
    pub(super) fn require_commands(&mut self, commands: &str) {
        self.reconfigure(|text| {
            text.lines()
                .map(|line| {
                    if line.starts_with("required_validation_commands = ") {
                        format!("required_validation_commands = {commands}")
                    } else {
                        line.to_string()
                    }
                })
                .collect::<Vec<_>>()
                .join("\n")
                + "\n"
        });
    }

    /// Replace only isolated fixture evidence, including deliberately inconsistent refs.
    pub(super) fn replace_refs(&self, refs: Vec<ExternalRef>) {
        use orbit_store::maintenance::task_registry::{TaskRegistryStore, task_registry_path};
        let registry =
            TaskRegistryStore::open(&task_registry_path(&self.runtime.base().global_root()))
                .unwrap();
        orbit_store::CoordinatedWorkspaceBackends::workspace_coordinated_backends(
            registry,
            self.runtime.base().workspace_id().unwrap(),
            self.runtime.stored().sqlite_store().unwrap().clone(),
        )
        .unwrap()
        .task
        .document
        .update_task_document(
            &self.task,
            orbit_store::contract::TaskDocumentUpdateParams {
                actor: "fixture".into(),
                external_refs: Some(refs),
                ..Default::default()
            },
        )
        .unwrap();
    }

    /// Model the durable host checkpoints after a reviewer correction was published.
    pub(super) fn publish_review(&mut self, landing: bool) {
        let implementation = self.head.clone();
        std::fs::write(self.repo.join("review.txt"), "reviewer correction\n").unwrap();
        git(&self.repo, &["add", "review.txt"]);
        git(&self.repo, &["commit", "-qm", "review: correct candidate"]);
        self.head = git(&self.repo, &["rev-parse", "HEAD"]);
        git(&self.repo, &["push", "-q", "origin", &self.branch]);
        let mut answer: Value =
            serde_json::from_slice(&std::fs::read(&self.answer).unwrap()).unwrap();
        answer["headRefOid"] = json!(self.head);
        std::fs::write(&self.answer, answer.to_string()).unwrap();
        let settle = if landing {
            "landing_review_gate_settle"
        } else {
            "review_gate_settle"
        };
        let validate = if landing {
            "landing_review_validate"
        } else {
            "review_validate"
        };
        self.state.pipeline[settle] = json!({"gate":"passed","reviewer_fixed":true,
            "implementation_head_sha":implementation,"reviewed_head_sha":self.head,"reviewed_base_sha":self.base});
        // A workspace that requires no command keeps the host's own output:
        // the reviewer revalidation observes and attributes, but runs nothing.
        self.state.pipeline[validate] = if self
            .runtime
            .base()
            .workflow_required_validation_commands()
            .is_empty()
        {
            self.action(
                "candidate_validate",
                json!({"job_run_id":self.source.run_id,"completed_task_ids":[self.task],
                    "workspace_path":self.repo,"base_sha":self.base,
                    "ownership_base_sha":implementation}),
            )
        } else {
            json!({"phase":"validate","decision":"passed","branch":self.branch,
                "tested_head":self.head})
        };
        if landing {
            self.state.pipeline["landing_push"] = json!({"phase":"push","branch":self.branch,
                "local_sha":self.head,"remote_sha_before":implementation});
        } else {
            self.state.pipeline["push"]["local_sha"] = json!(self.head);
        }
        let path = self
            ._root
            .path()
            .join("global/resources/jobs/task_pr_pipeline.yaml");
        let mut job: Value =
            serde_yaml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let steps = job["spec"]["steps"].as_array_mut().unwrap();
        let offset = if landing {
            steps
                .iter()
                .position(|step| step["id"] == "pr_open")
                .unwrap()
                + 1
        } else {
            steps.iter().position(|step| step["id"] == "push").unwrap()
        };
        steps.insert(
            offset,
            json!({"id":settle,"target":"activity:review_gate_settle"}),
        );
        steps.insert(offset + 1, json!({"id":validate,"target":"activity:candidate_validate",
            "default_input":{"ownership_base_sha":format!("{{{{ steps.{settle}.output.implementation_head_sha }}}}")}}));
        if landing {
            steps.insert(
                offset + 2,
                json!({"id":"landing_push","target":"activity:git_push",
                "default_input":{"lease_remote_sha":"{{ steps.push.output.local_sha }}",
                    "pr_number":"{{ steps.pr_open.output.pr_number }}"}}),
            );
        }
        self.state.step_states.clear();
        self.state.step_outputs.clear();
        self.state.step_output_pointers.clear();
        for (index, step) in steps.iter().enumerate() {
            let id = step["id"].as_str().unwrap();
            if let Some(output) = self.state.pipeline.get(id).cloned() {
                self.state
                    .record_step(index as u32, JobRunState::Success, Some(output), None);
                orbit_core::test_support::EngineHost::new(&self.runtime)
                    .complete_job_run_step(
                        &self.source.run_id,
                        &JobRunStepParams {
                            step_index: index,
                            target_type: JobTargetType::Activity,
                            target_id: id.into(),
                            state: JobRunState::Success,
                            started_at: self.source.created_at,
                            finished_at: Utc::now(),
                            duration_ms: Some(1),
                            exit_code: Some(0),
                            lock_wait_ms: None,
                            agent_response_json: None,
                            error_code: None,
                            error_message: None,
                        },
                    )
                    .unwrap();
            }
        }
        self.state.compact_for_terminal(JobRunState::Cancelled);
        std::fs::write(path, serde_yaml::to_string(&job).unwrap()).unwrap();
        orbit_core::app::run::write_run_state(
            self.runtime.stored(),
            &self.source.run_id,
            &self.state,
        )
        .unwrap();
    }

    pub(super) fn request(&self, action: &str) -> Value {
        json!({"id":self.source.run_id,"source_repair":{"action":action,"task_id":self.task}})
    }

    pub(super) fn inspect(&self) -> Value {
        orbit_core::adapter::tool_execution::run_tool_as_human(
            &self.runtime,
            "orbit.workflow.run.resume",
            self.request("inspect"),
        )
        .unwrap()["binding"]
            .clone()
    }

    pub(super) fn submit(&self, binding: Value) -> Value {
        let mut input = self.request("submit");
        input["source_repair"]["binding"] = binding;
        input["source_repair"]["request_key"] = json!("repair-1");
        input["source_repair"]["diagnosis"] = json!(
            "CI run 42/job 7: compiler error E0603 on the published head. Repair its visibility without replacing this PR."
        );
        input
    }

    /// End the run's stand-in worker and wait for the run to settle. A run
    /// whose worker exits without finishing it is interrupted, so a test that
    /// drives the run by hand calls [`Self::start_actions`] instead.
    pub(super) fn wait(&self, id: &str) {
        std::fs::write(self._root.path().join(format!("release-{id}")), "").unwrap();
        let waited = orbit_core::app::run::wait_pipeline_runs(
            &self.runtime,
            &[id.into()],
            10,
            1,
            Some("test"),
        )
        .unwrap();
        assert_eq!(
            waited.results.len(),
            1,
            "pipeline wait for {id} must report exactly one entry: {:?}",
            waited.results
        );
        for entry in &waited.results {
            assert!(
                entry.status != PipelineWaitStatus::Timeout && entry.status.is_settled(),
                "pipeline run {} did not settle before the wait returned: \
                 status={} error={:?}; a timed-out or unsettled substitute worker \
                 must not proceed to start_actions as if it had exited and been joined",
                entry.run_id,
                entry.status,
                entry.error
            );
        }
    }

    /// The harness now drives this admitted run's host actions in-process as
    /// its worker, while the stand-in worker stays alive.
    pub(super) fn start_actions(&self, id: &str) {
        let mut run =
            orbit_core::app::run::show_job_run_observed(self.runtime.stored(), id).unwrap();
        run.state = JobRunState::Running;
        run.started_at = Some(Utc::now());
        run.finished_at = None;
        run.pid = Some(std::process::id());
        self.runtime
            .stored()
            .sqlite_store()
            .unwrap()
            .write(|tx| {
                tx.job_run()
                    .put(&self.runtime.base().workspace_id().unwrap(), &run, None)
            })
            .unwrap();
    }

    pub(super) fn action(&self, name: &str, input: Value) -> Value {
        if name.starts_with("review_gate_") {
            orbit_core::test_support::EngineHost::new(&self.runtime)
                .run_deterministic(name, &json!({}), &input, Default::default())
                .unwrap()
        } else {
            execute_deterministic_action(
                &self.action_host(name, &input),
                name,
                &json!({}),
                &input,
                false,
                &HashMap::new(),
                None,
            )
            .unwrap_or_else(|error| panic!("{name}: {error}"))
        }
    }

    pub(super) fn assert_original(&self) {
        assert_eq!(
            orbit_core::app::run::show_job_run_observed(self.runtime.stored(), &self.source.run_id)
                .unwrap()
                .state,
            self.source.state
        );
        assert_eq!(
            orbit_core::app::run::read_run_state(self.runtime.stored(), &self.source.run_id)
                .unwrap()
                .unwrap(),
            self.state
        );
    }

    /// Rewrite the fixture's config with `edit` and reopen the runtime on it.
    fn reconfigure(&mut self, edit: impl FnOnce(String) -> String) {
        let config = self.repo.join(".orbit/config.toml");
        let text = edit(std::fs::read_to_string(&config).unwrap());
        std::fs::write(&config, text).unwrap();
        self.runtime = orbit_core::runtime::with_automation_execution_location(
            orbit_core::composition::from_roots(
                &self._root.path().join("global"),
                &self.repo.join(".orbit"),
            )
            .unwrap(),
            Some(ExecutionLocation {
                machine_id: "hm_fixture".into(),
                machine_name: None,
            }),
        );
    }
}

/// Gives a terminal run the duration that finalization writes beside
/// `finished_at`. A run saved with `finished_at` alone is repaired by the next
/// history read, and that write changes its evidence digest under a binding
/// already taken, so the scenario would test a state finalization does not write.
pub(super) fn complete_terminal_timing(run: &mut JobRun) {
    if !run.state.is_terminal() || run.duration_ms.is_some() {
        return;
    }
    if let (Some(finished), Some(started)) = (run.finished_at, run.started_at) {
        run.duration_ms = Some(
            finished
                .signed_duration_since(started)
                .num_milliseconds()
                .max(0) as u64,
        );
    }
}

pub(super) fn git(repo: &Path, args: &[&str]) -> String {
    let output = crate::git_test_support::command()
        .current_dir(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().into()
}

/// Run `operation` on a source clock that does not advance. Review proof reads
/// git under a wall-clock budget that a loaded test host can overrun, and these
/// scenarios assert verdicts, not that budget.
pub(super) fn with_steady_source_clock<T>(operation: impl FnOnce() -> T) -> T {
    let now = std::time::Instant::now();
    orbit_core::test_support::with_delivery_source_clock(move || now, operation)
}

/// The commit `branch` names on the fixture's origin, read through its
/// rewritten URL, which must reach this fixture's own bare remote.
fn origin_head(f: &Fixture) -> String {
    assert_eq!(
        git(&f.repo, &["ls-remote", "--get-url", "origin"]),
        f._root.path().join("origin.git").display().to_string(),
        "a fixture's origin must resolve to its own remote"
    );
    let refs = git(&f.repo, &["ls-remote", "origin", &f.branch]);
    refs.split_whitespace()
        .next()
        .unwrap_or_default()
        .to_string()
}

/// A fixture's commit and push stay in its own checkout and remote: the next
/// fixture from the same template starts from the unpublished candidate.
fn a_published_review_stays_in_its_own_checkout_and_remote() {
    let mut first = Fixture::new();
    first.publish_review(false);
    assert_eq!(origin_head(&first), first.head);
    let (branch, published) = (first.branch.clone(), first.head.clone());
    drop(first);
    let second = Fixture::new();
    assert_eq!(branch, second.branch, "both copy one template");
    assert_ne!(
        published,
        git(&second.repo, &["rev-parse", "HEAD"]),
        "an earlier fixture's commit reached the next checkout"
    );
    assert_eq!(
        origin_head(&second),
        second.head,
        "an earlier fixture's push reached this fixture's remote"
    );
    assert_eq!(git(&second.repo, &["rev-parse", "HEAD"]), second.head);
    assert!(!second.repo.join("review.txt").exists());
}

/// Runs after the publishing row in the same child process, so it observes any
/// commit that reached the shared template instead of the row's copy.
fn a_later_fixture_starts_from_the_published_candidate() {
    let f = Fixture::new();
    assert_eq!(git(&f.repo, &["rev-parse", "HEAD"]), f.head);
    assert_eq!(
        origin_head(&f),
        f.head,
        "an earlier row's push reached the shared checkout template"
    );
    assert_eq!(git(&f.repo, &["status", "--porcelain"]), "");
    assert!(!f.repo.join("review.txt").exists());
}

crate::scenario_table!(
    checkout_template_isolation_scenarios,
    a_published_review_stays_in_its_own_checkout_and_remote,
    a_later_fixture_starts_from_the_published_candidate,
);

/// A stand-in worker that stays alive while the test runs, so a run the test
/// drives by hand is not marked interrupted under it. [`Fixture::wait`] ends
/// one run's worker.
pub(super) fn install_held_worker(root: &Path) {
    install_held_worker_after(root, "", "");
}

/// [`install_held_worker`] running `preamble` first, which reads `arg` as `$3`.
pub(super) fn install_held_worker_after(root: &Path, preamble: &str, arg: &str) {
    let script = format!(
        "{preamble}while kill -0 {} 2>/dev/null && [ -d \"$1\" ] && [ ! -e \"$1/release-$2\" ]; do sleep 0.05; done",
        std::process::id()
    );
    orbit_core::test_support::install_substitute_pipeline_worker([
        "sh".to_string(),
        "-c".to_string(),
        script,
        "held-worker".to_string(),
        root.to_string_lossy().into_owned(),
        "{run_id}".to_string(),
        arg.to_string(),
    ]);
}
