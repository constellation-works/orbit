//! A doctor remediation that is one Orbit call, pressed from the Doctor page:
//! the call on the row, the card read, the operator-only run, and the
//! refusals that run nothing.

use orbit_types::telemetry::AuditEventStatus;
use serde_json::{Value, json};
use std::fs;

use super::support::{Fixture, error_code, isolated, json_ok};

const WS: &str = "?workspace=ws_http_fixture";

const CARD: &str = "/api/doctor/remediations/review?workspace=ws_http_fixture";

const RUN: &str = "/api/doctor/remediations/review/run?workspace=ws_http_fixture";

fn review_row(server: &super::support::Server) -> Value {
    let report = json_ok(server.get(&format!("/api/doctor{WS}&refresh=true")));
    report["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["check"] == "review")
        .unwrap_or_else(|| panic!("no review row: {report}"))
        .clone()
}

fn timing(fixture: &Fixture) -> String {
    fs::read_to_string(fixture.work.join("config.toml")).unwrap()
}

#[test]
fn remediation_press_shows_the_card_and_runs_the_call_once_as_the_operator() {
    isolated(
        "doctor_remediation::remediation_press_shows_the_card_and_runs_the_call_once_as_the_operator",
        || {
            use orbit_registry::workspace_registry::{
                load_registry_from, registry_path_for, save_registry_to,
            };
            let fixture = Fixture::new();
            let registry_path = registry_path_for(&fixture.global);
            let mut registry = load_registry_from(&registry_path).unwrap();
            registry.workspaces[0].ship_mode = Some("local".into());
            save_registry_to(&registry, &registry_path).unwrap();
            // Before-PR review on a workspace that ships locally refuses every
            // delivery; its remediation is one config write.
            fs::write(
                fixture.work.join("config.toml"),
                "[review]\ntiming = \"before_pr\"\n",
            )
            .unwrap();
            let blank = std::ffi::OsStr::new("");
            let operator = fixture.server_with_envs(
                true,
                &[("ORBIT_AGENT_NAME", blank), ("ORBIT_AGENT_MODEL", blank)],
            );

            // The row carries the call beside the text that names it.
            let row = review_row(&operator);
            assert_eq!(row["status"], "error", "{row}");
            let call = &row["call"];
            assert_eq!(call["tool"], "orbit.config.set", "{row}");
            assert_eq!(call["command"], "orbit config set review.timing off");
            assert!(
                row["remediation"]
                    .as_str()
                    .unwrap()
                    .contains("`orbit config set review.timing off`"),
                "{row}"
            );
            let input = call["input"].clone();
            assert_eq!(input["key"], "review.timing");
            assert_eq!(input["value"], "\"off\"");
            assert_eq!(input["old_value"], "\"before_pr\"");
            assert_eq!(input["workspace"], "ws_http_fixture");

            // The card is the act card of that call, read now.
            let card = json_ok(operator.get(CARD));
            assert_eq!(card["check"], "review");
            assert_eq!(card["tool"], "orbit.config.set");
            assert_eq!(card["input"], input);
            assert_eq!(card["card"]["tool"], "orbit.config.set");
            assert_eq!(card["card"]["registry"]["writes"], true);
            assert_eq!(card["card"]["admission"]["allowed"], true, "{card}");
            let unknown = error_code(
                operator.get(&format!("/api/doctor/remediations/no-such-check{WS}")),
                409,
                "remediation_refused",
            );
            assert!(
                unknown["error"].as_str().unwrap().contains("no-such-check"),
                "{unknown}"
            );

            // Without the operator session the run is refused and audited.
            let agent = fixture.server(false);
            let denied = error_code(
                agent.send(
                    "POST",
                    RUN,
                    json!({"tool": "orbit.config.set", "input": input}),
                ),
                403,
                "authorization_denied",
            );
            assert_eq!(denied["operation"], "doctor.remediation_run");
            assert!(timing(&fixture).contains("before_pr"));
            let denials = orbit_core::app::audit::list_audit_events_with_kind(
                fixture.runtime.stored(),
                None,
                None,
                Some("doctor.remediation_run".into()),
                Some(AuditEventStatus::Denied),
                None,
                10,
            )
            .unwrap();
            assert_eq!(denials.len(), 1, "{denials:?}");

            // A call other than the row's, or none, runs nothing.
            let mut other = input.clone();
            other["value"] = json!("\"before_landing\"");
            let stale = error_code(
                operator.send(
                    "POST",
                    RUN,
                    json!({"tool": "orbit.config.set", "input": other}),
                ),
                409,
                "remediation_refused",
            );
            assert!(
                stale["error"].as_str().unwrap().contains("Nothing ran"),
                "{stale}"
            );
            error_code(
                operator.send(
                    "POST",
                    RUN,
                    json!({"tool": "orbit.task.update", "input": input}),
                ),
                409,
                "remediation_refused",
            );
            error_code(
                operator.send("POST", RUN, json!({"input": input})),
                409,
                "remediation_refused",
            );
            assert!(timing(&fixture).contains("before_pr"));

            // The card's call runs once, as the operator, and answers the tool.
            let ran = json_ok(operator.send(
                "POST",
                RUN,
                json!({"tool": "orbit.config.set", "input": input}),
            ));
            assert_eq!(ran["tool"], "orbit.config.set");
            assert_eq!(ran["input"], input);
            assert!(!ran["output"].is_null(), "{ran}");
            assert!(timing(&fixture).contains("off"), "{}", timing(&fixture));

            // The check passes now; a second press finds no call and runs nothing.
            let after = review_row(&operator);
            assert!(after["call"].is_null(), "{after}");
            let again = error_code(
                operator.send(
                    "POST",
                    RUN,
                    json!({"tool": "orbit.config.set", "input": input}),
                ),
                409,
                "remediation_refused",
            );
            assert!(again["error"].as_str().is_some_and(|m| !m.is_empty()));
        },
    );
}
