use crate::executor::automation::vcs::delivery::failure::PipelineFailure;
use crate::executor::automation::vcs::delivery::failure::conflict::blocked_pr_body;

fn handoff_body(conflicting_paths: &[String], error_message: &str) -> String {
    blocked_pr_body(
        "ORB-1",
        PipelineFailure {
            run_id: "run-1",
            failed_step_id: "sync_base",
            error_code: "vcs_conflict",
            error_message,
        },
        "base-original",
        "base-target",
        conflicting_paths,
        false,
    )
}

fn conflicting_section(body: &str) -> &str {
    body.split_once("## Conflicting paths\n\n")
        .expect("blocked handoff body must name conflicting paths")
        .1
        .split_once("\n\n## Failure")
        .expect("conflicting paths must precede the failure section")
        .0
}

#[test]
fn ordinary_conflict_paths_render_as_before() {
    let body = handoff_body(
        &[
            "src/main.rs".to_string(),
            "crates/orbit-engine/src/lib.rs".to_string(),
        ],
        "conflict",
    );
    assert_eq!(
        conflicting_section(&body),
        "- `src/main.rs`\n- `crates/orbit-engine/src/lib.rs`",
        "ordinary conflict paths must render exactly as before"
    );
}

#[test]
fn crafted_conflict_path_stays_inside_one_list_item() {
    // Security invariant [ORB-38173]: paths stay inside their Markdown containers.
    let path = "notes```draft\r\nfinal.txt";
    let error = format!("conflicting paths: {path}");
    let body = handoff_body(&[path.to_string()], &error);
    assert_eq!(
        conflicting_section(&body),
        "- `notes\u{FFFD}\u{FFFD}\u{FFFD}draft\u{FFFD}\u{FFFD}final.txt`",
        "crafted conflict path must render as one escaped list item [ORB-38173]"
    );
    assert!(
        body.ends_with(&format!("## Failure\n\n````text\n{error}\n````")),
        "the diagnostic fence must be longer than any backtick run in the error [ORB-38173]"
    );
}
