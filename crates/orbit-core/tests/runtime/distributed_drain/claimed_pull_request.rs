//! A claimed leaf opens its pull request by the owner's `[pr]` settings, which
//! admission captures in the claim's receipt, not by the replica's own copy.
//! A claim an older owner admitted captured none, so the replica's own
//! settings stand in, except that no task's text is published: the replica
//! cannot tell which of the owner's tasks are held.
//!
//! The leaf's `pr_open` runs for real against a bare `origin`, with a
//! substitute `gh` first on the isolated child's `PATH` that keeps every
//! call's arguments, so the assertions read what the forge was asked for.

use super::claimed_owed_evidence::publish_origin;
use super::claimed_review::ReviewedLeaf;
use super::*;

const OWNER_PR: &str = r#"[pr]
title_template = "owner: {{title}}"
body_template = "docs/owner-body.md"
agent_sections = ["Owner notes"]
required_sections = ["Owner evidence"]
required_fields = ["Owner-Field"]
labels = ["owner-label"]
task_tag_labels = ["owner-tag"]
task_type_labels = { chore = "owner-chore" }
reviewers = ["owner-reviewer"]
task_url_template = "https://owner.example/{task_id}"
"#;

const REPLICA_PR: &str = r#"[pr]
title_template = "replica: {{title}}"
labels = ["replica-label"]
task_type_labels = { chore = "replica-chore" }
reviewers = ["replica-reviewer"]
task_url_template = "https://replica.example/{task_id}"
"#;

const DESCRIPTION: &str = "Distributed drain fixture task.";

const CRITERION: &str = "The fixture criterion stays on the task.";

/// Records each call's arguments, one per line, under `__FORGE__`.
const FAKE_GH: &str = r#"#!/bin/sh
set -eu
printf '%s\n' "$@" >> '__FORGE__/calls'
case "$1 ${2:-}" in
    "pr list") echo '[]' ;;
    "pr create")
        printf '%s\n' "$@" > '__FORGE__/create'
        while [ $# -gt 0 ]; do
            if [ "$1" = --body-file ]; then cat "$2" >> '__FORGE__/create'; fi
            shift
        done
        echo 'https://github.com/owner/repository/pull/7' ;;
    "pr view")
        head=$(git -C '__REPO__' rev-parse --abbrev-ref HEAD)
        printf '{"number":7,"title":"Delivery","body":"","state":"OPEN","isDraft":false,'
        printf '"headRefName":"%s","baseRefName":"main","files":[],"commits":[],' "$head"
        echo '"url":"https://github.com/owner/repository/pull/7"}' ;;
    "api "*) cat >> '__FORGE__/calls'; echo '[]' ;;
    *) echo "fake gh: unsupported call: $*" >&2; exit 2 ;;
esac
"#;

/// A hold tag of the owner's that the replica does not list.
const OWNER_HOLD: &str = "owner-only-hold";

/// What the replica can learn of the owner's settings from its claim.
#[derive(Clone, Copy, PartialEq)]
enum OwnerBuild {
    Current,
    /// Predates the captured settings and sends none.
    SendsNone,
    /// Still sets the removed `pr.publish_held_task_text`.
    PublishesHeldText,
    /// Sends its settings, but the claim's record cannot be read when the
    /// step starts.
    UnreadableClaim,
}

/// What the forge was asked: the create call with its body, and every call.
struct Opened {
    create: String,
    calls: String,
}

impl Opened {
    fn shows(&self, present: &[&str], absent: &[&str]) {
        let all = format!("{}\n{}", self.create, self.calls);
        for text in present {
            assert!(all.contains(text), "missing {text:?}: {all}");
        }
        for text in absent {
            assert!(!all.contains(text), "unexpected {text:?}: {all}");
        }
    }
}

/// Open the pull request of a claim admitted under `owner_config` from a
/// replica configured with `replica_config`. The task carries the tags
/// `owner-tag` and `hold_tag`.
fn open_pull_request(
    owner_config: &str,
    replica_config: &str,
    owner: OwnerBuild,
    hold_tag: &str,
) -> Opened {
    use std::os::unix::fs::PermissionsExt;

    let leaf = ReviewedLeaf::admit_launched(owner_config, replica_config, |pair, drain| {
        *pair.wire.gateless.lock().unwrap() = owner == OwnerBuild::SendsNone;
        *pair.wire.publishes_held_text.lock().unwrap() = owner == OwnerBuild::PublishesHeldText;
        // Before the claim, which alone may change its task afterwards.
        task::update_task_with_identity(
            &pair.wire.owner,
            &pair.tasks[0],
            orbit_core::app::task::TaskUpdateParams {
                execution_summary: Some("Outcome: success\nChanged the fixture.".into()),
                acceptance_criteria: Some(vec![CRITERION.into()]),
                tags: Some(vec!["owner-tag".into(), hold_tag.into()]),
                ..Default::default()
            },
            Some("codex".into()),
            None,
        )
        .unwrap();
        pair.launched_leaf(drain, 1, std::process::id())
    });
    assert_eq!(
        leaf.pair
            .admission(&leaf.leaf)
            .receipt
            .unwrap()
            .pull_request_settings
            .is_none(),
        owner == OwnerBuild::SendsNone
    );
    // The template belongs to the delivery's base revision.
    let repo = leaf.pair.follower_repo.clone();
    let branch = format!("orbit/{}", leaf.task);
    git(&repo, &["checkout", "-q", "main"]);
    std::fs::create_dir_all(repo.join("docs")).unwrap();
    std::fs::write(
        repo.join("docs/owner-body.md"),
        "From the owner's template.\n\n{{description}}\n\n{{acceptance_criteria}}\n\n## Owner evidence\n",
    )
    .unwrap();
    git(&repo, &["add", "docs"]);
    git(&repo, &["commit", "-q", "-m", "Add the template"]);
    git(&repo, &["checkout", "-q", &branch]);
    git(&repo, &["rebase", "-q", "main"]);
    let (root, _) = publish_origin(&leaf);
    git(&repo, &["push", "-q", "origin", &branch]);

    let forge = root.join("forge");
    std::fs::create_dir_all(&forge).unwrap();
    let bin = PathBuf::from(std::env::var("HOME").unwrap()).join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let gh = bin.join("gh");
    let script = FAKE_GH
        .replace("__FORGE__", forge.to_str().unwrap())
        .replace("__REPO__", repo.to_str().unwrap());
    std::fs::write(&gh, script).unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();

    let input = json!({
        "job_run_id": leaf.leaf, "completed_task_ids": [leaf.task],
        "workspace_path": repo, "head": branch,
        "base": "main", "base_ref": "main",
        "base_sha": git(&repo, &["rev-parse", "main"]).trim(),
        "base_sync": "local",
    });
    let database =
        rusqlite::Connection::open(leaf.bound.base().global_root().join("orbit.db")).unwrap();
    let records = |sql: &str| {
        if owner == OwnerBuild::UnreadableClaim {
            assert!(database.execute(sql, []).unwrap() > 0, "{sql}");
        }
    };
    records("UPDATE local_pull_admissions SET record_json = 'unreadable ' || record_json");
    let host = orbit_core::test_support::EngineHost::new(&leaf.bound).with_run_id(&leaf.leaf);
    records("UPDATE local_pull_admissions SET record_json = substr(record_json, 12)");
    let output = orbit_engine::execute_deterministic_action(
        &host,
        "pr_open",
        &json!({}),
        &input,
        false,
        &Default::default(),
        None,
    )
    .unwrap();
    assert_eq!(output["decision"], "performed", "{output}");
    Opened {
        create: std::fs::read_to_string(forge.join("create")).unwrap(),
        calls: std::fs::read_to_string(forge.join("calls")).unwrap(),
    }
}

fn a_claimed_leaf_opens_its_pull_request_by_the_owners_settings() {
    open_pull_request(OWNER_PR, REPLICA_PR, OwnerBuild::Current, "security").shows(
        &[
            "owner: Change src/f0.rs",
            "From the owner's template.",
            "Owner evidence",
            "--draft",
            "owner-label",
            "owner-tag",
            "owner-chore",
            "owner-reviewer",
        ],
        // Held task text is always withheld and replica settings do not apply.
        &["replica", DESCRIPTION, CRITERION],
    );

    // Unset on the owner is a value too: no replica title, label or reviewer
    // fills the gap, and held task text stays withheld.
    open_pull_request(
        "",
        "[pr]\ntitle_template = \"replica: {{title}}\"\nlabels = [\"replica-label\"]\n\
         reviewers = [\"replica-reviewer\"]\n",
        OwnerBuild::Current,
        "security",
    )
    .shows(&["Change src/f0.rs"], &["replica", DESCRIPTION, CRITERION]);
}

/// An older owner that still publishes held text sends no hold tags, so this
/// replica cannot tell which of its tasks are held. It publishes the text of
/// none, whether the body comes from the owner's template or Orbit's.
fn a_claim_of_an_owner_that_publishes_held_text_withholds_every_tasks_text() {
    for owner_config in [OWNER_PR, ""] {
        open_pull_request(
            owner_config,
            REPLICA_PR,
            OwnerBuild::PublishesHeldText,
            OWNER_HOLD,
        )
        .shows(&["Change src/f0.rs"], &["replica", DESCRIPTION, CRITERION]);
    }
}

/// The replica's own settings shape a pull request whose owner settings are
/// missing, but its own hold tags say nothing about the owner's tasks.
fn a_claim_without_owner_settings_keeps_the_replicas_format_and_withholds_text() {
    for owner in [OwnerBuild::SendsNone, OwnerBuild::UnreadableClaim] {
        open_pull_request(OWNER_PR, REPLICA_PR, owner, OWNER_HOLD).shows(
            &[
                "replica: Change src/f0.rs",
                "replica-label",
                "replica-chore",
                "replica-reviewer",
            ],
            &[
                "owner: ",
                "owner-label",
                "owner-reviewer",
                "Owner evidence",
                DESCRIPTION,
                CRITERION,
            ],
        );
    }
}

/// An older follower's build reads the receipt without knowing the field, and
/// sends back the ship contract it was given. Neither changes with the
/// captured settings: the receipt minus the field is the receipt such a build
/// knows, and the contract the owner compares never names a setting.
fn an_older_follower_ignores_the_captured_settings() {
    let leaf = ReviewedLeaf::admit_from(OWNER_PR, "");
    let receipt = leaf.pair.admission(&leaf.leaf).receipt.unwrap();
    let ship = serde_json::to_string(&receipt.request.ship).unwrap();
    assert!(!ship.contains("owner-label"), "{ship}");

    let mut wire = serde_json::to_value(&receipt).unwrap();
    assert!(wire["pull_request_settings"].is_object(), "{wire}");
    // A field this build does not know stands for the captured settings on a
    // build that predates them.
    wire["field_of_a_newer_owner"] = wire["pull_request_settings"].take();
    let read: orbit_store::contract::AdmissionReceipt = serde_json::from_value(wire).unwrap();
    assert_eq!(read.pull_request_settings, None);
    assert_eq!(read.claim, receipt.claim);
    assert_eq!(read.request, receipt.request);
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    a_claimed_leaf_opens_its_pull_request_by_the_owners_settings_scenarios,
    a_claimed_leaf_opens_its_pull_request_by_the_owners_settings,
    a_claim_of_an_owner_that_publishes_held_text_withholds_every_tasks_text,
    a_claim_without_owner_settings_keeps_the_replicas_format_and_withholds_text,
    an_older_follower_ignores_the_captured_settings
);
