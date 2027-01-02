//! The operator's standing acts: who may change them, where they live, and how
//! they take over from the deprecated `[[acts.allow]]` list.

use orbit_common::OrbitError;
use orbit_core::app::task::{
    self, Command, StandingActChange, StandingActCommand, StandingActFields, StandingActList,
    StandingActWritten,
};
use orbit_core::composition::core_for_command;
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use super::Fixture;
use super::script_act::install_worker;

/// The variables that say who calls, cleared unless a call sets them.
const CALLER_ENV: [&str; 4] = [
    "ORBIT_OPERATOR",
    "ORBIT_MANAGED_RUN_CONTEXT",
    "ORBIT_RUN_ID",
    "ORBIT_AGENT_NAME",
];

/// The operator's `orbit decision act` change.
pub(super) fn standing_act(
    fx: &Fixture,
    command: StandingActCommand,
) -> Result<StandingActWritten, OrbitError> {
    call(
        fx,
        &[("ORBIT_OPERATOR", "1")],
        Command::StandingAct(command),
    )
    .and_then(|outcome| outcome.into_standing_act())
    .map(|written| *written)
}

/// The operator's `orbit decision act list`.
pub(super) fn list_standing_acts(fx: &Fixture) -> StandingActList {
    call(
        fx,
        &[("ORBIT_OPERATOR", "1")],
        Command::StandingAct(StandingActCommand::List),
    )
    .and_then(|outcome| outcome.into_standing_acts())
    .map(|list| *list)
    .unwrap()
}

fn call(
    fx: &Fixture,
    vars: &[(&str, &str)],
    command: Command<'_>,
) -> Result<task::Outcome, OrbitError> {
    let scoped = orbit_common::test_env::scoped(CALLER_ENV.into_iter().map(|name| {
        let value = vars.iter().find(|(key, _)| *key == name);
        (name, value.map(|(_, value)| *value))
    }));
    let result = task::exec(&core_for_command(fx.operator()), command);
    drop(scoped);
    result
}

fn src(fx: &Fixture) -> PathBuf {
    fx.repo.canonicalize().unwrap().join("src")
}

fn open_to_all(fx: &Fixture, line: &str) -> StandingActFields {
    StandingActFields {
        enabled: true,
        line: line.to_string(),
        cwd: src(fx).display().to_string(),
        branch: None,
        resident_only: false,
        require_approval: false,
        timeout_seconds: None,
    }
}

/// An agent's raise of `command` in [`src`], and whether a standing act
/// settled it.
fn raise(fx: &Fixture, command: &str) -> Value {
    let holder = fx.task(command, "dk");
    fx.raise(
        "codex",
        json!({
            "task_id": holder,
            "question": format!("{command}?"),
            "options": [{
                "label": "Run it",
                "consequence": "The line runs once.",
                "acts": [{"kind": "free_form", "command": command, "cwd": src(fx),
                    "reason": "Fixture work."}],
            }],
        }),
    )
    .unwrap()
}

/// Every change is refused from an agent envelope, with the operator flag set
/// or not, and writes nothing.
fn an_agent_changes_no_standing_act() {
    let fx = Fixture::new();
    let stored = standing_act(&fx, StandingActCommand::Add(open_to_all(&fx, "make one")))
        .unwrap()
        .act;
    let id = stored.id;
    let agents: [&[(&str, &str)]; 3] = [
        &[
            ("ORBIT_MANAGED_RUN_CONTEXT", "1"),
            ("ORBIT_RUN_ID", "run-1"),
        ],
        &[("ORBIT_AGENT_NAME", "codex")],
        &[
            ("ORBIT_AGENT_NAME", "codex"),
            ("ORBIT_MANAGED_RUN_CONTEXT", "1"),
            ("ORBIT_OPERATOR", "1"),
        ],
    ];
    for vars in agents {
        for command in [
            StandingActCommand::Add(open_to_all(&fx, "make two")),
            StandingActCommand::Update {
                id,
                change: StandingActChange {
                    line: Some("make *".into()),
                    ..StandingActChange::default()
                },
            },
            StandingActCommand::SetEnabled { id, enabled: false },
            StandingActCommand::SetEnabled { id, enabled: true },
            StandingActCommand::Remove { id },
        ] {
            let label = format!("{vars:?} {command:?}");
            assert!(
                call(&fx, vars, Command::StandingAct(command)).is_err(),
                "{label}"
            );
        }
    }
    assert_eq!(list_standing_acts(&fx).acts, [stored]);
}

/// The database sits in the private channel store directory, which the agent
/// sandbox masks whole, and only its owner may read it.
fn standing_acts_live_in_the_private_channel_store() {
    let fx = Fixture::new();
    assert!(list_standing_acts(&fx).acts.is_empty());
    let store = orbit_core::runtime::plugin::paths::decision_channel_store_dir(&fx.global);
    let database = store.join("standing-acts.db");
    assert!(!database.exists(), "a read creates no database");

    standing_act(&fx, StandingActCommand::Add(open_to_all(&fx, "make one"))).unwrap();
    let mode = |path: &std::path::Path| path.metadata().unwrap().permissions().mode() & 0o077;
    assert_eq!(mode(&store), 0, "the directory is the owner's alone");
    assert_eq!(mode(&database), 0, "the database is the owner's alone");
    let strays: Vec<_> = std::fs::read_dir(&fx.global)
        .unwrap()
        .filter_map(|entry| entry.unwrap().file_name().into_string().ok())
        .filter(|name| name.contains("standing-acts"))
        .collect();
    assert!(strays.is_empty(), "{strays:?}");

    // Opened up to others, it settles nothing until the operator fixes it.
    std::fs::set_permissions(&database, std::fs::Permissions::from_mode(0o666)).unwrap();
    let raised = raise(&fx, "make one");
    assert_eq!(raised["state"], "open", "{raised}");
}

/// What an operator cannot pre-approve is refused when it is stored, and a
/// refused change keeps what was there.
fn a_standing_act_that_breaks_the_pattern_rules_is_not_stored() {
    let fx = Fixture::new();
    let good = standing_act(&fx, StandingActCommand::Add(open_to_all(&fx, "make one")))
        .unwrap()
        .act;
    for (fields, says) in [
        (open_to_all(&fx, "m* one"), "first word"),
        (open_to_all(&fx, "make one && make two"), "outside quotes"),
        (
            StandingActFields {
                cwd: "src".into(),
                ..open_to_all(&fx, "make one")
            },
            "absolute",
        ),
        (
            StandingActFields {
                timeout_seconds: Some(0),
                ..open_to_all(&fx, "make one")
            },
            "timeout",
        ),
    ] {
        let refused = standing_act(&fx, StandingActCommand::Add(fields.clone()))
            .unwrap_err()
            .to_string();
        assert!(refused.contains(says), "{fields:?}: {refused}");
    }
    let refused = standing_act(
        &fx,
        StandingActCommand::Update {
            id: good.id,
            change: StandingActChange {
                line: Some("make $TARGET".into()),
                ..StandingActChange::default()
            },
        },
    );
    assert!(refused.is_err());
    assert_eq!(list_standing_acts(&fx).acts, [good]);
}

/// An act that is off settles nothing until it is turned on again.
fn an_act_that_is_off_waits_for_an_approval() {
    let fx = Fixture::new();
    install_worker(&fx);
    let id = standing_act(&fx, StandingActCommand::Add(open_to_all(&fx, "mkdir *")))
        .unwrap()
        .act
        .id;
    standing_act(&fx, StandingActCommand::SetEnabled { id, enabled: false }).unwrap();
    assert_eq!(raise(&fx, "mkdir while-off")["state"], "open");
    standing_act(&fx, StandingActCommand::SetEnabled { id, enabled: true }).unwrap();
    let raised = raise(&fx, "mkdir while-on");
    assert_eq!(raised["state"], "answered", "{raised}");
    assert_eq!(
        raised["resolution"]["provenance"],
        format!("standing act {id}"),
        "{raised}"
    );
}

/// The deprecated list applies until the first standing act, which retires it
/// for good: removing that act never brings an old entry back.
fn the_first_standing_act_retires_the_deprecated_list() {
    let fx = Fixture::new();
    install_worker(&fx);
    std::fs::write(
        fx.global.join("config.toml"),
        format!(
            "[[acts.allow]]\nline = \"mkdir old-*\"\ncwd = {:?}\nby = \"any\"\n",
            src(&fx).display().to_string()
        ),
    )
    .unwrap();
    let listed = list_standing_acts(&fx);
    assert!(listed.acts.is_empty());
    assert_eq!(listed.legacy.len(), 1);
    let raised = raise(&fx, "mkdir old-one");
    assert_eq!(raised["state"], "answered", "{raised}");
    assert_eq!(
        raised["resolution"]["provenance"], "acts.allow[1]",
        "{raised}"
    );

    let added = standing_act(
        &fx,
        StandingActCommand::Add(open_to_all(&fx, "mkdir new-*")),
    )
    .unwrap();
    assert_eq!(added.legacy_retired, 1);
    assert!(list_standing_acts(&fx).legacy.is_empty());
    assert_eq!(raise(&fx, "mkdir old-two")["state"], "open");
    assert_eq!(raise(&fx, "mkdir new-one")["state"], "answered");

    standing_act(&fx, StandingActCommand::Remove { id: added.act.id }).unwrap();
    let listed = list_standing_acts(&fx);
    assert!(listed.acts.is_empty() && listed.legacy.is_empty());
    assert_eq!(raise(&fx, "mkdir old-three")["state"], "open");
}

crate::scenario_table!(
    mutable_scenarios,
    an_agent_changes_no_standing_act,
    standing_acts_live_in_the_private_channel_store,
    a_standing_act_that_breaks_the_pattern_rules_is_not_stored,
    an_act_that_is_off_waits_for_an_approval,
    the_first_standing_act_retires_the_deprecated_list,
);
