//! The accepted-handoff landing host and the absent-context forge setup shared by the PR landing
//! scenarios.

use orbit_engine::test_support::impl_test_host;
use orbit_engine::{ReviewGate, RunLifecycle};

use super::*;

pub(super) const NEW: &str = concat!(
    "name: CI\n",
    "on:\n",
    "  pull_request:\n",
    "    branches: [agent-main]\n",
    "permissions: {}\n",
    "jobs:\n",
    "  check:\n",
    "    name: Protected (${{ matrix.language }})\n",
    "    strategy:\n",
    "      matrix:\n",
    "        language: [rust]\n",
    "    runs-on: ubuntu-latest\n",
    "    steps:\n",
    "      - run: echo check\n",
);

pub(super) struct AcceptedLanding {
    pub(super) host: DeliveryHost,
    pub(super) context: orbit_engine::HandoffLandingContext,
    pub(super) updates: Mutex<Vec<orbit_engine::HandoffLandingUpdate>>,
    /// Errors the next stop writes fail with, one per stop, before the
    /// update is recorded.
    stop_errors: Mutex<std::collections::VecDeque<OrbitError>>,
}

impl AcceptedLanding {
    /// Fail the next stop write with `error`, as a task store whose lock stays
    /// held past its deadline would.
    pub(super) fn fail_next_stop_with(&self, error: OrbitError) {
        self.stop_errors.lock().unwrap().push_back(error);
    }

    /// Run `hook` once, just before the next merge reaches the provider.
    pub(super) fn before_merge(&self, hook: impl FnOnce() + Send + 'static) {
        *locked(&self.host.before_merge) = Some(Box::new(hook));
    }
}

impl_test_host! { impl Dispatch for AcceptedLanding {} }

impl_test_host! {
    impl HostEnvironment for AcceptedLanding {
        fn run_private_vcs_operation(&self, operation: &str, input: Value) -> Res<Value> {
            // A fixture may change host state just before the merge reaches
            // the real provider adapter.
            if operation == "pr.merge"
                && let Some(before_merge) = locked(&self.host.before_merge).take()
            {
                before_merge();
            }
            run_private_vcs_operation(&orbit_common::Env::capture(), operation, &input)
        }
    }
}

impl_test_host! { impl RuntimeHostRunSettings for AcceptedLanding {} }

impl_test_host! {
    impl RunLifecycle for AcceptedLanding {
        fn get_task_history(&self, id: &str) -> Result<Vec<TaskHistoryEntry>, OrbitError> {
            RunLifecycle::get_task_history(&self.host, id)
        }
    }
}

impl_test_host! { impl Recovery for AcceptedLanding {} }

impl_test_host! {
    impl ReviewGate for AcceptedLanding {
        fn admit_handoff_base_update(
            &self,
            _: &str,
            request: &orbit_types::workflow::PrBaseUpdateReservation,
        ) -> Result<orbit_types::workflow::PrBaseUpdateAdmission, OrbitError> {
            ReviewGate::admit_pr_base_update(self, &[TASK_ID.into()], request)
        }

        fn handoff_landing_context(
            &self,
            _: &str,
        ) -> Result<orbit_engine::HandoffLandingContext, OrbitError> {
            Ok(self.context.clone())
        }

        fn admit_pr_base_update(
            &self,
            tasks: &[String],
            request: &orbit_types::workflow::PrBaseUpdateReservation,
        ) -> Result<orbit_types::workflow::PrBaseUpdateAdmission, OrbitError> {
            ReviewGate::admit_pr_base_update(&self.host, tasks, request)
        }

        fn record_handoff_landing(
            &self,
            update: &orbit_engine::HandoffLandingUpdate,
        ) -> Result<(), OrbitError> {
            if matches!(update.step, orbit_engine::HandoffLandingStep::Stop { .. })
                && let Some(error) = self.stop_errors.lock().unwrap().pop_front()
            {
                return Err(error);
            }
            self.updates.lock().unwrap().push(update.clone());
            Ok(())
        }
    }
}

impl_test_host! {
    impl RuntimeHostProcessEnvironment for AcceptedLanding {}
}

pub(super) fn setup(sandbox: &Path, source: &str) -> (Fixture, DeliveryHost) {
    setup_with_context(sandbox, source, "Protected (rust)")
}

pub(super) fn setup_with_context(
    sandbox: &Path,
    source: &str,
    context: &str,
) -> (Fixture, DeliveryHost) {
    let initial = Fixture::new(sandbox);
    initial.commit_on_base(
        ".github/workflows/ci.yml",
        concat!(
            "name: CI\n",
            "on: [pull_request]\n",
            "jobs:\n",
            "  test:\n",
            "    runs-on: ubuntu-latest\n",
            "    steps:\n",
            "      - run: echo test\n",
        ),
    );
    git(
        &initial.repo,
        &["merge", "--no-ff", "-qm", "Seed accepted base", BASE],
    );
    git(&initial.repo, &["push", "origin", BRANCH]);
    let candidate = initial.head();
    let base_sha = git(&initial.repo, &["rev-parse", BASE]);
    let fx = Fixture {
        base_sha,
        candidate,
        ..initial
    };
    let remote = fx.forge.join("orbit/test.git");
    fs::create_dir_all(remote.parent().unwrap()).unwrap();
    fs::rename(fx.forge.join("remote.git"), &remote).unwrap();
    git(
        &fx.repo,
        &["remote", "set-url", "origin", path_str(&remote)],
    );
    fx.commit_on_base(".github/workflows/ci.yml", source);
    for (name, value) in [
        ("remote", path_str(&remote)),
        ("slug", "orbit/test"),
        ("pr-head", BRANCH),
        ("pr-base", BASE),
        ("old-base", fx.base_sha.as_str()),
    ] {
        fs::write(fx.forge.join(name), value).unwrap();
    }
    install_refresh_provider(sandbox, &fx.forge, context);
    let host = DeliveryHost::new(&fx.repo, TaskStatus::Review);
    (fx, host)
}

/// The substitute provider, bound to `forge`. A newly written image is primed
/// once so the host's first-exec assessment (ORB-15293) is not on the timed
/// path. `handoff_land` with `max_wait_seconds: 0` still reads PR status under
/// the 15s default process budget.
fn install_refresh_provider(sandbox: &Path, forge: &Path, context: &str) {
    let provider = sandbox.join("bin/gh");
    fs::write(
        &provider,
        fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/engine/pr_landing/fixtures/base-refresh-forge.sh"),
        )
        .unwrap()
        .replace("__FORGE__", path_str(forge))
        .replace("Protected (rust)", context),
    )
    .unwrap();
    fs::set_permissions(&provider, fs::Permissions::from_mode(0o755)).unwrap();
    let mut prime = Command::new(&provider);
    prime.arg("__prime__");
    test_env::prime_executable(&mut prime);
}

/// `setup` for the unchanged [`NEW`] source, built once per child. Rows that
/// only add a forge control file copy this seed instead of replaying its git
/// preparation.
pub(super) fn copied_new_setup(sandbox: &Path) -> (Fixture, DeliveryHost) {
    use std::cell::RefCell;
    thread_local! {
        static TEMPLATE: RefCell<Option<Fixture>> = const { RefCell::new(None) };
    }
    TEMPLATE.with(|slot| {
        let mut template = slot.borrow_mut();
        let seed =
            template.get_or_insert_with(|| setup_with_context(sandbox, NEW, "Protected (rust)").0);
        let fx = seed.copy_to(sandbox);
        let remote = fx.forge.join("orbit/test.git");
        fs::write(fx.forge.join("remote"), path_str(&remote)).unwrap();
        git(
            &fx.repo,
            &["remote", "set-url", "origin", path_str(&remote)],
        );
        install_refresh_provider(sandbox, &fx.forge, "Protected (rust)");
        let host = DeliveryHost::new(&fx.repo, TaskStatus::Review);
        (fx, host)
    })
}

pub(super) fn accepted_landing(fx: &Fixture, host: DeliveryHost) -> AcceptedLanding {
    let revision = |commit: &str| orbit_types::workflow::automation::SourceRevision {
        commit: commit.into(),
        tree: git(&fx.repo, &["rev-parse", &format!("{commit}^{{tree}}")]),
    };
    AcceptedLanding {
        host,
        context: orbit_engine::HandoffLandingContext {
            security_state_review_required: false,
            handoff_id: "accepted-fixture".into(),
            task_id: TASK_ID.into(),
            claim_id: "fixture-claim".into(),
            producing_run_id: "run-1".into(),
            workspace_path: fx.repo.clone(),
            unresolved_merge_intent: None,
            owed_hosted_checks: vec!["Protected (rust)".into()],
            automatic_repair_spent: false,
            operator_approved: false,
            owner_distributed_completion_done: false,
            candidate: orbit_types::workflow::handoff::HandoffCandidate {
                repository: "orbit/test".into(),
                source_branch: BRANCH.into(),
                base_branch: BASE.into(),
                landing_branch: BASE.into(),
                candidate: revision(&fx.candidate),
                base: revision(&fx.base_sha),
                delivery: HandoffDelivery::PullRequest { number: 42 },
            },
        },
        updates: Mutex::default(),
        stop_errors: Mutex::default(),
    }
}
