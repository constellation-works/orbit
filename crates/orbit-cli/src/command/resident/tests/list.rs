use serde_json::json;

use crate::command::resident::list::list_rows;

// ORB-32537: Daniel approved this single renderer regression because no existing CLI
// fixture can force the interleaving between the mandate and seat-status scans.
/// The seat-status read ran after a keeper opening that the mandate scan had missed: the seat is
/// filled with its task ID, and no mandate row carries that task. The seat still shows once.
#[test]
fn filled_seat_without_a_mandate_row_renders_once_with_its_task() {
    let value = json!({
        "count": 0,
        "mandates": [],
        "seats": [{
            "seat": "ws_audit-qa",
            "status": "filled",
            "task_id": "AQ-1",
        }],
    });

    let rows = list_rows(&value);

    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0][0], "AQ-1");
    assert_eq!(rows[0][1], "ws_audit-qa");
    assert_eq!(rows[0][2], "filled");
}
