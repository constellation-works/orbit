//! Auth recovery through the real pull action, owner claims and CLI runner.
//! The fixture advances worker bookkeeping because this test binary cannot
//! re-exec Orbit workers; provider invocations themselves are real subprocesses.

use orbit_engine::{DispatchOutcome, V2AuditWriter};
use orbit_types::workflow::activity_job::{AgentLoopSpec, Provider};
use orbit_types::workflow::{AuthProbe, AuthProbeSuccess};

use super::*;

const CONFIG: &str = r#"
[workflow]
default_crew = "opus"
[crews.opus]
provider = "claude"
model = "claude-opus"
[crews.sonnet]
provider = "anthropic"
model = "claude-sonnet"
[execution.env]
pass = ["HOME", "PATH", "AUTH_FIXTURE_ALLOWED", "CLAUDE_CODE_OAUTH_TOKEN"]
"#;

fn provider(pair: &Pair, binary: &str, probe: bool, timeout: u64) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let bin = pair.follower_repo.join(binary);
    std::fs::write(&bin, r#"#!/bin/sh
[ "$AUTH_FIXTURE_ALLOWED" = permitted ] || exit 21
[ -z "$AUTH_FIXTURE_NOT_ALLOWED" ] || exit 22
[ "$CLAUDE_CODE_DISABLE_BACKGROUND_TASKS" = 1 ] || exit 23
if [ "$1" = auth-recovery-probe ]; then
    [ -z "$ORBIT_ACTIVITY_TOOLS" ] || exit 24
    [ -z "$ORBIT_TASK_ID" ] || exit 25
    printf 'probe\n' >> probe-calls
    cat > probe-stdin
    if [ -f probe-hang ]; then
        mkfifo probe-release
        printf 'ready\n' > probe-ready
        read release < probe-release
    fi
    [ -f auth-ok ] || exit 1
    printf 'ORBIT_AUTH_OK\n'
else
    printf 'leaf\n' >> leaf-calls
    cat > leaf-stdin
    if [ ! -f auth-ok ]; then
        printf 'Authentication Error: HTTP 401 OAuth token revoked\n' >&2
        exit 1
    fi
    printf '%s\n' '{"type":"result","is_error":false,"result":"{\"schemaVersion\":1,\"status\":\"success\",\"result\":{\"ran\":true},\"error\":null}"}'
fi
"#).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    pair.follower_cli("claude", bin.to_str().unwrap());
    let mut def = pair
        .follower
        .stored()
        .get_executor_def("claude")
        .unwrap()
        .unwrap();
    def.auth_probe = probe.then(|| AuthProbe {
        args: vec!["auth-recovery-probe".into()],
        stdin: "Reply with exactly ORBIT_AUTH_OK.".into(),
        timeout_seconds: timeout,
        success: AuthProbeSuccess::StdoutContains {
            text: "ORBIT_AUTH_OK".into(),
        },
        relogin_hint: "Run `claude login`.".into(),
    });
    pair.follower.stored().upsert_executor_def(&def).unwrap();
    bin
}

fn run_leaf(pair: &Pair, leaf: &str) -> Result<DispatchOutcome, orbit_engine::DispatchError> {
    let audit_dir = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let audit = V2AuditWriter::with_disk_sinks(
        audit_dir.path(),
        orbit_store::Store::open_in_memory().unwrap(),
        "ws_test",
        leaf,
        "claude:fixture",
        None,
    )
    .unwrap();
    let spec = AgentLoopSpec {
        require_response_envelope: true,
        ..AgentLoopSpec::for_provider(
            "Return a success envelope.".to_string(),
            Provider::Claude,
            10,
        )
    };
    orbit_engine::activity_job::cli_runner::run_cli_backend(
        &orbit_core::test_support::EngineHost::new(&pair.follower),
        &spec,
        "auth_fixture_leaf",
        leaf,
        audit,
        &json!({"workspace_path": pair.follower_repo}),
        None,
    )
}

/// Make every unrecovered recorded incident's probe due now, returning how
/// many incidents the run recorded. An undeclared provider gets a due time
/// too, so the pass reaches the no-declared-probe skip.
fn make_due(pair: &Pair, drain: &str) -> usize {
    let mut state = orbit_core::app::run::read_run_state(pair.follower.stored(), drain)
        .unwrap()
        .unwrap();
    for incident in state.pull_drain.pull_auth_recovery.values_mut() {
        if incident.recovered_at.is_none() {
            incident.exclusion.next_probe_at = Some(Utc::now() - chrono::Duration::seconds(1));
        }
    }
    let recorded = state.pull_drain.pull_auth_recovery.len();
    orbit_core::app::run::write_run_state(pair.follower.stored(), drain, &state).unwrap();
    recorded
}

fn due(pair: &Pair, drain: &str) {
    assert!(make_due(pair, drain) > 0, "an auth incident is recorded");
}

fn auth_probe_backoff_recovery_and_later_leaf_run_in_the_same_drain() {
    let clock = std::time::Instant::now();
    orbit_core::test_support::with_cli_supervision_clock(
        move || clock,
        || auth_probe_backoff_recovery_fixture("claude"),
    );
}

/// The same backoff, re-admission and later-leaf recovery through a
/// custom-named launcher: the probe selects the declared provider, and the
/// recovered leaf dispatches through it [ORB-19862].
fn auth_probe_backoff_recovery_with_custom_named_launcher() {
    let clock = std::time::Instant::now();
    orbit_core::test_support::with_cli_supervision_clock(
        move || clock,
        || auth_probe_backoff_recovery_fixture("claude-wrapper"),
    );
}

fn auth_probe_backoff_recovery_fixture(binary: &str) {
    let _env = orbit_common::test_env::scoped([
        ("AUTH_FIXTURE_ALLOWED", Some("permitted")),
        ("AUTH_FIXTURE_NOT_ALLOWED", Some("private")),
        ("CLAUDE_CODE_OAUTH_TOKEN", Some("fixture-oauth-credential")),
        ("ORBIT_ACTIVITY_TOOLS", Some("orbit.task.update")),
        ("ORBIT_TASK_ID", Some("parent-task")),
    ]);
    let pair = Pair::with_configs(
        CONFIG,
        CONFIG,
        &[Some("opus"), Some("sonnet"), Some("opus")],
    );
    provider(&pair, binary, true, 5);
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    assert!(
        !pair.follower_repo.join("probe-calls").exists(),
        "healthy crews never probe"
    );
    let failure = match run_leaf(&pair, &leaf) {
        Err(error) => error.to_string(),
        Ok(outcome) => {
            assert!(!outcome.success);
            outcome.message.unwrap()
        }
    };
    assert!(
        failure.contains("provider_unavailable"),
        "actual provider classification: {failure}"
    );
    pair.leaf_fails_with(&leaf, &failure);
    let pass = pair.pass(&drain);
    for crew in ["opus", "sonnet"] {
        assert!(
            pass["crews"]["excluded"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["crew"] == crew)
        );
    }
    let first = &pass["crews"]["auth_exclusions"][0];
    assert_eq!(first["provider"], "claude");
    assert_eq!(first["host"], FOLLOWER);
    assert!(
        first["credential_source"]
            .as_str()
            .unwrap()
            .contains("CLAUDE_CODE_OAUTH_TOKEN")
    );
    assert!(first["next_probe_at"].is_string());
    assert!(
        !pair.follower_repo.join("probe-calls").exists(),
        "first delay is respected"
    );

    // Persist initial incidents without waiting in real time. Exercise due
    // timestamps in the same state document the production refill reads.
    pair.pass(&drain);
    due(&pair, &drain);
    let failed = pair.pass(&drain);
    assert_eq!(failed["admitted"], 0);
    let incident = orbit_core::app::run::read_run_state(pair.follower.stored(), &drain)
        .unwrap()
        .unwrap()
        .pull_drain
        .pull_auth_recovery
        .into_values()
        .next()
        .unwrap();
    assert!(incident.recovered_at.is_none());
    assert_eq!(incident.exclusion.attempts, 1);
    assert!(incident.exclusion.next_probe_at.unwrap() > Utc::now());
    let first_wait = incident.exclusion.next_probe_at.unwrap() - Utc::now();
    pair.pass(&drain);
    assert_eq!(
        std::fs::read_to_string(pair.follower_repo.join("probe-calls"))
            .unwrap()
            .lines()
            .count(),
        1,
        "backoff prevents per-refill calls"
    );
    due(&pair, &drain);
    pair.pass(&drain);
    let second = orbit_core::app::run::read_run_state(pair.follower.stored(), &drain)
        .unwrap()
        .unwrap()
        .pull_drain
        .pull_auth_recovery
        .into_values()
        .next()
        .unwrap();
    assert!(
        second.exclusion.next_probe_at.unwrap() - Utc::now() > first_wait,
        "failed probes back off"
    );
    assert_eq!(second.exclusion.attempts, 2);

    std::fs::write(pair.follower_repo.join("auth-ok"), "ready").unwrap();
    due(&pair, &drain);
    // Stop after real owner claim/bind; this fixture then owns the worker and
    // runs the recovered crew's provider through the actual CLI runner.
    pair.wire.lose_next_reply("orbit.drain.claim.bind");
    let before = pair.leaf_runs();
    let recovered = pair.pass(&drain);
    assert!(
        recovered["crews"]["auth_exclusions"]
            .as_array()
            .unwrap()
            .is_empty(),
        "{recovered}"
    );
    let next = pair
        .leaf_runs()
        .into_iter()
        .find(|id| !before.contains(id))
        .unwrap();
    assert_eq!(pair.claimed_task(&next), pair.tasks[1]);
    pair.advance(&next, LocalPullMutation::Bound);
    pair.advance(&next, LocalPullMutation::LaunchIntent);
    pair.follower_jobs
        .mark_job_run_running(&next, Utc::now(), std::process::id())
        .unwrap();
    pair.advance(&next, LocalPullMutation::Launched);
    assert!(
        run_leaf(&pair, &next).unwrap().success,
        "later claimed leaf runs after re-login"
    );
    assert_eq!(
        std::fs::read_to_string(pair.follower_repo.join("leaf-calls"))
            .unwrap()
            .lines()
            .count(),
        2
    );
    assert_eq!(
        std::fs::read_to_string(pair.follower_repo.join("probe-stdin")).unwrap(),
        "Reply with exactly ORBIT_AUTH_OK."
    );
    let state = orbit_core::app::run::read_run_state(pair.follower.stored(), &drain)
        .unwrap()
        .unwrap();
    let recovery = state.pull_drain.pull_auth_recovery.values().next().unwrap();
    assert!(recovery.recovered_at.is_some());
    assert_eq!(recovery.recovery_source.as_deref(), Some("auth_probe"));
    assert!(
        orbit_core::unit::distributed::pull_drain_crew_window(&pair.follower, &drain)
            .unwrap()
            .unwrap()
            .auth_exclusions
            .is_empty(),
        "historical released incidents stay acknowledged"
    );
    // A new failure is a distinct incident and must re-exclude the provider.
    pair.leaf_fails_with(
        &next,
        "[provider_unavailable] claude provider authentication failure (HTTP 401)",
    );
    let again = pair.pass(&drain);
    assert_eq!(again["crews"]["auth_exclusions"][0]["attempts"], 0);
    assert!(again["crews"]["auth_exclusions"][0]["next_probe_at"].is_string());
}

fn only_declared_auth_exclusions_probe_and_timeout_keeps_them_excluded() {
    let _env = orbit_common::test_env::scoped([
        ("AUTH_FIXTURE_ALLOWED", Some("permitted")),
        ("AUTH_FIXTURE_NOT_ALLOWED", Some("private")),
    ]);
    for (diagnostic, declared, expect_probe) in [
        (
            "[provider_capacity] claude selected model is at capacity",
            true,
            false,
        ),
        (
            "[provider_refusal] claude refused this request",
            true,
            false,
        ),
        (
            "[provider_unavailable] claude authentication failure (HTTP 401)",
            false,
            false,
        ),
        (
            "[provider_unavailable] claude authentication failure (HTTP 401)",
            true,
            true,
        ),
    ] {
        let pair = Pair::with_configs(CONFIG, CONFIG, &[Some("opus")]);
        provider(&pair, "claude", declared, 1);
        let drain = pair.run_drain();
        let leaf = pair.running_leaf(&drain, 1);
        pair.leaf_fails_with(&leaf, diagnostic);
        pair.pass(&drain);
        pair.pass(&drain);
        // Every row's probe is due, so only the failure class and the
        // declaration decide whether a probe runs. Only an authentication
        // failure records an incident at all.
        let recorded = make_due(&pair, &drain);
        assert_eq!(
            recorded,
            usize::from(diagnostic.contains("authentication failure")),
            "{diagnostic}: only an authentication failure records an incident"
        );
        if expect_probe {
            std::fs::write(pair.follower_repo.join("probe-hang"), "hang").unwrap();
        }
        // Freeze the supervisor clock until the real child has validated its
        // environment and consumed stdin. Then expire the declared one-second
        // budget while it blocks on a FIFO. No shell-startup race or sleep.
        let started = std::time::Instant::now();
        let expired = std::rc::Rc::new(std::cell::Cell::new(false));
        let observed = expired.clone();
        let ready = pair.follower_repo.join("probe-ready");
        let initialized = std::cell::Cell::new(false);
        orbit_core::test_support::with_cli_supervision_clock(
            move || {
                if initialized.replace(true) && ready.exists() {
                    observed.set(true);
                    started + Duration::from_secs(2)
                } else {
                    started
                }
            },
            || pair.pass(&drain),
        );
        assert_eq!(
            expired.get(),
            expect_probe,
            "the hung probe reaches its deadline"
        );
        assert_eq!(
            pair.follower_repo.join("probe-calls").exists(),
            expect_probe,
            "{diagnostic}"
        );
        if expect_probe {
            let window =
                orbit_core::unit::distributed::pull_drain_crew_window(&pair.follower, &drain)
                    .unwrap()
                    .unwrap();
            assert_eq!(window.auth_exclusions.len(), 1);
            assert_eq!(window.auth_exclusions[0].attempts, 1);
            assert!(window.auth_exclusions[0].next_probe_at.unwrap() > Utc::now());
        } else {
            let window =
                orbit_core::unit::distributed::pull_drain_crew_window(&pair.follower, &drain)
                    .unwrap()
                    .unwrap();
            // A non-auth failure never records an exclusion; an undeclared
            // provider's exclusion stays, unprobed and unreserved.
            assert_eq!(
                window.auth_exclusions.len(),
                usize::from(recorded > 0),
                "{diagnostic}"
            );
            assert!(
                window.auth_exclusions.iter().all(|e| e.attempts == 0),
                "{diagnostic}: no probe was reserved"
            );
        }
    }
}

/// Two crews on the Claude subscription and, on the follower, one on its own
/// API key [ORB-17288]. The owner defines the same crews without `env`,
/// which only the executing host's global file may set.
const ACCOUNT_CREWS: &str = r#"
[workflow]
default_crew = "opus"
[crews.opus]
provider = "claude"
model = "claude-opus"
[crews.sonnet]
provider = "claude"
model = "claude-sonnet"
[crews.opus-credits]
provider = "claude"
model = "claude-opus"
"#;

/// [ORB-17288] An authentication failure of a crew that sets `env` excludes
/// that crew alone: the subscription's crews stay runnable. Its probe runs
/// with that crew's credential and re-admits it, and only it.
fn a_crew_account_auth_failure_excludes_and_recovers_only_that_crew() {
    let _env =
        orbit_common::test_env::scoped([("CREW_ACCOUNT_FIXTURE_KEY", Some("credits-fixture-key"))]);
    let follower_global = format!(
        "{ACCOUNT_CREWS}env = [\"ANTHROPIC_API_KEY=CREW_ACCOUNT_FIXTURE_KEY\"]\n\
         [execution.env]\npass = [\"HOME\", \"PATH\"]\n"
    );
    let pair =
        Pair::with_follower_global_crews(ACCOUNT_CREWS, &follower_global, &[Some("opus-credits")]);
    let bin = pair.follower_repo.join("claude");
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(
            &bin,
            "#!/bin/sh\n\
             [ \"$1\" = auth-recovery-probe ] || exit 1\n\
             printf 'probe key=%s\\n' \"${ANTHROPIC_API_KEY:-none}\" >> probe-calls\n\
             [ -f auth-ok ] || exit 1\n\
             printf 'ORBIT_AUTH_OK\\n'\n",
        )
        .unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    pair.follower_cli("claude", bin.to_str().unwrap());
    let mut def = pair
        .follower
        .stored()
        .get_executor_def("claude")
        .unwrap()
        .unwrap();
    def.auth_probe = Some(AuthProbe {
        args: vec!["auth-recovery-probe".into()],
        stdin: "Reply with exactly ORBIT_AUTH_OK.".into(),
        timeout_seconds: 5,
        success: AuthProbeSuccess::StdoutContains {
            text: "ORBIT_AUTH_OK".into(),
        },
        relogin_hint: "Run `claude login`.".into(),
    });
    pair.follower.stored().upsert_executor_def(&def).unwrap();

    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    assert_eq!(pair.claimed_task(&leaf), pair.tasks[0]);
    pair.leaf_fails_with(
        &leaf,
        "[provider_unavailable] provider=claude account=opus-credits claude provider \
         authentication failure (HTTP 401)",
    );
    let pass = pair.pass(&drain);
    let excluded = pass["crews"]["excluded"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["crew"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(excluded, ["opus-credits"], "the credits crew alone: {pass}");
    let runnable = pass["crews"]["runnable"].as_array().unwrap();
    for crew in ["opus", "sonnet"] {
        assert!(runnable.iter().any(|name| name == crew), "{crew}: {pass}");
    }
    let [exclusion] = pass["crews"]["auth_exclusions"]
        .as_array()
        .unwrap()
        .as_slice()
    else {
        panic!("one account excluded: {pass}");
    };
    assert_eq!(
        (&exclusion["provider"], &exclusion["account"]),
        (&json!("claude"), &json!("opus-credits"))
    );

    pair.pass(&drain);
    std::fs::write(pair.follower_repo.join("auth-ok"), "ready").unwrap();
    due(&pair, &drain);
    let recovered = pair.pass(&drain);
    assert!(
        recovered["crews"]["auth_exclusions"]
            .as_array()
            .unwrap()
            .is_empty(),
        "{recovered}"
    );
    assert!(
        !recovered["crews"]["excluded"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["crew"] == "opus-credits"),
        "the probe re-admits the credits crew: {recovered}"
    );
    assert_eq!(
        std::fs::read_to_string(pair.follower_repo.join("probe-calls")).unwrap(),
        "probe key=credits-fixture-key\n",
        "one probe, on the credits crew's own credential"
    );
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    auth_probe_backoff_recovery_and_later_leaf_run_in_the_same_drain_scenarios,
    auth_probe_backoff_recovery_and_later_leaf_run_in_the_same_drain,
    auth_probe_backoff_recovery_with_custom_named_launcher,
    only_declared_auth_exclusions_probe_and_timeout_keeps_them_excluded,
    a_crew_account_auth_failure_excludes_and_recovers_only_that_crew
);
