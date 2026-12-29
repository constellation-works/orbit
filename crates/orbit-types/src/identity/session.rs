//! The recorded form of an agent session's ID.

use super::sha256_hex;

const DIGEST_PREFIX: &str = "session-digest-";

/// What stands in for the UUID `id` where it must not be recorded in clear, or
/// `None` when `id` is no UUID. Only a UUID carries enough chance to be
/// neither guessed nor shared.
pub fn session_id_digest(id: &str) -> Option<String> {
    let bytes = id.as_bytes();
    let is_uuid = bytes.len() == 36
        && bytes.iter().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => *byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        });
    is_uuid.then(|| {
        let digest = sha256_hex(format!("orbit-session:{}", id.to_ascii_lowercase()));
        format!("{DIGEST_PREFIX}{}", &digest[..32])
    })
}

/// Whether `id` has the form only [`session_id_digest`] may give an ID.
pub fn is_session_id_digest(id: &str) -> bool {
    id.trim().starts_with(DIGEST_PREFIX)
}

/// Whether redaction left nothing of `id` that names a session.
pub fn is_redacted_session(id: &str) -> bool {
    id.contains("[REDACTED")
}

/// Whether a recorded `id` names a session at all: it is neither blank nor
/// redacted.
pub fn is_named_session(id: &str) -> bool {
    !id.trim().is_empty() && !is_redacted_session(id)
}

/// Whether two recorded IDs name one session. One process can record an ID in
/// clear and another its digest, so compare with this and never the texts. A
/// blank or redacted ID names no session.
pub fn is_same_session(left: &str, right: &str) -> bool {
    let (left, right) = (left.trim(), right.trim());
    let form = |id: &str| session_id_digest(id).unwrap_or_else(|| id.to_owned());
    is_named_session(left) && is_named_session(right) && form(left) == form(right)
}

/// Whether two recorded write callers are one. A caller is a session ID, with
/// the client's name and a colon before it when the client gave one.
pub fn is_same_caller(left: &str, right: &str) -> bool {
    let split = |caller: &'_ str| {
        let (client, session) = caller.rsplit_once(':').unwrap_or(("", caller));
        (client.trim().to_owned(), session.to_owned())
    };
    let ((left_client, left), (right_client, right)) = (split(left), split(right));
    left_client == right_client && is_same_session(&left, &right)
}
