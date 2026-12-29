#![allow(missing_docs, clippy::expect_used, clippy::unwrap_used)]

//! Scheduling and coverage guarantees through the public automation boundary.

#[path = "scheduling/breaker_read.rs"]
mod breaker_read;
#[path = "scheduling/condition_guards.rs"]
mod condition_guards;
#[path = "scheduling/definition_symlinks.rs"]
mod definition_symlinks;
#[path = "scheduling/delivery.rs"]
mod delivery;
#[path = "scheduling/delivery_adopt.rs"]
mod delivery_adopt;
#[path = "scheduling/delivery_recovery.rs"]
mod delivery_recovery;
#[path = "scheduling/delivery_security.rs"]
mod delivery_security;
#[path = "scheduling/failed_members.rs"]
mod failed_members;
#[path = "scheduling/frequency.rs"]
mod frequency;
#[path = "scheduling/member_consumers.rs"]
mod member_consumers;
#[path = "scheduling/missed_slot_reason.rs"]
mod missed_slot_reason;
#[path = "scheduling/pass_timing.rs"]
mod pass_timing;
#[path = "scheduling/pending_mints.rs"]
mod pending_mints;
#[path = "scheduling/released_attempts.rs"]
mod released_attempts;
#[path = "scheduling/retired_block_trigger.rs"]
mod retired_block_trigger;
#[path = "scheduling/routine_sweep.rs"]
mod routine_sweep;

use chrono::{DateTime, Duration, Local, TimeZone, Utc};
use orbit_automation::AutomationError;
use orbit_automation::auto_tasks::schedule::{
    AutoTaskDueDecision, decide_due, next_scheduled_slot, validate_schedule,
};
use orbit_automation::auto_tasks::scheduler::{
    AutoTaskDispatch, BlockedCandidateProbe, ChangeProbe, SchedulerOptions,
    run_auto_task_scheduler_at,
};
use orbit_automation::members::{
    MemberAdmission, MemberEvaluation, MemberHost, MemberOutcome, MemberPage, evaluate,
};
use orbit_automation::routines::due::{
    DueDecision, due_decision_with_grace, missed_slots_through, natural_slot_grace_for_cadence,
    next_occurrence, parse_cron, truncate_to_minute,
};
use orbit_automation::routines::loader::{RoutineCatalogLookup, RoutineSource, collect_routines};
use orbit_automation::routines::sweep::{
    RoutineDispatch, RunOwnerLiveness, SweepOptions, run_sweep_core,
};
use orbit_common::{OrbitError, test_env};
use orbit_store::Store;
use orbit_types::workflow::automation::members::{
    MemberAttempt, MemberBatchEvidence, MemberEvidence, StateMember, StateTrigger, StateTriggerKind,
};
use orbit_types::workflow::automation::{AutomationDiagnostic, AutomationState, SourceRevision};
use orbit_types::workflow::{
    AutoTaskDefinition, AutoTaskSchedule, JobRunState, MAX_AUTO_TASK_INTERVAL_MINUTES,
    MissedRunPolicy,
};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Berlin's 2025 rule: CET (+01) with CEST (+02) from 02:00 on the last
/// Sunday of March to 03:00 on the last Sunday of October.
const BERLIN_POSIX_TZ: &str = "CET-1CEST,M3.5.0,M10.5.0/3";

/// One due-decision row evaluated in zone `Tz`, with every time given in UTC.
struct DueRow {
    name: &'static str,
    cron: &'static str,
    policy: MissedRunPolicy,
    cadence: u64,
    lower: &'static str,
    now: &'static str,
    fire: Option<(&'static str, bool)>,
    skip: Option<&'static str>,
}

impl DueRow {
    fn check<Tz: TimeZone>(&self, zone: &Tz) {
        let cron = parse_cron(self.cron).unwrap();
        let grace = natural_slot_grace_for_cadence(self.cadence).unwrap();
        let lower = at(self.lower).with_timezone(zone);
        let now = at(self.now).with_timezone(zone);
        let actual = due_decision_with_grace(&cron, self.policy, &lower, &now, grace)
            .unwrap_or_else(|error| panic!("{}: {error}", self.name));
        let expected = match (self.skip, self.fire) {
            (Some(slot), _) => DueDecision::RecordSkip { slot: at(slot) },
            (None, Some((slot, is_catch_up))) => DueDecision::Fire {
                slot: at(slot),
                is_catch_up,
            },
            (None, None) => DueDecision::NotDue,
        };
        assert_eq!(in_utc(actual.clone()), expected, "{}", self.name);
        let consumed = match actual {
            DueDecision::Fire { slot, .. } | DueDecision::RecordSkip { slot } => Some(slot),
            DueDecision::NotDue => None,
        };
        if let Some(slot) = consumed {
            let again = due_decision_with_grace(&cron, self.policy, &slot, &now, grace).unwrap();
            assert_eq!(
                in_utc(again),
                DueDecision::NotDue,
                "{}: consuming the latest slot must collapse every older slot",
                self.name,
            );
        }
    }
}

#[derive(Default)]
struct RoutineHost {
    submitted: RefCell<Vec<String>>,
    states: RefCell<BTreeMap<String, JobRunState>>,
}

impl RoutineDispatch for RoutineHost {
    fn submit(&self, _: &Path, _: &str, _: &str, slot: &str) -> Result<String, OrbitError> {
        let mut submitted = self.submitted.borrow_mut();
        submitted.push(slot.into());
        Ok(format!("fixture-run-{}", submitted.len()))
    }

    fn run_state(&self, _: &Path, run: &str) -> Option<JobRunState> {
        self.states.borrow().get(run).copied()
    }

    fn run_owner_liveness(&self, _: &Path, _: &str) -> RunOwnerLiveness {
        RunOwnerLiveness::Alive
    }
}

struct AutoHost {
    root: PathBuf,
    minted: Cell<usize>,
    skip_version: RefCell<Option<String>>,
    /// The blocked-candidate probe's next answer; `Err` is a probe failure.
    blocked: RefCell<Option<Result<BlockedCandidateProbe, String>>>,
}

impl AutoTaskDispatch for AutoHost {
    fn definition_root(&self) -> PathBuf {
        self.root.clone()
    }

    fn state_dir(&self) -> PathBuf {
        self.root.join("state")
    }

    fn evaluate_delivery(
        &self,
        _: &AutoTaskDefinition,
        _: bool,
        _: DateTime<Utc>,
    ) -> Result<AutomationDiagnostic, OrbitError> {
        panic!("time fixture cannot evaluate deliveries")
    }

    fn has_open_instance(&self, _: &AutoTaskDefinition) -> Result<Option<String>, OrbitError> {
        Ok(None)
    }

    fn skip_reason(
        &self,
        _: &AutoTaskDefinition,
    ) -> Option<orbit_automation::auto_tasks::scheduler::InactivePluginSkip> {
        self.skip_version.borrow().as_ref().map(|version| {
            orbit_automation::auto_tasks::scheduler::InactivePluginSkip {
                plugin: "fixture".into(),
                version: version.clone(),
                reason: "inactive fixture plugin".into(),
            }
        })
    }

    fn mint_task(&self, _: &AutoTaskDefinition) -> Result<String, OrbitError> {
        let count = self.minted.get() + 1;
        self.minted.set(count);
        Ok(format!("fixture-task-{count}"))
    }

    fn probe_change_since_last_sweep(
        &self,
        _: &AutoTaskDefinition,
        _: &orbit_types::workflow::SkipIfUnchanged,
    ) -> Result<ChangeProbe, OrbitError> {
        panic!("time fixture has no change precondition")
    }

    fn probe_blocked_candidates(
        &self,
        _: &AutoTaskDefinition,
        _: DateTime<Utc>,
    ) -> Result<BlockedCandidateProbe, OrbitError> {
        self.blocked
            .borrow()
            .clone()
            .expect("this fixture has no blocked-candidate precondition")
            .map_err(OrbitError::Store)
    }
}

struct CoverageHost {
    evidence: RefCell<Option<MemberBatchEvidence>>,
    member: StateMember,
}

impl MemberHost for CoverageHost {
    fn head(&self, _: &str) -> Result<(String, SourceRevision), AutomationError> {
        Ok(("fixture-repo".into(), self.member.source.clone()))
    }

    fn observe(&self, _: Option<&str>, _: DateTime<Utc>) -> Result<MemberPage, AutomationError> {
        Ok(MemberPage {
            candidates: vec![self.member.clone()],
            withheld: BTreeMap::new(),
            next: None,
        })
    }

    fn admission(&self, _: &StateMember) -> Result<MemberAdmission, AutomationError> {
        Ok(MemberAdmission::Admit)
    }

    fn observable(&self, keys: &BTreeSet<String>) -> Result<BTreeSet<String>, AutomationError> {
        Ok(keys.clone())
    }

    fn lookup(&self, _: &MemberAttempt) -> Result<Option<String>, AutomationError> {
        Ok(None)
    }

    fn admit(&self, _: &MemberAttempt) -> Result<String, AutomationError> {
        Ok("fixture-run".into())
    }

    fn outcome(&self, _: &MemberAttempt) -> Result<MemberOutcome, AutomationError> {
        Ok(self
            .evidence
            .borrow()
            .clone()
            .map_or(MemberOutcome::Pending, MemberOutcome::Settled))
    }
}

fn at(value: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(value)
        .unwrap()
        .with_timezone(&Utc)
}

fn sweep_deadline() -> std::time::Instant {
    std::time::Instant::now() + std::time::Duration::from_secs(300)
}

/// Re-exec only the requested test, without the enclosing managed run's authority.
/// The shared child-test hang guard kills and reaps the child on overrun.
fn isolated(test: &str) -> bool {
    isolated_in_zone(test, "UTC")
}

/// [`isolated`], with the child's host-local zone (`TZ`) set to `zone`.
fn isolated_in_zone(test: &str, zone: &str) -> bool {
    if std::env::var("ORBIT_AUTOMATION_TEST_CHILD").as_deref() == Ok(test) {
        return false;
    }
    let fixture = tempfile::tempdir_in(test_env::canonical_temp_dir()).unwrap();
    run_child_in_zone(test, fixture.path(), zone);
    true
}

/// Run one isolated child of `test` with `dir` as its working directory, so
/// successive children can share a fixture root.
fn run_child(test: &str, dir: &Path) {
    run_child_in_zone(test, dir, "UTC");
}

fn run_child_in_zone(test: &str, dir: &Path, zone: &str) {
    let home = dir.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap());
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    command
        .args([test, "--exact", "--nocapture", "--test-threads=1"])
        .current_dir(dir)
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env_remove("ORBIT_HOME")
        .env("TZ", zone)
        .env("ORBIT_AUTOMATION_TEST_CHILD", test);
    let logs = tempfile::tempdir().unwrap();
    let output = test_env::run_child_test(&mut command, test, logs.path());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed; 0 failed"),
        "{test}: {stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn due_decisions_respect_dst_cadence_and_collapse_downtime() {
    // Cron is evaluated in host-local time, so the DST rows run in a child
    // whose host zone is Berlin's rule (as a POSIX TZ string, so no system
    // zoneinfo is needed); the UTC rows evaluate in `Utc`.
    if isolated_in_zone(
        "due_decisions_respect_dst_cadence_and_collapse_downtime",
        BERLIN_POSIX_TZ,
    ) {
        return;
    }
    assert_host_zone_is_berlin();
    enum Zone {
        Utc,
        Berlin,
    }
    struct Case {
        name: &'static str,
        zone: Zone,
        cron: &'static str,
        policy: MissedRunPolicy,
        cadence: u64,
        lower: &'static str,
        now: &'static str,
        fire: Option<(&'static str, bool)>,
    }
    use MissedRunPolicy::{CatchUpOnce, Skip};
    let cases = [
        Case {
            name: "delayed five-minute poll remains natural",
            zone: Zone::Utc,
            cron: "5 * * * *",
            policy: Skip,
            cadence: 300,
            lower: "2026-09-07T00:05:00Z",
            now: "2026-09-07T01:08:43Z",
            fire: Some(("2026-09-07T01:05:00Z", false)),
        },
        Case {
            name: "inclusive cadence grace",
            zone: Zone::Utc,
            cron: "5 * * * *",
            policy: Skip,
            cadence: 300,
            lower: "2026-09-07T00:05:00Z",
            now: "2026-09-07T01:15:00Z",
            fire: Some(("2026-09-07T01:05:00Z", false)),
        },
        Case {
            name: "real downtime skips",
            zone: Zone::Utc,
            cron: "5 * * * *",
            policy: Skip,
            cadence: 300,
            lower: "2026-09-07T00:05:00Z",
            now: "2026-09-07T01:15:01Z",
            fire: None,
        },
        Case {
            name: "real downtime catches up once",
            zone: Zone::Utc,
            cron: "5 * * * *",
            policy: CatchUpOnce,
            cadence: 300,
            lower: "2026-09-07T00:05:00Z",
            now: "2026-09-07T01:15:01Z",
            fire: Some(("2026-09-07T01:05:00Z", true)),
        },
        Case {
            name: "week collapses to latest cron slot",
            zone: Zone::Utc,
            cron: "0 22 * * *",
            policy: CatchUpOnce,
            cadence: 60,
            lower: "2026-07-01T22:00:00Z",
            now: "2026-07-08T09:30:00Z",
            fire: Some(("2026-07-07T22:00:00Z", true)),
        },
        Case {
            name: "consumed slot never refires",
            zone: Zone::Utc,
            cron: "0 22 * * *",
            policy: CatchUpOnce,
            cadence: 60,
            lower: "2026-07-07T22:00:00Z",
            now: "2026-07-08T09:30:00Z",
            fire: None,
        },
        Case {
            name: "fold first occurrence fires",
            zone: Zone::Berlin,
            cron: "30 2 * * *",
            policy: Skip,
            cadence: 60,
            lower: "2025-10-26T00:29:00Z",
            now: "2025-10-26T00:30:45Z",
            fire: Some(("2025-10-26T00:30:00Z", false)),
        },
        // Croner's daily fold policy chooses the first occurrence, so a second
        // wall-clock 02:30 must not fire the already-consumed daily schedule.
        Case {
            name: "fold second occurrence does not duplicate",
            zone: Zone::Berlin,
            cron: "30 2 * * *",
            policy: Skip,
            cadence: 60,
            lower: "2025-10-26T00:30:00Z",
            now: "2025-10-26T01:30:45Z",
            fire: None,
        },
        Case {
            // A fixed wall time inside the spring gap runs at the first real
            // instant after it (03:00 CEST), as classic cron does, and the
            // forward projection below names the same slot. Guard that real
            // slot and its consumption rather than a nonexistent local time.
            name: "fixed spring gap resolves to the first real minute after it",
            zone: Zone::Berlin,
            cron: "30 2 * * *",
            policy: CatchUpOnce,
            cadence: 60,
            lower: "2025-03-29T01:30:00Z",
            now: "2025-03-30T01:30:45Z",
            fire: Some(("2025-03-30T01:00:00Z", true)),
        },
        Case {
            name: "spring gap crosses directly to the next real slot",
            zone: Zone::Berlin,
            cron: "*/30 * * * *",
            policy: CatchUpOnce,
            cadence: 60,
            lower: "2025-03-30T00:30:00Z",
            now: "2025-03-30T01:00:45Z",
            fire: Some(("2025-03-30T01:00:00Z", false)),
        },
        Case {
            name: "consumed spring boundary cannot invent a gap slot",
            zone: Zone::Berlin,
            cron: "*/30 * * * *",
            policy: CatchUpOnce,
            cadence: 60,
            lower: "2025-03-30T01:00:00Z",
            now: "2025-03-30T01:00:45Z",
            fire: None,
        },
        Case {
            name: "day after spring gap fires",
            zone: Zone::Berlin,
            cron: "30 2 * * *",
            policy: Skip,
            cadence: 60,
            lower: "2025-03-29T01:30:00Z",
            now: "2025-03-31T00:30:45Z",
            fire: Some(("2025-03-31T00:30:00Z", false)),
        },
    ];
    for case in cases {
        let row = DueRow {
            name: case.name,
            cron: case.cron,
            policy: case.policy,
            cadence: case.cadence,
            lower: case.lower,
            now: case.now,
            fire: case.fire,
            skip: (case.name == "real downtime skips").then_some("2026-09-07T01:05:00Z"),
        };
        match case.zone {
            Zone::Utc => row.check(&Utc),
            Zone::Berlin => row.check(&Local),
        }
    }
    let cron = parse_cron("*/30 * * * *").unwrap();
    assert_eq!(
        next_occurrence(&cron, &at("2025-03-30T00:59:45Z").with_timezone(&Local))
            .unwrap()
            .with_timezone(&Utc),
        at("2025-03-30T01:00:00Z"),
        "the spring projection jumps from 01:59 to the real 03:00 slot",
    );
    assert_eq!(
        next_occurrence(
            &parse_cron("30 2 * * *").unwrap(),
            &at("2025-03-30T00:30:45Z").with_timezone(&Local),
        )
        .unwrap()
        .with_timezone(&Utc),
        at("2025-03-30T01:00:00Z"),
        "a fixed slot in the spring gap projects to the slot the due path fires",
    );
    // croner 4's strict default refuses the single-start step `a/n` that
    // croner 3 accepted, so stored definitions using it must still parse
    // [ORB-25521]; a step with no start stays refused as before.
    let single_start = parse_cron("5/20 * * * *").expect("stored `a/n` steps still parse");
    assert_eq!(
        next_occurrence(
            &single_start,
            &at("2026-09-07T00:26:00Z").with_timezone(&Utc)
        )
        .unwrap(),
        at("2026-09-07T00:45:00Z"),
        "`5/20` steps from minute 5 to the field's end",
    );
    assert!(
        parse_cron("/20 * * * *").is_err(),
        "a startless step stays invalid"
    );
    for slot in ["2025-10-26T00:30:00Z", "2025-10-26T01:30:00Z"] {
        let slot = at(slot).with_timezone(&Local);
        assert_eq!(
            truncate_to_minute(slot + Duration::seconds(45)),
            slot,
            "fold slot retains its offset"
        );
    }
}

#[test]
fn cron_validation_rejects_startless_weekday_steps_and_keeps_supported_steps() {
    if isolated("cron_validation_rejects_startless_weekday_steps_and_keeps_supported_steps") {
        return;
    }

    let invalid_cron = "0 9 1 * +/2";
    let auto_task_error = validate_schedule(&AutoTaskSchedule::cron(invalid_cron))
        .expect_err("auto-task validation rejects a startless weekday step");
    assert!(
        matches!(auto_task_error, OrbitError::InvalidInput(ref message) if message.starts_with("invalid cron expression")),
        "auto-task validation reports an invalid-cron error: {auto_task_error}"
    );

    let root = std::env::current_dir().unwrap().join(".orbit");
    let routines_dir = root.join("routines");
    std::fs::create_dir_all(&routines_dir).unwrap();
    std::fs::write(
        routines_dir.join("startless.yaml"),
        format!(
            "schemaVersion: 1\nname: startless\nenabled: true\ntrigger:\n  cron: '{invalid_cron}'\ntarget: job:fixture\n"
        ),
    )
    .unwrap();
    let collection = collect_routines(
        &[RoutineSource {
            workspace: "fixture".into(),
            orbit_dir: root,
        }],
        &|_, _| RoutineCatalogLookup {
            resolves: true,
            error: None,
        },
    );
    assert!(collection.routines.is_empty());
    assert_eq!(
        collection.errors.len(),
        1,
        "the invalid routine is rejected"
    );
    assert!(
        collection.errors[0]
            .message
            .contains("invalid cron expression"),
        "routine validation reports an invalid-cron error: {:?}",
        collection.errors
    );

    for cron in [
        "0 9 1 * +*/2",
        "*/15 * * * *",
        "0-30/5 * * * *",
        "5/20 * * * *",
    ] {
        parse_cron(cron).unwrap_or_else(|error| panic!("valid cron '{cron}' is rejected: {error}"));
        validate_schedule(&AutoTaskSchedule::cron(cron))
            .unwrap_or_else(|error| panic!("valid auto-task cron '{cron}' is rejected: {error}"));
    }
}

#[test]
fn cron_misplaced_plus_never_suggests_illegal_correction() {
    // A `+` is only legal at the very start of the whole weekday field. Any
    // other `+` must not be "corrected" to a `+*/n` suggestion that croner
    // still rejects; the error must name the illegal plus or offer a fix the
    // public validator accepts. The valid weekday AND step beside a misplaced
    // plus is the case that once slipped through: its suggestion fixes only
    // the weekday step and leaves the other plus behind.
    for cron in [
        "+/2 * * * *",
        "0 9 1 * 1,+/2",
        "+/2 9 1 * +/3",
        "+/2 * * * /3",
        "0 9 1 * +/2,+/3",
    ] {
        let error = match parse_cron(cron) {
            Ok(value) => panic!("misplaced plus '{cron}' is rejected, got {value:?}"),
            Err(error) => error,
        };
        let message = error.to_string();
        if let Some(suggestion) = extract_wildcard_suggestion(&message) {
            let item = extract_startless_item(&message)
                .unwrap_or_else(|| panic!("suggestion without a step in: {message}"));
            let fixed = cron.replacen(item, suggestion, 1);
            parse_cron(&fixed).unwrap_or_else(|error| {
                panic!("suggestion '{suggestion}' for '{cron}' still fails: {error}")
            });
        } else {
            assert!(
                message.contains("illegal character '+'")
                    || message.contains("illegal character `+'"),
                "misplaced plus '{cron}' names the illegal plus: {message}",
            );
        }
        validate_schedule(&AutoTaskSchedule::cron(cron))
            .expect_err("auto-task validation rejects a misplaced plus");
    }

    let error = match parse_cron("0 9 1 * +/2") {
        Ok(value) => panic!("startless weekday AND step is rejected, got {value:?}"),
        Err(error) => error,
    };
    assert!(
        error.to_string().contains("'+*/2'"),
        "weekday AND position still suggests '+*/2': {error}",
    );
    parse_cron("0 9 1 * +*/2")
        .unwrap_or_else(|error| panic!("suggested weekday AND form is rejected: {error}"));
}

fn extract_startless_item(message: &str) -> Option<&str> {
    let start = message.find("step '")? + "step '".len();
    let end = message[start..].find('\'')?;
    Some(&message[start..start + end])
}

fn extract_wildcard_suggestion(message: &str) -> Option<&str> {
    let start = message.find("use '")? + "use '".len();
    let end = message[start..].find('\'')?;
    Some(&message[start..start + end])
}

/// The DST rows mean nothing if the child's host zone silently fell back to
/// UTC, so prove the zone first.
fn assert_host_zone_is_berlin() {
    for (instant, hours) in [("2025-01-15T12:00:00Z", 1), ("2025-07-15T12:00:00Z", 2)] {
        assert_eq!(
            at(instant).with_timezone(&Local).offset().local_minus_utc(),
            hours * 3600,
            "host-local zone must follow {BERLIN_POSIX_TZ} at {instant}",
        );
    }
}

/// A decision with its slot reported in UTC, as the stores record it.
fn in_utc<Tz: TimeZone>(decision: DueDecision<Tz>) -> DueDecision<Utc> {
    match decision {
        DueDecision::NotDue => DueDecision::NotDue,
        DueDecision::Fire { slot, is_catch_up } => DueDecision::Fire {
            slot: slot.with_timezone(&Utc),
            is_catch_up,
        },
        DueDecision::RecordSkip { slot } => DueDecision::RecordSkip {
            slot: slot.with_timezone(&Utc),
        },
    }
}

#[test]
fn interval_decisions_validate_ranges_and_preserve_the_anchor() {
    let baseline = at("2026-01-01T00:07:30Z");
    let schedule = AutoTaskSchedule::every_minutes(60);
    for (name, now, consumed, expected, next) in [
        (
            "before baseline",
            baseline - Duration::seconds(1),
            None,
            None,
            baseline + Duration::hours(1),
        ),
        (
            "before boundary",
            baseline + Duration::minutes(59),
            None,
            None,
            baseline + Duration::hours(1),
        ),
        (
            "inclusive boundary",
            baseline + Duration::hours(1),
            None,
            Some(baseline + Duration::hours(1)),
            baseline + Duration::hours(2),
        ),
        (
            "week collapse",
            baseline + Duration::days(7) + Duration::minutes(29),
            None,
            Some(baseline + Duration::days(7)),
            baseline + Duration::days(7) + Duration::hours(1),
        ),
        (
            "consumed latest boundary",
            baseline + Duration::days(7) + Duration::minutes(29),
            Some(baseline + Duration::days(7)),
            None,
            baseline + Duration::days(7) + Duration::hours(1),
        ),
    ] {
        assert_eq!(
            decide_due(&schedule, baseline, consumed, now).unwrap(),
            expected.map_or(AutoTaskDueDecision::NotDue, |slot| {
                AutoTaskDueDecision::Fire {
                    slot: slot.to_rfc3339(),
                }
            }),
            "{name}"
        );
        assert_eq!(
            next_scheduled_slot(&schedule, Some(baseline), now).unwrap(),
            Some(next),
            "{name}: projection stays strictly ahead of now"
        );
    }
    for minutes in [0, MAX_AUTO_TASK_INTERVAL_MINUTES + 1, u64::MAX] {
        let schedule = AutoTaskSchedule::every_minutes(minutes);
        assert!(
            validate_schedule(&schedule).is_err(),
            "invalid interval {minutes} is rejected by validation"
        );
        assert!(
            decide_due(&schedule, baseline, None, baseline + Duration::days(7)).is_err(),
            "invalid interval {minutes} cannot reach due arithmetic"
        );
        assert!(
            next_scheduled_slot(&schedule, Some(baseline), baseline).is_err(),
            "invalid interval {minutes} cannot reach projection arithmetic"
        );
    }
    for minutes in [1, MAX_AUTO_TASK_INTERVAL_MINUTES] {
        let schedule = AutoTaskSchedule::every_minutes(minutes);
        validate_schedule(&schedule).unwrap();
        let boundary = baseline + Duration::minutes(i64::try_from(minutes).unwrap());
        assert_eq!(
            decide_due(&schedule, baseline, None, boundary).unwrap(),
            AutoTaskDueDecision::Fire {
                slot: boundary.to_rfc3339()
            }
        );
        assert_eq!(
            next_scheduled_slot(&schedule, Some(baseline), baseline).unwrap(),
            Some(boundary),
            "supported interval {minutes} still projects its next boundary"
        );
    }
    assert!(
        next_scheduled_slot(
            &schedule,
            Some(DateTime::<Utc>::MAX_UTC),
            DateTime::<Utc>::MAX_UTC
        )
        .is_err(),
        "unrepresentable future boundary must fail without wrapping"
    );
}

#[test]
fn scheduler_ticks_collapse_catch_up_and_wait_for_terminal_overlap() {
    if isolated("scheduler_ticks_collapse_catch_up_and_wait_for_terminal_overlap") {
        return;
    }
    let root = std::env::current_dir().unwrap().join(".orbit");
    std::fs::create_dir_all(root.join("routines")).unwrap();
    std::fs::write(root.join("routines/overlap.yaml"), "schemaVersion: 1\nname: overlap\nenabled: true\ntrigger:\n  cron: '* * * * *'\n  missed_run: catch_up_once\ntarget: job:fixture\npolicy:\n  overlap: forbid\n  timeout_minutes: 30\n").unwrap();
    let collection = collect_routines(
        &[RoutineSource {
            workspace: "fixture".into(),
            orbit_dir: root.clone(),
        }],
        &|_, _| RoutineCatalogLookup {
            resolves: true,
            error: None,
        },
    );
    assert!(collection.errors.is_empty(), "{:?}", collection.errors);
    assert_eq!(collection.routines.len(), 1);
    let store = Store::open(&root.join("routine.db")).unwrap();
    let host = RoutineHost::default();
    for (now, terminal, action, count, slot) in [
        ("2026-10-03T00:00:30Z", false, "baselined", 0, None),
        (
            "2026-10-03T00:01:20Z",
            false,
            "fired",
            1,
            Some("2026-10-03T00:01:00Z"),
        ),
        (
            "2026-10-03T00:02:20Z",
            false,
            "skipped",
            1,
            Some("2026-10-03T00:02:00Z"),
        ),
        (
            "2026-10-03T00:03:20Z",
            false,
            "skipped",
            1,
            Some("2026-10-03T00:03:00Z"),
        ),
        (
            "2026-10-03T00:03:20Z",
            true,
            "fired",
            2,
            Some("2026-10-03T00:03:00Z"),
        ),
        ("2026-10-03T00:03:45Z", true, "skipped", 2, None),
    ] {
        host.states.borrow_mut().insert(
            "fixture-run-1".into(),
            if terminal {
                JobRunState::Success
            } else {
                JobRunState::Running
            },
        );
        let reports = run_sweep_core(
            &store,
            &collection,
            &host,
            SweepOptions::default(),
            at(now),
            sweep_deadline(),
        )
        .unwrap();
        assert_eq!(
            reports[0].action, action,
            "routine tick {now}, terminal={terminal}: {:?}",
            reports[0]
        );
        assert_eq!(
            reports[0].slot,
            slot.map(|s| at(s).to_rfc3339()),
            "routine tick {now}"
        );
        assert_eq!(
            host.submitted.borrow().len(),
            count,
            "overlap must wait, then submit only the latest slot once"
        );
        if !terminal && action == "skipped" {
            assert_eq!(reports[0].reason.as_deref(), Some("overlap_in_flight"));
        }
    }
    assert_eq!(
        store
            .read()
            .unwrap()
            .routine()
            .recent_fires("overlap", 20)
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        store
            .read()
            .unwrap()
            .routine()
            .cursor("overlap")
            .unwrap()
            .unwrap()
            .last_slot,
        Some(at("2026-10-03T00:03:00Z").to_rfc3339())
    );

    for (name, schedule) in [
        ("interval", "every_minutes: 60"),
        ("cron", "cron: '7 * * * *'"),
    ] {
        let root = root.join(name);
        std::fs::create_dir_all(root.join("auto_tasks")).unwrap();
        std::fs::write(root.join("auto_tasks/catchup.yaml"), format!("schemaVersion: 1\nname: catchup\nenabled: true\nschedule:\n  {schedule}\ndedupe: always\ntemplate:\n  title: Catch-up fixture\n")).unwrap();
        let host = AutoHost {
            root,
            minted: Cell::new(0),
            skip_version: RefCell::new(None),
            blocked: RefCell::new(None),
        };
        for (now, action, count, slot) in [
            ("2026-10-01T00:07:00Z", "baselined", 0, None),
            (
                "2026-10-08T00:36:00Z",
                "fired",
                1,
                Some("2026-10-08T00:07:00Z"),
            ),
            ("2026-10-08T00:36:00Z", "skipped", 1, None),
            (
                "2026-10-08T01:07:00Z",
                "fired",
                2,
                Some("2026-10-08T01:07:00Z"),
            ),
        ] {
            let outcome =
                run_auto_task_scheduler_at(&host, at(now), SchedulerOptions::default()).unwrap();
            assert!(outcome.errors.is_empty(), "{name}: {:?}", outcome.errors);
            assert_eq!(outcome.reports.len(), 1);
            assert_eq!(
                outcome.reports[0].action, action,
                "{name} tick {now}: {:?}",
                outcome.reports[0]
            );
            assert_eq!(
                outcome.reports[0].slot,
                slot.map(|s| at(s).to_rfc3339()),
                "{name} tick {now}"
            );
            assert_eq!(
                host.minted.get(),
                count,
                "{name}: downtime must mint at most one task per latest slot"
            );
        }
        let cursors = orbit_store::AutoTaskStore::cursor_store(&orbit_store::cursor_state_path(
            &host.state_dir(),
        ))
        .read()
        .auto_task()
        .get()
        .unwrap();
        assert_eq!(
            cursors.definitions["catchup"].last_slot,
            Some(at("2026-10-08T01:07:00Z").to_rfc3339())
        );
        assert!(cursors.definitions["catchup"].pending.is_none());
    }
}

/// `name.yaml` beside `name.yml` were two definitions of one auto-task: the
/// enabled alias fired on the cursor the disabled canonical file owns
/// [ORB-25602]. Both are refused, by file name, and the rest still fire.
#[test]
fn two_files_defining_one_auto_task_name_are_both_refused() {
    if isolated("two_files_defining_one_auto_task_name_are_both_refused") {
        return;
    }
    let root = std::env::current_dir().unwrap().join(".orbit");
    let dir = root.join("auto_tasks");
    std::fs::create_dir_all(&dir).unwrap();
    let body = |name: &str, enabled: bool| {
        format!(
            "schemaVersion: 1\nname: {name}\nenabled: {enabled}\nschedule:\n  every_minutes: 60\n\
             dedupe: always\ntemplate:\n  title: {name} fixture\n"
        )
    };
    std::fs::write(dir.join("twin.yaml"), body("twin", false)).unwrap();
    std::fs::write(dir.join("twin.yml"), body("twin", true)).unwrap();
    std::fs::write(dir.join("single.yaml"), body("single", true)).unwrap();
    let host = AutoHost {
        root,
        minted: Cell::new(0),
        skip_version: RefCell::new(None),
        blocked: RefCell::new(None),
    };

    for (now, minted) in [("2026-10-01T00:00:00Z", 0), ("2026-10-01T01:00:00Z", 1)] {
        let outcome =
            run_auto_task_scheduler_at(&host, at(now), SchedulerOptions::default()).unwrap();
        let reported = outcome
            .reports
            .iter()
            .map(|report| (report.name.as_str(), report.action))
            .collect::<Vec<_>>();
        assert_eq!(reported.len(), 1, "{now}: {reported:?}");
        assert_eq!(reported[0].0, "single", "{now}");
        assert_eq!(host.minted.get(), minted, "{now}: only `single` mints");

        let mut refused = outcome
            .errors
            .iter()
            .map(|error| {
                assert!(
                    error.message.contains("twin.yaml") && error.message.contains("twin.yml"),
                    "{}",
                    error.message
                );
                error.path.as_ref().unwrap().file_name().unwrap().to_owned()
            })
            .collect::<Vec<_>>();
        refused.sort();
        assert_eq!(refused, ["twin.yaml", "twin.yml"], "{now}");
    }
    let cursors = orbit_store::AutoTaskStore::cursor_store(&orbit_store::cursor_state_path(
        &host.state_dir(),
    ))
    .read()
    .auto_task()
    .get()
    .unwrap();
    assert!(!cursors.definitions.contains_key("twin"));
}

/// A zero-limit walk returned `more: false` without looking, so a due missed
/// slot read as an empty interval [ORB-25602].
#[test]
fn a_zero_limit_missed_slot_walk_still_reports_a_due_slot() {
    let cron = parse_cron("* * * * *").unwrap();
    let now = at("2026-10-01T12:00:00Z");
    let lower = at("2026-10-01T10:00:00Z");
    let grace = Duration::seconds(90);

    let due = missed_slots_through(&cron, &lower, &now, &now, grace, true, 0).unwrap();
    assert!(due.slots.is_empty());
    assert!(due.more, "a past-grace slot after the lower bound is due");

    let empty = missed_slots_through(&cron, &lower, &lower, &now, grace, true, 0).unwrap();
    assert!(empty.slots.is_empty());
    assert!(!empty.more, "an empty interval has no further slot");

    let page = missed_slots_through(&cron, &lower, &now, &now, grace, true, 2).unwrap();
    assert_eq!(
        page.slots,
        [at("2026-10-01T10:01:00Z"), at("2026-10-01T10:02:00Z")]
    );
    assert!(page.more);
}

fn member_tick(
    store: &Store,
    host: &CoverageHost,
    minute: i64,
) -> Result<AutomationDiagnostic, AutomationError> {
    evaluate(
        store,
        host,
        MemberEvaluation {
            consumer: "fixture/member-coverage",
            epoch: "fixture-epoch",
            enabled: true,
            dry_run: false,
            now: host.member.first_seen + Duration::minutes(minute),
            trigger: &StateTrigger {
                kind: StateTriggerKind::PreparationEligible,
                owner_machine: "fixture-host".into(),
                branch: "fixture-branch".into(),
                debounce_minutes: 2,
                max_wait_minutes: 10,
                max_items: 1,
                retries: 1,
                deadline_minutes: 30,
                batch_size: Some(1),
                eligibility: Default::default(),
                freshness: Default::default(),
            },
        },
    )
}

#[test]
fn forged_member_outputs_never_advance_coverage() {
    if isolated("forged_member_outputs_never_advance_coverage") {
        return;
    }
    for forgery in [
        "outer run",
        "outer attempt",
        "member run",
        "member attempt",
        "unknown member",
        "input fingerprint",
        "empty resulting fingerprint",
        "null result",
        "duplicate member",
    ] {
        let store = Store::open_in_memory().unwrap();
        let host = CoverageHost {
            evidence: RefCell::new(None),
            member: StateMember {
                key: "fixture-member".into(),
                task_ids: vec!["fixture-task".into()],
                fingerprint: "fixture-input".into(),
                source: SourceRevision {
                    commit: "fixture-head".into(),
                    tree: "fixture-tree".into(),
                },
                evidence: serde_json::json!({}),
                first_seen: at("2026-01-01T00:00:00Z"),
                changed_at: at("2026-01-01T00:00:00Z"),
                crew: None,
            },
        };
        assert_eq!(member_tick(&store, &host, 0).unwrap().reason, "debouncing");
        assert_eq!(member_tick(&store, &host, 2).unwrap().reason, "fired");
        let before = store
            .read()
            .and_then(|snapshot| snapshot.automation().state("fixture/member-coverage"))
            .unwrap()
            .unwrap();
        let attempt = before.members.as_ref().unwrap().active.as_ref().unwrap();
        let valid = MemberBatchEvidence {
            action_id: attempt.action_id.clone().unwrap(),
            attempt_id: attempt.id.clone(),
            failed: BTreeMap::new(),
            superseded: BTreeMap::new(),
            applied: vec![MemberEvidence {
                action_id: attempt.action_id.clone().unwrap(),
                attempt_id: attempt.id.clone(),
                member_key: host.member.key.clone(),
                input_fingerprint: host.member.fingerprint.clone(),
                resulting_fingerprint: host.member.fingerprint.clone(),
                ready: true,
                result: serde_json::json!({"task_id": "fixture-task"}),
            }],
        };
        let mut forged = valid.clone();
        match forgery {
            "outer run" => forged.action_id = "wrong-run".into(),
            "outer attempt" => forged.attempt_id = "wrong-attempt".into(),
            "member run" => forged.applied[0].action_id = "wrong-run".into(),
            "member attempt" => forged.applied[0].attempt_id = "wrong-attempt".into(),
            "unknown member" => forged.applied[0].member_key = "wrong-member".into(),
            "input fingerprint" => forged.applied[0].input_fingerprint = "wrong-input".into(),
            "empty resulting fingerprint" => forged.applied[0].resulting_fingerprint.clear(),
            "null result" => forged.applied[0].result = serde_json::Value::Null,
            "duplicate member" => forged.applied.push(forged.applied[0].clone()),
            _ => unreachable!(),
        }
        *host.evidence.borrow_mut() = Some(forged);
        assert!(
            matches!(
                member_tick(&store, &host, 3),
                Err(AutomationError::Evidence(_))
            ),
            "{forgery}: forged output must be rejected"
        );
        assert_eq!(
            store
                .read()
                .and_then(|snapshot| snapshot.automation().state("fixture/member-coverage"))
                .unwrap()
                .unwrap(),
            before,
            "{forgery}: failed evidence cannot change the checkpoint or assessments"
        );
        assert!(
            store
                .read()
                .and_then(|snapshot| snapshot
                    .automation()
                    .receipts("fixture/member-coverage", 20))
                .unwrap()
                .is_empty(),
            "{forgery}: failed evidence cannot mint a coverage receipt"
        );
        *host.evidence.borrow_mut() = Some(valid);
        member_tick(&store, &host, 4).unwrap();
        let state = store
            .read()
            .and_then(|snapshot| snapshot.automation().state("fixture/member-coverage"))
            .unwrap()
            .unwrap();
        let members = state.members.unwrap();
        assert!(members.active.is_none());
        assert!(members.pending.is_empty());
        assert_eq!(
            members.assessed[&host.member.key].resulting_fingerprint,
            host.member.fingerprint
        );
        assert_eq!(
            store
                .read()
                .and_then(|snapshot| snapshot
                    .automation()
                    .receipts("fixture/member-coverage", 20))
                .unwrap()
                .len(),
            1,
            "{forgery}: correct evidence still advances coverage exactly once"
        );
    }
}

#[test]
fn inactive_plugin_warning_is_deduplicated_across_scheduler_passes() {
    if isolated("inactive_plugin_warning_is_deduplicated_across_scheduler_passes") {
        return;
    }
    use std::sync::{Arc, Mutex};
    use tracing_subscriber::Layer;
    use tracing_subscriber::layer::SubscriberExt;
    struct Capture(Arc<Mutex<Vec<tracing::Level>>>);
    impl<S: tracing::Subscriber> Layer<S> for Capture {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _: tracing_subscriber::layer::Context<'_, S>,
        ) {
            if event.metadata().target() == "orbit.automation.auto_tasks" {
                self.0.lock().unwrap().push(*event.metadata().level());
            }
        }
    }
    let levels = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::registry().with(Capture(levels.clone()));
    tracing::subscriber::with_default(subscriber, || {
        for workspace in ["one", "two"] {
            let root = std::env::current_dir()
                .unwrap()
                .join(workspace)
                .join(".orbit");
            std::fs::create_dir_all(root.join("auto_tasks")).unwrap();
            std::fs::create_dir_all(root.join("state")).unwrap();
            std::fs::write(root.join("auto_tasks/parked.yaml"), "schemaVersion: 1\nname: parked\nenabled: true\nschedule:\n  every_minutes: 60\ndedupe: always\ntemplate:\n  title: Parked fixture\n").unwrap();
            let host = AutoHost {
                root,
                minted: Cell::new(0),
                skip_version: RefCell::new(Some("1.0".into())),
                blocked: RefCell::new(None),
            };
            let versions: &[&str] = if workspace == "one" {
                &["1.0", "1.0", "2.0", "2.0"]
            } else {
                &["1.0"]
            };
            for version in versions {
                *host.skip_version.borrow_mut() = Some((*version).into());
                let outcome = run_auto_task_scheduler_at(
                    &host,
                    at("2026-10-07T00:00:00Z"),
                    SchedulerOptions::default(),
                )
                .unwrap();
                assert!(outcome.errors.is_empty());
                assert_eq!(outcome.reports.len(), 1);
                assert_eq!(outcome.reports[0].action, "skipped");
                assert_eq!(host.minted.get(), 0);
            }
        }
    });
    assert_eq!(
        *levels.lock().unwrap(),
        [
            tracing::Level::WARN,
            tracing::Level::DEBUG,
            tracing::Level::WARN,
            tracing::Level::DEBUG,
            tracing::Level::WARN
        ],
        "repeat passes must downgrade while a new version or workspace warns once"
    );
}

/// Each clock tick is a new process, so the warned key must outlive the
/// process: two ticks against one root warn once in total.
#[test]
fn inactive_plugin_warning_is_deduplicated_across_clock_tick_processes() {
    const TEST: &str = "inactive_plugin_warning_is_deduplicated_across_clock_tick_processes";
    let levels_path = Path::new("levels.log");
    if std::env::var("ORBIT_AUTOMATION_TEST_CHILD").as_deref() != Ok(TEST) {
        let fixture = tempfile::tempdir_in(test_env::canonical_temp_dir()).unwrap();
        run_child(TEST, fixture.path());
        run_child(TEST, fixture.path());
        let levels = std::fs::read_to_string(fixture.path().join(levels_path)).unwrap();
        assert_eq!(
            levels.lines().collect::<Vec<_>>(),
            ["WARN", "DEBUG"],
            "the second tick process must not repeat the first one's warning"
        );
        return;
    }
    use std::io::Write;
    use std::sync::{Arc, Mutex};
    use tracing_subscriber::Layer;
    use tracing_subscriber::layer::SubscriberExt;
    struct Capture(Arc<Mutex<Vec<tracing::Level>>>);
    impl<S: tracing::Subscriber> Layer<S> for Capture {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _: tracing_subscriber::layer::Context<'_, S>,
        ) {
            if event.metadata().target() == "orbit.automation.auto_tasks" {
                self.0.lock().unwrap().push(*event.metadata().level());
            }
        }
    }
    let root = std::env::current_dir().unwrap().join(".orbit");
    std::fs::create_dir_all(root.join("auto_tasks")).unwrap();
    std::fs::write(root.join("auto_tasks/parked.yaml"), "schemaVersion: 1\nname: parked\nenabled: true\nschedule:\n  every_minutes: 60\ndedupe: always\ntemplate:\n  title: Parked fixture\n").unwrap();
    let host = AutoHost {
        root,
        minted: Cell::new(0),
        skip_version: RefCell::new(Some("1.0".into())),
        blocked: RefCell::new(None),
    };
    let levels = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::registry().with(Capture(levels.clone()));
    tracing::subscriber::with_default(subscriber, || {
        let outcome = run_auto_task_scheduler_at(
            &host,
            at("2026-10-07T00:00:00Z"),
            SchedulerOptions::default(),
        )
        .unwrap();
        assert_eq!(outcome.reports[0].action, "skipped");
    });
    assert_eq!(host.minted.get(), 0);
    let mut log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(levels_path)
        .unwrap();
    for level in levels.lock().unwrap().iter() {
        writeln!(log, "{level}").unwrap();
    }
}

/// `skip_unless_blocked_candidates` skips only when the host establishes that
/// no episode awaits triage, and records that skip like `skip_if_unchanged`;
/// a probe that cannot answer mints, so a broken probe never hides a block.
#[test]
fn blocked_candidate_precondition_skips_only_on_a_definite_none() {
    if isolated("blocked_candidate_precondition_skips_only_on_a_definite_none") {
        return;
    }
    let root = std::env::current_dir().unwrap().join(".orbit");
    std::fs::create_dir_all(root.join("auto_tasks")).unwrap();
    std::fs::write(
        root.join("auto_tasks/triage.yaml"),
        "schemaVersion: 1\nname: triage\nenabled: true\nschedule:\n  every_minutes: 1\n\
         dedupe: always\nskip_unless_blocked_candidates: true\ntemplate:\n  title: Triage fixture\n",
    )
    .unwrap();
    let host = AutoHost {
        root,
        minted: Cell::new(0),
        skip_version: RefCell::new(None),
        blocked: RefCell::new(None),
    };
    let tick = |now: &str, probe: Result<BlockedCandidateProbe, String>| {
        *host.blocked.borrow_mut() = Some(probe);
        let mut outcome =
            run_auto_task_scheduler_at(&host, at(now), SchedulerOptions::default()).unwrap();
        assert!(outcome.errors.is_empty(), "{:?}", outcome.errors);
        outcome.reports.remove(0)
    };
    let none = || Ok(BlockedCandidateProbe::None { blocked: 3 });
    assert_eq!(tick("2026-10-21T00:00:30Z", none()).action, "baselined");

    let skipped = tick("2026-10-21T00:02:30Z", none());
    assert_eq!(skipped.action, "skipped", "{skipped:?}");
    assert_eq!(
        skipped.reason.as_deref(),
        Some("no_blocked_candidates: 3 blocked task(s) read; no block episode awaits triage")
    );
    assert_eq!(host.minted.get(), 0, "a definite none mints nothing");
    let cursors = orbit_store::AutoTaskStore::cursor_store(&orbit_store::cursor_state_path(
        &host.state_dir(),
    ))
    .read()
    .auto_task()
    .get()
    .unwrap();
    let skip = cursors.definitions["triage"].last_skip.clone().unwrap();
    assert_eq!(skip.reason, "no_blocked_candidates");
    assert_eq!(
        skip.slot,
        at("2026-10-21T00:02:30Z").to_rfc3339(),
        "interval slots keep the baseline anchor"
    );

    for (now, probe) in [
        ("2026-10-21T00:04:30Z", Err("store unreadable".to_string())),
        (
            "2026-10-21T00:06:30Z",
            Ok(BlockedCandidateProbe::Unknown {
                reason: "history unreadable".into(),
            }),
        ),
    ] {
        let fired = tick(now, probe);
        assert_eq!(
            fired.action, "fired",
            "an inconclusive probe mints: {fired:?}"
        );
        assert!(
            fired.reason.as_deref().is_some_and(|reason| reason
                .starts_with("no_blocked_candidates precondition inconclusive; minted")),
            "{fired:?}"
        );
    }
    let fired = tick(
        "2026-10-21T00:08:30Z",
        Ok(BlockedCandidateProbe::Qualifying {
            task_ids: vec!["fixture-blocked".into()],
        }),
    );
    assert_eq!(fired.action, "fired", "{fired:?}");
    assert_eq!(host.minted.get(), 3);
}
