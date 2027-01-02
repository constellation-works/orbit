//! Delivery attention from owner run state, task history and the current PR.

mod history;
mod query;
mod review_gate;
mod stalled_review;
mod value;

pub(in crate::app::run) use query::active_review_deliveries;
pub use query::{
    DeliveryHold, DeliveryHoldReadError, delivery_attention, delivery_attention_map,
    newest_delivery_run, newest_single_task_delivery_run,
};
pub(crate) use query::{ReviewDeliverySource, stalled_review_deliveries};
pub(crate) use query::{delivery_hold, latest_delivery_holds};
pub use review_gate::LANDING_REVIEW_SETTLE_STEP;
pub use review_gate::landing_review_gate_facts;
pub(crate) use stalled_review::StalledReviewDelivery;
#[cfg(test)]
pub(in crate::app::run) use value::delivery_attention_value;

#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use query::with_review_read_budget_for_test;
