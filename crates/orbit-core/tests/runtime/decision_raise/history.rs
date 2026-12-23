//! The bounded closed-request listing: state, gate and text filters, the
//! summary projection, paging and refusals of `decision.list`.

use orbit_common::{DecisionRefusalCode, OrbitError};
use orbit_core::app::task::{self, DecisionListProfile, DecisionListQuery};
use serde_json::{Value, json};

use super::{Fixture, options};

fn raise(fx: &Fixture, filer: &str, task: &str, question: &str, topic: &str) -> Value {
    fx.raise(
        filer,
        json!({"task_id": task, "question": question, "options": options(), "topic": topic}),
    )
    .unwrap()
}

fn list(fx: &Fixture, input: Value) -> Value {
    orbit_core::adapter::tool_execution::run_tool(&fx.runtime, "orbit.decision.list", input)
        .unwrap()
}

fn ids(listed: &Value) -> Vec<String> {
    listed["requests"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_str().unwrap().to_string())
        .collect()
}

fn closed_listing_is_bounded_filtered_and_summarised() {
    let fx = Fixture::new();
    let (price_task, cache_task, train_task) = (
        fx.task("Sign off the price", "dk"),
        fx.task("Pick the cache", "dk"),
        fx.task("Pick the train", "dk"),
    );
    let price = raise(
        &fx,
        "claude",
        &price_task,
        "Which price do we ship?",
        "pricing/sign-off",
    );
    let cache = raise(
        &fx,
        "codex",
        &cache_task,
        "Which cache backend?",
        "cache/backend",
    );
    let train = raise(
        &fx,
        "gemini",
        &train_task,
        "Which release train?",
        "release/train",
    );
    let id = |value: &Value| value["id"].as_str().unwrap().to_string();
    let (price_id, cache_id, train_id) = (id(&price), id(&cache), id(&train));
    assert_eq!(price["recommended"], "1", "{price}");
    let worker = fx
        .operator()
        .map_host(|host| host.with_fixture_confinement(true));
    let refusal = task::answer_decision_request_as_human(
        &worker,
        &price_id,
        "1",
        None,
        "human:operator".into(),
        None,
    )
    .expect_err("a confined caller must leave this question open");
    assert!(refusal.to_string().contains("unconfined operator"));
    let operator = fx.operator();
    task::answer_decision_request_as_human(
        &operator,
        &price_id,
        "1",
        Some("Kept per the vendor quote".into()),
        "human:operator".into(),
        None,
    )
    .unwrap();
    task::answer_decision_request_as_human(
        &operator,
        &cache_id,
        "2",
        None,
        "human:operator".into(),
        None,
    )
    .unwrap();

    // No new parameter: open only, oldest first, today's envelope.
    let open = list(&fx, json!({}));
    assert_eq!(ids(&open), [train_id.as_str()], "{open}");
    assert_eq!(open["count"], 1);
    assert!(
        open.get("total").is_none() && open.get("truncated").is_none(),
        "{open}"
    );

    // An explicit zero offset is a page even though it skips no matches.
    let first_open_page = list(&fx, json!({"offset": 0}));
    assert_eq!(
        ids(&first_open_page),
        [train_id.as_str()],
        "{first_open_page}"
    );
    assert_eq!(first_open_page["count"], 1, "{first_open_page}");
    assert_eq!(first_open_page["total"], 1, "{first_open_page}");
    assert_eq!(first_open_page["truncated"], false, "{first_open_page}");

    // Any closed state: newest first by answer time, else raise time, paged.
    let all = list(&fx, json!({"include_closed": true}));
    assert_eq!(
        ids(&all),
        [cache_id.as_str(), price_id.as_str(), train_id.as_str()],
        "{all}"
    );
    assert_eq!(
        (all["count"].clone(), all["total"].clone()),
        (json!(3), json!(3))
    );
    assert_eq!(all["truncated"], false);

    // The summary row: what was asked and answered, nothing else.
    let rows = list(&fx, json!({"state": "answered", "projection": "summary"}));
    assert_eq!(ids(&rows), [cache_id.as_str(), price_id.as_str()], "{rows}");
    let cache_row = &rows["requests"][0];
    let chosen = cache["answers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|answer| answer["id"] == "2")
        .unwrap();
    assert_eq!(
        cache_row["answer"],
        json!({"id": "2", "label": chosen["label"]})
    );
    assert_eq!(cache_row["off_recommendation"], true, "{cache_row}");
    assert_eq!(cache_row["has_note"], false);
    assert_eq!(cache_row["topic"], "cache/backend");
    assert_eq!(cache_row["answered_by"], "human:operator");
    for absent in ["answers", "binding", "resolution", "expires_at"] {
        assert!(cache_row.get(absent).is_none(), "{absent}: {cache_row}");
    }
    let price_row = &rows["requests"][1];
    assert_eq!(price_row["off_recommendation"], false, "{price_row}");
    assert_eq!(price_row["has_note"], true);
    assert!(price_row.get("note").is_none());

    // Paging reports every match and whether more remain.
    let first = list(&fx, json!({"state": ["answered"], "limit": 1}));
    assert_eq!(ids(&first), [cache_id.as_str()]);
    assert_eq!(
        (first["count"].clone(), first["total"].clone()),
        (json!(1), json!(2))
    );
    assert_eq!(first["truncated"], true);
    let second = list(&fx, json!({"state": ["answered"], "limit": 1, "offset": 1}));
    assert_eq!(ids(&second), [price_id.as_str()]);
    assert_eq!(second["truncated"], false);

    // Every term must appear, case-insensitively, in the searchable text.
    let noted = list(&fx, json!({"include_closed": true, "q": "VENDOR quote"}));
    assert_eq!(ids(&noted), [price_id.as_str()], "the note is searchable");
    let by_label = list(&fx, json!({"include_closed": true, "q": "release train"}));
    assert_eq!(ids(&by_label), [train_id.as_str()]);
    let by_task = list(
        &fx,
        json!({"include_closed": true, "q": cache_task.to_lowercase()}),
    );
    assert_eq!(ids(&by_task), [cache_id.as_str()]);
    let missing = list(&fx, json!({"include_closed": true, "q": "cache nowhere"}));
    assert_eq!(missing["total"], 0, "{missing}");

    // Repeatable gates and states.
    let gated = list(
        &fx,
        json!({"gate": ["block_triage", "agent_request"], "state": ["open", "answered"]}),
    );
    assert_eq!(gated["total"], 3, "{gated}");
    let none = list(&fx, json!({"gate": "block_triage", "include_closed": true}));
    assert_eq!(none["total"], 0, "{none}");

    // The dashboard envelope carries the same page.
    let dashboard = task::list_decision_requests_projected(
        &fx.runtime,
        &DecisionListQuery {
            states: vec!["answered".into()],
            limit: Some(1),
            ..Default::default()
        },
        DecisionListProfile::Dashboard,
    )
    .unwrap();
    assert_eq!(
        dashboard["items"][0]["id"],
        cache_id.as_str(),
        "{dashboard}"
    );
    assert_eq!(
        (dashboard["total"].clone(), dashboard["truncated"].clone()),
        (json!(2), json!(true))
    );

    for refused in [
        json!({"state": "closed"}),
        json!({"gate": ["agent_request", "nope"]}),
        json!({"projection": "brief"}),
        json!({"limit": 0}),
        json!({"limit": 201}),
        json!({"limit": -1}),
    ] {
        let error = orbit_core::adapter::tool_execution::run_tool(
            &fx.runtime,
            "orbit.decision.list",
            refused.clone(),
        )
        .unwrap_err();
        assert!(
            matches!(error, OrbitError::InvalidInput(_)),
            "{refused}: {error:?}"
        );
    }

    // The single-request read serves the show form and refuses unknown ids.
    let shown = task::decision_request_shown(&fx.runtime, &cache_id, None).unwrap();
    assert_eq!(shown["state"], "answered");
    assert_eq!(shown["resolution"]["answer_id"], "2", "{shown}");
    assert_eq!(
        shown,
        orbit_core::adapter::tool_execution::run_tool(
            &fx.runtime,
            "orbit.decision.show",
            json!({"id": cache_id})
        )
        .unwrap()
    );
    assert!(matches!(
        task::decision_request_shown(&fx.runtime, "dr-missing", None),
        Err(OrbitError::DecisionRefused {
            code: DecisionRefusalCode::RequestNotFound,
            ..
        })
    ));
}

crate::scenario_table!(
    mutable_scenarios,
    closed_listing_is_bounded_filtered_and_summarised
);
