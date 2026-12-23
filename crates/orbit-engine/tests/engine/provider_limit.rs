//! [ORB-14695] A provider whose account hit a usage limit, run through
//! `dispatch_v2_activity` and `execute_job_with_resume` against fake provider
//! CLIs that print recorded limit texts.
//!
//! Only text the provider wrote about itself types the failure as
//! `[provider_limit]`: stderr, the terminal error, or its own failure frames.
//! The typed failure carries the reset the provider reported, the run records
//! the limit in its host's store, and step and final recovery are skipped.

use chrono::{DateTime, Duration, Local, TimeZone, Timelike, Utc};
use orbit_engine::{V2DispatchInput, dispatch_v2_activity};
use orbit_types::telemetry::{ProviderLimitObservation, ProviderLimitSource};
use orbit_types::workflow::activity_job::AgentLoopSpec;
use orbit_types::workflow::activity_job::{ActivityV2Spec, Provider};
use orbit_types::workflow::{
    ProviderFailureClass, ProviderLimitFailure, failed_account, failed_provider, is_provider_limit,
    is_provider_unavailable,
};
use serde_json::json;

use super::provider_capacity::{
    CapacityHost, FakeProvider, SUCCESS_ENVELOPE, agent_spec, failure_message, implementation_job,
    outcome_writer, run_job,
};

/// What Antigravity wrote for crew `gemini-flash` (runs
/// jrun-20260920-0742-c19 and -c21): its terminal `ERROR` result on stdout.
const ANTIGRAVITY_QUOTA: &str = "Individual quota reached. Please upgrade your subscription to \
     increase your limits. Resets in 1h37m37s.";

/// [ORB-15102] What `agy` wrote on exit 0 for crew `gemini-flash` (run
/// jrun-20261009-2155-c5): the terminal `event=result` frame, after progress.
const ANTIGRAVITY_EXIT_ZERO_QUOTA: &str = "Individual quota reached. Please upgrade your \
     subscription to increase your limits. Resets in 20h52m17s.";

/// What `agy` wrote for crew `opus-high`, on `claude-opus-5-5-high` (run
/// jrun-20261220-2021-c4), exiting 3.
const ANTIGRAVITY_THIRD_PARTY_QUOTA: &str = "Third-party quota reached. Please switch to Gemini \
     models or upgrade your subscription to increase your limits. Resets in 130h28m28s.";

/// Gemini CLI's quota error (ORB-10814), on stderr.
const GEMINI_QUOTA: &str = "TerminalQuotaError: You exceeded your current quota, please check \
     your plan and billing details.";

/// codex-cli 0.161.0's limit message for one model, with an absolute reset
/// on another day.
const CODEX_LIMIT: &str = "You've hit your usage limit for gpt-5.1-codex-max. Visit \
     https://chatgpt.com/codex/settings/usage to purchase more credits or try again at Oct 9th, \
     2026 3:42 PM.";

/// The same message on the day it resets, with no model.
const CODEX_LIMIT_TODAY: &str = "You've hit your usage limit. Upgrade to Pro \
     (https://chatgpt.com/explore/pro) or try again at 3:42 PM.";

/// grok 1.0.46's HTTP failure, on stderr.
const GROK_LIMIT: &str = "Error: Too Many Requests (429): rate limit exceeded for this account";

/// Grok Build's billing error, on stderr.
const GROK_BUILD_402_LIMIT: &str =
    "API error (status 402 Payment Required): Grok Build usage balance exhausted";

/// An agent's declared envelope failure quoting Grok Build's 402 error: the
/// work's report, not the provider's.
const GROK_BUILD_402_ENVELOPE: &str = r#"{"schemaVersion":1,"status":"failed","result":{},"error":{"code":"upstream_limit","message":"API error (status 402 Payment Required): Grok Build usage balance exhausted"}}"#;

/// An agent's declared envelope failure that quotes a GitHub rate limit (box
/// run jrun-20261003-0630-c2): the work's report, not the provider's.
const GITHUB_RATE_LIMIT_ENVELOPE: &str = r#"{"schemaVersion":1,"status":"failed","result":{},"error":{"code":"partial_scan","message":"partial_scan: GitHub rate-limit exhaustion; Too Many Requests (429) from api.github.com; You've hit your usage limit"}}"#;

struct Case {
    binary: &'static str,
    provider: Provider,
    stdout: String,
    stderr: &'static str,
    exit_code: i32,
    limit: bool,
}

fn antigravity_quota_stdout() -> String {
    format!(
        r#"{{"status":"ERROR","response":"","error":{}}}"#,
        serde_json::to_string(ANTIGRAVITY_QUOTA).unwrap()
    )
}

fn antigravity_result_frame(status: &str, error: &str) -> String {
    format!(
        "{}\n{}",
        r#"{"event":"step","step":{"type":"thinking","text":"working"}}"#,
        json!({
            "event": "result",
            "result": {"status": status, "response": "", "error": error, "usage": {}},
        })
    )
}

/// Codex's own `error` and `turn.failed` frames after the turn's tool traffic.
fn codex_limit_frames(message: &str) -> String {
    let message = serde_json::to_string(message).unwrap();
    format!(
        r#"{{"type":"item.completed","item":{{"id":"item_1","type":"command_execution","command":"cargo test","aggregated_output":"","exit_code":0,"status":"completed"}}}}
{{"type":"error","message":{message}}}
{{"type":"turn.failed","error":{{"message":{message}}}}}"#
    )
}

fn case(
    binary: &'static str,
    provider: Provider,
    stdout: String,
    stderr: &'static str,
    exit_code: i32,
    limit: bool,
) -> Case {
    Case {
        binary,
        provider,
        stdout,
        stderr,
        exit_code,
        limit,
    }
}

/// Dispatch one fake provider and return its failure message and the limits
/// the run recorded.
fn dispatch(
    index: usize,
    case: &Case,
) -> (bool, Option<String>, Vec<ProviderLimitObservation>, String) {
    let fake = FakeProvider::new(case.binary, &case.stdout, case.stderr, case.exit_code, "");
    let run_id = format!("limit-{index}");
    let audit = tempfile::tempdir().unwrap();
    let host = CapacityHost::new(&fake.path, audit.path());
    let outcome = dispatch_v2_activity(V2DispatchInput {
        activity_name: "limit_fixture",
        spec: &ActivityV2Spec::AgentLoop(agent_spec(case.provider)),
        fs_profile: None,
        input: json!({ "prompt": "implement" }),
        audit: outcome_writer(&run_id),
        run_id: &run_id,
        host: Some(&host),
    })
    .unwrap();
    let limits = host.limits.lock().unwrap().clone();
    (outcome.success, outcome.message, limits, run_id)
}

/// The limit a typed failure carries, after asserting the failure is typed.
fn typed_limit(message: Option<&str>, provider: &str) -> ProviderLimitFailure {
    let message = message.expect("a failed step has a message");
    assert!(is_provider_limit(None, Some(message)), "{message}");
    assert!(
        is_provider_unavailable(None, Some(message)),
        "a limit is an unavailability, as capacity is: {message}"
    );
    assert_eq!(
        ProviderFailureClass::of(None, Some(message)),
        Some(ProviderFailureClass::Limit),
        "{message}"
    );
    assert_eq!(failed_provider(message), Some(provider), "{message}");
    ProviderLimitFailure::from_text(message).expect("the failure carries the limit")
}

/// Every recorded provider limit text types the failure, and nothing the
/// agent wrote does.
fn usage_limits_are_typed_only_from_text_the_failed_provider_wrote() {
    let envelope_answer = format!(
        r#"{{"type":"item.completed","item":{{"type":"agent_message","text":{}}}}}"#,
        serde_json::to_string(SUCCESS_ENVELOPE).unwrap()
    );
    let declared_failure = format!(
        r#"{{"type":"item.completed","item":{{"type":"agent_message","text":{}}}}}"#,
        serde_json::to_string(GITHUB_RATE_LIMIT_ENVELOPE).unwrap()
    );
    let grok_declared_failure = format!(
        r#"{{"type":"item.completed","item":{{"type":"agent_message","text":{}}}}}"#,
        serde_json::to_string(GROK_BUILD_402_ENVELOPE).unwrap()
    );
    let cases = vec![
        case(
            "agy",
            Provider::Antigravity,
            antigravity_quota_stdout(),
            "",
            1,
            true,
        ),
        case(
            "gemini",
            Provider::Gemini,
            String::new(),
            GEMINI_QUOTA,
            1,
            true,
        ),
        case(
            "codex",
            Provider::Codex,
            codex_limit_frames(CODEX_LIMIT),
            "",
            1,
            true,
        ),
        case("grok", Provider::Grok, String::new(), GROK_LIMIT, 1, true),
        case(
            "grok",
            Provider::Grok,
            String::new(),
            GROK_BUILD_402_LIMIT,
            1,
            true,
        ),
        // The agent declared its own failure over a GitHub rate limit.
        case("codex", Provider::Codex, declared_failure, "", 0, false),
        case(
            "claude",
            Provider::Claude,
            GITHUB_RATE_LIMIT_ENVELOPE.to_string(),
            "",
            1,
            false,
        ),
        // The agent declared its own failure quoting Grok Build's 402 error.
        case(
            "codex",
            Provider::Codex,
            grok_declared_failure,
            "",
            0,
            false,
        ),
        case(
            "claude",
            Provider::Claude,
            GROK_BUILD_402_ENVELOPE.to_string(),
            "",
            1,
            false,
        ),
        // A tool the agent ran printed a limit.
        case(
            "codex",
            Provider::Codex,
            format!(
                r#"{{"type":"item.completed","item":{{"type":"command_execution","command":"gh api","aggregated_output":{},"exit_code":1,"status":"failed"}}}}"#,
                serde_json::to_string(GROK_LIMIT).unwrap()
            ),
            "",
            1,
            false,
        ),
        case(
            "codex",
            Provider::Codex,
            format!(
                r#"{{"type":"item.completed","item":{{"type":"command_execution","command":"curl","aggregated_output":{},"exit_code":1,"status":"failed"}}}}"#,
                serde_json::to_string(GROK_BUILD_402_LIMIT).unwrap()
            ),
            "",
            1,
            false,
        ),
        // Reported mid-turn, then the turn finished.
        case(
            "codex",
            Provider::Codex,
            format!("{}\n{envelope_answer}", codex_limit_frames(CODEX_LIMIT)),
            "",
            0,
            false,
        ),
    ];
    for (index, case) in cases.iter().enumerate() {
        let before = Utc::now();
        let (success, message, limits, run_id) = dispatch(index, case);
        let after = Utc::now();
        let label = format!("case {index} ({} exit {})", case.binary, case.exit_code);
        assert_eq!(
            is_provider_limit(None, message.as_deref()),
            case.limit,
            "{label}: {message:?}"
        );
        if !case.limit {
            assert!(
                limits.is_empty(),
                "{label}: nothing is recorded: {limits:?}"
            );
            continue;
        }
        assert!(!success, "{label}");
        // Pin the provider from the case table. Deriving it from the failure
        // text would make `typed_limit`'s provider check, and the observation
        // comparison below, agree with a misattributed name.
        let provider = case.provider.as_str();
        let limit = typed_limit(message.as_deref(), provider);
        let [observation] = limits.as_slice() else {
            panic!("{label}: one observation per limit failure: {limits:?}");
        };
        assert_eq!(observation.provider.as_str(), provider, "{label}");
        assert!(observation.exhausted, "{label}");
        assert_eq!(observation.source, ProviderLimitSource::Error, "{label}");
        assert_eq!(observation.resets_at, limit.resets_at, "{label}");
        assert_eq!(observation.model, limit.model, "{label}");
        assert_eq!(observation.run_id.as_deref(), Some(run_id.as_str()));
        assert!(
            observation.observed_at >= before && observation.observed_at <= after,
            "{label}: {observation:?}"
        );
        assert!(!observation.detail.is_empty(), "{label}");

        match case.binary {
            "agy" => {
                let reset = Duration::hours(1) + Duration::minutes(37) + Duration::seconds(37);
                let resets_at = limit.resets_at.expect("Antigravity said when it resets");
                assert!(
                    resets_at >= before + reset - Duration::seconds(1)
                        && resets_at <= after + reset,
                    "{label}: resets 1h37m37s after the failure: {resets_at}"
                );
                assert!(
                    message.as_deref().unwrap().contains(ANTIGRAVITY_QUOTA),
                    "the operator sees the provider's own words"
                );
            }
            "codex" => {
                // `<+05>-5` is UTC+5, so 15:42 local on 2026-10-09 is 10:42 UTC.
                let expected = Utc
                    .with_ymd_and_hms(2026, 10, 9, 10, 42, 0)
                    .single()
                    .unwrap();
                assert_eq!(limit.resets_at, Some(expected), "{label}");
                assert_eq!(limit.model.as_deref(), Some("gpt-5.1-codex-max"));
            }
            _ => assert_eq!(
                limit.resets_at, None,
                "{label}: no reset is invented: {message:?}"
            ),
        }
    }
}

/// [ORB-15102] Antigravity's quota arrives as an in-band `ERROR` result frame
/// with exit 0. It fails the turn as the typed limit, not as a missing
/// envelope, and records the reset; another terminal error does not.
fn an_antigravity_error_result_on_exit_zero_is_a_usage_limit() {
    let before = Utc::now();
    let (success, message, limits, _) = dispatch(
        0,
        &case(
            "agy",
            Provider::Antigravity,
            antigravity_result_frame("ERROR", ANTIGRAVITY_EXIT_ZERO_QUOTA),
            "",
            0,
            true,
        ),
    );
    let after = Utc::now();
    assert!(!success, "an exit-0 quota result fails the turn");
    let message = message.expect("a failed step has a message");
    assert!(
        !message.contains("protocol violation") && !message.contains("no valid terminating"),
        "not a missing envelope: {message}"
    );
    let limit = typed_limit(Some(&message), "antigravity");
    let reset = Duration::hours(20) + Duration::minutes(52) + Duration::seconds(17);
    let resets_at = limit.resets_at.expect("Antigravity said when it resets");
    assert!(
        resets_at >= before + reset - Duration::seconds(1) && resets_at <= after + reset,
        "resets 20h52m17s after the failure: {resets_at}"
    );
    assert!(message.contains(ANTIGRAVITY_EXIT_ZERO_QUOTA), "{message}");
    let [observation] = limits.as_slice() else {
        panic!("one gating observation: {limits:?}");
    };
    assert_eq!(observation.provider, "antigravity");
    assert!(observation.exhausted && observation.gating);
    assert_eq!(observation.resets_at, limit.resets_at);

    // Any other terminal error on exit 0 stays what it was.
    let (success, message, limits, _) = dispatch(
        1,
        &case(
            "agy",
            Provider::Antigravity,
            antigravity_result_frame("ERROR", "Model produced an invalid tool call."),
            "",
            0,
            false,
        ),
    );
    assert!(!success);
    assert!(!is_provider_limit(None, message.as_deref()), "{message:?}");
    assert!(limits.is_empty(), "{limits:?}");
}

/// Antigravity's third-party quota leaves its Gemini models usable: the
/// failure is scoped to the invoked family, and both families sharing the
/// pool are recorded as exhausted, whether or not the run named a model. Its
/// account quota names no model.
fn an_antigravity_third_party_quota_spares_gemini() {
    let third_party =
        |status: &str| antigravity_result_frame(status, ANTIGRAVITY_THIRD_PARTY_QUOTA);
    for (index, model, error, exit_code, scope, recorded) in [
        (
            0,
            Some("claude-opus-5-5-high"),
            third_party("ERROR"),
            3,
            Some("claude"),
            vec![Some("claude"), Some("gpt")],
        ),
        (
            1,
            Some("gpt-oss-120b-medium"),
            third_party("ERROR"),
            0,
            Some("gpt"),
            vec![Some("gpt"), Some("claude")],
        ),
        (
            2,
            Some("claude-opus-5-5-high"),
            antigravity_result_frame("ERROR", ANTIGRAVITY_QUOTA),
            3,
            None,
            vec![None],
        ),
        // No model override: the refusal still names the third-party pool.
        (
            3,
            None,
            third_party("ERROR"),
            3,
            Some("claude"),
            vec![Some("claude"), Some("gpt")],
        ),
        (
            4,
            None,
            antigravity_result_frame("ERROR", ANTIGRAVITY_QUOTA),
            3,
            None,
            vec![None],
        ),
    ] {
        let fake = FakeProvider::new("agy", &error, "", exit_code, "");
        let run_id = format!("third-party-{index}");
        let audit = tempfile::tempdir().unwrap();
        let host = CapacityHost::new(&fake.path, audit.path());
        let spec = AgentLoopSpec {
            model: model.map(str::to_string),
            ..agent_spec(Provider::Antigravity)
        };
        let before = Utc::now();
        let outcome = dispatch_v2_activity(V2DispatchInput {
            activity_name: "limit_fixture",
            spec: &ActivityV2Spec::AgentLoop(spec),
            fs_profile: None,
            input: json!({ "prompt": "implement" }),
            audit: outcome_writer(&run_id),
            run_id: &run_id,
            host: Some(&host),
        })
        .unwrap();
        assert!(!outcome.success);
        let limit = typed_limit(outcome.message.as_deref(), "antigravity");
        assert_eq!(limit.model.as_deref(), scope, "{model:?}");
        let resets_at = limit.resets_at.expect("Antigravity said when it resets");
        if scope.is_some() {
            let reset = Duration::hours(130) + Duration::minutes(28) + Duration::seconds(28);
            assert!(
                resets_at >= before + reset - Duration::seconds(1),
                "{resets_at}"
            );
            assert!(resets_at <= Utc::now() + reset, "{resets_at}");
        }
        let limits = host.limits.lock().unwrap().clone();
        let models: Vec<_> = limits.iter().map(|seen| seen.model.as_deref()).collect();
        assert_eq!(models, recorded, "{model:?}");
        assert!(
            limits
                .iter()
                .all(|seen| seen.exhausted && seen.resets_at == Some(resets_at)),
            "{limits:?}"
        );
    }
}

/// Codex's same-day reset is the host's local time today; Claude's
/// `rate_limit_info` names the window and its epoch reset, and fails the turn
/// even on exit 0.
fn reported_resets_and_windows_are_read_from_the_providers_own_words() {
    let offset = *Local::now().offset();
    assert_ne!(offset.local_minus_utc(), 0);
    let before = Local::now().date_naive();
    let (_, message, _, _) = dispatch(
        0,
        &case(
            "codex",
            Provider::Codex,
            codex_limit_frames(CODEX_LIMIT_TODAY),
            "",
            1,
            true,
        ),
    );
    let limit = typed_limit(message.as_deref(), "codex");
    let after = Local::now().date_naive();
    let resets_at = limit.resets_at.expect("codex said when it resets");
    let expected_before = before
        .and_hms_opt(15, 42, 0)
        .unwrap()
        .and_local_timezone(offset)
        .single()
        .unwrap()
        .with_timezone(&Utc);
    let expected_after = after
        .and_hms_opt(15, 42, 0)
        .unwrap()
        .and_local_timezone(offset)
        .single()
        .unwrap()
        .with_timezone(&Utc);
    assert!(
        resets_at >= expected_before && resets_at <= expected_after,
        "UTC instant must honor host offset {offset}: {resets_at} not in {expected_before}..={expected_after}"
    );
    assert_eq!(
        (resets_at.hour(), resets_at.minute()),
        (10, 42),
        "{message:?}"
    );
    let local = resets_at.with_timezone(&Local);
    assert_eq!((local.hour(), local.minute()), (15, 42), "{message:?}");
    assert!(local.date_naive() >= before && local.date_naive() <= after);
    assert_eq!(limit.model, None, "the limit names no model");

    let resets_at = DateTime::from_timestamp(1_791_561_600, 0).unwrap();
    let stdout = format!(
        "{}\n{}",
        r#"{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":1791561600,"rateLimitType":"seven_day_opus"}}"#,
        r#"{"type":"result","subtype":"success","is_error":true,"result":"You've reached your Opus limit"}"#
    );
    let (success, message, limits, _) =
        dispatch(1, &case("claude", Provider::Claude, stdout, "", 0, true));
    assert!(!success, "a limit result fails the turn on exit 0");
    let limit = typed_limit(message.as_deref(), "claude");
    assert_eq!(limit.window.as_deref(), Some("seven_day_opus"));
    assert_eq!(limit.model.as_deref(), Some("opus"));
    assert_eq!(limit.resets_at, Some(resets_at));
    assert_eq!(limits.len(), 1);
    assert_eq!(limits[0].window.as_deref(), Some("seven_day_opus"));
    assert_eq!(limits[0].resets_at, Some(resets_at));
}

/// The incident runs spent a step recovery on a quota. Now the provider is
/// invoked once, neither recovery runs, and the failure handoff gets the typed
/// code.
fn a_usage_limit_skips_recovery_and_hands_off() {
    let worktree = tempfile::tempdir().unwrap();
    let fake = FakeProvider::new("agy", &antigravity_quota_stdout(), "", 1, "");
    let host = CapacityHost::new(&fake.path, worktree.path());
    let run = run_job(
        &implementation_job(agent_spec(Provider::Antigravity)),
        &host,
        "limit-run",
    );

    let message = failure_message(&run.outcome);
    typed_limit(Some(&message), "antigravity");
    assert_eq!(
        fake.invocations(),
        1,
        "the limited account is not asked again"
    );
    assert!(host.calls("step_fix").is_empty(), "no step recovery runs");
    assert_eq!(
        *host.final_recovery_admissions.lock().unwrap(),
        0,
        "final recovery is not admitted"
    );
    assert!(host.calls("decide").is_empty(), "no final recovery runs");
    let handoff = host.calls("handoff");
    assert_eq!(handoff.len(), 1, "one failure handoff runs");
    assert_eq!(handoff[0]["error_code"], "provider_limit", "{handoff:?}");
    assert_eq!(
        host.limits.lock().unwrap().len(),
        1,
        "the limit is recorded"
    );
}

/// [ORB-17288] A crew that sets `env` is its own account: its usage-limit
/// failure names that account after the provider, still parses as the limit
/// the provider reported, and its reading and invocation are attributed to
/// it rather than to the provider's default login.
fn a_crew_accounts_limit_names_its_account() {
    let stdout = format!(
        "{}\n{}",
        r#"{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":1791561600,"rateLimitType":"five_hour"}}"#,
        r#"{"type":"result","subtype":"success","is_error":true,"result":"You've hit your usage limit"}"#
    );
    let fake = FakeProvider::new("claude", &stdout, "", 0, "");
    let audit = tempfile::tempdir().unwrap();
    let host = CapacityHost::new(&fake.path, audit.path());
    let spec = AgentLoopSpec {
        crew_account: Some("opus-credits".into()),
        ..agent_spec(Provider::Claude)
    };
    let outcome = dispatch_v2_activity(V2DispatchInput {
        activity_name: "limit_fixture",
        spec: &ActivityV2Spec::AgentLoop(spec),
        fs_profile: None,
        input: json!({ "prompt": "implement" }),
        audit: outcome_writer("limit-account"),
        run_id: "limit-account",
        host: Some(&host),
    })
    .unwrap();
    assert!(!outcome.success);
    let message = outcome.message.as_deref();
    let limit = typed_limit(message, "claude");
    assert_eq!(failed_account(message.unwrap()), Some("opus-credits"));
    assert_eq!(limit.window.as_deref(), Some("five_hour"));
    assert_eq!(
        limit.resets_at,
        DateTime::from_timestamp(1_791_561_600, 0),
        "the account token leaves the limit's own tokens readable"
    );
    let limits = host.limits.lock().unwrap().clone();
    assert!(!limits.is_empty(), "the reading is recorded");
    assert!(
        limits
            .iter()
            .all(|reading| reading.account.as_deref() == Some("opus-credits")),
        "every reading belongs to the crew account: {limits:?}"
    );
    let invocation = outcome.invocation.expect("the turn's invocation trace");
    assert_eq!(invocation.account.as_deref(), Some("opus-credits"));
}

/// Behavior-distinct rows share one bounded family process.
#[test]
fn provider_limit_contracts_1() {
    let parent_timezone = std::env::var_os("TZ");
    crate::git_fixture::isolated_with_timezone(
        module_path!(),
        "provider_limit_contracts_1",
        Some("<+05>-5"),
        || {
            assert_eq!(std::env::var("TZ").as_deref(), Ok("<+05>-5"));
            assert_eq!(Local::now().offset().local_minus_utc(), 5 * 3600);
            assert_ne!(Local::now().offset().local_minus_utc(), 0);
            crate::git_fixture::run_scenarios(&[
                (
                    "usage_limits_are_typed_only_from_text_the_failed_provider_wrote",
                    usage_limits_are_typed_only_from_text_the_failed_provider_wrote,
                ),
                (
                    "an_antigravity_error_result_on_exit_zero_is_a_usage_limit",
                    an_antigravity_error_result_on_exit_zero_is_a_usage_limit,
                ),
                (
                    "an_antigravity_third_party_quota_spares_gemini",
                    an_antigravity_third_party_quota_spares_gemini,
                ),
                (
                    "reported_resets_and_windows_are_read_from_the_providers_own_words",
                    reported_resets_and_windows_are_read_from_the_providers_own_words,
                ),
                (
                    "a_usage_limit_skips_recovery_and_hands_off",
                    a_usage_limit_skips_recovery_and_hands_off,
                ),
                (
                    "a_crew_accounts_limit_names_its_account",
                    a_crew_accounts_limit_names_its_account,
                ),
            ]);
        },
    );
    assert_eq!(std::env::var_os("TZ"), parent_timezone);
}

#[test]
fn muse_subscription_quota_is_a_limit_for_leaf_and_pilot() {
    crate::git_fixture::isolated_with_timezone(
        module_path!(),
        "muse_subscription_quota_is_a_limit_for_leaf_and_pilot",
        Some("UTC"),
        || {
            for (activity, reset, exit_code) in [
                ("implement_one", Some("2026-11-20T08:00:00Z"), 1),
                ("task_pilot", None, 0),
            ] {
                let suffix = reset.map_or(String::new(), |at| format!("; resets at {at}"));
                let reason = format!(
                    "API error 429: rate_limit_error: Subscription quota exhausted{suffix}"
                );
                let stdout = json!({"payload_type":"run.terminal.failed", "payload":{"kind":"run_terminal", "terminal":"failed", "text":reason}}).to_string();
                let fake = FakeProvider::new("muse", &stdout, "", exit_code, "");
                let audit = tempfile::tempdir().unwrap();
                let host = CapacityHost::new(&fake.path, audit.path());
                let outcome = dispatch_v2_activity(V2DispatchInput {
                    activity_name: activity,
                    spec: &ActivityV2Spec::AgentLoop(agent_spec(Provider::Muse)),
                    fs_profile: None,
                    input: json!({"prompt":"implement"}),
                    audit: outcome_writer(activity),
                    run_id: activity,
                    host: Some(&host),
                })
                .unwrap();
                assert!(!outcome.success);
                let limit = typed_limit(outcome.message.as_deref(), "muse");
                assert_eq!(limit.resets_at, reset.map(|at| at.parse().unwrap()));
                let limits = host.limits.lock().unwrap();
                let [observation] = limits.as_slice() else {
                    panic!("expected one observation: {limits:?}");
                };
                assert_eq!(observation.provider, "muse");
                assert_eq!(observation.source, ProviderLimitSource::Error);
                assert!(observation.exhausted && observation.gating);
                assert_eq!(observation.resets_at, limit.resets_at);
            }
        },
    );
}
