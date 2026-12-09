//! [ORB-34199] Post-synchronization build checks.
//!
//! A rebase onto new base commits can merge cleanly and still leave a tree
//! that no longer builds, and the required list may not compile anything.
//! With `base_synchronized` set, `candidate_validate` runs
//! `workflow.post_sync_check_commands` ahead of the required list and fails
//! with the check's output; a candidate synchronization left alone pays for
//! no check. Each command appends its name to a trace outside the checkout.

use super::*;

const RUN: &str = "jrun-post-sync-check";

const TASK: &str = "T-POST-SYNC";

/// A run's checkout holding one candidate file, validated through the shipped
/// `candidate_validate` action. The check "fails to compile" only when the
/// candidate's `lib.rs` and a base-introduced `base.rs` meet, as in a
/// candidate that builds on its own base and on the new one, but not together.
struct Candidate {
    fixture: Fixture,
    host: LifecycleHost,
    checkout: Checkout,
    base_sha: String,
    trace: PathBuf,
    /// The post-sync check command, for a required list that also names it.
    check: String,
    /// A required-only command that always fails, after tracing itself.
    guard: String,
}

impl Candidate {
    fn new() -> Self {
        let fixture = Fixture::new();
        let host = LifecycleHost::new(&fixture.repo);
        host.add_task(TASK, TaskStatus::Backlog);
        let setup = action(&host, "worktree_setup", &setup_input(&[TASK], RUN)).unwrap();
        let checkout = Checkout::from_setup(&setup);
        let trace = fixture.root.path().join("validation-trace");
        let check = format!(
            "printf 'check\\n' >> '{}'; if [ -f lib.rs ] && [ -f base.rs ]; then \
             echo 'error[E0063]: missing field in lib.rs' >&2; exit 1; fi",
            trace.display()
        );
        let required = format!("printf 'required\\n' >> '{}'", trace.display());
        let guard = format!("printf 'guard\\n' >> '{}'; exit 1", trace.display());
        host.set_required_commands(&[&required]);
        host.set_post_sync_checks(&[&check]);
        commit_file(&checkout.path, "lib.rs", "fn feature() {}\n");
        Self {
            fixture,
            host,
            checkout,
            base_sha: setup["base_sha"].as_str().unwrap().to_string(),
            trace,
            check,
            guard,
        }
    }

    fn validate(&self, base_synchronized: Option<bool>) -> Result<Value, OrbitError> {
        self.validate_from(base_synchronized, None)
    }

    /// Validate with the re-review's `ownership_base_sha` pinned to the head
    /// the reviewer began on.
    fn validate_from(
        &self,
        base_synchronized: Option<bool>,
        ownership_base_sha: Option<&str>,
    ) -> Result<Value, OrbitError> {
        let mut input = json!({
            "job_run_id": RUN, "completed_task_ids": [TASK],
            "workspace_path": self.checkout.path,
            "base_ref": BASE, "base_sha": self.base_sha,
        });
        if let Some(head) = ownership_base_sha {
            input["ownership_base_sha"] = json!(head);
        }
        if let Some(synchronized) = base_synchronized {
            input["base_synchronized"] = json!(synchronized);
        }
        action(&self.host, "candidate_validate", &input)
    }

    /// The commands that ran since the last call, in order.
    fn take_trace(&self) -> Vec<String> {
        let trace = fs::read_to_string(&self.trace).unwrap_or_default();
        fs::write(&self.trace, "").unwrap();
        trace.lines().map(str::to_string).collect()
    }

    /// The durable log at `validation/{RUN}/{index}.json`.
    fn log(&self, index: usize) -> Value {
        let artifacts = self.host.artifacts.lock().unwrap();
        let path = format!("validation/{RUN}/{index}.json");
        let log = artifacts[TASK]
            .iter()
            .find(|artifact| artifact.path == path)
            .unwrap_or_else(|| panic!("missing durable validation evidence at {path}"));
        serde_json::from_slice::<Value>(&log.content).unwrap()
    }

    fn tree(&self) -> String {
        git(&self.checkout.path, &["rev-parse", "HEAD^{tree}"])
    }

    /// The base gains `file`, and the candidate is rebased onto it.
    fn rebase_onto_new_base(&mut self, file: &str) {
        self.base_sha = commit_file(&self.fixture.repo, file, "fn base() {}\n");
        git(&self.checkout.path, &["rebase", "-q", BASE]);
    }
}

/// A clean rebase whose result no longer builds fails validation with the
/// compiler's output, and the required list never runs on the broken tree.
fn a_rebase_that_breaks_the_build_fails_validation() {
    isolated_in(
        module_path!(),
        "a_rebase_that_breaks_the_build_fails_validation",
        || {
            let mut candidate = Candidate::new();
            candidate.rebase_onto_new_base("base.rs");
            let error = candidate
                .validate(Some(true))
                .expect_err("the rebased tree does not build");
            assert!(error.to_string().contains("E0063"), "{error}");
            assert_eq!(candidate.take_trace(), ["check", "check"]);
        },
    );
}

/// A synchronization that kept the build working runs the check once, then the
/// required list.
fn a_rebase_that_still_builds_runs_the_check_before_the_required_list() {
    isolated_in(
        module_path!(),
        "a_rebase_that_still_builds_runs_the_check_before_the_required_list",
        || {
            let mut candidate = Candidate::new();
            fs::remove_file(candidate.checkout.path.join("lib.rs")).unwrap();
            git(&candidate.checkout.path, &["commit", "-qam", "drop lib"]);
            commit_file(&candidate.checkout.path, "other.rs", "fn other() {}\n");
            candidate.rebase_onto_new_base("base.rs");
            let output = candidate.validate(Some(true)).expect("the tree builds");
            assert_eq!(candidate.take_trace(), ["check", "required"], "{output}");
        },
    );
}

/// With no new base commits (`base_synchronized` false or absent) the same
/// tree runs no check, so the compile cost is not added.
fn an_unsynchronized_candidate_runs_no_check() {
    isolated_in(
        module_path!(),
        "an_unsynchronized_candidate_runs_no_check",
        || {
            let mut candidate = Candidate::new();
            candidate.rebase_onto_new_base("base.rs");
            for flag in [Some(false), None] {
                candidate
                    .validate(flag)
                    .expect("only the required list runs");
                assert_eq!(candidate.take_trace(), ["required"]);
            }
        },
    );
}

/// A check the required list also names runs once, at its post-sync position
/// ahead of the required-only commands, so a failing required guard listed
/// first cannot hide the compiler's diagnosis.
fn an_overlapping_check_runs_first_and_once() {
    isolated_in(
        module_path!(),
        "an_overlapping_check_runs_first_and_once",
        || {
            let mut candidate = Candidate::new();
            let (check, guard) = (candidate.check.clone(), candidate.guard.clone());
            candidate.host.set_required_commands(&[&guard, &check]);
            candidate.rebase_onto_new_base("base.rs");
            let error = candidate
                .validate(Some(true))
                .expect_err("the rebased tree does not build");
            assert!(error.to_string().contains("E0063"), "{error}");
            assert!(!candidate.take_trace().contains(&"guard".to_string()));

            // Repeated required entries collapse into the one post-sync run.
            fs::remove_file(candidate.checkout.path.join("lib.rs")).unwrap();
            git(&candidate.checkout.path, &["commit", "-qam", "drop lib"]);
            let required = format!("printf 'required\\n' >> '{}'", candidate.trace.display());
            candidate
                .host
                .set_required_commands(&[&check, &required, &check]);
            candidate.validate(Some(true)).expect("the tree builds");
            assert_eq!(candidate.take_trace(), ["check", "required"]);
        },
    );
}

/// A re-review round that passed without a repair leaves the head it began
/// on: unrewritten, it adds no build [ORB-34289]; rewritten, it still runs
/// the post-sync check before the required list.
fn a_repair_free_re_review_head_builds_only_when_rewritten() {
    isolated_in(
        module_path!(),
        "a_repair_free_re_review_head_builds_only_when_rewritten",
        || {
            let mut candidate = Candidate::new();
            candidate.rebase_onto_new_base("base.rs");
            let head = git(&candidate.checkout.path, &["rev-parse", "HEAD"]);
            for flag in [Some(false), None] {
                let output = candidate
                    .validate_from(flag, Some(&head))
                    .expect("an unchanged head runs nothing");
                assert_eq!(output["decision"], "skipped_unchanged_candidate");
                assert!(candidate.take_trace().is_empty());
            }
            let error = candidate
                .validate_from(Some(true), Some(&head))
                .expect_err("a rewritten head runs the failing post-sync check");
            assert!(error.to_string().contains("E0063"), "{error}");
        },
    );
}

/// An unchanged base keeps the required list as written, overlap included.
fn an_unsynchronized_candidate_keeps_the_required_order() {
    isolated_in(
        module_path!(),
        "an_unsynchronized_candidate_keeps_the_required_order",
        || {
            let candidate = Candidate::new();
            let (check, guard) = (candidate.check.clone(), candidate.guard.clone());
            candidate.host.set_required_commands(&[&check, &guard]);
            candidate
                .validate(Some(false))
                .expect_err("the guard fails after the check");
            // A failing command is re-run once to classify it, so only the
            // order of first runs is the contract.
            let trace = candidate.take_trace();
            assert_eq!(trace[..2], ["check", "guard"], "{trace:?}");
            assert_eq!(trace.iter().filter(|line| *line == "check").count(), 1);
        },
    );
}

/// A reviewer commit past the pinned head is validated even when the base was
/// not rewritten.
fn a_repaired_re_review_head_still_runs_the_required_list() {
    isolated_in(
        module_path!(),
        "a_repaired_re_review_head_still_runs_the_required_list",
        || {
            let candidate = Candidate::new();
            let head = git(&candidate.checkout.path, &["rev-parse", "HEAD"]);
            commit_file(&candidate.checkout.path, "fix.rs", "fn fix() {}\n");
            let output = candidate
                .validate_from(Some(false), Some(&head))
                .expect("the repaired head passes");
            assert_eq!(output["decision"], "passed", "{output}");
            assert_eq!(candidate.take_trace(), ["required"]);
        },
    );
}

/// When an actual rewrite differs from a previously validated tree only in
/// unlocked paths, applicable post-sync checks run ahead of the narrowed
/// unlocked-path commands, a failing check blocks validation, and ordinary
/// unre-based repairs still narrow cleanly.
fn a_rewritten_unlocked_repair_runs_post_sync_checks_before_narrowed_commands() {
    isolated_in(
        module_path!(),
        "a_rewritten_unlocked_repair_runs_post_sync_checks_before_narrowed_commands",
        || {
            let mut candidate = Candidate::new();
            let check = format!(
                "printf 'check\\n' >> '{}'; if grep -q 'broken' docs/guide.md 2>/dev/null; then \
                 echo 'error[E0063]: broken docs include' >&2; exit 1; fi",
                candidate.trace.display()
            );
            let required = format!("printf 'required\\n' >> '{}'", candidate.trace.display());
            let docs = format!("printf 'docs\\n' >> '{}'", candidate.trace.display());
            candidate.host.set_post_sync_checks(&[&check]);
            candidate.host.set_required_commands(&[&required]);
            candidate
                .host
                .set_unlocked_validation(&["**/*.md"], &[&docs]);
            fs::create_dir_all(candidate.checkout.path.join("docs")).unwrap();
            fs::create_dir_all(candidate.fixture.repo.join("docs")).unwrap();
            commit_file(&candidate.checkout.path, "docs/guide.md", "# Guide\n");

            // Initial rebased full validation becomes the comparison point.
            candidate.rebase_onto_new_base("docs/base-init.md");
            let first = candidate
                .validate(Some(true))
                .expect("initial rebased validation passes");
            assert_eq!(candidate.take_trace(), ["check", "required"]);
            assert_eq!(first["commands"], json!([check, required]));
            assert_eq!(first["validation_scope"]["kind"], "full");
            let validated_tree = candidate.tree();
            let validated_head = git(&candidate.checkout.path, &["rev-parse", "HEAD"]);

            // An ordinary unre-based unlocked repair still narrows even though
            // the full pass ran post-sync checks.
            commit_file(&candidate.checkout.path, "docs/guide.md", "# Guide v2\n");
            let unrebased = candidate
                .validate_from(Some(false), Some(&validated_head))
                .expect("ordinary unlocked repair narrows");
            assert_eq!(candidate.take_trace(), ["docs"]);
            assert_eq!(unrebased["commands"], json!([docs]));
            assert_eq!(unrebased["validation"].as_array().unwrap().len(), 1);
            assert_eq!(unrebased["validation_scope"]["kind"], "narrowed");
            assert_eq!(candidate.log(0)["command"], docs);

            // A later rebase plus reviewer repair touching only unlocked paths
            // runs the post-sync check before the narrowed unlocked commands.
            let head_before_rebase = git(&candidate.checkout.path, &["rev-parse", "HEAD"]);
            candidate.rebase_onto_new_base("docs/release-notes.md");
            commit_file(&candidate.checkout.path, "docs/guide.md", "# Guide v3\n");
            let rebased_narrowed = candidate
                .validate_from(Some(true), Some(&head_before_rebase))
                .expect("rebased unlocked repair runs check then docs");
            assert_eq!(candidate.take_trace(), ["check", "docs"]);
            assert_eq!(rebased_narrowed["commands"], json!([check, docs]));
            assert_eq!(rebased_narrowed["validation"].as_array().unwrap().len(), 2);
            let scope = &rebased_narrowed["validation_scope"];
            assert_eq!(scope["kind"], "narrowed");
            assert_eq!(scope["reason"], "unlocked_paths_only");
            assert_eq!(scope["required_commands"], json!([required]));
            assert_eq!(scope["validated_tree"], validated_tree.as_str());
            assert_eq!(candidate.log(0)["command"], check);
            assert_eq!(candidate.log(0)["validation_scope"], *scope);
            assert_eq!(candidate.log(1)["command"], docs);
            assert_eq!(candidate.log(1)["validation_scope"], *scope);

            // A failing post-sync check on a rewritten unlocked-path tree
            // fails before unlocked commands run, preventing publication.
            let head_before_failing_rebase = git(&candidate.checkout.path, &["rev-parse", "HEAD"]);
            candidate.rebase_onto_new_base("docs/more.md");
            commit_file(&candidate.checkout.path, "docs/guide.md", "broken\n");
            let error = candidate
                .validate_from(Some(true), Some(&head_before_failing_rebase))
                .expect_err("failing post-sync check blocks publication");
            assert!(error.to_string().contains("E0063"), "{error}");
            let trace = candidate.take_trace();
            assert!(!trace.contains(&"docs".to_string()), "{trace:?}");
            assert!(trace.iter().all(|line| line == "check"), "{trace:?}");
            assert_eq!(candidate.log(0)["command"], check);
            assert_eq!(candidate.log(0)["exit_code"], 1);
            assert_eq!(candidate.log(0)["validation_scope"]["kind"], "narrowed");

            // After fixing the doc without another rebase, narrowing still
            // compares against the initial full tree and skips post-sync checks.
            let failing_head = git(&candidate.checkout.path, &["rev-parse", "HEAD"]);
            commit_file(&candidate.checkout.path, "docs/guide.md", "# Guide v4\n");
            let repaired = candidate
                .validate_from(Some(false), Some(&failing_head))
                .expect("ordinary repair still narrows against initial full tree");
            assert_eq!(candidate.take_trace(), ["docs"]);
            assert_eq!(repaired["commands"], json!([docs]));
            assert_eq!(
                repaired["validation_scope"]["validated_tree"],
                validated_tree.as_str()
            );
        },
    );
}

/// An overlapping post-sync check runs once ahead of the remaining unlocked
/// commands, and empty required commands never invent unlocked commands.
fn an_overlapping_post_sync_check_runs_once_ahead_of_narrowed_commands() {
    isolated_in(
        module_path!(),
        "an_overlapping_post_sync_check_runs_once_ahead_of_narrowed_commands",
        || {
            let mut candidate = Candidate::new();
            let check = format!("printf 'check\\n' >> '{}'", candidate.trace.display());
            let required = format!("printf 'required\\n' >> '{}'", candidate.trace.display());
            let docs = format!("printf 'docs\\n' >> '{}'", candidate.trace.display());
            candidate.host.set_post_sync_checks(&[&check]);
            candidate.host.set_required_commands(&[&required]);
            candidate
                .host
                .set_unlocked_validation(&["**/*.md"], &[&docs, &check]);
            fs::create_dir_all(candidate.checkout.path.join("docs")).unwrap();
            fs::create_dir_all(candidate.fixture.repo.join("docs")).unwrap();
            commit_file(&candidate.checkout.path, "docs/guide.md", "# Guide\n");

            candidate.validate(Some(true)).expect("full pass");
            assert_eq!(candidate.take_trace(), ["check", "required"]);

            candidate.rebase_onto_new_base("docs/base.md");
            commit_file(&candidate.checkout.path, "docs/guide.md", "# Guide v2\n");
            let rebased = candidate
                .validate(Some(true))
                .expect("overlapping check runs once first");
            assert_eq!(candidate.take_trace(), ["check", "docs"]);
            assert_eq!(rebased["commands"], json!([check, docs]));
            assert_eq!(rebased["validation_scope"]["kind"], "narrowed");

            let unrebased = candidate
                .validate(Some(false))
                .expect("unrebased keeps unlocked order");
            assert_eq!(candidate.take_trace(), ["docs", "check"]);
            assert_eq!(unrebased["commands"], json!([docs, check]));

            // Empty required commands keep only the post-sync check.
            candidate.host.set_required_commands(&[]);
            candidate.rebase_onto_new_base("docs/base2.md");
            commit_file(&candidate.checkout.path, "docs/guide.md", "# Guide v3\n");
            let post_sync_only = candidate
                .validate(Some(true))
                .expect("empty required runs post-sync check only");
            assert_eq!(candidate.take_trace(), ["check"]);
            assert_eq!(post_sync_only["commands"], json!([check]));
            assert_eq!(post_sync_only["validation_scope"]["kind"], "full");
        },
    );
}

/// Behavior-distinct rows share one bounded family process.
#[test]
fn post_sync_check_contracts() {
    isolated_in(module_path!(), "post_sync_check_contracts", || {
        crate::git_fixture::run_scenarios(&[
            (
                "a_rebase_that_breaks_the_build_fails_validation",
                a_rebase_that_breaks_the_build_fails_validation,
            ),
            (
                "a_rebase_that_still_builds_runs_the_check_before_the_required_list",
                a_rebase_that_still_builds_runs_the_check_before_the_required_list,
            ),
            (
                "an_unsynchronized_candidate_runs_no_check",
                an_unsynchronized_candidate_runs_no_check,
            ),
            (
                "an_overlapping_check_runs_first_and_once",
                an_overlapping_check_runs_first_and_once,
            ),
            (
                "an_unsynchronized_candidate_keeps_the_required_order",
                an_unsynchronized_candidate_keeps_the_required_order,
            ),
            (
                "a_repair_free_re_review_head_builds_only_when_rewritten",
                a_repair_free_re_review_head_builds_only_when_rewritten,
            ),
            (
                "a_repaired_re_review_head_still_runs_the_required_list",
                a_repaired_re_review_head_still_runs_the_required_list,
            ),
            (
                "a_rewritten_unlocked_repair_runs_post_sync_checks_before_narrowed_commands",
                a_rewritten_unlocked_repair_runs_post_sync_checks_before_narrowed_commands,
            ),
            (
                "an_overlapping_post_sync_check_runs_once_ahead_of_narrowed_commands",
                an_overlapping_post_sync_check_runs_once_ahead_of_narrowed_commands,
            ),
        ]);
    });
}
