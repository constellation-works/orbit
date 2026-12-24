//! `orbit resident list` plain text for a seat's shift in each state the keeper can leave it:
//! opened, attached but unfinished, and never created.

use chrono::{DateTime, Duration, TimeZone, Timelike, Utc};
use orbit_core::app::resident::{
    ResidentShiftKeeperDecision, run_resident_shift_keeper_tick_in_tz_for_test,
    with_next_keeper_rights_grant_failure,
};

use crate::confined_answer::defer_confined_answer;
use crate::isolated_cli_fixture::Fixture;

/// How the keeper's one tick at the seat's start goes.
enum Tick {
    Opens,
    /// The shift is attached, then its default-rights grant fails.
    GrantFails,
    /// The authorization record for the default rights is unreadable, so no task is created.
    RightsUnreadable,
}

/// A fixture after one keeper tick, with the seat's cycle routine on so that no mandate is
/// stalled on that account. The tick's instant is read from the clock once.
fn fixture_after(tick: Tick) -> Fixture {
    fixture_after_at(tick, Utc::now())
}

/// A fixture after one keeper tick at `now`, in UTC so that neither the host's timezone nor a
/// date rollover while the fixture is built can move the seat's shift window. The seat's start
/// is due two minutes before `now`, kept within `now`'s UTC day so that the window is the one
/// `now` falls in.
fn fixture_after_at(tick: Tick, now: DateTime<Utc>) -> Fixture {
    let fixture = Fixture::new();
    let runtime = orbit_core::composition::from_roots(&fixture.root, &fixture.root).unwrap();
    let seat = runtime.base().workspace_id().unwrap();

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

    let runtime = orbit_core::composition::from_roots(&fixture.root, &fixture.root).unwrap();
    let core = orbit_core::composition::core_for_command(runtime);
    let ticked = match tick {
        Tick::GrantFails => with_next_keeper_rights_grant_failure(|| {
            run_resident_shift_keeper_tick_in_tz_for_test(&core, now, &Utc)
        }),
        Tick::Opens | Tick::RightsUnreadable => {
            run_resident_shift_keeper_tick_in_tz_for_test(&core, now, &Utc)
        }
    };
    // The scenario's own transition, never a skip: a tick that did not reach the opening would
    // leave the output below describing some other state.
    let decision = ticked.unwrap().expect("keeper decision");
    match (tick, &decision) {
        (Tick::Opens, ResidentShiftKeeperDecision::Opened { .. })
        | (Tick::GrantFails | Tick::RightsUnreadable, ResidentShiftKeeperDecision::Failed { .. }) =>
            {}
        _ => panic!("unexpected keeper decision: {decision:?}"),
    }
    fixture
}

/// The plain `orbit resident list` output after one keeper tick.
fn list_after(tick: Tick) -> String {
    list_of(&fixture_after(tick))
}

/// The plain `orbit resident list` output for `fixture`.
fn list_of(fixture: &Fixture) -> String {
    let stdout = fixture
        .command(&["resident", "list"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    String::from_utf8(stdout).unwrap()
}

/// Run an Orbit command with a terminal `width` columns wide.
#[cfg(unix)]
fn on_terminal(fixture: &Fixture, width: u16, args: &[&str]) -> String {
    use std::io::Read;
    use std::os::fd::FromRawFd;
    use std::process::{Command, Stdio};

    let mut master_fd = -1;
    let mut slave_fd = -1;
    let mut dimensions = libc::winsize {
        ws_row: 24,
        ws_col: width,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: openpty initializes both descriptors on success and reads a valid winsize.
    let rc = unsafe {
        libc::openpty(
            &mut master_fd,
            &mut slave_fd,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::addr_of_mut!(dimensions),
        )
    };
    assert_eq!(rc, 0, "openpty: {}", std::io::Error::last_os_error());
    // SAFETY: openpty returned two fresh, distinct descriptors, each wrapped once.
    let mut master = unsafe { std::fs::File::from_raw_fd(master_fd) };
    // SAFETY: openpty returned two fresh, distinct descriptors, each wrapped once.
    let slave = unsafe { std::fs::File::from_raw_fd(slave_fd) };
    let mut command = Command::new(assert_cmd::cargo::cargo_bin!("orbit"));
    orbit_common::test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    let child = command
        .current_dir(&fixture.repo)
        .env("HOME", &fixture.home)
        .env("USERPROFILE", &fixture.home)
        .env("XDG_CONFIG_HOME", fixture.home.join("xdg"))
        .env("TERM", "xterm-256color")
        .env_remove("COLUMNS")
        .env_remove("ORBIT_FORMAT")
        .env("NO_COLOR", "1")
        .arg("--root")
        .arg(&fixture.root)
        .env("ORBIT_OPERATOR", "1")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::from(slave))
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(command);
    let mut rendered = Vec::new();
    let mut buffer = [0; 2048];
    loop {
        match master.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => rendered.extend_from_slice(&buffer[..read]),
            Err(error) if error.raw_os_error() == Some(libc::EIO) => break,
            Err(error) => panic!("read terminal output: {error}"),
        }
    }
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(rendered).unwrap()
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
    // This tick's fixture answers the default-rights request.
    if defer_confined_answer("resident_list_cli::resident_list_text_keeps_an_empty_failed_seat_row")
    {
        return;
    }

    let text = list_after(Tick::RightsUnreadable);
    assert_eq!(
        only_row(&text)[..3],
        ["-", "ws_audit-qa", "fill failed (stalled)"],
        "{text}"
    );
}

/// The keeper opens the seat at the instants on both sides of a UTC date rollover, where a
/// start label read off one clock and a tick read off another used to land on different days.
#[test]
fn resident_list_text_opens_the_seat_across_a_date_rollover() {
    if crate::isolated_test::run_in_child(
        "resident_list_cli::resident_list_text_opens_the_seat_across_a_date_rollover",
    ) {
        return;
    }

    for now in [
        Utc.with_ymd_and_hms(2026, 12, 5, 23, 59, 59).unwrap(),
        Utc.with_ymd_and_hms(2026, 12, 6, 0, 0, 1).unwrap(),
    ] {
        let text = list_of(&fixture_after_at(Tick::Opens, now));
        assert_eq!(only_row(&text)[2], "active", "{now}: {text}");
    }
}

#[cfg(unix)]
#[test]
fn resident_list_terminal_keeps_task_seat_and_fill_failure_on_one_row() {
    if crate::isolated_test::run_in_child(
        "resident_list_cli::resident_list_terminal_keeps_task_seat_and_fill_failure_on_one_row",
    ) {
        return;
    }

    let fixture = fixture_after(Tick::GrantFails);
    for width in [64, 80] {
        let rendered = on_terminal(&fixture, width, &["resident", "list"]);
        let rows: Vec<&str> = rendered
            .lines()
            .filter(|line| line.contains("AQ-"))
            .collect();
        assert_eq!(rows.len(), 1, "{width} columns:\n{rendered}");
        let row = rows[0];
        assert!(row.contains("ws_audit-qa"), "{width} columns:\n{rendered}");
        assert!(
            row.contains("active (fill failed)"),
            "{width} columns:\n{rendered}"
        );
        assert!(
            rendered
                .lines()
                .all(|line| line.chars().count() <= usize::from(width)),
            "{width} columns:\n{rendered}"
        );
    }

    // Piped, the full reason still reaches the reader and the payload keeps its shape.
    let text = String::from_utf8(
        fixture
            .command(&["resident", "list"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    assert!(
        only_row(&text)[6].contains("keeper could not fill seat"),
        "{text}"
    );
    let payload = fixture.json(&["resident", "list", "--json"]);
    assert!(
        payload["seats"]
            .as_array()
            .is_some_and(
                |seats| seats.iter().any(|seat| seat["status"] == "fill_failed"
                    && seat["reason"]
                        .as_str()
                        .is_some_and(|reason| reason.contains("keeper could not fill seat")))
            ),
        "{payload}"
    );
}

#[cfg(unix)]
#[test]
fn attention_shows_unfilled_resident_seat_reference() {
    if crate::isolated_test::run_in_child(
        "resident_list_cli::attention_shows_unfilled_resident_seat_reference",
    ) {
        return;
    }
    // This tick's fixture answers the default-rights request.
    if defer_confined_answer("resident_list_cli::attention_shows_unfilled_resident_seat_reference")
    {
        return;
    }

    let fixture = fixture_after(Tick::RightsUnreadable);
    let output = fixture
        .command(&[
            "attention",
            "--kind",
            "resident_stalled",
            "--format",
            "plain",
            "--header",
        ])
        .env("ORBIT_OPERATOR", "1")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let plain = String::from_utf8(output).unwrap();
    let lines: Vec<_> = plain.lines().collect();
    let header = lines
        .iter()
        .find(|line| line.starts_with("SEVERITY\t"))
        .unwrap();
    let ref_index = header.split('\t').position(|field| field == "REF").unwrap();
    let row = lines
        .iter()
        .find(|line| line.contains("resident_stalled"))
        .unwrap();
    assert_eq!(
        row.split('\t').nth(ref_index),
        Some("ws_audit-qa"),
        "{plain}"
    );

    let terminal = on_terminal(&fixture, 120, &["attention", "--kind", "resident_stalled"]);
    let heading = terminal
        .lines()
        .find(|line| line.contains("resident_stalled"))
        .unwrap();
    assert!(heading.contains("(ws_audit-qa)"), "{terminal}");
}
