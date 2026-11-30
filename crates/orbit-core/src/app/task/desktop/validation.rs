use orbit_common::OrbitError;

pub(super) fn invalid(message: &str) -> OrbitError {
    OrbitError::InvalidInput(message.into())
}

pub(crate) fn bounded_text(value: &str, required: bool) -> Result<(), OrbitError> {
    if value.len() > 32_768 || (required && value.trim().is_empty()) {
        return Err(invalid(
            "task text must be non-empty when required and at most 32768 bytes",
        ));
    }
    Ok(())
}

pub(crate) fn criteria(values: &[String]) -> Result<(), OrbitError> {
    if values.is_empty() || values.len() > 100 {
        return Err(invalid("tasks require 1 to 100 acceptance criteria"));
    }
    for value in values {
        bounded_text(value, true)?;
    }
    Ok(())
}
