use orbit_common::OrbitError;

use super::keys::REVIEW_MINUTES_KEY;

pub(crate) const MAX_REVIEW_MINUTES: u32 = 1_440;

pub(crate) fn review_minutes(raw: Option<u32>) -> Result<Option<u32>, OrbitError> {
    bounded(raw, REVIEW_MINUTES_KEY, 1, MAX_REVIEW_MINUTES)
}

fn bounded<T>(raw: Option<T>, key: &str, min: T, max: T) -> Result<Option<T>, OrbitError>
where
    T: PartialOrd + std::fmt::Display + Copy,
{
    match raw {
        Some(value) if value < min || value > max => Err(OrbitError::InvalidInput(format!(
            "{key} has invalid value {value}; expected {min}..={max}"
        ))),
        other => Ok(other),
    }
}
