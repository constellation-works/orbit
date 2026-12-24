use orbit_common::governance::attention::cursor::attention_fingerprint;
use orbit_types::tool::{AttentionAwaits, AttentionItem, AttentionKind};
use orbit_types::workflow::DeliveryRefusal;
use serde_json::{Value, json};
use std::collections::BTreeSet;

use crate::app::attention::awaited_party::attention_awaits;

fn item(kind: &str, detail: Value) -> AttentionItem {
    serde_json::from_value(json!({
        "id": format!("att_{kind}"), "kind": kind, "severity": "low",
        "workspace": {"id": "ws", "name": "w"},
        "host": {"machine_id": "m", "name": "h"},
        "refs": {}, "since": null, "age_seconds": null, "expires_at": null,
        "reason": "r", "detail": detail,
        "next": {"summary": "s", "command": "c"}, "fingerprint": "",
    }))
    .unwrap()
}

/// Every kind has a value, and so does every detail that changes it. Naming
/// who an item waits for leaves its fingerprint alone, so a saved cursor does
/// not see it as new.
#[test]
fn each_kind_and_detail_waits_for_one_party() {
    use AttentionAwaits::{Agent as A, Held as H, Operator as O};
    let held =
        |code: DeliveryRefusal| json!({"waiting_on": "delivery_hold", "code": code.error_code()});
    let hold = |code: &str| json!({"hold": code});
    let check = |status: &str, sign_in: bool| {
        json!({
            "cause": "doctor", "sign_in_needed": sign_in,
            "checks": [{"status": status}],
        })
    };
    let none = || json!({});
    let rows = [
        ("decision_open", none(), O),
        ("act_open", none(), O),
        ("act_failed", none(), O),
        ("blocked", json!({"basis": "undecided"}), O),
        ("drain_breaker_open", none(), O),
        ("delivery_stale_base", none(), O),
        ("run_failed", none(), A),
        ("run_stuck", none(), A),
        ("parked_lock", none(), A),
        ("friction_untriaged", none(), A),
        ("provider_limit_wait", none(), A),
        ("final_recovery_wait", none(), A),
        ("routine_tripped", none(), A),
        ("held_ready", none(), H),
        ("drain_paused", none(), H),
        ("pilot_warning", json!({"held": true}), H),
        ("pilot_warning", json!({"held": false}), A),
        ("pilot_hold", hold("stable_tier_breaking"), O),
        ("pilot_hold", hold("operator_validation"), O),
        ("pilot_hold", hold("host_operational"), O),
        ("pilot_hold", hold("native_os"), O),
        ("pilot_hold", hold("pilot_duplicate"), A),
        ("pilot_hold", hold("pilot_already_landed"), A),
        ("pilot_hold", hold("pilot_assessment_stale"), A),
        ("pilot_hold", hold("pilot_footprint_unresolved"), A),
        ("pilot_hold", hold("a_hold_not_yet_known"), O),
        (
            "pilot_hold",
            json!({"hold": "pilot_duplicate", "decision_awaits_operator": true}),
            O,
        ),
        ("review_waiting", json!({"waiting_on": "approval"}), O),
        (
            "review_waiting",
            json!({"waiting_on": "completion_hold"}),
            O,
        ),
        ("review_waiting", json!({"waiting_on": "review_budget"}), O),
        (
            "review_waiting",
            json!({"waiting_on": "unmet_criteria_held"}),
            O,
        ),
        ("review_waiting", held(DeliveryRefusal::PullRequestDraft), O),
        ("review_waiting", held(DeliveryRefusal::StaleBranch), O),
        ("review_waiting", held(DeliveryRefusal::LandingConflict), A),
        (
            "review_waiting",
            held(DeliveryRefusal::BaseChecksPending),
            A,
        ),
        (
            "review_waiting",
            json!({"waiting_on": "delivery_hold", "code": null}),
            O,
        ),
        (
            "review_delivery_stalled",
            json!({"blocker": "landing_stopped", "base_green": true}),
            O,
        ),
        (
            "review_delivery_stalled",
            json!({"blocker": "landing_stopped", "base_green": false}),
            A,
        ),
        ("review_delivery_stalled", json!({"blocker": "conflict"}), A),
        (
            "review_delivery_stalled",
            json!({"blocker": "failed_checks"}),
            A,
        ),
        (
            "merge_settlement_refused",
            json!({"code": "unmet_criteria_held"}),
            O,
        ),
        (
            "merge_settlement_refused",
            json!({"code": "unverified_merged_head"}),
            O,
        ),
        (
            "merge_settlement_refused",
            json!({"code": "settlement_refused"}),
            A,
        ),
        ("merge_settlement_refused", none(), O),
        ("claim_stale", json!({"run_alive": true}), A),
        ("claim_stale", none(), O),
        ("ci_red", none(), A),
        (
            "ci_red",
            json!({"os_stranded_repair": {"task_id": "ORB-1"}}),
            O,
        ),
        ("host_unhealthy", check("warning", false), A),
        ("host_unhealthy", check("warning", true), O),
        ("host_unhealthy", check("error", false), O),
        ("host_unhealthy", json!({"cause": "unreachable"}), O),
        ("notice_open", json!({"notice_kind": "warn"}), O),
        ("notice_open", json!({"notice_kind": "incident"}), A),
        ("notice_open", json!({"notice_kind": "info"}), A),
        ("notice_open", json!({"notice_kind": "maintenance"}), H),
        ("resident_stalled", json!({"kind": "seat_unfilled"}), O),
        (
            "resident_stalled",
            json!({"cycle_routine_disabled": true}),
            O,
        ),
        (
            "resident_stalled",
            json!({"cycle_routine_disabled": false}),
            A,
        ),
    ];
    let covered = rows.iter().map(|row| row.0).collect::<BTreeSet<_>>();
    assert_eq!(covered, AttentionKind::NAMES.iter().copied().collect());
    for (kind, detail, expected) in rows {
        let mut item = item(kind, detail.clone());
        let unsaid = attention_fingerprint(&item, json!({}));
        item.awaits = attention_awaits(&item);
        assert_eq!(item.awaits, expected, "{kind} {detail}");
        assert_eq!(attention_fingerprint(&item, json!({})), unsaid);
    }
}
