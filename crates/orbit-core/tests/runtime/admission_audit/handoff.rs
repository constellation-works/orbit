//! Every owner claim refusal kind reaches the console as its fixed refusal
//! code, decided from the error's variant rather than its wording.

use orbit_common::{ClaimRefusalKind, OrbitError};
use orbit_core::app::review::HandoffConsoleRefusal;

/// Each refusal kind and the console code its operator response depends on.
/// The match in the test fails to compile when a kind is added without a row
/// here.
const REFUSALS: [(ClaimRefusalKind, Option<&str>); 11] = [
    (ClaimRefusalKind::StaleClaim, Some("stale_claim")),
    (ClaimRefusalKind::NotCurrent, Some("handoff_not_current")),
    (
        ClaimRefusalKind::HandoffCandidateMismatch,
        Some("stale_claim"),
    ),
    (
        ClaimRefusalKind::HandoffIdentityMismatch,
        Some("stale_claim"),
    ),
    (
        ClaimRefusalKind::ValidationRequirementsChanged,
        Some("stale_claim"),
    ),
    (
        ClaimRefusalKind::LandingAuthorityRevoked,
        Some("stale_claim"),
    ),
    (ClaimRefusalKind::HandoffAlreadyLanded, Some("stale_claim")),
    (
        ClaimRefusalKind::UnresolvedMergeIntent,
        Some("uncertain_merge_intent"),
    ),
    (
        ClaimRefusalKind::MergeIntentReplayUnreconciled,
        Some("uncertain_merge_intent"),
    ),
    // Refuses an ordinary work start, which no console action performs.
    (ClaimRefusalKind::FootprintOverlap, None),
    // Refuses an unscoped task write, which no console action performs.
    (ClaimRefusalKind::ActiveClaim, None),
];

#[test]
fn refusal_kinds_map_to_console_codes_regardless_of_wording() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "refusal_kinds_map_to_console_codes_regardless_of_wording",
    ) {
        return;
    }

    let mut tabled = Vec::new();
    for (kind, code) in REFUSALS {
        match kind {
            ClaimRefusalKind::StaleClaim
            | ClaimRefusalKind::NotCurrent
            | ClaimRefusalKind::HandoffCandidateMismatch
            | ClaimRefusalKind::HandoffIdentityMismatch
            | ClaimRefusalKind::ValidationRequirementsChanged
            | ClaimRefusalKind::LandingAuthorityRevoked
            | ClaimRefusalKind::HandoffAlreadyLanded
            | ClaimRefusalKind::UnresolvedMergeIntent
            | ClaimRefusalKind::MergeIntentReplayUnreconciled
            | ClaimRefusalKind::FootprintOverlap
            | ClaimRefusalKind::ActiveClaim => {}
        }
        assert!(!tabled.contains(&kind), "{kind:?} is tabled once");
        tabled.push(kind);
        for message in [kind.message().to_string(), "reworded refusal".to_string()] {
            let error = OrbitError::ClaimRefused { kind, message };
            let classified = error
                .claim_refusal()
                .unwrap_or_else(|| panic!("{kind:?} must classify as a claim refusal"));
            let refusal = HandoffConsoleRefusal::for_claim_refusal(classified);
            assert_eq!(refusal.map(HandoffConsoleRefusal::code), code, "{kind:?}");
        }
    }
}
