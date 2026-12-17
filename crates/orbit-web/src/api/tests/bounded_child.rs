use orbit_common::process::output_capture::OUTPUT_TRUNCATED_MARKER;
use std::process::Command;
use std::time::Duration;

use crate::api::bounded_child::{ChildFailure, ChildLimits, is_truncated, run_bounded};

const SHORT: ChildLimits = ChildLimits {
    deadline: Duration::from_secs(2),
    output_limit: 1024,
};

const QUICK: ChildLimits = ChildLimits {
    deadline: Duration::from_millis(500),
    ..SHORT
};

fn sh(script: &str) -> Command {
    let mut command = Command::new("sh");
    command.args(["-c", script]);
    command
}

/// Whether `pid` is gone: no such process, or only a zombie awaiting its
/// reaper.
fn process_gone(pid: u32) -> bool {
    let pid = libc::pid_t::try_from(pid).expect("pid fits");
    // SAFETY: signal 0 only probes for the process.
    if unsafe { libc::kill(pid, 0) } != 0 {
        return std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
    }
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
        stat.rsplit(')')
            .next()
            .is_some_and(|rest| rest.trim_start().starts_with('Z'))
    })
}

/// The pid the child printed for its background descendant, once it is gone.
fn assert_descendant_swept(failure: &ChildFailure) {
    let pid: u32 = String::from_utf8_lossy(&failure.stdout)
        .trim()
        .parse()
        .unwrap_or_else(|_| panic!("the child prints its descendant's pid:\n{failure}"));
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !process_gone(pid) {
        assert!(
            std::time::Instant::now() < deadline,
            "descendant {pid} survived the failed run"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Both routes return the exit status and both streams, and keep at most
/// the limit per stream, marked, without blocking a child that writes more.
#[test]
fn both_routes_return_status_and_capped_output() {
    for terminal in [false, true] {
        let output = run_bounded(
            &mut sh("test -t 2 && echo tty >&2; echo out; exit 3"),
            terminal,
            SHORT,
        )
        .expect("child finishes");
        assert_eq!(output.status.code(), Some(3), "terminal={terminal}");
        assert_eq!(output.stdout, b"out\n", "terminal={terminal}");
        assert_eq!(
            String::from_utf8_lossy(&output.stderr).contains("tty"),
            terminal,
            "only the terminal route gives the child a terminal"
        );

        let flood = "head -c 200000 /dev/zero | tr '\\0' x; \
                     head -c 200000 /dev/zero | tr '\\0' y >&2";
        let output = run_bounded(&mut sh(flood), terminal, SHORT).expect("noisy child ends");
        for stream in [&output.stdout, &output.stderr] {
            assert!(is_truncated(stream), "terminal={terminal}: marked");
            assert!(
                stream.len() <= SHORT.output_limit + OUTPUT_TRUNCATED_MARKER.len(),
                "terminal={terminal}: {} bytes kept",
                stream.len()
            );
        }
    }
}

/// A stalled child, then one that exits but leaves a descendant holding the
/// pipe or terminal: each fails at the deadline with what it printed, and
/// the whole group is killed and reaped.
#[test]
fn stalled_or_retained_streams_fail_at_the_deadline_and_sweep_the_group() {
    let started = std::time::Instant::now();
    let stalled = run_bounded(
        &mut sh("sleep 600 & echo $!; echo seen >&2; wait"),
        false,
        QUICK,
    )
    .expect_err("a stalled child must fail");
    assert!(stalled.reason.contains("still running"), "{stalled}");
    assert!(String::from_utf8_lossy(&stalled.stderr).contains("seen"));
    assert_descendant_swept(&stalled);

    // The shell exits; the background sleep keeps the stream open.
    for terminal in [false, true] {
        let retained = run_bounded(&mut sh("sleep 600 & echo $!; exit 0"), terminal, QUICK)
            .expect_err("a retained stream must fail");
        assert!(
            retained.reason.contains("did not reach end-of-file"),
            "terminal={terminal}: {retained}"
        );
        assert_descendant_swept(&retained);
    }
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "bounded by the deadline, not by the descendants"
    );
}
