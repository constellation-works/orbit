//! Which grant records a task's history may trust for its current scope, and
//! the record a scope write must leave behind.

use chrono::{DateTime, Utc};
use orbit_types::task::{
    CONTEXT_CREATION_AUTHORIZED_EVENT, ContextCreationGrant, ContextCreationState,
    MAX_CONTEXT_CREATION_SELECTORS, TASK_ARTIFACT_SCHEMA_VERSION, TaskDecision, TaskEventRowV2,
    TaskHistoryEntry,
};
use serde_json::{Value, json};

const TASK: &str = "ORB-00001";

fn revision() -> DateTime<Utc> {
    DateTime::from_timestamp(0, 0).unwrap()
}

fn scope(selectors: &[&str]) -> Vec<String> {
    selectors
        .iter()
        .map(|selector| selector.to_string())
        .collect()
}

fn entry(decision: Option<TaskDecision>, note: Option<String>) -> TaskHistoryEntry {
    TaskHistoryEntry::new(revision(), "operator", CONTEXT_CREATION_AUTHORIZED_EVENT)
        .with_decision(decision)
        .with_note(note)
}

fn typed_entry(grant: &ContextCreationGrant) -> TaskHistoryEntry {
    entry(
        Some(TaskDecision::ContextCreationAuthorized(grant.clone())),
        Some(grant.to_note()),
    )
}

fn resolve_entries(
    context_files: &[String],
    updated_at: DateTime<Utc>,
    sealed_at: Option<DateTime<Utc>>,
    entries: &[TaskHistoryEntry],
) -> ContextCreationState {
    ContextCreationState::resolve(TASK, context_files, updated_at, sealed_at, entries.iter())
}

fn resolve(context_files: &[String], notes: &[String]) -> ContextCreationState {
    resolve_at(context_files, revision(), Some(revision()), notes)
}

fn resolve_at(
    context_files: &[String],
    updated_at: DateTime<Utc>,
    sealed_at: Option<DateTime<Utc>>,
    notes: &[String],
) -> ContextCreationState {
    let entries = notes
        .iter()
        .map(|note| entry(None, Some(note.clone())))
        .collect::<Vec<_>>();
    resolve_entries(context_files, updated_at, sealed_at, &entries)
}

#[test]
fn only_the_latest_grant_bound_to_this_task_and_scope_is_current() {
    let files = scope(&["file:a.rs", "file:b.rs"]);
    let mut grant = ContextCreationGrant::new(TASK, scope(&["file:b.rs"]), &files, revision());
    grant.generation = Some("EV-0002".to_string());
    let reordered = scope(&["file:b.rs", "file:a.rs"]);

    // Typed decision serializes under `kind = "context_creation_authorized"` and
    // resolves identically to a legacy note-only entry, preserving identity().
    let typed = typed_entry(&grant);
    let stored = serde_json::to_value(&typed).unwrap();
    assert_eq!(
        stored["decision"]["kind"],
        json!("context_creation_authorized")
    );
    assert_eq!(stored["note"], Value::String(grant.to_note()));
    let restored: TaskHistoryEntry = serde_json::from_value(stored).unwrap();
    assert_eq!(restored, typed);

    let typed_without_note = entry(
        Some(TaskDecision::ContextCreationAuthorized(grant.clone())),
        None,
    );
    assert_eq!(
        resolve_entries(&reordered, revision(), Some(revision()), &[restored]),
        ContextCreationState::Current(grant.clone()),
        "the scope binding ignores order"
    );
    let resolved_without_note = resolve_entries(
        &reordered,
        revision(),
        Some(revision()),
        &[typed_without_note],
    );
    assert_eq!(
        resolved_without_note,
        ContextCreationState::Current(grant.clone())
    );
    assert_eq!(resolved_without_note.selectors(), ["file:b.rs"]);
    assert_eq!(
        resolved_without_note.identity().as_deref(),
        Some(grant.identity().as_str())
    );

    // Pre-change note-only entry (`decision: None`) resolves the same grant and identity.
    let legacy_resolved = resolve(&reordered, &[grant.to_note()]);
    assert_eq!(
        legacy_resolved,
        ContextCreationState::Current(grant.clone())
    );
    assert_eq!(
        legacy_resolved.identity().as_deref(),
        Some(grant.identity().as_str())
    );

    // Bundle event rows (`TaskEventRowV2`) resolve through the same boundary.
    let row = TaskEventRowV2 {
        actor: None,
        schema_version: TASK_ARTIFACT_SCHEMA_VERSION,
        event_id: "EV-0002".to_string(),
        at: revision(),
        by: "operator".to_string(),
        event_type: CONTEXT_CREATION_AUTHORIZED_EVENT.to_string(),
        note: None,
        from_status: None,
        to_status: None,
        operation_id: None,
        decision: Some(TaskDecision::ContextCreationAuthorized(grant.clone())),
        surface: None,
        caller: None,
    };
    assert_eq!(
        ContextCreationState::resolve(
            TASK,
            &reordered,
            revision(),
            Some(revision()),
            std::slice::from_ref(&row).iter(),
        ),
        ContextCreationState::Current(grant.clone())
    );

    let revoked = ContextCreationGrant::new(TASK, Vec::new(), &files, revision());
    assert_eq!(
        resolve(&files, &[grant.to_note(), revoked.to_note()]).selectors(),
        [] as [String; 0]
    );
    assert_eq!(
        resolve_entries(
            &files,
            revision(),
            Some(revision()),
            &[typed_entry(&grant), typed_entry(&revoked)]
        )
        .selectors(),
        [] as [String; 0]
    );

    let mut unsorted =
        ContextCreationGrant::new(TASK, scope(&["file:a.rs", "file:b.rs"]), &files, revision());
    unsorted.selectors.reverse();
    let mut over_cap = grant.clone();
    over_cap.selectors = (0..=MAX_CONTEXT_CREATION_SELECTORS)
        .map(|index| format!("file:{index:03}.rs"))
        .collect();
    let mut outside_scope = grant.clone();
    outside_scope.selectors = scope(&["file:c.rs"]);
    let mut future_version = grant.clone();
    future_version.version += 1;
    let other_task =
        ContextCreationGrant::new("ORB-00002", scope(&["file:b.rs"]), &files, revision());
    let other_scope = ContextCreationGrant::new(
        TASK,
        scope(&["file:b.rs"]),
        &scope(&["file:b.rs"]),
        revision(),
    );
    let void_entries = [
        ("copied from another task (typed)", typed_entry(&other_task)),
        ("bound to another scope (typed)", typed_entry(&other_scope)),
        ("unsorted (typed)", typed_entry(&unsorted)),
        ("over the cap (typed)", typed_entry(&over_cap)),
        ("outside the scope (typed)", typed_entry(&outside_scope)),
        ("another version (typed)", typed_entry(&future_version)),
        (
            "wrong decision variant with valid note",
            entry(
                Some(TaskDecision::DrainApprovalHeld {
                    classification: "other".to_string(),
                }),
                Some(grant.to_note()),
            ),
        ),
        (
            "legacy malformed note",
            entry(None, Some("authorize file:b.rs".to_string())),
        ),
        (
            "legacy unknown field",
            entry(
                None,
                Some(grant.to_note().replacen('{', "{\"blanket\":true,", 1)),
            ),
        ),
        ("legacy missing note", entry(None, None)),
    ];
    for (case, invalid_entry) in void_entries {
        assert_eq!(
            resolve_entries(
                &files,
                revision(),
                Some(revision()),
                &[typed_entry(&grant), invalid_entry]
            ),
            ContextCreationState::Void,
            "{case}: a later untrusted record must void the grant, not fall back to an older one"
        );
    }
}

#[test]
fn a_scope_write_retains_kept_grants_adds_new_ones_and_rebinds() {
    let files = scope(&["file:a.rs", "file:b.rs"]);
    let mut grant = ContextCreationGrant::new(TASK, scope(&["file:b.rs"]), &files, revision());
    grant.generation = Some("EV-0002".to_string());
    let current = ContextCreationState::Current(grant);

    assert_eq!(
        current.next_grant(TASK, &files, &[], revision()).unwrap(),
        None,
        "an unchanged record is not rewritten"
    );

    let widened = scope(&["file:a.rs", "file:b.rs", "file:c.rs"]);
    let next = current
        .next_grant(TASK, &widened, &scope(&["file:c.rs"]), revision())
        .unwrap()
        .unwrap();
    assert_eq!(
        next,
        ContextCreationGrant::new(
            TASK,
            scope(&["file:b.rs", "file:c.rs"]),
            &widened,
            revision(),
        )
    );

    let narrowed = scope(&["file:a.rs"]);
    let revoked = current
        .next_grant(TASK, &narrowed, &[], revision())
        .unwrap()
        .unwrap();
    assert!(
        revoked.selectors.is_empty(),
        "a dropped selector's grant is revoked explicitly"
    );

    assert_eq!(
        ContextCreationState::Absent
            .next_grant(TASK, &files, &[], revision())
            .unwrap(),
        None
    );
    let void = ContextCreationState::Void
        .next_grant(TASK, &files, &[], revision())
        .unwrap()
        .unwrap();
    assert!(
        void.selectors.is_empty(),
        "a void grant is replaced, never carried"
    );

    assert!(
        current
            .next_grant(TASK, &files, &scope(&["file:c.rs"]), revision())
            .is_err(),
        "authorized outside the written scope"
    );
    let many = (0..=MAX_CONTEXT_CREATION_SELECTORS)
        .map(|index| format!("file:{index:03}.rs"))
        .collect::<Vec<_>>();
    assert!(
        ContextCreationState::Absent
            .next_grant(TASK, &many, &many, revision())
            .is_err(),
        "over the cap"
    );
}

#[test]
fn refreshing_the_revision_seal_keeps_semantic_identity_and_generation() {
    let files = scope(&["file:a.rs", "file:b.rs"]);
    let mut initial = ContextCreationGrant::new(TASK, scope(&["file:b.rs"]), &files, revision());
    initial.generation = Some("EV-0002".to_string());
    let state = ContextCreationState::Current(initial.clone());
    let refreshed_at = revision() + chrono::Duration::seconds(1);

    // An unchanged grant emits no new history row when only `updated_at` advances.
    assert_eq!(
        state.next_grant(TASK, &files, &[], refreshed_at).unwrap(),
        None
    );

    // Carrying the envelope seal forward keeps the existing grant current with
    // the exact same selectors, generation and identity.
    let note = initial.to_note();
    assert_eq!(
        resolve_at(
            &files,
            refreshed_at,
            Some(refreshed_at),
            std::slice::from_ref(&note)
        ),
        ContextCreationState::Current(initial.clone())
    );

    // A stale or missing seal fails closed once `updated_at` advances, for both
    // legacy note-only and typed entries.
    let typed = typed_entry(&initial);
    assert_eq!(
        resolve_at(
            &files,
            refreshed_at,
            Some(revision()),
            std::slice::from_ref(&note)
        ),
        ContextCreationState::Void
    );
    assert_eq!(
        resolve_entries(
            &files,
            refreshed_at,
            Some(revision()),
            std::slice::from_ref(&typed)
        ),
        ContextCreationState::Void
    );
    assert_eq!(
        resolve_at(&files, refreshed_at, None, std::slice::from_ref(&note)),
        ContextCreationState::Void
    );
    assert_eq!(
        resolve_entries(&files, refreshed_at, None, std::slice::from_ref(&typed)),
        ContextCreationState::Void
    );
    assert_eq!(
        resolve_entries(
            &files,
            refreshed_at,
            Some(refreshed_at),
            std::slice::from_ref(&typed)
        ),
        ContextCreationState::Current(initial.clone())
    );

    // Legacy bundles with no envelope seal resolve via `grant.updated_at`.
    assert_eq!(
        resolve_at(&files, revision(), None, std::slice::from_ref(&note)),
        ContextCreationState::Current(initial.clone())
    );

    // A grant missing its recorded `updated_at` stays void even if sealed.
    let mut without_updated_at = initial.clone();
    without_updated_at.updated_at = None;
    assert_eq!(
        resolve_at(
            &files,
            refreshed_at,
            Some(refreshed_at),
            &[without_updated_at.to_note()],
        ),
        ContextCreationState::Void
    );

    let mut next_generation = initial.clone();
    next_generation.generation = Some("EV-0003".to_string());
    assert_ne!(next_generation.identity(), initial.identity());
}
