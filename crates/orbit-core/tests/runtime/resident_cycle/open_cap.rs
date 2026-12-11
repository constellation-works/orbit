//! ORB-35421: a resident's standing warn and the incident it escalated into
//! name one ask, so they hold one slot against `max_open_per_resident`
//! between them. The cap still counts distinct asks.

use super::*;

/// Posts one blocker notice of `kind` under `key`, linked to the watched task.
fn post_blocker(
    fx: &Fixture,
    kind: &str,
    key: String,
    watched: &str,
    index: usize,
) -> Result<Value, String> {
    fx.agent_call(
        "orbit.notice.post",
        json!({
            "kind": kind,
            "title": format!("Blocker {index}"),
            "dedupe_key": key,
            "linked_task": watched,
        }),
    )
}

/// Posts a blocker notice using the default key derived from its linked task.
fn post_default_blocker(
    fx: &Fixture,
    kind: &str,
    title: &str,
    watched: &str,
) -> Result<Value, String> {
    fx.agent_call(
        "orbit.notice.post",
        json!({
            "kind": kind,
            "title": title,
            "linked_task": watched,
        }),
    )
}

fn assert_resident_cap_refusal(refused: Result<Value, String>, what: &str) {
    let error = refused.expect_err(what);
    assert!(
        error.starts_with("notice_limit_exceeded") && error.contains("max_open_per_resident"),
        "expected max_open_per_resident refusal for {what}, got: {error}"
    );
}

#[test]
fn overlapping_default_incident_and_warn_keys_consume_separate_slots() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::open_cap::overlapping_default_incident_and_warn_keys_consume_separate_slots",
    ) {
        return;
    }
    let fx = fixture();
    let (watched, mandate) = fx.watched_mandate("Resident overlapping default notice keys");
    fx.grant(&mandate, &["dispatch"]);
    let run = fx.cycle_run(&mandate, "resident-notice-overlapping-default-keys");
    let now = Utc::now();
    let brief = fx.begin_cycle(&run, now);
    assert_eq!(brief["cycle_count"], 1, "{brief}");

    let prefix = orbit_types::record::resident_notice_key_prefix(&mandate);
    let (incident, warning, fillers, over_cap) =
        orbit_core::test_support::with_notice_post_time(now, || {
            fx.as_cycle_agent(&run, || {
                let incident =
                    post_default_blocker(&fx, "incident", "Ordinary linked incident", &watched)
                        .unwrap();
                let warning =
                    post_default_blocker(&fx, "warn", "Standalone linked warning", &watched)
                        .unwrap();
                let fillers = (0..8)
                    .map(|index| {
                        post_blocker(
                            &fx,
                            "warn",
                            format!("{prefix}warn:filler-{index}"),
                            &watched,
                            index,
                        )
                        .unwrap()
                    })
                    .collect::<Vec<_>>();
                let over_cap =
                    post_blocker(&fx, "warn", format!("{prefix}warn:filler-8"), &watched, 8);
                (incident, warning, fillers, over_cap)
            })
        });

    assert_eq!(incident["outcome"], "created", "{incident}");
    assert_eq!(warning["outcome"], "created", "{warning}");
    let incident_key = incident["notice"]["dedupe_key"]
        .as_str()
        .expect("default incident key is returned");
    let warning_key = warning["notice"]["dedupe_key"]
        .as_str()
        .expect("default warning key is returned");
    assert_eq!(
        incident_key,
        format!("task:{}", watched.to_ascii_lowercase())
    );
    assert_eq!(warning_key, format!("{prefix}{incident_key}"));
    for post in fillers {
        assert_eq!(post["outcome"], "created", "{post}");
    }
    assert_resident_cap_refusal(over_cap, "an eleventh distinct resident ask");

    fx.checkpoint(&brief, &run);
    fx.finish_cycle(&run);
}

#[test]
fn six_standing_warns_with_their_four_escalations_hold_six_slots() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::open_cap::six_standing_warns_with_their_four_escalations_hold_six_slots",
    ) {
        return;
    }
    let fx = fixture();
    let (watched, mandate) = fx.watched_mandate("Resident paired escalation slots");
    fx.grant(&mandate, &["dispatch"]);
    let run = fx.cycle_run(&mandate, "resident-notice-paired-slots");
    let now = Utc::now();
    let brief = fx.begin_cycle(&run, now);
    assert_eq!(brief["cycle_count"], 1, "{brief}");

    let prefix = orbit_types::record::resident_notice_key_prefix(&mandate);
    let (warns, escalations, more_warns, over_cap_warn, new_ask_escalation) =
        orbit_core::test_support::with_notice_post_time(now, || {
            fx.as_cycle_agent(&run, || {
                let warns = (0..6)
                    .map(|index| {
                        post_blocker(
                            &fx,
                            "warn",
                            format!("{prefix}warn:blocker-{index}"),
                            &watched,
                            index,
                        )
                        .unwrap()
                    })
                    .collect::<Vec<_>>();
                // Four of the six warns escalate, each into an incident under its own ask.
                let escalations = (0..4)
                    .map(|index| {
                        post_blocker(
                            &fx,
                            "incident",
                            format!("{prefix}escalated:blocker-{index}"),
                            &watched,
                            index,
                        )
                        .unwrap()
                    })
                    .collect::<Vec<_>>();
                // Six asks hold six slots, so four more distinct warns fit under the cap of ten.
                let more_warns = (6..10)
                    .map(|index| {
                        post_blocker(
                            &fx,
                            "warn",
                            format!("{prefix}warn:blocker-{index}"),
                            &watched,
                            index,
                        )
                        .unwrap()
                    })
                    .collect::<Vec<_>>();
                let over_cap_warn = post_blocker(
                    &fx,
                    "warn",
                    format!("{prefix}warn:blocker-10"),
                    &watched,
                    10,
                );
                let new_ask_escalation = post_blocker(
                    &fx,
                    "incident",
                    format!("{prefix}escalated:blocker-10"),
                    &watched,
                    10,
                );
                (
                    warns,
                    escalations,
                    more_warns,
                    over_cap_warn,
                    new_ask_escalation,
                )
            })
        });

    for post in warns
        .iter()
        .chain(escalations.iter())
        .chain(more_warns.iter())
    {
        assert_eq!(post["outcome"], "created", "{post}");
    }
    assert_resident_cap_refusal(over_cap_warn, "an eleventh distinct warn");
    assert_resident_cap_refusal(new_ask_escalation, "an escalation of an eleventh ask");

    for post in warns
        .iter()
        .chain(escalations.iter())
        .chain(more_warns.iter())
    {
        let id = post["notice"]["id"].as_str().unwrap();
        let shown = call(
            &fx.runtime,
            "orbit.notice.show",
            json!({"id": id}),
            McpCapability::Operator,
        )
        .unwrap();
        assert_eq!(shown["notice"]["status"], "open", "{shown}");
    }

    fx.checkpoint(&brief, &run);
    fx.finish_cycle(&run);
}

#[test]
fn an_escalation_of_a_held_ask_is_not_refused_at_the_cap() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::open_cap::an_escalation_of_a_held_ask_is_not_refused_at_the_cap",
    ) {
        return;
    }
    let fx = fixture();
    let (watched, mandate) = fx.watched_mandate("Resident escalation at cap");
    fx.grant(&mandate, &["dispatch"]);
    let run = fx.cycle_run(&mandate, "resident-notice-escalation-at-cap");
    let now = Utc::now();
    let brief = fx.begin_cycle(&run, now);
    assert_eq!(brief["cycle_count"], 1, "{brief}");

    let prefix = orbit_types::record::resident_notice_key_prefix(&mandate);
    let (warns, held_escalation, over_cap_warn, new_ask_escalation) =
        orbit_core::test_support::with_notice_post_time(now, || {
            fx.as_cycle_agent(&run, || {
                let warns = (0..10)
                    .map(|index| {
                        post_blocker(
                            &fx,
                            "warn",
                            format!("{prefix}warn:blocker-{index}"),
                            &watched,
                            index,
                        )
                        .unwrap()
                    })
                    .collect::<Vec<_>>();
                // The resident is at the cap of ten asks; escalating a held ask adds no slot.
                let held_escalation = post_blocker(
                    &fx,
                    "incident",
                    format!("{prefix}escalated:blocker-3"),
                    &watched,
                    3,
                );
                let over_cap_warn = post_blocker(
                    &fx,
                    "warn",
                    format!("{prefix}warn:blocker-10"),
                    &watched,
                    10,
                );
                let new_ask_escalation = post_blocker(
                    &fx,
                    "incident",
                    format!("{prefix}escalated:blocker-10"),
                    &watched,
                    10,
                );
                (warns, held_escalation, over_cap_warn, new_ask_escalation)
            })
        });

    for post in &warns {
        assert_eq!(post["outcome"], "created", "{post}");
    }
    let held_escalation = held_escalation.expect("escalating a held ask must not be refused");
    assert_eq!(held_escalation["outcome"], "created", "{held_escalation}");
    assert_eq!(held_escalation["notice"]["kind"], "incident");
    assert_resident_cap_refusal(over_cap_warn, "an eleventh distinct warn");
    assert_resident_cap_refusal(new_ask_escalation, "an escalation of an eleventh ask");

    fx.checkpoint(&brief, &run);
    fx.finish_cycle(&run);
}
