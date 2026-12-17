//! Follow-mode readers poll a run's CLI invocations without re-reading
//! captures they already emitted or captures of other steps.

use chrono::Utc;
use orbit_common::storage::blob_store::BlobStore;
use orbit_core::runtime::Run;
use orbit_store::contract::V2AuditEventInsertParams;
use orbit_store::maintenance::task_registry::{WorkspaceConfig, write_workspace_config};
use serde_json::{Value, json};
use std::collections::HashSet;
use tempfile::TempDir;

use super::dispatch_admission::isolated;

const RUN: &str = "jrun-follow";

fn insert(runtime: &Run, event_id: &str, body: Value) {
    let mut payload = body;
    payload["event_id"] = json!(event_id);
    payload["run_id"] = json!(RUN);
    payload["ts"] = json!(Utc::now().to_rfc3339());
    runtime
        .stored()
        .insert_v2_audit_event(&V2AuditEventInsertParams {
            workspace_id: runtime.base().workspace_id().unwrap(),
            event_id: event_id.into(),
            source: "v2_envelope".into(),
            schema_version: 1,
            event_type: payload["body_kind"].as_str().unwrap().into(),
            ts: Utc::now(),
            run_id: RUN.into(),
            agent_identity: "codex".into(),
            parent_event_id: payload["parent_event_id"].as_str().map(str::to_string),
            workspace_path: None,
            payload_json: payload.to_string(),
        })
        .unwrap();
}

fn invocation(runtime: &Run, event_id: &str, step: &str, stdout: &str) -> String {
    let blobs =
        BlobStore::new(orbit_core::runtime::data_root(runtime.base()).join("state/audit/blobs"));
    let blob = blobs.write(stdout.as_bytes()).unwrap();
    insert(
        runtime,
        event_id,
        json!({
            "body_kind": "cli_invocation_finished",
            "parent_event_id": format!("start-{step}"),
            "provider": "codex",
            "stdout_blob_ref": blob.clone(),
        }),
    );
    blob
}

#[cfg(target_os = "linux")]
fn watch_capture_reads(runtime: &Run, refs: &[&str]) -> (std::fs::File, Vec<i32>) {
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    // SAFETY: `inotify_init1` takes only flag bits here (`IN_NONBLOCK | IN_CLOEXEC`,
    // both valid init flags) and no pointer arguments, so the call reads no memory.
    let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
    assert!(fd >= 0, "inotify: {}", std::io::Error::last_os_error());
    // SAFETY: `fd` is non-negative per the assert above, so it names a live kernel
    // descriptor freshly returned by `inotify_init1` and owned nowhere else; this
    // single `from_raw_fd` makes `file` its sole owner.
    let file = unsafe { std::fs::File::from_raw_fd(fd) };
    let root = orbit_core::runtime::data_root(runtime.base()).join("state/audit/blobs");
    let fd = file.as_raw_fd();
    let watches = refs
        .iter()
        .map(|hash| {
            let path = root.join(&hash[..2]).join(hash);
            let path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
            // SAFETY: `file` stays live as the sole owner of this inotify descriptor while
            // registering watches, and `path` is a NUL-terminated `CString` that outlives
            // the call; `IN_OPEN` is a valid watch mask.
            let wd = unsafe { libc::inotify_add_watch(fd, path.as_ptr(), libc::IN_OPEN) };
            assert!(
                wd >= 0,
                "inotify watch: {}",
                std::io::Error::last_os_error()
            );
            wd
        })
        .collect();
    (file, watches)
}

#[cfg(target_os = "linux")]
fn opened_captures(mut events: &std::fs::File) -> Vec<i32> {
    use std::io::Read;
    let mut buffer = [0u8; 4096];
    let size = events.read(&mut buffer).unwrap();
    let mut opened = Vec::new();
    let mut offset = 0;
    while offset < size {
        opened.push(i32::from_ne_bytes(
            buffer[offset..offset + 4].try_into().unwrap(),
        ));
        let length =
            u32::from_ne_bytes(buffer[offset + 12..offset + 16].try_into().unwrap()) as usize;
        offset += 16 + length;
    }
    opened
}

#[test]
fn new_invocations_skip_seen_events_and_other_steps() {
    if !isolated("run_cli_invocations::new_invocations_skip_seen_events_and_other_steps") {
        return;
    }
    let temp = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let root = temp.path().join("root");
    std::fs::create_dir_all(&root).unwrap();
    write_workspace_config(
        &root,
        &WorkspaceConfig {
            schema_version: 1,
            workspace_id: "ws_follow".into(),
        },
    )
    .unwrap();
    let runtime = orbit_core::composition::from_roots(&root, &root).unwrap();
    for step in ["implement", "review"] {
        insert(
            &runtime,
            &format!("start-{step}"),
            json!({"body_kind": "step_started", "step_id": step}),
        );
    }
    let seen_blob = invocation(&runtime, "inv-1", "implement", "first\n");
    let other_blob = invocation(&runtime, "inv-other", "review", "elsewhere\n");

    let mut seen = HashSet::new();
    let first = runtime
        .stored()
        .collect_new_run_cli_invocations(RUN, Some("implement"), &seen)
        .unwrap();
    assert_eq!(
        first
            .iter()
            .map(|record| (record.event_id.as_str(), record.stdout.as_str()))
            .collect::<Vec<_>>(),
        [("inv-1", "first\n")],
        "only the selected step's invocation is loaded, with its full capture"
    );
    seen.extend(first.into_iter().map(|record| record.event_id));

    assert!(
        runtime
            .stored()
            .collect_new_run_cli_invocations(RUN, Some("implement"), &seen)
            .unwrap()
            .is_empty(),
        "an emitted invocation is not loaded again"
    );

    let selected_blob = invocation(&runtime, "inv-2", "implement", "second\n");
    #[cfg(target_os = "linux")]
    let (events, watches) =
        watch_capture_reads(&runtime, &[&seen_blob, &other_blob, &selected_blob]);
    #[cfg(not(target_os = "linux"))]
    let _ = (seen_blob, other_blob, selected_blob);
    let next = runtime
        .stored()
        .collect_new_run_cli_invocations(RUN, Some("implement"), &seen)
        .unwrap();
    #[cfg(target_os = "linux")]
    assert_eq!(
        opened_captures(&events),
        vec![watches[2]],
        "only the selected capture is opened"
    );
    assert_eq!(
        next.iter()
            .map(|record| record.event_id.as_str())
            .collect::<Vec<_>>(),
        ["inv-2"]
    );

    let unfiltered = runtime
        .stored()
        .collect_new_run_cli_invocations(RUN, None, &seen)
        .unwrap();
    assert_eq!(
        unfiltered
            .iter()
            .map(|record| record.event_id.as_str())
            .collect::<Vec<_>>(),
        ["inv-other", "inv-2"],
        "without a step filter every unseen invocation is returned in event order"
    );
}
