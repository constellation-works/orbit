use orbit_common::OrbitError;

pub(super) fn refused(id: &str, reason: &str) -> OrbitError {
    OrbitError::InvalidInput(format!(
        "task '{id}' does not settle from a merged delivery pull request: {reason}"
    ))
}

pub(super) fn refused_error(id: &str, error: OrbitError) -> OrbitError {
    refused(id, &reason(error))
}

pub(super) fn reason(error: OrbitError) -> String {
    match error {
        OrbitError::InvalidInput(message)
        | OrbitError::ClaimRefused { message, .. }
        | OrbitError::InvalidInputDiagnostic { message, .. } => message,
        OrbitError::ForceOverridable(refusal) => refusal.message,
        error => error.to_string(),
    }
}
