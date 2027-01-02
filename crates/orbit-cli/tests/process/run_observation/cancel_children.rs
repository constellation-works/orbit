//! Cancelling a run also stops the child process of its step.

use orbit_common::env_vars::ORBIT_REQUIRE_SANDBOX_EXEC;
use orbit_common::process::identity::{
    ProbeOutcome, probe_process_start_identity, process_is_alive,
};
use orbit_common::test_env::create_fixture_fifo;
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::os::unix::process::CommandExt as _;
use std::process::Stdio;
use std::time::{Duration, Instant};

use super::*;

const WAIT: Duration = Duration::from_secs(30);

/// Far enough ahead that the startup grace cannot expire before the cancel.
const GRACE_HELD_PAST_CANCEL: &str = "2099-01-01T00:00:00+00:00";

/// Force the foreign-leader prerequisite absent, so a control can observe
/// the row's unavailable reporting on a host that has such a leader.
const FOREIGN_PID_UNAVAILABLE_CONTROL: &str = "ORBIT_TEST_FOREIGN_PID_UNAVAILABLE";

const FOREIGN_PID_ROW: &str = "a_number_another_user_has_now_is_not_the_child";

const FOREIGN_PID_UNAVAILABLE: &str = "no other-user process-group leader available on this host";

/// Force the foreign-process observation denied, so a control can observe
/// the row's unavailable reporting on a host that can read it.
const FOREIGN_OBSERVATION_DENIED_CONTROL: &str = "ORBIT_TEST_FOREIGN_OBSERVATION_DENIED";

const FOREIGN_OBSERVATION_UNAVAILABLE: &str =
    "foreign-process observation denied: process-start identity unreadable on this host";

/// Force the script sandbox probe to report a refusal, so a control can observe
/// the script rows' reporting on a host that can apply one: the Bubblewrap
/// deferral notice on Linux, the unavailable capability on macOS.
const SCRIPT_SANDBOX_REFUSED_CONTROL: &str = "ORBIT_TEST_SCRIPT_SANDBOX_REFUSED";

#[cfg(target_os = "linux")]
const SCRIPT_SANDBOX_REFUSED_DETAIL: &str =
    "Bubblewrap capability probe failed: Creating new namespace failed: Operation not permitted";

/// The runnable libtest that owns the script-step rows. Deferral notices
/// name it (not the fixture job) so review-gate settlement can synthesize
/// a `host_sandbox_test` command that selects this test.
#[cfg(target_os = "linux")]
const SCRIPT_STEP_TEST: &str = "cancel_stops_the_child_of_a_script_step";

/// A child that ignores SIGTERM. It and the program it waits for hold the
/// writing end of `alive` for as long as they run.
const STUBBORN: &str = r#"trap '' TERM
exec 3>"$MARKS/alive"
echo up >&3
/bin/cat "$MARKS/hold""#;

/// A child that SIGTERM ends while the program it waits for ignores it, so
/// that program is left in a process group whose leader is gone.
const ABANDONING: &str = r#"exec 3>"$MARKS/alive"
echo $$ > "$MARKS/leader"
(trap '' TERM; echo up >&3; exec /bin/cat "$MARKS/hold")
echo not reached"#;

/// A child that writes `cleaned` when SIGTERM ends it. It keeps reading `hold`
/// after `cat` exits so a signal sent to `cat` first cannot let it finish
/// before its own SIGTERM arrives.
const POLITE: &str = r#"trap 'echo done > "$MARKS/cleaned"; exit 0' TERM
exec 3>"$MARKS/alive"
echo up >&3
/bin/cat "$MARKS/hold" &
wait
read _ < "$MARKS/hold""#;

/// What a step's child shares with the test.
struct Marks {
    folder: PathBuf,
    alive: File,
    /// Keeps the child waiting. It ends when the test does, so a failed
    /// assertion leaves nothing behind.
    _hold: File,
}

impl Marks {
    fn new(fx: &Fixture, job: &str) -> Self {
        let folder = fx.home.with_file_name(format!("marks-{job}"));
        fs::create_dir(&folder).expect("marks folder");
        let folder = folder.canonicalize().expect("marks folder");
        for name in ["alive", "hold"] {
            create_fixture_fifo(&folder.join(name)).expect("fifo");
        }
        let alive = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(folder.join("alive"))
            .expect("open alive");
        let hold = OpenOptions::new()
            .read(true)
            .write(true)
            .open(folder.join("hold"))
            .expect("open hold");
        Self {
            folder,
            alive,
            _hold: hold,
        }
    }

    /// Whether the child has written that it runs.
    fn started(&self) -> bool {
        (&self.alive)
            .read(&mut [0; 16])
            .is_ok_and(|bytes| bytes > 0)
    }

    /// Whether any process of the step still runs.
    fn running(&self) -> bool {
        match (&self.alive).read(&mut [0; 16]) {
            Ok(bytes) => bytes > 0,
            Err(error) => {
                assert_eq!(error.kind(), ErrorKind::WouldBlock, "{error}");
                true
            }
        }
    }
}

/// Kill and reap a spawned child on drop, including unwinding assertions.
struct ChildCleanup(Option<std::process::Child>);

impl Drop for ChildCleanup {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            if child.try_wait().ok().flatten().is_none() {
                let _ = child.kill();
            }
            let _ = child.wait();
        }
    }
}

fn orbit(fx: &Fixture, args: &[&str]) -> std::process::Command {
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_orbit"));
    clear_std_authority(&mut command);
    command
        .args(args)
        .current_dir(&fx.work)
        .env("HOME", &fx.home)
        .env("USERPROFILE", &fx.home)
        .env("PATH", fx.home.join("empty-bin"))
        .stdin(Stdio::null());
    command
}

/// Start `job` with the one step `step` and return its run once the step's
/// child runs.
fn start_job(fx: &Fixture, job: &str, step: &str, marks: &Marks) -> String {
    fx.write_job(
        &format!("{job}.yaml"),
        &format!(
            "schemaVersion: 2\nkind: Job\nmetadata:\n  name: {job}\nspec:\n  state: enabled\n\
             \x20 kind: workflow\n  steps:\n    - id: step\n{step}"
        ),
    );
    let started = orbit(fx, &["run", "job", job])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("start the run");
    assert!(started.success(), "{job} was not started: {started}");
    let run_id: String = fx
        .db()
        .query_row(
            "SELECT run_id FROM job_runs WHERE job_id = ?1",
            [job],
            |row| row.get(0),
        )
        .expect("the run");
    let deadline = Instant::now() + WAIT;
    while !marks.started() {
        assert!(
            Instant::now() < deadline,
            "the step's child never ran: {}",
            fx.text(&["run", "show", &run_id, "--json"])
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    run_id
}

fn start_shell_step(fx: &Fixture, job: &str, script: &str) -> (String, Marks) {
    let marks = Marks::new(fx, job);
    let script =
        format!("MARKS='{}'\n{script}", marks.folder.display()).replace('\n', "\n            ");
    let step = format!(
        "      spec:\n        type: deterministic\n        action: local_shell\n        config:\n\
         \x20         shell: /bin/sh\n          script: |\n            {script}\n"
    );
    (start_job(fx, job, &step, &marks), marks)
}

/// As [`start_shell_step`], for a workspace script the operator granted. Where
/// this host cannot confine a script it starts nothing and returns the row's
/// outcome: a Bubblewrap refusal on Linux is deferred with its notice, and any
/// other refusal (such as a start nested in a Seatbelt lane) is unavailable.
///
/// Panics on a macOS refusal when `ORBIT_REQUIRE_SANDBOX_EXEC=1`, as the native
/// CI job sets: there a row that did not run is a failure.
fn start_script_step(fx: &Fixture, job: &str, script: &str) -> Result<(String, Marks), RowOutcome> {
    #[cfg(target_os = "linux")]
    {
        if std::env::var(SCRIPT_SANDBOX_REFUSED_CONTROL).as_deref() == Ok("1") {
            orbit_exec::report_bwrap_deferral(SCRIPT_STEP_TEST, SCRIPT_SANDBOX_REFUSED_DETAIL);
            return Err(RowOutcome::Deferred);
        }
        let probe = orbit_exec::probe_bwrap();
        if !probe.available {
            orbit_exec::report_bwrap_deferral(SCRIPT_STEP_TEST, &probe.detail);
            return Err(RowOutcome::Deferred);
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        #[cfg(target_os = "macos")]
        {
            if std::env::var(SCRIPT_SANDBOX_REFUSED_CONTROL).as_deref() == Ok("1") {
                orbit_exec::force_seatbelt_refusal_for_test();
            }
        }
        // The probe production dispatch applies: it names the profile that
        // cannot run here, and nothing is spawned when it refuses.
        if let Err(reason) = orbit_exec::probe_script_sandbox() {
            let env = orbit_common::Env::capture();
            assert!(
                env.orbit_require_sandbox_exec() != Some(std::ffi::OsStr::new("1")),
                "ORBIT_REQUIRE_SANDBOX_EXEC=1: {job}: {reason}"
            );
            return Err(RowOutcome::Unavailable(reason));
        }
    }
    let marks = Marks::new(fx, job);
    fs::write(
        fx.work.join(format!("{job}.sh")),
        format!("MARKS='{}'\n{script}\n", marks.folder.display()),
    )
    .expect("script entry");
    let scripts = fx.work.join(".orbit/resources/scripts");
    fs::create_dir_all(&scripts).expect("scripts folder");
    fs::write(
        scripts.join(format!("{job}.yaml")),
        format!(
            "schemaVersion: 1\nkind: Script\nmetadata:\n  name: {job}\nspec:\n\
             \x20 description: Fixture.\n  entry: {job}.sh\n  interpreter: [/bin/sh]\n"
        ),
    )
    .expect("script manifest");
    let root = marks.folder.to_str().expect("utf-8 path");
    let granted = orbit(fx, &["script", "grant", job, "--write-root", root])
        .env("ORBIT_OPERATOR", "1")
        .output()
        .expect("grant the script");
    assert!(granted.status.success(), "{granted:?}");
    let step = format!("      target: script:{job}\n");
    Ok((start_job(fx, job, &step, &marks), marks))
}

fn assert_cancel_stops_the_child(fx: &Fixture, run_id: &str, marks: &Marks) {
    assert!(marks.running(), "the child ended before the cancel");
    let result = fx.cancel(run_id);
    assert_eq!(result["final_state"], "cancelled", "{result}");
    assert!(
        !marks.running(),
        "the step's child outlived its cancelled run: {result}"
    );
}

#[test]
fn cancel_stops_the_child_of_a_shell_step() {
    if !isolated_run_observation(
        "run_observation::cancel_children::cancel_stops_the_child_of_a_shell_step",
    ) {
        return;
    }
    run_outcome_rows(&[
        (
            "a_shell_child_that_ignores_sigterm_is_stopped",
            a_shell_child_that_ignores_sigterm_is_stopped as fn(&Fixture) -> RowOutcome,
        ),
        (
            "a_program_that_outlives_its_shell_is_stopped",
            a_program_that_outlives_its_shell_is_stopped,
        ),
        (
            "a_program_without_its_shell_and_worker_keeps_the_run_open",
            a_program_without_its_shell_and_worker_keeps_the_run_open,
        ),
        (
            "a_number_another_user_has_now_is_not_the_child",
            a_number_another_user_has_now_is_not_the_child,
        ),
        #[cfg(target_os = "linux")]
        (
            "a_group_recorded_before_a_restart_is_gone",
            a_group_recorded_before_a_restart_is_gone,
        ),
        (
            "a_shell_child_that_stops_on_sigterm_may_clean_up",
            a_shell_child_that_stops_on_sigterm_may_clean_up,
        ),
    ]);
}

#[test]
fn cancel_stops_the_child_of_a_script_step() {
    if !isolated_run_observation(
        "run_observation::cancel_children::cancel_stops_the_child_of_a_script_step",
    ) {
        return;
    }
    run_outcome_rows(&[
        (
            "a_script_that_ignores_sigterm_is_stopped",
            a_script_that_ignores_sigterm_is_stopped as fn(&Fixture) -> RowOutcome,
        ),
        (
            "a_program_that_outlives_its_script_is_stopped",
            a_program_that_outlives_its_script_is_stopped,
        ),
    ]);
}

#[test]
fn cancel_stops_the_child_of_an_agent_step() {
    if !isolated_run_observation(
        "run_observation::cancel_children::cancel_stops_the_child_of_an_agent_step",
    ) {
        return;
    }
    run_outcome_rows(&[
        (
            "a_program_that_outlives_its_agent_is_stopped",
            a_program_that_outlives_its_agent_is_stopped as fn(&Fixture) -> RowOutcome,
        ),
        (
            "an_agent_that_ignores_sigterm_is_stopped",
            an_agent_that_ignores_sigterm_is_stopped,
        ),
        (
            "an_agent_that_stops_on_sigterm_may_clean_up",
            an_agent_that_stops_on_sigterm_may_clean_up,
        ),
        (
            "a_program_without_its_agent_and_worker_keeps_the_run_open",
            a_program_without_its_agent_and_worker_keeps_the_run_open,
        ),
    ]);
}

fn is_host_notice(line: &str) -> bool {
    const PREFIXES: &[&str] = &["SKIP:", "DEFERRED:", "skipping:", "skipping "];
    PREFIXES.iter().any(|prefix| line.starts_with(prefix))
}

/// Run `test` in a child with `control_env` set. `required` decides whether the
/// child must have the sandbox, whatever this process inherited.
fn run_table_control(
    test: &str,
    control_env: &str,
    required: bool,
) -> orbit_common::process::CapturedOutput {
    let root = tempfile::tempdir().expect("cancellation control scratch");
    let mut command = std::process::Command::new(std::env::current_exe().expect("test binary"));
    clear_std_authority(&mut command);
    command
        .args(["--exact", test, "--nocapture", "--test-threads=1"])
        .env(control_env, "1")
        .env_remove("ORBIT_TEST_SECURITY_SWEEP_CHILD")
        .env_remove(ORBIT_REQUIRE_SANDBOX_EXEC)
        .current_dir(root.path());
    if required {
        command.env(ORBIT_REQUIRE_SANDBOX_EXEC, "1");
    }
    orbit_common::test_env::run_child_test(&mut command, test, root.path())
}

/// Control for the foreign-PID row: with its prerequisite forced absent, the
/// table reports the missing coverage with a visible `test-note:` (not a
/// `SKIP:` notice that blocks sandbox deferral handoffs) and awards no pass
/// marker for the row, while executed sibling rows still earn theirs.
#[test]
fn foreign_pid_row_reports_unavailable_coverage_without_a_pass() {
    assert_foreign_row_unavailable(FOREIGN_PID_UNAVAILABLE_CONTROL, FOREIGN_PID_UNAVAILABLE);
}

/// Control for the foreign-PID row with its observation denied: the same
/// named `test-note:` reporting, with the denied-observation reason, no
/// pass marker for the row, and sibling pass markers kept.
#[test]
fn foreign_pid_row_reports_denied_observation_without_a_pass() {
    assert_foreign_row_unavailable(
        FOREIGN_OBSERVATION_DENIED_CONTROL,
        FOREIGN_OBSERVATION_UNAVAILABLE,
    );
}

fn assert_foreign_row_unavailable(control_env: &str, reason: &str) {
    const TEST: &str = "run_observation::cancel_children::cancel_stops_the_child_of_a_shell_step";
    let output = run_table_control(TEST, control_env, false);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let context = format!("stdout:\n{stdout}\nstderr:\n{stderr}");
    let lines: Vec<&str> = stdout
        .lines()
        .chain(stderr.lines())
        .map(str::trim_start)
        .collect();
    let note = format!("test-note: {FOREIGN_PID_ROW}: {reason}");
    assert!(
        lines.contains(&note.as_str()),
        "missing {note:?}: {context}"
    );
    let notices: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|line| is_host_notice(line))
        .collect();
    assert!(
        notices.is_empty(),
        "foreign-PID gap must not emit a skip or deferral notice: {notices:?}\n{context}"
    );
    let pass = format!("qa-scenario-pass: {FOREIGN_PID_ROW}");
    assert!(
        !lines.contains(&pass.as_str()),
        "unexecuted foreign-PID cancellation must earn no pass marker: {context}"
    );
    let sibling = "qa-scenario-pass: a_shell_child_that_ignores_sigterm_is_stopped";
    assert!(
        lines.contains(&sibling),
        "executed sibling row must keep its pass marker: {context}"
    );
    // Consume only the intentional note checked above; forward any other
    // notice through the normal child-test contract.
    let remaining: Vec<&str> = stderr.lines().filter(|line| line.trim() != note).collect();
    orbit_common::test_env::assert_child_test_passed(
        TEST,
        output.status,
        &output.stdout,
        remaining.join("\n"),
    );
}

/// Control for the script-step rows on Linux: when the Bubblewrap probe is
/// refused, each row prints only the sanctioned Bubblewrap deferral notice
/// with no extra `SKIP:` line and earns no pass marker.
#[cfg(target_os = "linux")]
#[test]
fn script_rows_report_only_bwrap_deferral_without_a_pass() {
    const TEST: &str = "run_observation::cancel_children::cancel_stops_the_child_of_a_script_step";
    let output = run_table_control(TEST, SCRIPT_SANDBOX_REFUSED_CONTROL, false);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let context = format!("stdout:\n{stdout}\nstderr:\n{stderr}");
    let lines: Vec<&str> = stdout
        .lines()
        .chain(stderr.lines())
        .map(str::trim_start)
        .collect();
    // One notice per deferred row; both name the runnable libtest.
    let notice = orbit_exec::bwrap_deferral_notice(SCRIPT_STEP_TEST, SCRIPT_SANDBOX_REFUSED_DETAIL);
    let expected = [notice.clone(), notice];
    let notices: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|line| is_host_notice(line))
        .collect();
    assert_eq!(
        notices,
        expected.iter().map(String::as_str).collect::<Vec<_>>(),
        "deferred script rows must emit only their sanctioned Bubblewrap notices: {context}"
    );
    for row in [
        "a_script_that_ignores_sigterm_is_stopped",
        "a_program_that_outlives_its_script_is_stopped",
    ] {
        let pass = format!("qa-scenario-pass: {row}");
        assert!(
            !lines.contains(&pass.as_str()),
            "deferred script row {row} must earn no pass marker: {context}"
        );
    }
    // Consume only the two intentional synthetic deferral notices checked above;
    // forward any other notice through the normal child-test contract.
    let remaining: Vec<&str> = stderr
        .lines()
        .filter(|line| !expected.iter().any(|notice| line.trim() == notice))
        .collect();
    orbit_common::test_env::assert_child_test_passed(
        TEST,
        output.status,
        &output.stdout,
        remaining.join("\n"),
    );
}

/// Control for the script-step rows on macOS: when the script profile's apply
/// is refused, as inside a Seatbelt lane, each row names the unavailable
/// capability with a visible `test-note:`, earns no pass marker and starts no
/// child. The refusal is forced, so this holds on any Mac.
#[cfg(target_os = "macos")]
#[test]
fn script_rows_report_unavailable_capability_without_a_pass() {
    const TEST: &str = "run_observation::cancel_children::cancel_stops_the_child_of_a_script_step";
    let output = run_table_control(TEST, SCRIPT_SANDBOX_REFUSED_CONTROL, false);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let context = format!("stdout:\n{stdout}\nstderr:\n{stderr}");
    let lines: Vec<&str> = stdout
        .lines()
        .chain(stderr.lines())
        .map(str::trim_start)
        .collect();
    let mut synthetic = Vec::new();
    for row in [
        "a_script_that_ignores_sigterm_is_stopped",
        "a_program_that_outlives_its_script_is_stopped",
    ] {
        let note = format!("test-note: {row}: ");
        let reported = lines.iter().find(|line| line.starts_with(&note));
        synthetic.push(*reported.unwrap_or_else(|| {
            panic!("{row} must name the unavailable capability: {context}");
        }));
        let pass = format!("qa-scenario-pass: {row}");
        assert!(
            !lines.contains(&pass.as_str()),
            "unavailable script row {row} must earn no pass marker: {context}"
        );
    }
    // The refusal is forced, so its notes say nothing about this host: keep
    // them here and forward anything else the child reported.
    orbit_common::test_env::assert_child_test_passed_filtering(
        TEST,
        output.status,
        &output.stdout,
        &output.stderr,
        |line| !synthetic.contains(&line),
    );
}

/// Control for the native macOS job: with the sandbox required, the same forced
/// refusal fails the script-step test, names its cause and earns no row a pass.
#[cfg(target_os = "macos")]
#[test]
fn script_rows_fail_when_the_required_sandbox_is_refused() {
    const TEST: &str = "run_observation::cancel_children::cancel_stops_the_child_of_a_script_step";
    let output = run_table_control(TEST, SCRIPT_SANDBOX_REFUSED_CONTROL, true);
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !output.status.success(),
        "a refused required sandbox must fail: {text}"
    );
    assert!(
        text.contains("ORBIT_REQUIRE_SANDBOX_EXEC=1: stubborn_script: "),
        "the failure must name its cause: {text}"
    );
    assert!(
        !text.contains("qa-scenario-pass: "),
        "a refused row must earn no pass marker: {text}"
    );
}

fn a_shell_child_that_ignores_sigterm_is_stopped(fx: &Fixture) -> RowOutcome {
    let (run_id, marks) = start_shell_step(fx, "stubborn_shell", STUBBORN);
    assert_cancel_stops_the_child(fx, &run_id, &marks);
    RowOutcome::Passed
}

fn a_program_that_outlives_its_shell_is_stopped(fx: &Fixture) -> RowOutcome {
    let (run_id, marks) = start_shell_step(fx, "abandoning_shell", ABANDONING);
    assert_cancel_stops_the_child(fx, &run_id, &marks);
    RowOutcome::Passed
}

/// Start a shell step and kill its worker and its shell, so that only the
/// program the shell waited for is left.
fn start_headless_group(fx: &Fixture, job: &str) -> (String, Marks) {
    let (run_id, marks) = start_shell_step(fx, job, ABANDONING);
    let worker: libc::pid_t = fx
        .db()
        .query_row(
            "SELECT pid FROM job_runs WHERE run_id = ?1",
            [&run_id],
            |row| row.get(0),
        )
        .expect("the worker");
    let shell: libc::pid_t = fs::read_to_string(marks.folder.join("leader"))
        .expect("the shell's pid")
        .trim()
        .parse()
        .expect("pid");
    // The worker first: it would stop the group once it saw the shell end.
    for pid in [worker, shell] {
        // SAFETY: `kill` takes no pointers; both are this fixture's processes.
        assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0, "kill {pid}");
        let deadline = Instant::now() + WAIT;
        while process_is_alive(pid as u32) {
            assert!(Instant::now() < deadline, "{pid} did not end");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    (run_id, marks)
}

/// Change what the audit trail recorded about the child of `run_id`.
fn rewrite_record(fx: &Fixture, run_id: &str, field: &str, value: &dyn rusqlite::ToSql) {
    let changed = fx
        .db()
        .execute(
            "UPDATE v2_audit_events SET payload_json = json_set(payload_json, ?1, ?2)
             WHERE run_id = ?3 AND event_type = 'step.process.started'",
            params![field, value, run_id],
        )
        .expect("rewrite the record");
    assert_eq!(changed, 1, "one child recorded");
}

/// Once the record no longer names the child, only the startup grace keeps the
/// run open. The grace counts from `started_at`, so a start in the future keeps
/// the run inside it until the cancel, however long the fixture takes.
fn hold_startup_grace_past_cancel(fx: &Fixture, run_id: &str) {
    let changed = fx
        .db()
        .execute(
            "UPDATE job_runs SET started_at = ?1 WHERE run_id = ?2",
            params![GRACE_HELD_PAST_CANCEL, run_id],
        )
        .expect("move the run's start");
    assert_eq!(changed, 1, "one run recorded");
}

/// A process-group leader of another user: signaling it answers `EPERM`.
/// Root may signal every process, so there is none like that there.
fn foreign_leader() -> Option<libc::pid_t> {
    if std::env::var(FOREIGN_PID_UNAVAILABLE_CONTROL).as_deref() == Ok("1") {
        return None;
    }
    // SAFETY: neither call takes a pointer, and signal 0 is only a check.
    (2..100_000).find(|&pid| unsafe {
        libc::getpgid(pid) == pid
            && libc::kill(pid, 0) == -1
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    })
}

/// Why the foreign leader's start identity cannot be observed here, if it
/// cannot. A sandbox that refuses `ps` (and offers no libproc reading for
/// another user's process) leaves the probe `Unavailable`; production then
/// correctly refuses to signal the unverified number, so this row has no
/// observation to verify against and reports `Unavailable` instead of
/// failing on that refusal. A readable identity (`Token`) leaves the row
/// to run as before.
fn foreign_observation_blocker(foreign: libc::pid_t) -> Option<&'static str> {
    match probe_process_start_identity(foreign as u32) {
        ProbeOutcome::Token(_) => None,
        ProbeOutcome::Unavailable => Some(FOREIGN_OBSERVATION_UNAVAILABLE),
        ProbeOutcome::NoProcess => Some(FOREIGN_PID_UNAVAILABLE),
    }
}

/// The number of the step's child may name another user's process by now. That
/// process cannot be bound, but its start time tells that it is not the child.
fn a_number_another_user_has_now_is_not_the_child(fx: &Fixture) -> RowOutcome {
    if std::env::var(FOREIGN_OBSERVATION_DENIED_CONTROL).as_deref() == Ok("1") {
        return RowOutcome::Unavailable(FOREIGN_OBSERVATION_UNAVAILABLE.into());
    }
    let Some(foreign) = foreign_leader() else {
        return RowOutcome::Unavailable(FOREIGN_PID_UNAVAILABLE.into());
    };
    if let Some(reason) = foreign_observation_blocker(foreign) {
        return RowOutcome::Unavailable(reason.into());
    }
    let (run_id, marks) = start_headless_group(fx, "reused_number");
    drop(marks);
    rewrite_record(fx, &run_id, "$.pid", &foreign);
    hold_startup_grace_past_cancel(fx, &run_id);
    // macOS shows another user's process to `ps` only.
    #[cfg(target_os = "macos")]
    std::os::unix::fs::symlink("/bin/ps", fx.home.join("empty-bin/ps")).expect("ps");

    let result = fx.cancel(&run_id);
    assert_eq!(result["final_state"], "cancelled", "{result}");
    RowOutcome::Passed
}

/// A record from before the host restarted: its group cannot be left, so one
/// that has the number now is another one and does not hold the run open.
#[cfg(target_os = "linux")]
fn a_group_recorded_before_a_restart_is_gone(fx: &Fixture) -> RowOutcome {
    let (run_id, marks) = start_headless_group(fx, "earlier_boot");
    let token: String = fx
        .db()
        .query_row(
            "SELECT json_extract(payload_json, '$.pid_start_time') FROM v2_audit_events
             WHERE run_id = ?1 AND event_type = 'step.process.started'",
            [&run_id],
            |row| row.get(0),
        )
        .expect("the start identity");
    let running = fs::read_to_string("/proc/sys/kernel/random/boot_id").expect("boot id");
    let earlier = token.replace(running.trim(), "00000000-0000-4000-8000-000000000000");
    assert_ne!(token, earlier, "the identity names its boot");
    rewrite_record(fx, &run_id, "$.pid_start_time", &earlier);
    hold_startup_grace_past_cancel(fx, &run_id);

    let result = fx.cancel(&run_id);
    assert_eq!(result["final_state"], "cancelled", "{result}");
    assert!(marks.running(), "a program of another group was stopped");
    RowOutcome::Passed
}

/// With the shell gone before the cancel, nothing proves whose program is
/// left, so it gets no signal and the run is not reported as over.
fn a_program_without_its_shell_and_worker_keeps_the_run_open(fx: &Fixture) -> RowOutcome {
    let (run_id, marks) = start_headless_group(fx, "headless_group");

    let failure = fx.failure(&["run", "cancel", &run_id, "--confirm", "--json"]);
    contains(&failure.to_string(), "leader_alive=false, group_alive=true");
    assert!(marks.running(), "a program of unproven origin was stopped");
    // `run history` closes orphaned runs, but none in its first seconds.
    std::thread::sleep(Duration::from_secs(3));
    fx.cmd_json("run history --json");
    assert_eq!(fx.run_state(&run_id), "running");

    drop(marks);
    let deadline = Instant::now() + WAIT;
    while fx.run_state(&run_id) == "running" {
        assert!(Instant::now() < deadline, "the run was never closed");
        std::thread::sleep(Duration::from_millis(100));
        fx.cmd_json("run history --json");
    }
    assert_eq!(fx.run_state(&run_id), "interrupted");
    RowOutcome::Passed
}

fn a_shell_child_that_stops_on_sigterm_may_clean_up(fx: &Fixture) -> RowOutcome {
    let (run_id, marks) = start_shell_step(fx, "polite_shell", POLITE);
    assert_cancel_stops_the_child(fx, &run_id, &marks);
    assert!(marks.folder.join("cleaned").exists(), "no time to clean up");
    RowOutcome::Passed
}

fn a_script_that_ignores_sigterm_is_stopped(fx: &Fixture) -> RowOutcome {
    match start_script_step(fx, "stubborn_script", STUBBORN) {
        Ok((run_id, marks)) => {
            assert_cancel_stops_the_child(fx, &run_id, &marks);
            RowOutcome::Passed
        }
        Err(outcome) => outcome,
    }
}

fn a_program_that_outlives_its_script_is_stopped(fx: &Fixture) -> RowOutcome {
    match start_script_step(fx, "abandoning_script", ABANDONING) {
        Ok((run_id, marks)) => {
            assert_cancel_stops_the_child(fx, &run_id, &marks);
            RowOutcome::Passed
        }
        Err(outcome) => outcome,
    }
}

/// Start an agent step whose fake `codex` binary runs `script`, returning the
/// run id once both the agent has written to `MARKS/alive` and its
/// `cli_invocation_process` audit record is persisted.
fn start_agent_step(fx: &Fixture, job: &str, script: &str) -> (String, Marks) {
    let executor_path = fx.home.join(".orbit/resources/executors/codex.yaml");
    let mut executor: serde_yaml::Value =
        serde_yaml::from_str(&fs::read_to_string(&executor_path).expect("codex executor"))
            .expect("parse codex executor");
    executor["spec"]["sandbox"] = serde_yaml::Value::String("off".to_string());
    fs::write(
        executor_path,
        serde_yaml::to_string(&executor).expect("serialize codex executor"),
    )
    .expect("write codex executor");

    let activity_path = fx
        .home
        .join(format!(".orbit/resources/activities/{job}.yaml"));
    fs::write(
        activity_path,
        format!(
            "schemaVersion: 2\nkind: Activity\nmetadata:\n  name: {job}\nspec:\n\
             \x20 type: agent_loop\n  description: Fixture.\n  instruction: Fixture.\n\
             \x20 require_completion_envelope: true\n  require_response_envelope: true\n\
             \x20 wall_clock_timeout_seconds: 60\n"
        ),
    )
    .expect("write activity");

    let marks = Marks::new(fx, job);
    let provider_path = fx.home.join("empty-bin/codex");
    fs::write(
        &provider_path,
        format!(
            "#!/bin/sh\n/bin/cat > /dev/null\nMARKS='{}'\n{script}\n",
            marks.folder.display()
        ),
    )
    .expect("write fake codex");
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(&provider_path, fs::Permissions::from_mode(0o755))
        .expect("chmod fake codex");

    let step = format!("      target: activity:{job}\n");
    let run_id = start_job(fx, job, &step, &marks);
    let deadline = Instant::now() + WAIT;
    loop {
        let recorded: i64 = fx
            .db()
            .query_row(
                "SELECT COUNT(*) FROM v2_audit_events
                 WHERE run_id = ?1
                   AND json_extract(payload_json, '$.body_kind') = 'cli_invocation_process'",
                [&run_id],
                |row| row.get(0),
            )
            .expect("query provider process record");
        if recorded > 0 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the agent's process record never appeared: {}",
            fx.text(&["run", "show", &run_id, "--json"])
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    (run_id, marks)
}

/// When the agent process ends on SIGTERM during worker shutdown while a
/// program in its process group ignores SIGTERM, cancellation must still stop
/// that program and count the agent as stopped.
fn a_program_that_outlives_its_agent_is_stopped(fx: &Fixture) -> RowOutcome {
    let marks = Marks::new(fx, "abandoning_agent");
    let agent_reaped_fifo = marks.folder.join("agent_reaped");
    let worker_ready_fifo = marks.folder.join("worker_ready");
    create_fixture_fifo(&agent_reaped_fifo).expect("agent_reaped fifo");
    create_fixture_fifo(&worker_ready_fifo).expect("worker_ready fifo");
    let worker_ready = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&worker_ready_fifo)
        .expect("open worker_ready");

    // Spawn the agent in its own process group running ABANDONING: the leader
    // dies on SIGTERM while its child ignores SIGTERM and holds `MARKS/alive`.
    let mut agent_cmd = std::process::Command::new("/bin/sh");
    agent_cmd
        .args([
            "-c",
            &format!("MARKS='{}'\n{ABANDONING}", marks.folder.display()),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    let mut agent = agent_cmd.spawn().expect("spawn agent");
    let agent_pid = agent.id();
    let deadline = Instant::now() + WAIT;
    while !marks.started() {
        assert!(
            Instant::now() < deadline,
            "the abandoning agent never started"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let ProbeOutcome::Token(agent_token) = probe_process_start_identity(agent_pid) else {
        panic!("agent start identity must be readable");
    };

    // Keep the write end of `agent_reaped` open until `agent` is dead and
    // reaped, so the worker waits until the agent leader is genuinely gone
    // before exiting on SIGTERM.
    let agent_reaped_writer = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&agent_reaped_fifo)
        .expect("open agent_reaped");
    let agent_reaper = std::thread::spawn(move || {
        let _ = agent.wait();
        drop(agent_reaped_writer);
    });

    // Spawn a worker in its own process group whose SIGTERM handler forwards
    // SIGTERM to the agent leader and waits until the leader is reaped before
    // exiting. Opening `agent_reaped` on fd 5 before signalling guarantees
    // `read` observes EOF regardless of whether the reaper finishes first, and
    // spawns no new child inside the trap.
    let mut worker_cmd = std::process::Command::new("/bin/sh");
    worker_cmd
        .args([
            "-c",
            &format!(
                "hold_pid=''\n\
                 exec 5<\"{reaped}\"\n\
                 trap 'if [ -n \"$hold_pid\" ]; then kill -KILL \"$hold_pid\" 2>/dev/null; wait \"$hold_pid\" 2>/dev/null; fi; kill -TERM {agent_pid}; read _ <&5; exit 0' TERM\n\
                 /bin/cat \"{hold}\" &\n\
                 hold_pid=$!\n\
                 exec 4>\"{ready}\"\n\
                 echo up >&4\n\
                 wait",
                reaped = agent_reaped_fifo.display(),
                ready = worker_ready_fifo.display(),
                hold = marks.folder.join("hold").display(),
            ),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    let mut worker = ChildCleanup(Some(worker_cmd.spawn().expect("spawn worker")));
    let worker_pid = worker.0.as_ref().expect("worker").id();
    let deadline = Instant::now() + WAIT;
    while !(&worker_ready)
        .read(&mut [0; 16])
        .is_ok_and(|bytes| bytes > 0)
    {
        assert!(Instant::now() < deadline, "the worker never became ready");
        std::thread::sleep(Duration::from_millis(20));
    }
    let ProbeOutcome::Token(worker_token) = probe_process_start_identity(worker_pid) else {
        panic!("worker start identity must be readable");
    };

    let run_id = "jrun-abandoning-agent";
    fx.insert_run(
        run_id,
        "abandoning_agent",
        "running",
        None,
        Some(worker_pid),
    );
    fx.db()
        .execute(
            "UPDATE job_runs SET pid_start_time = ?1 WHERE run_id = ?2",
            params![worker_token, run_id],
        )
        .expect("record worker start identity");
    let now = chrono::Utc::now().to_rfc3339();
    let ev_body = json!({
        "event_id": "agent-proc",
        "parent_event_id": "agent-inv",
        "run_id": run_id,
        "step_id": "step",
        "provider": "codex",
        "ts": now,
        "body_kind": "cli_invocation_process",
        "pid": agent_pid,
        "pid_start_time": agent_token,
    })
    .to_string();
    fx.insert_audit(
        run_id,
        "activity.progress",
        &[("agent-proc", &now, Some("agent-inv"), &ev_body)],
    );

    assert!(marks.running(), "the agent's child ended before the cancel");
    let result = fx.cancel(run_id);
    // Reap worker and agent cleanly before asserting, so a failure leaves
    // nothing behind.
    if let Some(mut w) = worker.0.take() {
        if w.try_wait().ok().flatten().is_none() {
            let _ = w.kill();
        }
        let _ = w.wait();
    }
    let still_running = marks.running();
    drop(marks);
    let _ = agent_reaper.join();

    assert_eq!(result["final_state"], "cancelled", "{result}");
    assert!(
        !still_running,
        "the agent's child outlived its cancelled run: {result}"
    );
    assert_eq!(
        result["provider_processes_stopped"], 1,
        "stopping the agent's surviving group must still count the agent: {result}"
    );
    RowOutcome::Passed
}

fn an_agent_that_ignores_sigterm_is_stopped(fx: &Fixture) -> RowOutcome {
    let (run_id, marks) = start_agent_step(fx, "stubborn_agent", STUBBORN);
    assert!(marks.running(), "the agent ended before the cancel");
    let result = fx.cancel(&run_id);
    assert_eq!(result["final_state"], "cancelled", "{result}");
    assert_eq!(result["provider_processes_stopped"], 1, "{result}");
    assert!(
        !marks.running(),
        "the stubborn agent outlived its cancelled run: {result}"
    );
    RowOutcome::Passed
}

fn an_agent_that_stops_on_sigterm_may_clean_up(fx: &Fixture) -> RowOutcome {
    let (run_id, marks) = start_agent_step(fx, "polite_agent", POLITE);
    assert!(marks.running(), "the agent ended before the cancel");
    let result = fx.cancel(&run_id);
    assert_eq!(result["final_state"], "cancelled", "{result}");
    assert_eq!(result["provider_processes_stopped"], 1, "{result}");
    assert!(
        !marks.running(),
        "the polite agent outlived its cancelled run: {result}"
    );
    assert!(marks.folder.join("cleaned").exists(), "no time to clean up");
    RowOutcome::Passed
}

/// With the agent leader gone before the cancel, nothing proves whose program
/// is left, so it gets no signal, cancellation fails, and orphan
/// reconciliation keeps the run open until that group ends.
fn a_program_without_its_agent_and_worker_keeps_the_run_open(fx: &Fixture) -> RowOutcome {
    let (run_id, marks) = start_agent_step(fx, "headless_agent", ABANDONING);
    let worker: libc::pid_t = fx
        .db()
        .query_row(
            "SELECT pid FROM job_runs WHERE run_id = ?1",
            [&run_id],
            |row| row.get(0),
        )
        .expect("the worker");
    let agent: libc::pid_t = fs::read_to_string(marks.folder.join("leader"))
        .expect("the agent's pid")
        .trim()
        .parse()
        .expect("pid");
    for pid in [worker, agent] {
        // SAFETY: `kill` takes no pointers; both are this fixture's processes.
        assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0, "kill {pid}");
        let deadline = Instant::now() + WAIT;
        while process_is_alive(pid as u32) {
            assert!(Instant::now() < deadline, "{pid} did not end");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    let failure = fx.failure(&["run", "cancel", &run_id, "--confirm", "--json"]);
    contains(&failure.to_string(), "leader_alive=false, group_alive=true");
    assert!(marks.running(), "a program of unproven origin was stopped");
    // `run history` closes orphaned runs, but none in its first seconds.
    std::thread::sleep(Duration::from_secs(3));
    fx.cmd_json("run history --json");
    assert_eq!(fx.run_state(&run_id), "running");

    drop(marks);
    let deadline = Instant::now() + WAIT;
    while fx.run_state(&run_id) == "running" {
        assert!(Instant::now() < deadline, "the run was never closed");
        std::thread::sleep(Duration::from_millis(100));
        fx.cmd_json("run history --json");
    }
    assert_eq!(fx.run_state(&run_id), "interrupted");
    RowOutcome::Passed
}
