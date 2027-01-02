//! `free_form` acts: an agent raises one command line on an option; the
//! operator's approval starts it as one run of the shipped act job, which
//! runs the line through `/bin/sh -c` in its directory, with the `host`
//! capability on that one run, and records how it exited on the act's row.
//! A line needs no sandbox, so every case here runs for real.

use orbit_common::OrbitError;
use orbit_core::app::task;
use orbit_core::runtime::scripts::ScriptGrantOptions;
use orbit_core::test_support::with_decision_answer_checkpoint;
use orbit_runtime::stored::audit::run::RunScriptExecution;
use orbit_types::task::{DecisionActState, DecisionRequestState, TaskStatus};
use orbit_types::workflow::JobRunState;
use orbit_types::workflow::activity_job::{
    SCRIPT_CAPABILITY_HOST, ScriptExecutionRecord, ScriptGrantCapabilities, script_failure,
    script_refusal,
};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

use super::Fixture;
use super::script_act::{
    approve, assert_press_refused, install_worker, only_row, press, settled, status,
};
use crate::git_test_support;

/// The one name the fixture host lets a line ask for, and its value in the
/// worker's environment.
const PASSED: &str = "LINE_TOKEN";

/// That name's value, which no record or log may show.
const SECRET: &str = "line-secret-4f1c9a7e";

/// The names a line's environment may hold: the allowlisted baseline, the
/// passed name, and what a shell sets for itself.
const ALLOWED_ENV: &[&str] = &[
    "HOME", "LANG", "LC_ALL", "LOGNAME", "PATH", "SHELL", "TERM", "TMPDIR", "TZ", "USER", PASSED,
    "PWD", "OLDPWD", "SHLVL", "_",
];

/// Let lines on this host ask for [`PASSED`].
fn allow_passed(fx: &Fixture) {
    std::fs::write(
        fx.global.join("config.toml"),
        format!("[decision]\nenv_pass = [\"{PASSED}\"]\n"),
    )
    .unwrap();
}

/// The fixture checkout on its physical path.
fn repo(fx: &Fixture) -> PathBuf {
    fx.repo.canonicalize().unwrap()
}

/// A directory outside the checkout that a line writes its evidence to.
fn evidence(fx: &Fixture) -> PathBuf {
    let dir = fx.global.canonicalize().unwrap().join("line-evidence");
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn head(dir: &Path) -> String {
    let output = git_test_support::command()
        .args(["rev-parse", "HEAD"])
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(output.status.success());
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

fn line_act(command: &str, cwd: &Path) -> Value {
    json!({"kind": "free_form", "command": command, "cwd": cwd, "reason": "Rebuild the index."})
}

fn raise(fx: &Fixture, holder: &str, acts: Value) -> Result<Value, OrbitError> {
    fx.raise(
        "codex",
        json!({
            "task_id": holder,
            "question": "Rebuild the index?",
            "options": [
                {"label": "Rebuild it", "consequence": "The line runs once.",
                    "recommended": true, "acts": acts},
                {"label": "Leave it", "consequence": "Nothing runs."},
            ],
        }),
    )
}

fn raised(fx: &Fixture, holder: &str, act: Value) -> String {
    raise(fx, holder, json!([act])).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string()
}

fn card(fx: &Fixture, request_id: &str) -> Value {
    task::decision_request_shown(&fx.runtime, request_id, None).unwrap()["answers"][0]["acts"]
        [0]["card"]
        .clone()
}

fn lines(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .map(|text| text.lines().map(str::to_string).collect())
        .unwrap_or_default()
}

/// The one `script_execution` entry of `run_id`.
fn execution(fx: &Fixture, run_id: &str) -> ScriptExecutionRecord {
    let view = fx.runtime.stored().collect_run_audit_view(run_id).unwrap();
    let [execution] = view.script_executions.as_slice() else {
        panic!("one script execution: {:?}", view.script_executions);
    };
    execution.record.clone()
}

/// The operator-facing audit description for the one `script_execution` entry.
fn execution_description(fx: &Fixture, run_id: &str) -> String {
    let view = fx.runtime.stored().collect_run_audit_view(run_id).unwrap();
    let [execution] = view.script_executions.as_slice() else {
        panic!("one script execution: {:?}", view.script_executions);
    };
    execution.describe()
}

/// Every file under `root` that holds `needle`.
fn files_holding(root: &Path, needle: &[u8]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                pending.push(path);
            } else if kind.is_file()
                && std::fs::read(&path)
                    .is_ok_and(|bytes| bytes.windows(needle.len()).any(|w| w == needle))
            {
                found.push(path);
            }
        }
    }
    found
}

/// Approve `request_id`, wait for its run, and return the act's row as it
/// reads after, with the run's id.
fn approve_and_settle(
    fx: &Fixture,
    holder: &str,
    request_id: &str,
) -> (orbit_types::task::DecisionActRow, String) {
    let answered = approve(fx, request_id).unwrap();
    let run_id = only_row(&answered)
        .run_id
        .expect("the press returns the run id");
    (only_row(&settled(fx, holder, &run_id)), run_id)
}

fn an_approved_line_runs_once_with_only_the_allowed_environment() {
    // The worker inherits the passed name's value, beside `ORBIT_*` names
    // a line must never see.
    let _operator =
        orbit_common::test_env::scoped([("ORBIT_OPERATOR", Some("1")), (PASSED, Some(SECRET))]);
    let fx = Fixture::new();
    allow_passed(&fx);
    install_worker(&fx);
    let cwd = repo(&fx).join("src");
    let out = evidence(&fx);
    let command = format!(
        "echo ran >> {out}/runs; env > {out}/env; pwd > {out}/pwd; echo \"$0\" > {out}/shell; \
         cat > {out}/stdin; (: < /dev/tty) 2>/dev/null && echo yes > {out}/tty; \
         echo to-the-log; echo \"token=${PASSED}\" >&2",
        out = out.display()
    );
    let holder = fx.task("Rebuild the index", "dk");
    let mut act = line_act(&command, &cwd);
    act["env"] = json!([PASSED]);
    let request_id = raised(&fx, &holder, act.clone());

    // The card: the line whole, then where and as whom it would run.
    let shown = card(&fx, &request_id);
    assert_eq!(shown["kind"], "free_form", "{shown}");
    assert_eq!(shown["command"], command.as_str(), "{shown}");
    assert_eq!(shown["cwd"], json!(cwd), "{shown}");
    assert!(shown["host"].is_string(), "{shown}");
    assert!(shown["user"].is_string(), "{shown}");
    assert!(shown["workspace"].is_string(), "{shown}");
    assert_eq!(shown["branch"], "main", "{shown}");
    assert_eq!(shown["head"], head(&cwd).as_str(), "{shown}");
    assert_eq!(shown["env"], json!([PASSED]), "{shown}");
    assert_eq!(shown["timeout_seconds"], 120, "{shown}");
    assert_eq!(
        shown["runs_with"]["capability"], SCRIPT_CAPABILITY_HOST,
        "{shown}"
    );
    assert_eq!(shown["runs_with"]["shell"], json!(["/bin/sh", "-c"]));
    assert_eq!(shown["approved_before"], 0, "{shown}");
    assert!(shown.get("unavailable").is_none(), "{shown}");
    // Core describes none of the line.
    assert!(shown.get("description").is_none(), "{shown}");
    assert!(shown.get("preview").is_none(), "{shown}");

    let answered = approve(&fx, &request_id).unwrap();
    let row = only_row(&answered);
    assert!(
        matches!(
            row.state,
            DecisionActState::Pending | DecisionActState::Applied
        ),
        "{row:?}"
    );
    assert_eq!(row.tool, "free_form");
    let run_id = row.run_id.clone().expect("the press returns the run id");

    let row = only_row(&settled(&fx, &holder, &run_id));
    assert_eq!(row.state, DecisionActState::Applied, "{row:?}");
    assert_eq!(row.run_id.as_deref(), Some(run_id.as_str()));
    assert_eq!(
        row.output,
        Some(json!({"exit_code": 0, "signal": null, "timed_out": false})),
        "{row:?}"
    );
    assert_eq!(status(&fx, &holder), TaskStatus::Done);

    // Once, in its directory, through `/bin/sh -c`, with no stdin and no
    // terminal.
    assert_eq!(lines(&out.join("runs")), ["ran"]);
    assert_eq!(lines(&out.join("pwd")), [cwd.display().to_string()]);
    assert_eq!(lines(&out.join("shell")), ["/bin/sh"]);
    assert_eq!(std::fs::read(out.join("stdin")).unwrap(), b"");
    assert!(!out.join("tty").exists(), "the line has no terminal");

    // Only the allowlisted names and the one the act asked for; the
    // worker's own `ORBIT_*` names never reach it.
    let env = lines(&out.join("env"));
    assert!(env.contains(&format!("{PASSED}={SECRET}")), "{env:?}");
    for entry in &env {
        let name = entry.split('=').next().unwrap();
        assert!(!name.starts_with("ORBIT_"), "{entry}");
        assert!(ALLOWED_ENV.contains(&name), "unexpected `{entry}`");
    }
    assert!(
        std::env::vars().any(|(name, _)| name.starts_with("ORBIT_")),
        "the pressing process holds ORBIT_* names the line could have inherited"
    );

    // The run's record: the line, the one-run grant and its grantor, the
    // directory and its head, the capability, the exit code and the log.
    let record = execution(&fx, &run_id);
    assert_eq!(record.script, "", "{record:?}");
    assert_eq!(record.entry, command, "{record:?}");
    assert_eq!(record.argv, ["/bin/sh", "-c", command.as_str()]);
    assert_eq!(record.exit_code, Some(0), "{record:?}");
    assert_eq!(record.cwd.as_deref(), Some(cwd.as_path()), "{record:?}");
    assert_eq!(record.head, Some(head(&cwd)), "{record:?}");
    assert_eq!(record.capabilities, [SCRIPT_CAPABILITY_HOST], "{record:?}");
    let description = execution_description(&fx, &run_id);
    let expected_head = head(&cwd);
    assert!(
        description.contains(&format!("line `{command}`")),
        "{description}"
    );
    assert!(
        description.contains(&format!(
            "; ran with host in {} at {}",
            cwd.display(),
            &expected_head[..12]
        )),
        "{description}"
    );
    assert_eq!(record.profile, None, "{record:?}");
    assert_eq!(record.env_pass, [PASSED], "{record:?}");
    assert_eq!(record.grantor.as_deref(), Some("human:operator"));
    assert_eq!(record.grant_provenance.as_deref(), Some("act_request"));
    assert_eq!(
        record.grant_id.as_deref(),
        Some(format!("decision-act:{request_id}:{}", row.digest).as_str()),
        "the grant is the approval of this one act"
    );
    assert_eq!(record.granted_digest.as_deref(), Some(row.digest.as_str()));
    let log = record.log_blob_ref.expect("the run keeps a log");
    let logged = String::from_utf8(
        orbit_common::storage::blob_store::BlobStore::new(
            orbit_core::runtime::data_root(fx.runtime.base()).join("state/audit/blobs"),
        )
        .read(&log)
        .unwrap(),
    )
    .unwrap();
    assert!(logged.contains("to-the-log"), "{logged}");
    assert!(
        logged.contains("token="),
        "both streams are logged: {logged}"
    );
    assert!(!logged.contains(SECRET), "{logged}");
    // The passed value is stored nowhere but the file the line wrote.
    assert_eq!(
        files_holding(fx._root.path(), SECRET.as_bytes()),
        [out.join("env")]
    );

    // The press is final: another answer runs nothing again.
    assert!(approve(&fx, &request_id).is_err());
    assert_eq!(lines(&out.join("runs")), ["ran"]);

    // The same line raised again says it was approved before.
    let again = fx.task("Rebuild the index again", "dk");
    let request_id = raised(&fx, &again, act);
    assert_eq!(card(&fx, &request_id)["approved_before"], 1);
}

fn a_killed_worker_leaves_the_line_unknown_and_nothing_runs_it_again() {
    let _operator = orbit_common::test_env::scoped([("ORBIT_OPERATOR", Some("1"))]);
    let fx = Fixture::new();
    install_worker(&fx);
    let cwd = repo(&fx);
    let out = evidence(&fx);
    // The shell's parent is the worker: the line kills it, as a crash
    // would, after its own effect has landed.
    let command = format!("echo started >> {}/runs; kill -KILL $PPID", out.display());
    let holder = fx.task("Rebuild the index", "dk");
    let request_id = raised(&fx, &holder, line_act(&command, &cwd));

    let answered = approve(&fx, &request_id).unwrap();
    let run_id = only_row(&answered)
        .run_id
        .expect("the press returns the run id");
    // The dead worker's run ends without recording the act: the process
    // that spawned the worker settles it when it is still there to see the
    // worker die, and a read reconciles it otherwise.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(90);
    let run = loop {
        let run = orbit_core::app::run::show_job_run(&fx.runtime, &run_id).unwrap();
        if run.state.is_terminal() {
            break run;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the run never ended: {run:?}"
        );
        std::thread::sleep(std::time::Duration::from_millis(200));
    };
    assert!(
        matches!(run.state, JobRunState::Failed | JobRunState::Interrupted),
        "{run:?}"
    );
    assert!(format!("{run:?}").contains("SIGKILL"), "{run:?}");
    assert_eq!(lines(&out.join("runs")), ["started"]);

    let unknown = |fx: &Fixture| {
        let request = task::get_task_decision_requests(&fx.runtime, &holder)
            .unwrap()
            .remove(0);
        let row = only_row(&request);
        assert_eq!(row.state, DecisionActState::Unknown, "{row:?}");
        assert_eq!(row.run_id.as_deref(), Some(run_id.as_str()), "{row:?}");
        assert_eq!(request.state, DecisionRequestState::Answered);
    };
    unknown(&fx);
    assert_ne!(status(&fx, &holder), TaskStatus::Done);

    // Nothing runs it again: not its own worker started once more, not
    // another answer, not a run of the act job that names the request.
    orbit_core::app::run::execute_pipeline_run_worker(&fx.runtime, &run_id).unwrap();
    assert!(approve(&fx, &request_id).is_err());
    assert!(press(&fx, &request_id, true).is_err());
    let by_hand = submit_by_hand(&fx, &request_id);
    assert_eq!(by_hand.state, JobRunState::Failed, "{by_hand:?}");
    assert!(
        format!("{by_hand:?}").contains(script_refusal::ACT_UNAVAILABLE),
        "{by_hand:?}"
    );
    assert_eq!(lines(&out.join("runs")), ["started"]);
    unknown(&fx);
}

/// A run of the act job submitted by hand for `request_id`, once it ended.
fn submit_by_hand(fx: &Fixture, request_id: &str) -> orbit_types::workflow::JobRun {
    let submitted = orbit_core::app::run::submit_job_run(
        &fx.operator(),
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/assets/jobs/decision_act_pipeline.yaml"
        ),
        json!({"request_id": request_id}),
        Some("human:operator"),
    )
    .unwrap();
    orbit_core::app::run::wait_pipeline_runs(
        &fx.runtime,
        std::slice::from_ref(&submitted.run_id),
        120,
        1,
        None,
    )
    .unwrap();
    fx.runtime
        .stored()
        .stores()
        .jobs()
        .get_job_run(&submitted.run_id)
        .unwrap()
        .unwrap()
}

/// The `host` capability is on a line's one-run grant and nowhere else: a
/// script cannot ask for it, a standing grant cannot hold it, and no run
/// reaches a line the operator did not approve.
fn no_standing_script_grant_carries_the_host_capability() {
    let _operator = orbit_common::test_env::scoped([("ORBIT_OPERATOR", Some("1"))]);
    let fx = Fixture::new();
    install_worker(&fx);
    let scripts = fx.repo.join(".orbit/resources/scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    std::fs::create_dir_all(fx.repo.join("tools")).unwrap();
    std::fs::write(fx.repo.join("tools/run.sh"), "#!/bin/sh\necho '{}'\n").unwrap();
    let manifest = |name: &str, requests: &str| {
        std::fs::write(
            scripts.join(format!("{name}.yaml")),
            format!(
                "schemaVersion: 1\nkind: Script\nmetadata:\n  name: {name}\nspec:\n  \
                 description: Runs.\n  entry: tools/run.sh\n  interpreter: [sh]\n{requests}"
            ),
        )
        .unwrap();
    };

    // A manifest that asks for it, in any spelling, is not a script.
    for (name, requests) in [
        ("asks-host", "  requests:\n    host: true\n"),
        ("asks-capability", "  requests:\n    capabilities: [host]\n"),
        ("asks-network", "  requests:\n    network: host\n"),
        ("asks-top", "  capabilities: [host]\n"),
    ] {
        manifest(name, requests);
        let error = fx
            .runtime
            .stored()
            .grant_script(name, &ScriptGrantOptions::default())
            .expect_err("a manifest asking for `host` cannot be granted");
        assert!(
            fx.runtime
                .stored()
                .verified_script_grant(name)
                .unwrap()
                .is_none(),
            "{name}: {error}"
        );
    }

    // A grant of everything a manifest may ask holds no such capability,
    // and a grant record that names it does not read back with one.
    manifest("plain", "  requests:\n    network: https\n");
    fx.runtime
        .stored()
        .grant_script("plain", &ScriptGrantOptions::default())
        .expect("grant the plain script");
    let grant = fx
        .runtime
        .stored()
        .verified_script_grant("plain")
        .unwrap()
        .expect("the plain script is granted");
    let stored = serde_json::to_value(&grant).unwrap();
    let held = serde_json::to_value(ScriptGrantCapabilities::of_grant(&grant)).unwrap();
    for value in [&stored, &held] {
        let text = value.to_string();
        assert!(!text.contains("\"capabilities\""), "{text}");
        assert!(!text.contains("\"host\""), "{text}");
    }
    let mut forged = stored.clone();
    forged["capabilities"] = json!([SCRIPT_CAPABILITY_HOST]);
    forged["host"] = json!(true);
    let read: orbit_types::workflow::activity_job::ScriptGrant =
        serde_json::from_value(forged).expect("a grant record reads without the extra fields");
    assert_eq!(serde_json::to_value(&read).unwrap(), stored);

    // A line nobody approved is reached by no run, whoever submits it.
    let out = evidence(&fx);
    let command = format!("echo ran >> {}/runs", out.display());
    let holder = fx.task("Rebuild the index", "dk");
    let request_id = raised(&fx, &holder, line_act(&command, &repo(&fx)));
    let by_hand = submit_by_hand(&fx, &request_id);
    assert_eq!(by_hand.state, JobRunState::Failed, "{by_hand:?}");
    assert!(
        format!("{by_hand:?}").contains(script_refusal::ACT_UNAVAILABLE),
        "{by_hand:?}"
    );
    assert!(!out.join("runs").exists(), "nothing ran");
    // A dashboard without the operator session cannot press it either.
    assert!(press(&fx, &request_id, false).is_err());
    assert!(!out.join("runs").exists(), "nothing ran");

    // The operator's press, on the dashboard, runs it with `host`.
    let answered = press(&fx, &request_id, true).unwrap();
    let run_id = only_row(&answered)
        .run_id
        .expect("the press returns the run id");
    let row = only_row(&settled(&fx, &holder, &run_id));
    assert_eq!(row.state, DecisionActState::Applied, "{row:?}");
    assert_eq!(lines(&out.join("runs")), ["ran"]);
    let record = execution(&fx, &run_id);
    assert_eq!(record.capabilities, [SCRIPT_CAPABILITY_HOST], "{record:?}");
    assert_eq!(record.grantor.as_deref(), Some("human:operator"));
}

fn a_raise_refuses_a_line_that_cannot_run_as_written() {
    let fx = Fixture::new();
    allow_passed(&fx);
    let cwd = repo(&fx);
    let holder = fx.task("Rebuild the index", "dk");
    let target = fx.task("Old index", "sol");
    let outside = fx._root.path().canonicalize().unwrap().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    // A link inside the checkout that leads out of it.
    std::os::unix::fs::symlink(&outside, cwd.join("src/way-out")).unwrap();
    let with = |field: &str, value: Value| {
        let mut act = line_act("make index", &cwd);
        act[field] = value;
        json!([act])
    };
    let other = json!({"kind": "orbit", "tool": "orbit.task.update",
        "input": {"id": target, "status": "rejected"}, "reason": "Then retire the old one."});
    let long = "x".repeat(2_001);
    for (case, acts, why) in [
        (
            "a directory outside every registered checkout",
            with("cwd", json!(outside)),
            "outside every checkout and linked worktree registered on this host",
        ),
        (
            "a link out of the checkout",
            with("cwd", json!(cwd.join("src/way-out"))),
            "outside every checkout and linked worktree registered on this host",
        ),
        (
            "the filesystem root",
            with("cwd", json!("/")),
            "outside every checkout",
        ),
        (
            "a relative directory",
            with("cwd", json!("src")),
            "`cwd` must be an absolute path",
        ),
        (
            "a directory that is not there",
            with("cwd", json!(cwd.join("absent"))),
            "is not readable",
        ),
        (
            "a file",
            with("cwd", json!(cwd.join("src/lib.rs"))),
            "is not a directory",
        ),
        ("no directory", with("cwd", Value::Null), "names no `cwd`"),
        (
            "a name the host does not pass",
            with("env", json!([PASSED, "GH_TOKEN"])),
            "`GH_TOKEN`, which is not in this host's `decision.env_pass`",
        ),
        (
            "an ORBIT_* name",
            with("env", json!(["ORBIT_OPERATOR"])),
            "a line is never given an `ORBIT_*` name",
        ),
        (
            "a name that is not one",
            with("env", json!(["A=B"])),
            "not an environment variable name",
        ),
        ("no command", with("command", json!("  ")), "no `command`"),
        (
            "two lines",
            with("command", json!("make index\nmake install")),
            "`command` is one line",
        ),
        (
            "a line that reads otherwise than it runs",
            with("command", json!("make index \u{202E}llatsni ekam")),
            "`command` carries U+202E",
        ),
        (
            "a line with a character no card shows",
            with("command", json!("make\u{200B} index")),
            "`command` carries U+200B",
        ),
        (
            "combining grapheme joiner (U+034F)",
            with("command", json!("make\u{034F} index")),
            "`command` carries U+034F",
        ),
        (
            "hangul choseong filler (U+115F)",
            with("command", json!("make\u{115F} index")),
            "`command` carries U+115F",
        ),
        (
            "hangul jungseong filler (U+1160)",
            with("command", json!("make\u{1160} index")),
            "`command` carries U+1160",
        ),
        (
            "khmer vowel inherent aq (U+17B4)",
            with("command", json!("make\u{17B4} index")),
            "`command` carries U+17B4",
        ),
        (
            "khmer vowel inherent aa (U+17B5)",
            with("command", json!("make\u{17B5} index")),
            "`command` carries U+17B5",
        ),
        (
            "hangul filler (U+3164)",
            with("command", json!("make\u{3164} index")),
            "`command` carries U+3164",
        ),
        (
            "halfwidth hangul filler (U+FFA0)",
            with("command", json!("make\u{FFA0} index")),
            "`command` carries U+FFA0",
        ),
        (
            "variation selector (U+FE00)",
            with("command", json!("make\u{FE00} index")),
            "`command` carries U+FE00",
        ),
        (
            "variation selector 16 (U+FE0F)",
            with("command", json!("make\u{FE0F} index")),
            "`command` carries U+FE0F",
        ),
        (
            "variation selector supplement (U+E0100)",
            with("command", json!("make\u{E0100} index")),
            "`command` carries U+E0100",
        ),
        (
            "mongolian free variation selector (U+180B)",
            with("command", json!("make\u{180B} index")),
            "`command` carries U+180B",
        ),
        (
            "a line too long to read",
            with("command", json!(long)),
            "a line is at most 2000",
        ),
        (
            "no timeout at all",
            with("timeout_seconds", json!(0)),
            "it is from 1 to 3600",
        ),
        (
            "a timeout past the limit",
            with("timeout_seconds", json!(3_601)),
            "it is from 1 to 3600",
        ),
        (
            "a short commit id",
            with("at_head", json!("abc1234")),
            "it is a full commit id",
        ),
        (
            "a tool on a line",
            with("tool", json!("orbit.task.update")),
            "not `tool`",
        ),
        (
            "an input on a line",
            with("input", json!({})),
            "not `input`",
        ),
        (
            "an act after the line",
            json!([line_act("make index", &cwd), other.clone()]),
            "is a `free_form` act, which runs as its own run after the press, so it must be the option's last act",
        ),
        (
            "a command on a tool call",
            json!([{"kind": "orbit", "tool": "orbit.task.update", "command": "make index",
                "input": {"id": target, "status": "rejected"}, "reason": "Retire it."}]),
            "`command` belongs to a `free_form` act",
        ),
    ] {
        let error = raise(&fx, &holder, acts).unwrap_err();
        let message = error.to_string();
        assert!(message.contains(why), "{case}: {message}");
        assert!(message.contains("Nothing was raised"), "{case}: {message}");
        assert!(
            task::get_task_decision_requests(&fx.runtime, &holder)
                .unwrap()
                .is_empty(),
            "{case} raised a request"
        );
    }
}

/// What the raise binds: the directory on its physical path, a linked
/// worktree of the checkout, and a checkout of another workspace
/// registered on the host.
fn a_raise_binds_a_line_to_a_registered_directory() {
    use orbit_types::workspace::{
        Workspace, WorkspaceCheckout, WorkspaceRegistry, WorkspaceStatus,
    };

    let fx = Fixture::new();
    allow_passed(&fx);
    let cwd = repo(&fx);
    // A link into the checkout binds the directory it leads to.
    let root = fx._root.path().canonicalize().unwrap();
    std::os::unix::fs::symlink(cwd.join("src"), root.join("way-in")).unwrap();
    let holder = fx.task("Rebuild the index", "dk");
    let mut act = line_act("make index", &root.join("way-in"));
    act["env"] = json!([PASSED, PASSED]);
    act["timeout_seconds"] = json!(3_600);
    act["at_head"] = json!(head(&cwd).to_uppercase());
    let request_id = raised(&fx, &holder, act);
    let request = task::get_task_decision_requests(&fx.runtime, &holder)
        .unwrap()
        .remove(0);
    let stored = serde_json::to_value(&request.answers[0].acts[0]).unwrap();
    assert_eq!(stored["kind"], "free_form", "{stored}");
    assert_eq!(stored["cwd"], json!(cwd.join("src")), "{stored}");
    assert_eq!(stored["env"], json!([PASSED]), "{stored}");
    assert_eq!(stored["timeout_seconds"], 3_600, "{stored}");
    assert_eq!(stored["at_head"], head(&cwd).as_str(), "{stored}");
    assert!(
        stored["digest"]
            .as_str()
            .is_some_and(|digest| digest.starts_with("sha256:v2:")),
        "{stored}"
    );
    let shown = card(&fx, &request_id);
    assert_eq!(shown["at_head_matches"], true, "{shown}");

    // A linked worktree of the checkout.
    let worktree = cwd.join(".orbit/state/worktrees/line-worktree");
    std::fs::create_dir_all(&worktree).unwrap();
    let holder = fx.task("Rebuild the worktree's index", "dk");
    raised(&fx, &holder, line_act("make index", &worktree));

    // Another workspace's checkout, once the host's registry lists it.
    let other = root.join("other");
    std::fs::create_dir_all(other.join(".orbit")).unwrap();
    let holder = fx.task("Rebuild the other index", "dk");
    let error = raise(&fx, &holder, json!([line_act("make index", &other)])).unwrap_err();
    assert!(
        error.to_string().contains("outside every checkout"),
        "{error}"
    );
    let registry_path =
        orbit_registry::workspace_registry::registry_path_for(&fx.runtime.base().global_root());
    let mut registry = orbit_registry::workspace_registry::load_validated_registry_from(
        &registry_path,
        orbit_registry::workspace_registry::WorkspaceValidationMode::ReadOnly,
    )
    .unwrap_or_else(|_| WorkspaceRegistry::default());
    let now = chrono::Utc::now();
    registry.workspaces.push(Workspace {
        id: "ws_other".to_string(),
        name: "other".to_string(),
        retired_names: Vec::new(),
        owner_machine_id: None,
        git_remote: None,
        ship_mode: None,
        base_branch: "main".to_string(),
        status: WorkspaceStatus::Active,
        created_at: now,
        updated_at: now,
    });
    registry.checkouts.push(WorkspaceCheckout::owner(
        "ws_other".to_string(),
        other.clone(),
        other.join(".orbit"),
    ));
    orbit_registry::workspace_registry::save_registry_to(&registry, &registry_path).unwrap();
    let request_id = raised(&fx, &holder, line_act("make index", &other));
    let shown = card(&fx, &request_id);
    assert_eq!(shown["workspace"], "other", "{shown}");
    // Not a Git checkout: the card says so by showing no head.
    assert!(shown["head"].is_null(), "{shown}");
}

fn a_line_that_fails_or_cannot_start_records_why() {
    let _operator =
        orbit_common::test_env::scoped([("ORBIT_OPERATOR", Some("1")), (PASSED, Some(SECRET))]);
    let fx = Fixture::new();
    allow_passed(&fx);
    install_worker(&fx);
    let cwd = repo(&fx);
    let out = evidence(&fx);
    let ran = out.join("runs");
    let marked = |tail: &str| format!("echo ran >> {}; {tail}", ran.display());

    // A non-zero exit.
    let holder = fx.task("Rebuild the index", "dk");
    let request_id = raised(
        &fx,
        &holder,
        line_act(&marked("echo broke >&2; exit 3"), &cwd),
    );
    let (row, run_id) = approve_and_settle(&fx, &holder, &request_id);
    assert_eq!(row.state, DecisionActState::Failed, "{row:?}");
    assert_eq!(row.code.as_deref(), Some(script_failure::EXITED), "{row:?}");
    assert_eq!(row.output.as_ref().unwrap()["exit_code"], 3, "{row:?}");
    assert!(
        row.message
            .as_deref()
            .is_some_and(|message| message.contains("broke")),
        "{row:?}"
    );
    assert_eq!(execution(&fx, &run_id).exit_code, Some(3));
    assert_ne!(status(&fx, &holder), TaskStatus::Done);
    assert_eq!(lines(&ran).len(), 1);

    // A timeout kills the line.
    let holder = fx.task("Rebuild the slow index", "dk");
    let mut act = line_act(&marked("sleep 60"), &cwd);
    act["timeout_seconds"] = json!(1);
    let request_id = raised(&fx, &holder, act);
    let (row, run_id) = approve_and_settle(&fx, &holder, &request_id);
    assert_eq!(row.state, DecisionActState::Failed, "{row:?}");
    assert_eq!(
        row.code.as_deref(),
        Some(script_failure::TIMEOUT),
        "{row:?}"
    );
    assert!(execution(&fx, &run_id).timed_out);
    assert_eq!(lines(&ran).len(), 2);

    // A checkout that moved off `at_head` runs nothing.
    let holder = fx.task("Rebuild the pinned index", "dk");
    let mut act = line_act(&marked("true"), &cwd);
    act["at_head"] = json!(head(&cwd));
    let request_id = raised(&fx, &holder, act);
    std::fs::write(cwd.join("src/lib.rs"), "pub fn price() -> u8 { 1 }\n").unwrap();
    for args in [&["add", "-A"][..], &["commit", "-q", "-m", "moved"]] {
        assert!(
            git_test_support::command()
                .args(args)
                .current_dir(&cwd)
                .status()
                .unwrap()
                .success()
        );
    }
    let shown = card(&fx, &request_id);
    assert_eq!(shown["at_head_matches"], false, "{shown}");
    assert_eq!(shown["head"], head(&cwd).as_str(), "{shown}");
    assert_press_refused(&fx, &request_id, "the checkout moved to another commit");
    // A move only after the press was checked fails the run instead.
    let reset = |dir: &Path, to: &str| {
        assert!(
            git_test_support::command()
                .args(["reset", "-q", "--hard", to])
                .current_dir(dir)
                .status()
                .unwrap()
                .success()
        );
    };
    let (dir, moved) = (cwd.clone(), head(&cwd));
    reset(&cwd, "HEAD~1");
    let (row, run_id) = with_decision_answer_checkpoint(
        move || reset(&dir, &moved),
        || approve_and_settle(&fx, &holder, &request_id),
    );
    assert_eq!(row.state, DecisionActState::Failed, "{row:?}");
    assert_eq!(
        row.code.as_deref(),
        Some(script_refusal::ACT_HEAD_MOVED),
        "{row:?}"
    );
    let record = execution(&fx, &run_id);
    assert_eq!(
        record.refusal_code.as_deref(),
        Some(script_refusal::ACT_HEAD_MOVED),
        "{record:?}"
    );
    assert_eq!(record.exit_code, None, "{record:?}");
    assert_eq!(record.entry, marked("true"), "{record:?}");
    assert!(record.capabilities.is_empty(), "{record:?}");
    let description = execution_description(&fx, &run_id);
    assert!(
        description.contains(&format!("line `{}`", marked("true"))),
        "{description}"
    );
    assert!(!description.contains("; ran with host"), "{description}");
    assert_eq!(lines(&ran).len(), 2, "nothing ran");

    // A name the operator stopped passing after the raise runs nothing.
    let holder = fx.task("Rebuild the index with a token", "dk");
    let refused_line = marked(&format!("printf '{SECRET}'"));
    let mut act = line_act(&refused_line, &cwd);
    act["env"] = json!([PASSED]);
    let request_id = raised(&fx, &holder, act);
    std::fs::write(fx.global.join("config.toml"), "[decision]\nenv_pass = []\n").unwrap();
    let shown = card(&fx, &request_id);
    assert_eq!(
        shown["unavailable"]["code"],
        script_refusal::ACT_UNAVAILABLE,
        "{shown}"
    );
    assert_press_refused(&fx, &request_id, "is no longer in this host's");
    allow_passed(&fx);
    let config = fx.global.join("config.toml");
    let (row, run_id) = with_decision_answer_checkpoint(
        move || std::fs::write(config, "[decision]\nenv_pass = []\n").unwrap(),
        || approve_and_settle(&fx, &holder, &request_id),
    );
    assert_eq!(row.state, DecisionActState::Failed, "{row:?}");
    assert_eq!(
        row.code.as_deref(),
        Some(script_refusal::ACT_UNAVAILABLE),
        "{row:?}"
    );
    let record = execution(&fx, &run_id);
    assert!(record.entry.contains("printf"), "{record:?}");
    assert!(!record.entry.contains(SECRET), "{record:?}");
    assert!(record.capabilities.is_empty(), "{record:?}");
    let description = execution_description(&fx, &run_id);
    assert!(description.contains("line `"), "{description}");
    assert!(description.contains("printf"), "{description}");
    assert!(!description.contains(SECRET), "{description}");
    assert!(!description.contains("; ran with host"), "{description}");
    assert_eq!(lines(&ran).len(), 2, "nothing ran");

    // A directory that is gone by the press runs nothing.
    let gone = cwd.join("build");
    std::fs::create_dir_all(&gone).unwrap();
    let holder = fx.task("Rebuild the build directory", "dk");
    let request_id = raised(&fx, &holder, line_act(&marked("true"), &gone));
    std::fs::remove_dir(&gone).unwrap();
    assert_press_refused(&fx, &request_id, "cannot run as approved");
    std::fs::create_dir(&gone).unwrap();
    let (row, run_id) = with_decision_answer_checkpoint(
        move || std::fs::remove_dir(gone).unwrap(),
        || approve_and_settle(&fx, &holder, &request_id),
    );
    assert_eq!(row.state, DecisionActState::Failed, "{row:?}");
    assert_eq!(
        row.code.as_deref(),
        Some(script_refusal::ROOT_UNAVAILABLE),
        "{row:?}"
    );
    let record = execution(&fx, &run_id);
    assert_eq!(record.entry, marked("true"), "{record:?}");
    assert!(record.capabilities.is_empty(), "{record:?}");
    assert!(!execution_description(&fx, &run_id).contains("; ran with host"));
    assert_eq!(lines(&ran).len(), 2, "nothing ran");

    // A pre-approved line whose program is missing fails to start with a
    // host-program diagnostic (never a build-sandbox error) and keeps command
    // arguments/secrets out of the launch detail.
    let missing_secret = "missing-program-secret-7c3d9f10";
    std::fs::write(
        fx.global.join("config.toml"),
        format!(
            "[[acts.allow]]\nline = \"/orbit/nonexistent/host-program *\"\ncwd = {:?}\nby = \"any\"\n",
            cwd.display().to_string()
        ),
    )
    .unwrap();
    let holder = fx.task("Run a missing pre-approved program", "dk");
    let raised = raise(
        &fx,
        &holder,
        json!([line_act(
            &format!("/orbit/nonexistent/host-program {missing_secret}"),
            &cwd
        )]),
    )
    .unwrap();
    assert_eq!(raised["state"], "answered", "{raised}");
    let run_id = raised["resolution"]["act_apply"]["rows"][0]["run_id"]
        .as_str()
        .expect("pre-approved missing program started its act run")
        .to_string();
    let row = only_row(&settled(&fx, &holder, &run_id));
    assert_eq!(row.state, DecisionActState::Failed, "{row:?}");
    assert_eq!(
        row.code.as_deref(),
        Some(script_refusal::LINE_START_FAILED),
        "{row:?}"
    );
    let message = row.message.as_deref().unwrap_or("");
    assert!(
        message.contains("the line's program could not be started or supervised"),
        "{row:?}"
    );
    assert!(
        message.contains("failed to start the host program"),
        "{row:?}"
    );
    assert!(
        !message.contains("build sandbox"),
        "a host line launch failure must not blame a build sandbox: {row:?}"
    );
    assert!(
        message.contains("No such file or directory") || message.contains("os error 2"),
        "a host line launch failure must keep its OS cause: {row:?}"
    );
    assert!(
        !message.contains(missing_secret),
        "a host line launch failure must not echo command secrets: {row:?}"
    );
    let record = execution(&fx, &run_id);
    assert_eq!(
        record.refusal_code.as_deref(),
        Some(script_refusal::LINE_START_FAILED),
        "{record:?}"
    );
    assert!(record.capabilities.is_empty(), "{record:?}");
}

fn a_council_never_approves_a_line_naming_an_orbit_variable() {
    let fx = Fixture::new();
    std::fs::write(
        fx.global.join("config.toml"),
        "[workflow]\ndefault_crew = \"sol\"\n\n\
         [crews.sol]\nprovider = \"codex\"\nmodel = \"test\"\n\n\
         [decision.council]\ncrews = [\"sol\"]\n",
    )
    .unwrap();
    super::write_council_routine(&fx, true);
    let cwd = repo(&fx);
    let plain = raised(
        &fx,
        &fx.task("Rebuild the index", "dk"),
        line_act("make index", &cwd),
    );
    let overriding = raised(
        &fx,
        &fx.task("List as the operator", "dk"),
        line_act("ORBIT_OPERATOR=1 orbit task list", &cwd),
    );
    let approval = |request_id: &str| card(&fx, request_id)["approval"].clone();
    assert_eq!(
        approval(&plain),
        json!({
            "approval": "all",
            "reason": "the act council is on: every member that sits must approve",
        })
    );
    let shown = approval(&overriding);
    assert_eq!(shown["approval"], "operator", "{shown}");
    assert!(
        shown["reason"]
            .as_str()
            .unwrap()
            .contains("a line that names an ORBIT_* variable"),
        "{shown}"
    );
}

fn refused_audit_projections_suppress_stale_host_capabilities() {
    for refusal in [
        script_refusal::ACT_UNAVAILABLE,
        script_refusal::ROOT_UNAVAILABLE,
        script_refusal::ACT_HEAD_MOVED,
        script_refusal::LINE_START_FAILED,
    ] {
        let execution = RunScriptExecution {
            event_id: "event".into(),
            run_id: "run".into(),
            step_id: "line".into(),
            timestamp: None,
            record: ScriptExecutionRecord {
                entry: "printf hello".into(),
                capabilities: vec![SCRIPT_CAPABILITY_HOST.into()],
                refusal_code: Some(refusal.into()),
                ..ScriptExecutionRecord::default()
            },
        };

        let description = execution.describe();
        assert!(description.contains("line `printf hello`"), "{description}");
        assert!(!description.contains("; ran with host"), "{description}");
        assert!(
            execution.to_json()["capabilities"].is_null(),
            "{}",
            execution.to_json()
        );
    }
}

crate::scenario_table!(
    mutable_scenarios,
    an_approved_line_runs_once_with_only_the_allowed_environment,
    a_killed_worker_leaves_the_line_unknown_and_nothing_runs_it_again,
    no_standing_script_grant_carries_the_host_capability,
    a_raise_refuses_a_line_that_cannot_run_as_written,
    a_raise_binds_a_line_to_a_registered_directory,
    a_line_that_fails_or_cannot_start_records_why,
    a_council_never_approves_a_line_naming_an_orbit_variable,
    refused_audit_projections_suppress_stale_host_capabilities,
);
