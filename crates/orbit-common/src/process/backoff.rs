//! Overflow-safe, capped exponential backoff calculations.

use std::time::Duration;

/// Double a numeric base `doublings` times, saturating and clamping to `max`.
pub fn exponential_backoff_u64(base: u64, doublings: u32, max: u64) -> u64 {
    if base == 0 {
        return 0;
    }
    1_u64
        .checked_shl(doublings)
        .map_or(u64::MAX, |factor| base.saturating_mul(factor))
        .min(max)
}

/// Double a duration, saturating at `max` on overflow or 32 or more doublings.
pub fn exponential_backoff_duration(base: Duration, doublings: u32, max: Duration) -> Duration {
    if base.is_zero() {
        return Duration::ZERO;
    }
    match 1_u32.checked_shl(doublings) {
        Some(factor) => base.saturating_mul(factor).min(max),
        None => max,
    }
}

/// Double a nonnegative chrono duration, saturating at `max` on overflow or
/// 32 or more doublings. The maximum is expected to be nonnegative too.
pub fn exponential_backoff_chrono(
    base: chrono::Duration,
    doublings: u32,
    max: chrono::Duration,
) -> chrono::Duration {
    if base.is_zero() {
        return chrono::Duration::zero();
    }
    if doublings >= 32 {
        return max;
    }
    let mut value = base;
    for _ in 0..doublings {
        value = value
            .checked_mul(2)
            .unwrap_or(chrono::Duration::MAX)
            .min(max);
    }
    value.min(max)
}
