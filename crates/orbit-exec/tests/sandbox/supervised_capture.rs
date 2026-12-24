#[cfg(unix)]
use orbit_common::EnvSnapshot;
#[cfg(unix)]
use orbit_common::test_env::{SupervisorSeam, with_supervisor_seam};
#[cfg(unix)]
use orbit_exec::{
    EnvironmentMode, ExecRequest, NoSandbox, OUTPUT_CAPTURE_LIMIT_NOTE, ProcessStopCause,
    StdinMode, run_process_supervised_bytes,
};
#[cfg(unix)]
use std::fs::{self, OpenOptions};
#[cfg(unix)]
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
#[cfg(unix)]
use std::os::unix::process::ExitStatusExt;
#[cfg(unix)]
use std::process::Command;
#[cfg(unix)]
use std::sync::Arc;
#[cfg(unix)]
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(unix)]
#[test]
fn supervised_bytes_preserves_secondary_capture_stop_causes() {
    let in_limit_env = EnvSnapshot::from_vars([("ORBIT_EXEC_OUTPUT_CAPTURE_LIMIT_BYTES", "1024")]);
    let quoted_req = ExecRequest {
        program: "/bin/sh".to_string(),
        args: vec![
            "-c".to_string(),
            format!("printf 'ok\\n'; printf 'warning: {OUTPUT_CAPTURE_LIMIT_NOTE}stdout\\n' >&2"),
        ],
        current_dir: None,
        timeout_ms: Some(5_000),
        stdin_mode: StdinMode::Null,
        environment_mode: EnvironmentMode::Inherit,
        debug: false,
    };
    let quoted = run_process_supervised_bytes(&in_limit_env, &quoted_req, &NoSandbox)
        .expect("in-limit run quoting capture-limit diagnostic succeeds");
    assert!(quoted.success);
    assert!(!quoted.timed_out);
    assert_eq!(quoted.exit_code, Some(0));
    assert_eq!(quoted.stdout, b"ok\n");
    assert!(quoted.stop_cause.is_none(), "{:?}", quoted.stop_cause);
    assert!(quoted.stop_causes.is_empty(), "{:?}", quoted.stop_causes);
    assert!(
        quoted.stderr.contains(OUTPUT_CAPTURE_LIMIT_NOTE),
        "{}",
        quoted.stderr
    );

    let temp = tempfile::tempdir().expect("tempdir");
    let fifo = temp.path().join("gate.fifo");
    let mkfifo = Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .expect("create fifo");
    assert!(mkfifo.success());

    let released = Arc::new(AtomicBool::new(false));
    let fifo_for_wait = fifo.clone();
    let released_for_wait = Arc::clone(&released);
    let seam = SupervisorSeam {
        wait: Some(Box::new(move |child| {
            if !released_for_wait.load(Ordering::Acquire) {
                match OpenOptions::new()
                    .write(true)
                    .custom_flags(libc::O_NONBLOCK)
                    .open(&fifo_for_wait)
                {
                    Ok(mut pipe) => {
                        released_for_wait.store(true, Ordering::Release);
                        pipe.write_all(b"\n")?;
                        drop(pipe);
                        return child.wait().map(Some);
                    }
                    Err(err) if err.raw_os_error() == Some(libc::ENXIO) => {}
                    Err(err) => return Err(err),
                }
            }
            child.try_wait()
        })),
        ..Default::default()
    };

    let limited_env = EnvSnapshot::from_vars([("ORBIT_EXEC_OUTPUT_CAPTURE_LIMIT_BYTES", "64")]);
    let limited_req = ExecRequest {
        program: "/bin/sh".to_string(),
        args: vec![
            "-c".to_string(),
            "read dummy < \"$1\"; printf '%0128d' 0; kill -KILL $$".to_string(),
            "sh".to_string(),
            fifo.display().to_string(),
        ],
        current_dir: None,
        timeout_ms: Some(5_000),
        stdin_mode: StdinMode::Null,
        environment_mode: EnvironmentMode::Inherit,
        debug: false,
    };
    let outcome = with_supervisor_seam(seam, || {
        run_process_supervised_bytes(&limited_env, &limited_req, &NoSandbox)
    })
    .expect("supervised bytes run with secondary capture limit");
    assert!(released.load(Ordering::Acquire));
    assert!(!outcome.success);
    assert!(!outcome.timed_out);
    assert!(
        matches!(
            outcome.stop_cause,
            Some(ProcessStopCause::TerminationStatus { status })
                if status.signal() == Some(libc::SIGKILL)
        ),
        "expected TerminationStatus(SIGKILL) as primary stop cause, got {:?}",
        outcome.stop_cause
    );
    assert!(
        outcome.stop_causes.iter().any(|cause| {
            matches!(cause, ProcessStopCause::OutputCaptureLimit { stream } if *stream == "stdout")
        }),
        "expected OutputCaptureLimit in stop_causes, got {:?}",
        outcome.stop_causes
    );
    let _ = fs::remove_file(&fifo);
}
