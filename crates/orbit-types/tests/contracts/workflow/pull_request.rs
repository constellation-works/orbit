//! The owner-to-follower `[pr]` settings keep held task text private when one
//! side runs a build that still had `pr.publish_held_task_text`.

use orbit_types::workflow::{DeliveryConventions, PullRequestSettings};

#[test]
fn held_task_text_stays_withheld_across_rolling_upgrades() {
    let mut local = DeliveryConventions {
        withheld_text_tags: vec!["security".into(), "breaking-change".into()],
        ..DeliveryConventions::default()
    };
    let exported = PullRequestSettings::of(&local, None);
    assert!(!exported.publish_held_task_text);
    let wire = serde_json::to_value(&exported).expect("serialize settings");
    // Older followers require `publish_held_task_text` on the wire.
    assert_eq!(wire["publish_held_task_text"], serde_json::json!(false));

    // Future owners omitting the field still deserialize cleanly.
    let mut omitted = wire.clone();
    omitted
        .as_object_mut()
        .expect("object")
        .remove("publish_held_task_text");
    let parsed: PullRequestSettings =
        serde_json::from_value(omitted).expect("deserialize omitted field");
    assert!(!parsed.publish_held_task_text);

    // A legacy owner that sends `true` names no hold tag, so the follower
    // cannot tell which tasks are held and withholds the text of every one.
    let mut legacy = wire;
    legacy["publish_held_task_text"] = serde_json::json!(true);
    legacy["withheld_text_tags"] = serde_json::json!([]);
    let legacy: PullRequestSettings =
        serde_json::from_value(legacy).expect("deserialize legacy owner");
    let mut task_url = None;
    let unread = legacy.apply(&mut local, &mut task_url);
    assert!(unread.is_empty(), "{unread:?}");
    for tags in [vec!["owner-only-hold".to_string()], Vec::new()] {
        assert!(local.withholds_task_text(&tags), "{tags:?}");
    }

    // An owner that sends `false` decides by its own tags alone.
    parsed.apply(&mut local, &mut task_url);
    assert!(local.withholds_task_text(&["security".to_string()]));
    assert!(!local.withholds_task_text(&["owner-only-hold".to_string()]));
}
