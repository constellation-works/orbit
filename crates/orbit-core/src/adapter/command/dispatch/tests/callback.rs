//! Tests for `callback.rs`: the decision-apply attribution a panic must not
//! leak onto the thread's next dispatch.

use orbit_types::task::DecisionApplyProvenance;
use std::panic::{AssertUnwindSafe, catch_unwind};

use crate::adapter::command::dispatch::callback::{
    current_decision_apply_attribution, with_decision_apply_attribution,
};

fn decision(request_id: &str) -> DecisionApplyProvenance {
    DecisionApplyProvenance {
        request_id: request_id.to_string(),
        answered_by: "a-human".to_string(),
        via: "test".to_string(),
    }
}

/// Invariant: a panic inside a decision apply restores the attribution the
/// thread held before it, so an unrelated dispatch on the same thread is not
/// recorded as a human decision (STD-03 §R4, the audit-row attribution).
///
/// Admitted as a unit test under criterion 3 (a safety invariant, here
/// privilege propagation, that the boundary cannot reach cheaply): no public
/// call can make a decision apply panic, so the unwind is injected through
/// the closure seam this function takes.
#[test]
fn a_panic_inside_decision_apply_restores_the_prior_attribution() {
    let outer = decision("outer-request");
    with_decision_apply_attribution(outer.clone(), || {
        let unwound = catch_unwind(AssertUnwindSafe(|| {
            with_decision_apply_attribution(decision("inner-request"), || {
                panic!("the apply call unwinds")
            })
        }));
        assert!(unwound.is_err(), "the inner apply must panic");
        assert_eq!(
            current_decision_apply_attribution(),
            Some(outer.clone()),
            "a panicking apply must restore the attribution it found"
        );
    });
    assert_eq!(
        current_decision_apply_attribution(),
        None,
        "an apply outside any dispatch must leave no attribution behind"
    );
}
