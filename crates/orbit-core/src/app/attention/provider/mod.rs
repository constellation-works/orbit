//! Bounded single-flight GitHub provider reads and cached `ci_red` attention derivation.

mod read;
mod source;

pub(super) use source::read_ci_attention;

#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use read::ci_in_flight_waiter_count_for_test;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use source::expire_ci_cache_for_test;
