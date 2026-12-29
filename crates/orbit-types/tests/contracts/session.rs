use orbit_types::identity::{is_same_caller, is_same_session, session_id_digest};

const SESSION: &str = "0a7a2f0e-3c56-4a0e-9d43-6f1f6f0b7c11";

#[test]
fn a_session_is_recognised_in_clear_and_as_its_digest() {
    let digest = session_id_digest(SESSION).unwrap();
    assert!(!digest.contains(&SESSION[..8]));
    let other = "5d2f9c84-70be-4f0a-8a55-1be2c9d6e022";
    for (left, right, same) in [
        (SESSION, SESSION, true),
        (SESSION, &digest, true),
        (&digest, &SESSION.to_uppercase(), true),
        (&digest, &digest, true),
        ("mcp-session-1", "mcp-session-1", true),
        (SESSION, other, false),
        (&digest, other, false),
        ("mcp-session-1", "mcp-session-2", false),
        ("[REDACTED_ENV]", "[REDACTED_ENV]", false),
        ("", "", false),
        ("  ", "  ", false),
        (&format!(" {SESSION} "), &digest, true),
    ] {
        assert_eq!(is_same_session(left, right), same, "{left} / {right}");
    }
}

#[test]
fn a_caller_is_recognised_with_either_form_of_its_session() {
    let digest = session_id_digest(SESSION).unwrap();
    for (left, right, same) in [
        (format!("codex:{SESSION}"), format!("codex:{digest}"), true),
        (SESSION.to_owned(), digest.clone(), true),
        ("dashboard-1".to_owned(), "dashboard-1".to_owned(), true),
        (
            format!("codex:{SESSION}"),
            format!("claude:{digest}"),
            false,
        ),
        (format!("codex:{SESSION}"), digest, false),
        (
            "codex:[REDACTED_ENV]".to_owned(),
            "codex:[REDACTED_ENV]".to_owned(),
            false,
        ),
    ] {
        assert_eq!(is_same_caller(&left, &right), same, "{left} / {right}");
    }
}

#[test]
fn only_a_uuid_has_a_digest() {
    for id in ["", "token-17", &SESSION[1..], &SESSION.replace('-', "0")] {
        assert_eq!(session_id_digest(id), None, "{id}");
    }
}
