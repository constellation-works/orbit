//! What keeping a stopped run's work refuses: a name that is not a plain ref,
//! and staged content one commit cannot hold. A refusal writes no ref and
//! leaves the checkout as it was.

#![cfg(unix)]

use orbit_common::{EnvSnapshot, OrbitError};
use orbit_engine::review_gate::{
    ReviewInFlight, preserve_interrupted_review, preserve_rescue_candidate,
};
use orbit_types::workflow::{CommitEmails, CommitType};
use std::fs;
use std::path::Path;

use super::git_output;
use super::test_support::initialized_git_repo;

const NOT_PLAIN: [&str; 6] = ["", ".hidden", "run.lock", "run..1", "run 1", "run:1"];

/// The refs, `HEAD`, index and changed files of `repo`.
fn state(repo: &Path) -> [String; 4] {
    [
        git_output(repo, &["for-each-ref"]).unwrap(),
        git_output(repo, &["rev-parse", "HEAD"]).unwrap(),
        git_output(repo, &["ls-files", "--stage"]).unwrap(),
        git_output(repo, &["diff", "HEAD"]).unwrap(),
    ]
}

fn keep_review(repo: &Path, task_id: &str, run_id: &str) -> Result<(), OrbitError> {
    let review = ReviewInFlight {
        step_id: "review".to_string(),
        attempt_id: "att-1".to_string(),
        reviewer_model: None,
    };
    preserve_interrupted_review(
        &EnvSnapshot::capture(),
        repo,
        task_id,
        CommitType::Feat,
        run_id,
        &review,
        &CommitEmails::default(),
    )
    .map(|_| ())
}

#[test]
fn kept_work_refuses_names_that_are_not_plain_refs() {
    if !crate::admission_audit::run_isolated(concat!(
        module_path!(),
        "::kept_work_refuses_names_that_are_not_plain_refs"
    )) {
        return;
    }
    let temp = initialized_git_repo();
    let repo = temp.path();
    fs::write(repo.join("README.md"), "unfinished\n").unwrap();
    let before = state(repo);
    let objects = git_output(repo, &["count-objects"]).unwrap();
    for name in NOT_PLAIN {
        let error = preserve_rescue_candidate(
            &EnvSnapshot::capture(),
            repo,
            name,
            &CommitEmails::default(),
        )
        .unwrap_err();
        assert!(
            matches!(&error, OrbitError::InvalidInput(message) if *message
                == format!("rescue candidate: run '{name}' does not name a plain ref")),
            "{name}: {error}"
        );
    }
    // `-review` follows the run here, so an empty or `.lock` run is a plain name.
    let reviews = NOT_PLAIN.into_iter().map(|name| (name, "run-1")).chain([
        ("ORB-1", ".hidden"),
        ("ORB-1", "run..1"),
        ("ORB-1", "run 1"),
    ]);
    for (task_id, run_id) in reviews {
        let error = keep_review(repo, task_id, run_id).unwrap_err();
        assert!(
            matches!(&error, OrbitError::InvalidInput(message) if *message == format!(
                "interrupted review: task '{task_id}' and run '{run_id}' do not name a plain ref"
            )),
            "{task_id}/{run_id}: {error}"
        );
    }
    assert_eq!(state(repo), before);
    assert_eq!(git_output(repo, &["count-objects"]).unwrap(), objects);

    keep_review(repo, "ORB-1", "run-1").unwrap();
    let kept = preserve_rescue_candidate(
        &EnvSnapshot::capture(),
        repo,
        "run-1",
        &CommitEmails::default(),
    )
    .unwrap();
    assert_eq!(kept.rescue_ref, "refs/orbit/rescue/run-1");
    assert_eq!(
        git_output(repo, &["for-each-ref", "--format=%(refname)", "refs/orbit"]).unwrap(),
        "refs/orbit/candidates/ORB-1/run-1-review\nrefs/orbit/rescue/run-1"
    );
    assert_eq!(
        git_output(repo, &["rev-parse", "refs/orbit/rescue/run-1"]).unwrap(),
        kept.commit
    );
}

#[test]
fn a_rescue_refuses_staged_content_its_commit_would_drop() {
    if !crate::admission_audit::run_isolated(concat!(
        module_path!(),
        "::a_rescue_refuses_staged_content_its_commit_would_drop"
    )) {
        return;
    }
    let temp = initialized_git_repo();
    let repo = temp.path();
    fs::write(repo.join("README.md"), "staged version\n").unwrap();
    git_output(repo, &["add", "README.md"]).unwrap();
    fs::write(repo.join("README.md"), "working version\n").unwrap();
    let before = state(repo);
    let error = preserve_rescue_candidate(
        &EnvSnapshot::capture(),
        repo,
        "run-1",
        &CommitEmails::default(),
    )
    .unwrap_err();
    assert!(
        matches!(&error, OrbitError::Execution(message)
            if message.starts_with("staged paths differ from the working candidate;")),
        "{error}"
    );
    assert_eq!(state(repo), before);
}
