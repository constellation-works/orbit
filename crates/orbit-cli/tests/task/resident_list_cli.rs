//! `orbit resident list` plain text for a seat's shift in each state the keeper can leave it:
//! opened, attached but unfinished, and never created.

use chrono::{Duration, Local, Timelike, Utc};
use orbit_core::app::resident::{
    run_resident_shift_keeper_tick_in_tz_for_test, with_next_keeper_rights_grant_failure,
};
use orbit_core::runtime::OrbitRuntime;

use crate::isolated_cli_fixture::Fixture;

/// How the keeper's one tick at the seat's start goes.
enum Tick {
    Opens,
    /// The shift is attached, then its default-rights grant fails.
    GrantFails,
    /// The authorization record for the default rights is unreadable, so no task is created.
    RightsUnreadable,
}

/// The plain `orbit resident list` output after one keeper tick, with the seat's cycle routine on
/// so that no mandate is stalled on that account.
fn list_after(tick: Tick) -> String {
    let fixture = Fixture::new();
    let runtime = OrbitRuntime::from_roots(&fixture.root, &fixture.root).unwrap();
    let seat = runtime.workspace_id().unwrap();

    // A start due two minutes ago, kept within today so the readers project it as today's.
    let now = Local::now();
    let day_start = now.with_hour(0).unwrap().with_minute(0).unwrap();
    let start = (now - Duration::minutes(2))
        .max(day_start)
        .format("%H:%M")
        .to_string();
    for (key, value) in [
        ("resident.seats", format!("{{ \"{seat}\" = \"sol@high\" }}")),
        ("resident.shift_start", format!("\"{start}\"")),
        ("resident.keeper.enabled", "true".to_string()),
    ] {
        fixture
            .command(&["config", "set", "--global", key, &value])
            .assert()
            .success();
    }
    if matches!(tick, Tick::RightsUnreadable) {
        // Default rights need a recorded human authorization; corrupt it once granted.
        let requested = fixture
            .command(&[
                "config",
                "set",
                "--global",
                "resident.default_rights",
                "[\"dispatch\"]",
            ])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let requested = String::from_utf8(requested).unwrap();
        let request = requested
            .split("orbit decision answer ")
            .nth(1)
            .and_then(|rest| rest.split_whitespace().next())
            .expect("a decision request for the default rights");
        fixture
            .command(&["decision", "answer", request, "grant"])
            .env("ORBIT_OPERATOR", "1")
            .assert()
            .success();
        orbit_common::fs::io::atomic_write_text(
            &fixture.root.join("resident-default-rights.json"),
            "{",
        )
        .unwrap();
    }
    fixture
        .command(&[
            "routine",
            "enable",
            &format!("resident-cycle-{}", &seat["ws_".len()..]),
        ])
        .env("ORBIT_OPERATOR", "1")
        .assert()
        .success();

    let runtime = OrbitRuntime::from_roots(&fixture.root, &fixture.root).unwrap();
    let core = orbit_core::composition::core_for_command(runtime);
    let ticked = match tick {
        Tick::GrantFails => with_next_keeper_rights_grant_failure(|| {
            run_resident_shift_keeper_tick_in_tz_for_test(&core, Utc::now(), &Local)
        }),
        Tick::Opens | Tick::RightsUnreadable => {
            run_resident_shift_keeper_tick_in_tz_for_test(&core, Utc::now(), &Local)
        }
    };
    ticked.unwrap();

    let stdout = fixture
        .command(&["resident", "list"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    String::from_utf8(stdout).unwrap()
}

/// The tab-separated fields of the only row of `text`.
fn only_row(text: &str) -> Vec<&str> {
    let rows: Vec<&str> = text.lines().collect();
    assert_eq!(rows.len(), 1, "{text}");
    rows[0].split('\t').collect()
}

#[test]
fn resident_list_text_shows_an_attached_opening_fill_failure_on_the_mandate_row() {
    if crate::isolated_test::run_in_child(
        "resident_list_cli::resident_list_text_shows_an_attached_opening_fill_failure_on_the_mandate_row",
    ) {
        return;
    }

    let text = list_after(Tick::GrantFails);
    // One row names the mandate, its seat and the failure, though no heartbeat is overdue.
    let fields = only_row(&text);
    assert!(fields[0].starts_with("AQ-"), "{text}");
    assert_eq!(fields[1], "ws_audit-qa", "{text}");
    assert_eq!(fields[2], "active (fill failed)", "{text}");
    assert!(fields[6].contains("keeper could not fill seat"), "{text}");
}

#[test]
fn resident_list_text_keeps_a_filled_mandate_row_plain() {
    if crate::isolated_test::run_in_child(
        "resident_list_cli::resident_list_text_keeps_a_filled_mandate_row_plain",
    ) {
        return;
    }

    let text = list_after(Tick::Opens);
    assert_eq!(only_row(&text)[2], "active", "{text}");
}

#[test]
fn resident_list_text_keeps_an_empty_failed_seat_row() {
    if crate::isolated_test::run_in_child(
        "resident_list_cli::resident_list_text_keeps_an_empty_failed_seat_row",
    ) {
        return;
    }

    let text = list_after(Tick::RightsUnreadable);
    assert_eq!(
        only_row(&text)[..3],
        ["-", "ws_audit-qa", "fill failed (stalled)"],
        "{text}"
    );
}
