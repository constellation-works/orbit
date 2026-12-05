use crate::app::inventory::ImageStatus;

#[test]
fn a_record_is_the_same_image_only_when_its_digest_equals_the_readers() {
    let own = "a".repeat(64);
    let other = "b".repeat(64);

    assert_eq!(ImageStatus::of(&own, Some(&own)), ImageStatus::Same);
    assert_eq!(ImageStatus::of(&other, Some(&own)), ImageStatus::Other);
}
