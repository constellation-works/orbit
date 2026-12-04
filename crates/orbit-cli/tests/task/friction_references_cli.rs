#![allow(missing_docs)]
#![allow(clippy::expect_used, clippy::unwrap_used)]

//! Canonical (`FR-NNNN`) and workspace-qualified (`<workspace>:FYYYY-MM-NNN`)
//! friction references resolve to the same report across workspaces, while a
//! bare monthly ID keeps its scoped meaning.

use isolated_cli_fixture::Fixture;
use serde_json::Value;
use std::path::PathBuf;

use crate::{git_repo, isolated_cli_fixture};

fn add(fixture: &Fixture, workspace: &str, body: &str) -> Value {
    fixture.json(&[
        "--workspace",
        workspace,
        "friction",
        "add",
        "--body",
        body,
        "--model",
        "codex",
        "--json",
    ])
}

fn stderr_of(command: &mut assert_cmd::Command) -> String {
    String::from_utf8(command.assert().failure().get_output().stderr.clone()).unwrap()
}

fn status(fixture: &Fixture, workspace: &str, id: &str) -> Value {
    fixture.json(&["--workspace", workspace, "friction", "show", id, "--json"])["status"].clone()
}

#[test]
fn friction_references_resolve_one_report_through_every_address() {
    let mut fixture = Fixture::new();
    fixture.root = PathBuf::new();
    fixture
        .command(&[
            "init",
            "--non-interactive",
            "--machine-name",
            "friction-refs",
            "--task-prefix",
            "FX",
        ])
        .assert()
        .success();
    let source_repo = fixture.repo.clone();
    fixture
        .command(&["workspace", "init", "--name", "refs-source"])
        .assert()
        .success();
    let target_repo = fixture._temp.path().join("target-repo");
    git_repo::init(&target_repo);
    fixture
        .command(&["workspace", "init", "--name", "refs-target"])
        .current_dir(&target_repo)
        .assert()
        .success();
    let source = source_repo.to_str().unwrap();
    let target = target_repo.to_str().unwrap();

    // The same monthly ID in two workspaces names two reports.
    let a = add(&fixture, source, "Source report");
    let b = add(&fixture, target, "Target report");
    let monthly = a["id"].as_str().unwrap().to_string();
    assert_eq!(b["id"], a["id"], "fixture expects colliding monthly IDs");
    let a_canonical = a["canonical_id"].as_str().unwrap().to_string();
    let b_canonical = b["canonical_id"].as_str().unwrap().to_string();
    assert_ne!(a_canonical, b_canonical);
    assert!(a_canonical.starts_with("FR-") && a_canonical.len() >= 7);
    let a_workspace = a["workspace_id"].as_str().unwrap().to_string();
    let b_workspace = b["workspace_id"].as_str().unwrap().to_string();
    assert_ne!(a_workspace, b_workspace);

    // A bare ID keeps its scoped meaning in each workspace.
    let a_shown = fixture.json(&[
        "--workspace",
        source,
        "friction",
        "show",
        &monthly,
        "--json",
    ]);
    assert_eq!(a_shown["body"], "Source report");
    assert_eq!(a_shown["canonical_id"], a_canonical.as_str());
    // A canonical ID opens the same report from any workspace.
    let via_canonical = fixture.json(&[
        "--workspace",
        target,
        "friction",
        "show",
        &a_canonical,
        "--json",
    ]);
    assert_eq!(via_canonical, a_shown);
    // A workspace-qualified ID opens the original record by name or stored ID.
    for qualifier in ["refs-source", a_workspace.as_str()] {
        let qualified = format!("{qualifier}:{monthly}");
        assert_eq!(
            fixture.json(&[
                "--workspace",
                target,
                "friction",
                "show",
                &qualified,
                "--json"
            ]),
            a_shown
        );
    }

    // Resolving A through its qualified address leaves B open.
    let qualified_a = format!("refs-source:{monthly}");
    let resolved = fixture.json(&[
        "--workspace",
        target,
        "friction",
        "resolve",
        &qualified_a,
        "--json",
    ]);
    assert_eq!(resolved["status"], "resolved");
    assert_eq!(resolved["canonical_id"], a_canonical.as_str());
    assert_eq!(status(&fixture, source, &monthly), "resolved");
    assert_eq!(status(&fixture, target, &monthly), "open");

    // Updating B by canonical ID from A's workspace changes B only.
    let triaged = fixture.json(&[
        "--workspace",
        source,
        "friction",
        "update",
        &b_canonical,
        "--status",
        "triaged",
        "--json",
    ]);
    assert_eq!(triaged["status"], "triaged");
    assert_eq!(triaged["workspace_id"], b_workspace.as_str());
    assert_eq!(status(&fixture, target, &monthly), "triaged");
    assert_eq!(status(&fixture, source, &monthly), "resolved");

    // A bare ID only another workspace holds is refused with the qualified
    // choices; a write through it never picks one.
    let b_only = add(&fixture, target, "Second target report");
    let b_only_id = b_only["id"].as_str().unwrap();
    let refused = stderr_of(&mut fixture.command(&[
        "--workspace",
        source,
        "friction",
        "resolve",
        b_only_id,
        "--json",
    ]));
    assert!(
        refused.contains(b_only["canonical_id"].as_str().unwrap()),
        "{refused}"
    );
    assert_eq!(status(&fixture, target, b_only_id), "open");

    // Malformed, unissued and other-hub canonical references never substitute.
    for reference in [
        "FR-001",
        "FR-00001",
        "fr-0001",
        "FR-99999",
        "hm_other_hub/FR-0001",
        "refs-source:F2001-01-001",
    ] {
        fixture
            .command(&[
                "--workspace",
                source,
                "friction",
                "show",
                reference,
                "--json",
            ])
            .assert()
            .failure();
    }

    // A managed run keeps to its own workspace: another workspace's report
    // answers like a missing one through every address.
    for reference in [b_canonical.clone(), format!("refs-target:{monthly}")] {
        fixture
            .command(&[
                "--workspace",
                source,
                "friction",
                "show",
                &reference,
                "--json",
            ])
            .env("ORBIT_MANAGED_RUN_CONTEXT", "1")
            .env("ORBIT_RUN_ID", "jrun-fixture-refs")
            .assert()
            .failure();
    }
    fixture
        .command(&[
            "--workspace",
            source,
            "friction",
            "show",
            &a_canonical,
            "--json",
        ])
        .env("ORBIT_MANAGED_RUN_CONTEXT", "1")
        .env("ORBIT_RUN_ID", "jrun-fixture-refs")
        .assert()
        .success();

    // Both ends of a rehome stay independently addressable.
    let moving = add(&fixture, source, "Belongs to the target");
    let moved = fixture.json(&[
        "--workspace",
        source,
        "friction",
        "rehome",
        moving["canonical_id"].as_str().unwrap(),
        "--to-workspace",
        "refs-target",
        "--json",
    ]);
    assert_eq!(moved["canonical_id"], moving["canonical_id"]);
    let copy_canonical = moved["rehomed_as"]["canonical_id"].as_str().unwrap();
    assert_ne!(copy_canonical, moved["canonical_id"].as_str().unwrap());
    assert_eq!(moved["rehomed_as"]["workspace_id"], b_workspace.as_str());
    assert_eq!(
        fixture.json(&[
            "--workspace",
            source,
            "friction",
            "show",
            copy_canonical,
            "--json"
        ])["id"],
        moved["rehomed_as"]["id"]
    );
    assert_eq!(
        status(&fixture, target, moving["canonical_id"].as_str().unwrap()),
        "resolved"
    );

    // A retired origin stays readable through its canonical ID and stored
    // workspace ID, and is never written through a guess at its owner.
    fixture
        .command(&["workspace", "remove", "refs-target"])
        .env("ORBIT_OPERATOR", "1")
        .assert()
        .success();
    let stored_qualified = format!("{b_workspace}:{monthly}");
    for reference in [b_canonical.as_str(), stored_qualified.as_str()] {
        let shown = fixture.json(&[
            "--workspace",
            source,
            "friction",
            "show",
            reference,
            "--json",
        ]);
        assert_eq!(shown["body"], "Target report");
    }
    let retired = stderr_of(&mut fixture.command(&[
        "--workspace",
        source,
        "friction",
        "resolve",
        &b_canonical,
        "--json",
    ]));
    assert!(retired.contains("no longer registered"), "{retired}");
    assert_eq!(
        fixture.json(&[
            "--workspace",
            source,
            "friction",
            "show",
            &b_canonical,
            "--json"
        ])["status"],
        "triaged"
    );
}
