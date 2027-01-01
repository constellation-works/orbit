//! [ORB-15570] A claimed leaf whose before-landing review holds for named
//! evidence has already opened its pull request, which the hold leaves open.
//! The release carries it, the owner keeps it with the held candidate, and
//! the owner's run that resumes that candidate once the evidence arrived
//! closes it when its own pull request opens, so the task never has two
//! open Orbit pull requests.
//!
//! Git runs for real against a bare `origin`, and a substitute `gh` first on
//! the isolated child's `PATH` serves any number of pull requests from files
//! beside it, so the engine's own provider adapter lists, creates, views and
//! closes them.

use orbit_core::app::task;
use orbit_engine::ReviewGate;
use orbit_types::task::HostOs;
use orbit_types::workflow::{
    EvidenceHostOs, REVIEW_EVIDENCE_HOLD_ARTIFACT, ReviewEvidenceHold, ReviewEvidenceKind,
    ReviewEvidenceRequirement, ReviewVerdict,
};

use super::claimed_owed_evidence::{
    self, attach_result, ci_fast, owner_action, owner_checkout, owner_resumes, publish_origin,
};
use super::claimed_review::{REVIEW_CREW, ReviewedLeaf};
use super::*;

/// The pull request the leaf opened before its before-landing review.
const LEAF_PR: &str = "41";

const SWIFT_CODEQL: &str = "scripts/codeql-swift-local.sh";

const SWIFT_ARTIFACT: &str = "evidence/codeql-swift-macos.json";

/// The owner's rule: any change owes a macOS CodeQL run, which a Linux
/// leaf cannot produce and which no hosted CI stands in for.
fn macos_codeql_rule() -> String {
    format!(
        "\n[[review.host_evidence]]\nkind = \"codeql\"\nname = \"Swift CodeQL (macOS)\"\n\
         paths = [\"**/*.rs\"]\nos = \"macos\"\ncommand = \"{SWIFT_CODEQL}\"\n\
         artifact = \"{SWIFT_ARTIFACT}\"\n"
    )
}

/// The requirement the rule owes.
fn macos_owed() -> ReviewEvidenceRequirement {
    ReviewEvidenceRequirement {
        kind: ReviewEvidenceKind::CodeQl,
        name: "Swift CodeQL (macOS)".into(),
        command: SWIFT_CODEQL.into(),
        artifact: SWIFT_ARTIFACT.into(),
        os: Some(EvidenceHostOs::Macos),
        hosted_check: None,
    }
}

/// The `gh` surface the provider adapter calls, over the pull requests kept
/// as `prs/<number>/{head,base,state}` under `__FORGE__`.
const FAKE_GH: &str = r#"#!/bin/sh
set -eu
forge='__FORGE__'

# The value following flag `$1` among the remaining arguments.
flag() {
    name=$1; shift
    while [ $# -gt 0 ]; do
        if [ "$1" = "$name" ]; then printf '%s' "$2"; return; fi
        shift
    done
}

url() { printf 'https://github.com/owner/repository/pull/%s' "$1"; }

case "$1 ${2:-}" in
    "pr list")
        head=$(flag --head "$@")
        printf '['
        sep=
        for dir in "$forge"/prs/*; do
            [ "$(cat "$dir/state")" = OPEN ] || continue
            [ "$(cat "$dir/head")" = "$head" ] || continue
            printf '%s{"number":%s,"title":"Delivery","headRefName":"%s","author":{"login":"orbit"}}' \
                "$sep" "${dir##*/}" "$head"
            sep=,
        done
        printf ']\n' ;;
    "pr create")
        last=$(ls "$forge/prs" | sort -n | tail -n 1)
        number=$(( ${last:-0} + 1 ))
        mkdir -p "$forge/prs/$number"
        flag --head "$@" > "$forge/prs/$number/head"
        flag --base "$@" > "$forge/prs/$number/base"
        printf 'OPEN' > "$forge/prs/$number/state"
        url "$number"; echo ;;
    "pr view")
        number=${3##*/}
        dir="$forge/prs/$number"
        printf '{"number":%s,"title":"Delivery","body":"","state":"%s","headRefName":"%s","baseRefName":"%s","files":[],"commits":[],"url":"%s"}\n' \
            "$number" "$(cat "$dir/state")" "$(cat "$dir/head")" "$(cat "$dir/base")" "$(url "$number")" ;;
    "pr close")
        flag --comment "$@" > "$forge/prs/$3/comment"
        printf 'CLOSED' > "$forge/prs/$3/state" ;;
    *) echo "fake gh: unsupported call: $*" >&2; exit 2 ;;
esac
"#;

/// Install the substitute `gh` in `HOME/bin`, which leads this child's
/// `PATH`, with `head`'s pull request open; returns its forge directory.
fn forge_with_open_pull_request(root: &Path, head: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let forge = root.join("forge");
    let opened = forge.join("prs").join(LEAF_PR);
    std::fs::create_dir_all(&opened).unwrap();
    std::fs::write(opened.join("head"), head).unwrap();
    std::fs::write(opened.join("base"), "main").unwrap();
    std::fs::write(opened.join("state"), "OPEN").unwrap();
    let bin = PathBuf::from(std::env::var("HOME").unwrap()).join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let gh = bin.join("gh");
    std::fs::write(&gh, FAKE_GH.replace("__FORGE__", forge.to_str().unwrap())).unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    forge
}

/// The pull requests the forge holds open, by number.
fn open_pull_requests(forge: &Path) -> Vec<String> {
    let mut open = std::fs::read_dir(forge.join("prs"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|dir| std::fs::read_to_string(dir.join("state")).unwrap() == "OPEN")
        .map(|dir| dir.file_name().unwrap().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    open.sort();
    open
}

/// A Linux leaf pushed its branch, opened #41 and held in its before-landing
/// review for the macOS CodeQL run it owes. Its release names #41 on that
/// branch, and the owner keeps it with the held candidate, which it keeps
/// from the branch the leaf published it to for evidence. Once the owner's
/// result arrives, the owner's own run resumes the held candidate, publishes
/// on its own branch, and its `pr_open` closes #41 as superseded.
fn a_before_landing_evidence_hold_leaves_its_task_one_open_pull_request() {
    let mut leaf = ReviewedLeaf::admit_from(
        &format!(
            "[review]\ntiming = \"before_landing\"\n\n[workflow.purpose_crews]\nreview = [\"{REVIEW_CREW}\"]\n{}",
            macos_codeql_rule()
        ),
        "",
    );
    leaf.bound = orbit_core::runtime::with_host_os(leaf.bound.clone(), Some(HostOs::Linux));
    leaf.gate_input["before_landing"] = json!(true);
    let (root, origin) = publish_origin(&leaf);

    // The leaf's `push` and `pr_open`, before its before-landing review.
    let branch = format!("orbit/{}", leaf.task);
    let follower_repo = leaf.pair.follower_repo.clone();
    git(&follower_repo, &["push", "-q", "origin", &branch]);
    let pushed = git(&follower_repo, &["rev-parse", "HEAD"])
        .trim()
        .to_string();
    let forge = forge_with_open_pull_request(&root, &branch);
    let mut state = orbit_core::app::run::read_run_state(leaf.pair.follower.stored(), &leaf.leaf)
        .unwrap()
        .unwrap_or_else(|| PipelineState::new(leaf.leaf.clone(), LEAF_JOB.to_string(), json!({})));
    state.pipeline["push"] = json!({"branch": branch, "local_sha": pushed});
    state.pipeline["pr_open"] =
        json!({"decision": "performed", "pr_number": LEAF_PR, "head": branch});
    orbit_core::app::run::write_run_state(leaf.pair.follower.stored(), &leaf.leaf, &state).unwrap();

    let admitted = leaf.admit_review();
    assert_eq!(admitted["timing"], "before-landing", "{admitted}");
    leaf.put_report(&claimed_owed_evidence::claimed_review_report(
        &admitted,
        ReviewVerdict::Incomplete,
        Vec::new(),
        vec![ci_fast()],
        Some("Swift CodeQL cannot run on Linux"),
    ));
    let refused = leaf.settle().expect_err("missing evidence cannot land");
    assert!(refused.contains("review_awaiting_evidence"), "{refused}");
    let hold: ReviewEvidenceHold =
        claimed_owed_evidence::leaf_owner_artifact(&leaf, REVIEW_EVIDENCE_HOLD_ARTIFACT).unwrap();
    assert_eq!(hold.requirements, vec![macos_owed()]);
    let evidence_branch = format!("orbit-evidence/{branch}");
    assert_eq!(
        hold.published_ref,
        Some(format!("refs/heads/{evidence_branch}"))
    );
    leaf.leaf_holds(&hold);
    leaf.pair.pass(&leaf.drain);
    assert_eq!(leaf.pair.owner_status(&leaf.task), "in-progress");

    // The release names the leaf's open pull request, and the owner keeps it
    // with the held candidate.
    let (claim_id, _) = leaf.claim();
    let release = leaf
        .pair
        .wire
        .calls("orbit.drain.claim.settle")
        .into_iter()
        .rev()
        .find(|settle| settle["claim_id"] == claim_id.as_str())
        .map(|settle| settle["settlement"]["Release"].clone())
        .expect("the leaf's release was delivered");
    assert_eq!(
        release["held_pull_request"],
        json!({"number": LEAF_PR, "head": branch}),
        "{release}"
    );
    let owner = leaf.pair.wire.owner.clone();
    let kept = orbit_core::test_support::EngineHost::new(&owner)
        .kept_claim_candidate(&leaf.task)
        .unwrap()
        .expect("the owner keeps the held candidate");
    assert_eq!(kept.candidate.branch, evidence_branch);
    assert_eq!(kept.candidate.head_sha, hold.candidate.commit);
    assert_eq!(kept.candidate.pull_request.as_deref(), Some(LEAF_PR));
    assert_eq!(
        kept.candidate.pull_request_head.as_deref(),
        Some(branch.as_str())
    );

    owner_checkout(&leaf, &origin);
    attach_result(&leaf, &owner, &hold);
    assert_eq!(leaf.pair.owner_status(&leaf.task), "backlog");

    let resumed = owner_resumes(&leaf, ReviewTiming::BeforeLanding);
    let output = &resumed.output;
    assert_eq!(output["outcome"], "resumed_held", "{output}");
    assert_eq!(
        output["source_branch"],
        evidence_branch.as_str(),
        "{output}"
    );
    assert_eq!(output["prior_pull_request"], LEAF_PR, "{output}");
    assert_eq!(
        output["prior_pull_request_head"],
        branch.as_str(),
        "{output}"
    );

    // The held candidate's summary, which the delivery gate reads.
    task::update_task_with_identity(
        &owner,
        &leaf.task,
        orbit_core::app::task::TaskUpdateParams {
            execution_summary: Some(
                "Outcome: success\nResumed the held candidate after its evidence arrived.".into(),
            ),
            ..Default::default()
        },
        Some("codex".into()),
        None,
    )
    .unwrap();
    // The run's `push` and `pr_open`; its before-landing review follows.
    let head = git(&resumed.worktree, &["rev-parse", "--abbrev-ref", "HEAD"])
        .trim()
        .to_string();
    assert_ne!(head, branch, "the run publishes on its own branch");
    git(&resumed.worktree, &["push", "-q", "origin", &head]);
    let opened = owner_action(
        &owner,
        "pr_open",
        &json!({
            "job_run_id": resumed.run, "completed_task_ids": [leaf.task],
            "workspace_path": resumed.worktree, "head": head,
            "base": "main", "base_ref": "main", "base_sha": resumed.base_sha,
            "base_sync": "local", "candidate_resume": output,
        }),
    );
    assert_eq!(opened["decision"], "performed", "{opened}");
    let replacement = opened["pr_number"].as_str().unwrap().to_string();
    assert_ne!(replacement, LEAF_PR, "{opened}");
    let superseded = &opened["superseded_pull_request"];
    assert_eq!(superseded["number"], LEAF_PR, "{opened}");
    assert_eq!(superseded["decision"], "closed", "{opened}");
    assert_eq!(open_pull_requests(&forge), vec![replacement]);
    let comment = std::fs::read_to_string(forge.join("prs").join(LEAF_PR).join("comment")).unwrap();
    assert!(
        comment.contains(&format!("#{}", opened["pr_number"].as_str().unwrap())),
        "{comment}"
    );
}

/// [ORB-15635] Evidence holds bypass the failure hook. A reviewer-fixed tip
/// must still reach the next claim if the evidence-branch push is refused,
/// and a failed fallback must preserve the local tip rather than the PR head.
fn a_before_landing_evidence_hold_preserves_reviewer_fixes_for_next_claim() {
    use std::os::unix::fs::PermissionsExt;

    for (reject_evidence, reject_carry) in [(false, false), (true, false), (true, true)] {
        let mut leaf = ReviewedLeaf::admit_from(
            &format!(
                "[review]\ntiming = \"before_landing\"\n\n[workflow.purpose_crews]\nreview = [\"{REVIEW_CREW}\"]\n{}",
                macos_codeql_rule()
            ),
            "",
        );
        leaf.bound = orbit_core::runtime::with_host_os(leaf.bound.clone(), Some(HostOs::Linux));
        leaf.gate_input["before_landing"] = json!(true);
        let (_, origin) = publish_origin(&leaf);
        let repo = leaf.pair.follower_repo.clone();
        let branch = format!("orbit/{}", leaf.task);
        git(&repo, &["push", "-q", "origin", &branch]);
        let published = git(&repo, &["rev-parse", "HEAD"]).trim().to_string();
        let mut state =
            orbit_core::app::run::read_run_state(leaf.pair.follower.stored(), &leaf.leaf)
                .unwrap()
                .unwrap();
        state.pipeline["worktree"] = json!({"workspace_path": repo, "head_ref": branch});
        state.pipeline["push"] = json!({"branch": branch, "local_sha": published});
        state.pipeline["pr_open"] = json!({"pr_number": LEAF_PR, "head": branch});
        orbit_core::app::run::write_run_state(leaf.pair.follower.stored(), &leaf.leaf, &state)
            .unwrap();

        if reject_evidence {
            // A ref-specific refusal leaves candidate refs available, unlike
            // an unreachable remote, so the fallback is exercised separately.
            let hook = origin.join("hooks/pre-receive");
            std::fs::write(
                &hook,
                format!(
                    "#!/bin/sh\nwhile read old new ref; do\ncase \"$ref\" in\n\
                     refs/heads/orbit-evidence/*{}) echo 'fixture push refused' >&2; exit 1;;\n\
                     esac\ndone\n",
                    if reject_carry {
                        "|refs/orbit/candidates/*"
                    } else {
                        ""
                    }
                ),
            )
            .unwrap();
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let admitted = leaf.admit_review();
        assert_eq!(admitted["timing"], "before-landing");
        leaf.reviewer_reports(
            admitted["attempt_id"].as_str().unwrap(),
            ReviewVerdict::Incomplete,
            true,
        );
        let reviewer = &admitted["reviewer"];
        let fixed = orbit_engine::review_gate::commit_reviewer_repairs(
            &orbit_common::Env::capture(),
            &repo,
            &format!(
                "{} / {}",
                reviewer["provider"].as_str().unwrap(),
                reviewer["model"].as_str().unwrap()
            ),
            &format!(
                "review: fix the stub\n\nOrbit-Review-Attempt: {}",
                admitted["attempt_id"].as_str().unwrap()
            ),
            &orbit_types::workflow::CommitEmails::default(),
        )
        .unwrap()
        .expect("the reviewer committed a fix")
        .commit;
        let refused = leaf
            .settle()
            .expect_err("the named macOS check still holds review");
        assert!(refused.contains("review_awaiting_evidence"), "{refused}");
        let hold: ReviewEvidenceHold =
            claimed_owed_evidence::leaf_owner_artifact(&leaf, REVIEW_EVIDENCE_HOLD_ARTIFACT)
                .unwrap();
        assert_eq!(git(&repo, &["rev-parse", "HEAD"]).trim(), fixed);
        assert_ne!(
            fixed, published,
            "the reviewer committed past the published head"
        );
        assert_eq!(hold.candidate.commit, fixed);
        let certificate: orbit_types::workflow::ReviewCertificate =
            claimed_owed_evidence::leaf_owner_artifact(
                &leaf,
                orbit_types::workflow::REVIEW_GATE_ARTIFACT,
            )
            .unwrap();
        assert_eq!(certificate.repair_commits.last().unwrap().commit, fixed);
        let reference = format!("refs/orbit/candidates/{}/{}", leaf.task, leaf.leaf);
        if reject_evidence {
            assert!(hold.published_ref.is_none());
            let carry = hold
                .candidate_carry
                .as_ref()
                .expect("failed publication keeps its carry");
            assert_eq!(carry.branch, branch);
            assert_eq!(carry.published_sha.as_deref(), Some(published.as_str()));
            if reject_carry {
                assert!(carry.durable_ref.is_none());
                assert!(
                    carry
                        .carry_failure
                        .as_deref()
                        .is_some_and(|why| !why.is_empty())
                );
            } else {
                assert_eq!(carry.durable_ref.as_deref(), Some(reference.as_str()));
                assert!(carry.carry_failure.is_none());
                assert_eq!(git(&origin, &["rev-parse", &reference]).trim(), fixed);
            }
        } else {
            assert!(hold.candidate_carry.is_none());
            assert_eq!(
                git(
                    &origin,
                    &["rev-parse", hold.published_ref.as_deref().unwrap()]
                )
                .trim(),
                fixed
            );
        }
        assert_eq!(
            git(&origin, &["rev-parse", &format!("refs/heads/{branch}")]).trim(),
            published
        );
        leaf.leaf_holds(&hold);
        leaf.pair.pass(&leaf.drain);
        let owner = &leaf.pair.wire.owner;
        let kept = orbit_core::test_support::EngineHost::new(owner)
            .kept_claim_candidate(&leaf.task)
            .unwrap()
            .expect("the release keeps the reviewed tip");
        assert_eq!(kept.candidate.head_sha, fixed);
        assert_eq!(kept.candidate.pull_request.as_deref(), Some(LEAF_PR));
        assert_eq!(
            kept.candidate.pull_request_head.as_deref(),
            Some(branch.as_str())
        );
        assert_eq!(
            kept.candidate.failed_step_id, None,
            "an evidence hold is a complete candidate"
        );
        if reject_carry {
            assert!(kept.candidate.carry_failure.is_some());
            assert!(!kept.candidate.durable());
        } else if reject_evidence {
            assert_eq!(
                kept.candidate.durable_ref.as_deref(),
                Some(reference.as_str())
            );
        }
        attach_result(&leaf, owner, &hold);
        assert_eq!(leaf.pair.owner_status(&leaf.task), "backlog");

        let second;
        let pair = if reject_carry {
            // Both pushes failed: the host that made the fix can still resume.
            git(&repo, &["checkout", "-q", "main"]);
            &leaf.pair
        } else {
            second = leaf.pair.another_host("evidence-resumer");
            let next_repo = &second.follower_repo;
            git(next_repo, &["init", "-q", "-b", "main"]);
            git(
                next_repo,
                &["remote", "add", "origin", origin.to_str().unwrap()],
            );
            git(next_repo, &["fetch", "-q", "origin", "main"]);
            git(next_repo, &["reset", "-q", "--hard", "origin/main"]);
            assert!(
                !crate::git_test_support::command()
                    .current_dir(next_repo)
                    .args(["cat-file", "-e", &fixed])
                    .output()
                    .unwrap()
                    .status
                    .success(),
                "the next host starts without the reviewer's commit"
            );
            &second
        };
        let drain = pair.run_drain();
        let next = pair.running_leaf(&drain, 1);
        assert_eq!(pair.claimed_task(&next), leaf.task);
        let input = pair
            .follower_jobs
            .get_job_run(&next)
            .unwrap()
            .unwrap()
            .input
            .unwrap();
        assert_eq!(input["resume_candidate"]["head_sha"], fixed);
        let resumed = owner_action(
            &pair.follower,
            "candidate_resume",
            &json!({
                "job_run_id": next, "task_ids": [leaf.task],
                "workspace_path": pair.follower_repo, "base_sha": leaf.base.commit,
                "candidate": input["resume_candidate"], "claimed": true,
            }),
        );
        assert_eq!(resumed["source_sha"], fixed, "{resumed}");
        assert_eq!(resumed["repair"]["trigger"], "continuation", "{resumed}");
        assert_eq!(
            std::fs::read_to_string(pair.follower_repo.join("src/f0.rs")).unwrap(),
            "fn work() {}\n// reviewed\n",
            "the next claim applies the reviewer's fix"
        );
    }
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    a_before_landing_evidence_hold_leaves_its_task_one_open_pull_request_scenarios,
    a_before_landing_evidence_hold_leaves_its_task_one_open_pull_request,
    a_before_landing_evidence_hold_preserves_reviewer_fixes_for_next_claim
);
