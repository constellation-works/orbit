//! `orbit agents rank` marks rows the board keeps below Band 1 and prints
//! why: a model scored on fewer measures than the best-covered set ranks
//! below Band 1 even when its score is higher.

use serde_json::{Value, json};

use crate::command::agents::rank::{model_label, rank_blocks};
use crate::output::common::payload::Block;

const BELOW_BAND_REASON: &str = concat!(
    "measured weight 35 of 55 points, without Review outcome: ",
    "the top band takes only models scored on the best-covered set"
);

fn board_with_partial_weights() -> Value {
    json!({
        "since": "2026-11-01T00:00:00Z",
        "until": "2026-12-01T00:00:00Z",
        "execution": "managed",
        "settle_lag": "14d",
        "computed_at": "2026-12-13T00:00:00Z",
        "season": {"season": 7},
        "qualified": true,
        "eligible_models": 2,
        "measures": [],
        "rows": [
            {
                "model": "model-full",
                "rank_label": "1",
                "eligible": true,
                "units": 40,
                "score": 125.68,
                "interval": {"p10": 118.23, "p90": 132.65},
                "cost": {"ratio": 1.1},
                "measures": {},
                "top_band_ineligible_reason": null
            },
            {
                "model": "model-partial",
                "rank_label": "2=",
                "eligible": true,
                "single_tier": "hard",
                "units": 35,
                "score": 143.61,
                "interval": {"p10": 132.91, "p90": 154.43},
                "cost": {"ratio": 0.9},
                "measures": {},
                "top_band_ineligible_reason": BELOW_BAND_REASON
            }
        ],
        "unattributed": {"tasks": 0}
    })
}

#[test]
fn model_label_marks_only_rows_kept_below_band_1() {
    let board = board_with_partial_weights();
    let rows = board["rows"].as_array().unwrap();
    assert_eq!(model_label(&rows[0]), "model-full");
    assert_eq!(model_label(&rows[1]), "model-partial (single tier: hard) †");
}

#[test]
fn rank_blocks_prints_the_top_band_reason() {
    let board = board_with_partial_weights();
    let blocks = rank_blocks(&board);
    assert_eq!(blocks.len(), 1);
    let Block::Table(table) = &blocks[0] else {
        panic!("rank_blocks must return one table block");
    };
    let notices = table.trailing_notices();
    assert!(
        notices.iter().any(|notice| notice.contains("model-partial")
            && notice.contains("measured weight 35 of 55 points")),
        "the trailing notices must print the row's reason: {notices:?}"
    );
    assert!(
        notices.iter().all(|notice| !notice.contains("model-full:")),
        "rows at full weight must not be listed: {notices:?}"
    );
}

#[test]
fn rank_blocks_stays_silent_without_a_top_band_reason() {
    let mut board = board_with_partial_weights();
    for row in board["rows"].as_array_mut().unwrap() {
        row["top_band_ineligible_reason"] = Value::Null;
    }
    assert_eq!(model_label(&board["rows"][0]), "model-full");
    assert_eq!(
        model_label(&board["rows"][1]),
        "model-partial (single tier: hard)"
    );
    let blocks = rank_blocks(&board);
    let Block::Table(table) = &blocks[0] else {
        panic!("rank_blocks must return one table block");
    };
    assert!(
        table
            .trailing_notices()
            .iter()
            .all(|notice| !notice.contains("below Band 1")),
        "no row is below Band 1, so no band notice is printed"
    );
}
