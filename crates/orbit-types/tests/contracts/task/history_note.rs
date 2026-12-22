use orbit_types::task::history_note_summary;
use serde_json::Value;
use serde_json::json;

const SHA: &str = "a5ca9ee70220135af6dfd892ec470b998c0e9385";

const RUN_NOTE_FIELDS: &str =
    r#""run_id":"jrun-20261210-0556-c3","machine_id":"hm_9ca6004473492f06""#;

const DIGEST: &str = "c20705094d3a2f1e8b7c6d5e4f3a2b1c0d9e8f7a6b5c4d3e2f1a0b9c8d7e6f50";

fn assert_human(note: &Value, expected: &str) {
    let summary = history_note_summary(&note.to_string());
    assert_eq!(summary, expected);
    assert!(summary.chars().count() <= 76);
    for banned in ["schema_version", "operation_id", "run_id", "task_id", SHA] {
        assert!(!summary.contains(banned), "{summary} contains {banned}");
    }
}

#[test]
fn host_operational_held_shows_disposition() {
    assert_human(
        &json!({
            "operation_id": "96f67fdeb9907a2889b41784b7473d706df0892d0000000000000000000000ab",
            "disposition": "host_operational",
            "schema_version": 1,
        }),
        "host_operational",
    );
}

#[test]
fn decision_requested_shows_summary_not_ids() {
    assert_human(
        &json!({
            "id": "dr-0aa753f1f8a891eb",
            "task_id": "ORB-28985",
            "summary": "Choose how to publish the repair",
            "schema_version": 1,
        }),
        "Choose how to publish the repair",
    );
}

#[test]
fn source_repair_observation_has_no_bookkeeping() {
    assert_human(
        &json!({
            "schema_version": 1,
            "run_id": "jrun-20261126-1048-t1",
            "outcome": "published",
            "head_sha": SHA,
        }),
        "published",
    );
}

#[test]
fn pr_auto_fix_admitted_drops_the_head_sha() {
    assert_human(
        &json!({"pr_number": 10985, "head_sha": SHA, "blocker": "failed_checks"}),
        "failed_checks",
    );
}

#[test]
fn finding_verified_shows_verdict() {
    assert_human(
        &json!({
            "schema_version": 1,
            "verdict": "confirmed",
            "verified_sha": SHA,
            "run_id": "jrun-1",
            "reasoning": "the defect exists",
        }),
        "confirmed",
    );
}

#[test]
fn digest_words_are_stripped_before_clipping() {
    let note = json!({
        "summary": format!("before sha256:abc middle {DIGEST} after"),
    });
    let summary = history_note_summary(&note.to_string());

    assert_eq!(summary, "before middle after");
}

#[test]
fn long_summaries_are_bounded_with_ellipsis() {
    let note = json!({"summary": "word ".repeat(30)});
    let summary = history_note_summary(&note.to_string());

    assert!(summary.ends_with('…'));
    assert_eq!(summary.chars().count(), 76);
}

#[test]
fn retry_fields_keep_their_labels() {
    let note = json!({"classification": "transient", "attempts": 3, "code": "ci"});
    assert_eq!(
        history_note_summary(&note.to_string()),
        "ci · classification=transient · attempts=3"
    );
}

#[test]
fn notes_without_human_fields_and_plain_text() {
    assert_eq!(
        history_note_summary(r#"{"schema_version":1,"run_id":"x"}"#),
        "structured note"
    );
    assert_eq!(history_note_summary("plain text"), "plain text");
}

fn assert_bookkeeping_free(summary: &str) {
    assert!(summary.chars().count() <= 76, "{summary}");
    for banned in [
        "{",
        "}",
        "task_spec_digest",
        "machine_id",
        "run_id",
        "hm_9ca",
        SHA,
        DIGEST,
    ] {
        assert!(!summary.contains(banned), "{summary} contains {banned}");
    }
}

#[test]
fn candidate_held_marker_note_has_no_raw_json() {
    let note = format!(
        r#"[candidate_held] {{{RUN_NOTE_FIELDS},"head_sha":"{SHA}","task_spec_digest":"{DIGEST}"}}"#
    );
    let summary = history_note_summary(&note);
    assert_eq!(summary, "candidate_held");
    assert_bookkeeping_free(&summary);
}

#[test]
fn provider_failure_hold_keeps_class_provider_and_trailing_text() {
    let note = format!(
        r#"[provider_failure_hold] {{"class":"limit","provider":"antigravity","excluded_crews":["a","b"],{RUN_NOTE_FIELDS}}} workflow run held: provider limit {DIGEST}"#
    );
    let summary = history_note_summary(&note);
    assert_eq!(
        summary,
        "provider_failure_hold · class=limit · provider=antigravity · workflow run h…"
    );
    assert_bookkeeping_free(&summary);
}

#[test]
fn baseline_red_marker_note_is_bounded() {
    let note = format!(
        r#"[baseline_red] {{"detail":"main is red","head_sha":"{SHA}"}} {}"#,
        "word ".repeat(40)
    );
    let summary = history_note_summary(&note);
    assert!(summary.starts_with("baseline_red · main is red · word word"));
    assert!(summary.ends_with('…'));
    assert_bookkeeping_free(&summary);
}

#[test]
fn json_array_notes_summarize_to_their_item_count() {
    let note = format!(r#"["handoff-{DIGEST}",true,"{{\"delivery\":\"{SHA}\"}}"]"#);
    let summary = history_note_summary(&note);
    assert_eq!(summary, "3 items");
    assert_bookkeeping_free(&summary);
    assert_eq!(history_note_summary(r#"["x"]"#), "1 item");
}

#[test]
fn bracketed_text_that_is_not_a_marker_note_stays_intact() {
    for note in [
        "[note] plain words",
        "[a b] {\"code\":\"x\"}",
        "[marker] {not json} trailing",
        "[marker] [1,2]",
        "[] {\"code\":\"x\"}",
    ] {
        assert_eq!(history_note_summary(note), note);
    }
}
