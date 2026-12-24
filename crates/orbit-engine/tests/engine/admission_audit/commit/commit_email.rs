//! Focused real-Git checks for workspace `[commit]` role email overrides:
//! unset, partial, all-four, shared, invalid, multi-implementer, Orbit author
//! fallback, reviewer repair ownership, detached snapshots, and multi-author
//! squash composition with human, legacy and historical model-free identities.

#![cfg(unix)]

use orbit_types::workflow::{CommitEmails, CommitType, validate};
use serde_json::json;
use std::fs;
use std::path::Path;

use super::git_commit;
use super::git_output;
use super::test_support::{CommitTestHost, initialized_git_repo, task_with_file};

fn pr_config_with(emails: CommitEmails) -> orbit_engine::PrConfig {
    let mut config = orbit_engine::PrConfig::default();
    config.conventions.commit_emails = emails;
    config
}

fn head_identities(repo: &Path) -> String {
    git_output(repo, &["log", "-1", "--format=%an <%ae>|%cn <%ce>"]).expect("read HEAD identities")
}

fn raw_commit(
    repo: &Path,
    file: &str,
    content: &str,
    author: (&str, &str),
    committer: (&str, &str),
    message: &str,
) -> String {
    fs::write(repo.join(file), content).expect("write fixture file");
    git_output(repo, &["add", "--", file]).expect("stage fixture file");
    let output = crate::git_test_support::command()
        .args(["commit", "-q", "-m", message])
        .current_dir(repo)
        .env("GIT_AUTHOR_NAME", author.0)
        .env("GIT_AUTHOR_EMAIL", author.1)
        .env("GIT_COMMITTER_NAME", committer.0)
        .env("GIT_COMMITTER_EMAIL", committer.1)
        .output()
        .expect("git commit runs");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    git_output(repo, &["rev-parse", "HEAD"]).expect("rev-parse HEAD")
}

#[test]
fn workflow_commits_apply_unset_partial_all_four_shared_fallback_and_multi_implementer_emails() {
    if !crate::admission_audit::run_isolated(concat!(
        module_path!(),
        "::workflow_commits_apply_unset_partial_all_four_shared_fallback_and_multi_implementer_emails"
    )) {
        return;
    }

    let noreply = "270255973+orbit-agent-01@users.noreply.github.com";

    // Unset: defaults keep <role>@orbit.invalid and dynamic orbit[<model>].
    {
        let temp = initialized_git_repo();
        let repo = temp.path();
        fs::write(repo.join("README.md"), "unset\n").unwrap();
        let host = CommitTestHost::new(
            vec![task_with_file(
                "ORB-1",
                "Unset",
                "README.md",
                "gemini-helium-high",
            )],
            repo.to_path_buf(),
        )
        .with_resolved_model("google / gemini-helium-high");
        git_commit(
            &host,
            &json!({"workspace_path": repo, "job_run_id": "batch-1"}),
        )
        .unwrap();
        assert_eq!(
            head_identities(repo),
            "orbit[gemini-helium-high] <implementer@orbit.invalid>|orbit <orbit@orbit.invalid>"
        );
        // Repo local git config is never altered.
        assert_eq!(
            git_output(repo, &["config", "--get", "user.email"]).unwrap(),
            "local@example.test"
        );
    }

    // Partial: only implementer_email configured; committer retains default.
    {
        let temp = initialized_git_repo();
        let repo = temp.path();
        fs::write(repo.join("README.md"), "partial\n").unwrap();
        let host = CommitTestHost::new(
            vec![task_with_file(
                "ORB-2",
                "Partial",
                "README.md",
                "gemini-helium-high",
            )],
            repo.to_path_buf(),
        )
        .with_resolved_model("google / gemini-helium-high")
        .with_pr_config(pr_config_with(CommitEmails {
            implementer: Some(noreply.to_string()),
            ..CommitEmails::default()
        }));
        git_commit(
            &host,
            &json!({"workspace_path": repo, "job_run_id": "batch-1"}),
        )
        .unwrap();
        assert_eq!(
            head_identities(repo),
            format!("orbit[gemini-helium-high] <{noreply}>|orbit <orbit@orbit.invalid>")
        );
    }

    // Orbit author fallback: resolved_model = None uses committer_email for both
    // author and committer (CommitRole::Orbit).
    {
        let temp = initialized_git_repo();
        let repo = temp.path();
        fs::write(repo.join("README.md"), "fallback\n").unwrap();
        let host = CommitTestHost::new(
            vec![task_with_file("ORB-3", "Fallback", "README.md", "")],
            repo.to_path_buf(),
        )
        .with_pr_config(pr_config_with(CommitEmails {
            implementer: Some("impl@example.com".to_string()),
            committer: Some("committer@example.com".to_string()),
            ..CommitEmails::default()
        }));
        git_commit(
            &host,
            &json!({"workspace_path": repo, "job_run_id": "batch-1"}),
        )
        .unwrap();
        assert_eq!(
            head_identities(repo),
            "orbit <committer@example.com>|orbit <committer@example.com>"
        );
    }

    // Multi-implementer per_task_finalize commit: Orbit authors and commits with
    // committer_email, while each distinct implementer appears as Co-authored-by
    // with implementer_email and its own orbit[<model>] label.
    {
        let temp = initialized_git_repo();
        let repo = temp.path();
        fs::write(repo.join("a.txt"), "first\n").unwrap();
        fs::write(repo.join("b.txt"), "second\n").unwrap();
        let tasks = vec![
            task_with_file("ORB-10", "First", "a.txt", "google / gemini-helium-high"),
            task_with_file("ORB-11", "Second", "b.txt", "anthropic / claude-opus-5-5"),
        ];
        let host = CommitTestHost::new(tasks, repo.to_path_buf())
            .with_resolved_model("google / gemini-helium-high")
            .with_pr_config(pr_config_with(CommitEmails {
                implementer: Some(noreply.to_string()),
                committer: Some("orbit-committer@example.com".to_string()),
                ..CommitEmails::default()
            }));
        git_commit(
            &host,
            &json!({
                "workspace_path": repo,
                "job_run_id": "batch-1",
                "scope": "per_task_finalize",
            }),
        )
        .unwrap();
        assert_eq!(
            head_identities(repo),
            "orbit <orbit-committer@example.com>|orbit <orbit-committer@example.com>"
        );
        let body = git_output(repo, &["log", "-1", "--format=%B"]).unwrap();
        assert!(
            body.contains(&format!(
                "Co-authored-by: orbit[gemini-helium-high] <{noreply}>"
            )),
            "{body}"
        );
        assert!(
            body.contains(&format!(
                "Co-authored-by: orbit[claude-opus-5-5] <{noreply}>"
            )),
            "{body}"
        );
        validate(&body).expect("multi-implementer finalize commit meets standard");
    }

    // Shared email across all four roles + detached rescue/interrupted snapshots.
    {
        let temp = initialized_git_repo();
        let repo = temp.path();
        let shared = CommitEmails {
            implementer: Some("shared@example.com".to_string()),
            reviewer: Some("shared@example.com".to_string()),
            recovery: Some("shared@example.com".to_string()),
            committer: Some("shared@example.com".to_string()),
        };
        fs::write(repo.join("README.md"), "shared-impl\n").unwrap();
        let host = CommitTestHost::new(
            vec![task_with_file(
                "ORB-20",
                "Shared",
                "README.md",
                "gemini-helium-high",
            )],
            repo.to_path_buf(),
        )
        .with_resolved_model("google / gemini-helium-high")
        .with_pr_config(pr_config_with(shared.clone()));
        git_commit(
            &host,
            &json!({"workspace_path": repo, "job_run_id": "batch-1"}),
        )
        .unwrap();
        assert_eq!(
            head_identities(repo),
            "orbit[gemini-helium-high] <shared@example.com>|orbit <shared@example.com>"
        );

        // Interrupted review partial commit uses reviewer_email + committer_email.
        fs::write(repo.join("README.md"), "partial-review\n").unwrap();
        let kept = orbit_engine::review_gate::preserve_interrupted_review(
            &orbit_common::EnvSnapshot::capture(),
            repo,
            "ORB-20",
            CommitType::Feat,
            "run-shared",
            &orbit_engine::review_gate::ReviewInFlight {
                step_id: "review".to_string(),
                attempt_id: "att-1".to_string(),
                reviewer_model: Some("anthropic / haiku".to_string()),
            },
            &shared,
        )
        .unwrap();
        let repair_sha = kept.commit.expect("detached partial repair commit");
        assert_eq!(
            git_output(
                repo,
                &["show", "-s", "--format=%an <%ae>|%cn <%ce>", &repair_sha]
            )
            .unwrap(),
            "orbit[haiku] <shared@example.com>|orbit <shared@example.com>"
        );

        // Rescue candidate snapshot uses CommitRole::Orbit (committer_email).
        let rescue = orbit_engine::review_gate::preserve_rescue_candidate(
            &orbit_common::EnvSnapshot::capture(),
            repo,
            "run-rescue",
            &shared,
        )
        .unwrap();
        let partial_sha = rescue.partial_commit.expect("detached rescue commit");
        assert_eq!(
            git_output(
                repo,
                &["show", "-s", "--format=%an <%ae>|%cn <%ce>", &partial_sha]
            )
            .unwrap(),
            "orbit <shared@example.com>|orbit <shared@example.com>"
        );
    }

    // Invalid email is rejected before any Git commit is written.
    {
        let temp = initialized_git_repo();
        let repo = temp.path();
        let head_before = git_output(repo, &["rev-parse", "HEAD"]).unwrap();
        fs::write(repo.join("README.md"), "invalid\n").unwrap();
        let host = CommitTestHost::new(
            vec![task_with_file("ORB-99", "Invalid", "README.md", "gemini")],
            repo.to_path_buf(),
        )
        .with_resolved_model("google / gemini")
        .with_pr_config(pr_config_with(CommitEmails {
            implementer: Some("Orbit <bad@example.com>".to_string()),
            ..CommitEmails::default()
        }));
        let error = git_commit(
            &host,
            &json!({"workspace_path": repo, "job_run_id": "batch-1"}),
        )
        .expect_err("invalid email must be rejected before Git write")
        .to_string();
        assert!(error.contains("commit.implementer_email"), "{error}");
        assert_eq!(
            git_output(repo, &["rev-parse", "HEAD"]).unwrap(),
            head_before,
            "no Git commit may be written for an invalid email"
        );
    }
}

#[test]
fn reviewer_repair_ownership_checks_configured_shared_legacy_and_rejects_email_only_spoofs() {
    if !crate::admission_audit::run_isolated(concat!(
        module_path!(),
        "::reviewer_repair_ownership_checks_configured_shared_legacy_and_rejects_email_only_spoofs"
    )) {
        return;
    }

    let env = orbit_common::EnvSnapshot::capture();
    let shared = CommitEmails {
        implementer: Some("shared-bot@example.com".to_string()),
        reviewer: Some("shared-bot@example.com".to_string()),
        recovery: Some("shared-bot@example.com".to_string()),
        committer: Some("shared-bot@example.com".to_string()),
    };

    // 1. Configured reviewer + committer repair commit is recognized as owned.
    {
        let temp = initialized_git_repo();
        let repo = temp.path();
        let candidate = git_output(repo, &["rev-parse", "HEAD"]).unwrap();
        fs::write(repo.join("README.md"), "fixed\n").unwrap();
        let committed = orbit_engine::review_gate::commit_reviewer_repairs(
            &env,
            repo,
            "anthropic / haiku",
            "fix: repair [ORB-1]\n\nOrbit-Task: ORB-1\nOrbit-Review-Attempt: att-1",
            &shared,
        )
        .unwrap()
        .expect("repair commit");
        assert_eq!(committed.author, "orbit[haiku] <shared-bot@example.com>");
        assert_eq!(committed.committer, "orbit <shared-bot@example.com>");

        let owned = orbit_engine::review_gate::review_repair_at_head(
            &env,
            repo,
            &candidate,
            "att-1",
            "anthropic / haiku",
            &shared,
        )
        .unwrap();
        assert_eq!(owned.map(|c| c.commit), Some(committed.commit));
    }

    // 2. Historical orbit.invalid and legacy orbit.local repairs remain recognized
    //    even after workspace custom emails are configured.
    for (author_email, committer_email) in [
        ("reviewer@orbit.invalid", "orbit@orbit.invalid"),
        ("claude-reviewer@orbit.local", "orbit@orbit.local"),
    ] {
        let temp = initialized_git_repo();
        let repo = temp.path();
        let candidate = git_output(repo, &["rev-parse", "HEAD"]).unwrap();
        let repair_sha = raw_commit(
            repo,
            "README.md",
            "legacy-fix\n",
            ("orbit[haiku]", author_email),
            ("orbit", committer_email),
            "fix: legacy repair [ORB-1]\n\nOrbit-Task: ORB-1\nOrbit-Review-Attempt: att-2",
        );
        let owned = orbit_engine::review_gate::review_repair_at_head(
            &env,
            repo,
            &candidate,
            "att-2",
            "claude / haiku",
            &shared,
        )
        .unwrap();
        assert_eq!(
            owned.map(|c| c.commit),
            Some(repair_sha),
            "{author_email} / {committer_email}"
        );
    }

    // 3. Email match alone NEVER grants reviewer ownership.
    for (case, author_name, committer_name, message) in [
        (
            "human sharing reviewer email with matching trailer",
            "Daniel",
            "orbit",
            "fix: human edit [ORB-1]\n\nOrbit-Review-Attempt: att-3",
        ),
        (
            "different reviewer model sharing email",
            "orbit[opus]",
            "orbit",
            "fix: other model [ORB-1]\n\nOrbit-Review-Attempt: att-3",
        ),
        (
            "same model and shared email without review attempt trailer",
            "orbit[haiku]",
            "orbit",
            "feat: implementer or recovery commit [ORB-1]\n\nOrbit-Task: ORB-1",
        ),
        (
            "human committer with matching author and trailer",
            "orbit[haiku]",
            "Daniel",
            "fix: manual commit [ORB-1]\n\nOrbit-Review-Attempt: att-3",
        ),
    ] {
        let temp = initialized_git_repo();
        let repo = temp.path();
        let candidate = git_output(repo, &["rev-parse", "HEAD"]).unwrap();
        raw_commit(
            repo,
            "README.md",
            "spoof\n",
            (author_name, "shared-bot@example.com"),
            (committer_name, "shared-bot@example.com"),
            message,
        );
        let owned = orbit_engine::review_gate::review_repair_at_head(
            &env,
            repo,
            &candidate,
            "att-3",
            "anthropic / haiku",
            &shared,
        )
        .unwrap();
        assert!(owned.is_none(), "must refuse ownership for {case}");
    }
}

#[test]
fn squash_message_maps_roles_preserves_humans_and_deduplicates_without_rewriting_humans() {
    if !crate::admission_audit::run_isolated(concat!(
        module_path!(),
        "::squash_message_maps_roles_preserves_humans_and_deduplicates_without_rewriting_humans"
    )) {
        return;
    }

    let impl_email = "270255973+orbit-agent-01@users.noreply.github.com";
    let rev_email = "reviewer@example.org";
    let rec_email = "recovery@example.org";
    let orbit_email = "committer@example.org";

    let temp = initialized_git_repo();
    let repo = temp.path();
    let base = git_output(repo, &["rev-parse", "HEAD"]).unwrap();

    // 1. Implementer commit with configured email.
    raw_commit(
        repo,
        "a.txt",
        "1\n",
        ("orbit[gemini-helium-high]", impl_email),
        ("orbit", orbit_email),
        "feat: first [ORB-50]\n\nOrbit-Task: ORB-50",
    );
    // 2. Duplicate model authored under default orbit.invalid (must normalize and deduplicate).
    raw_commit(
        repo,
        "b.txt",
        "2\n",
        ("orbit[gemini-helium-high]", "implementer@orbit.invalid"),
        ("orbit", "orbit@orbit.invalid"),
        "feat: second [ORB-50]\n\nOrbit-Task: ORB-50",
    );
    // 3. Distinct implementer authored under legacy orbit.local.
    raw_commit(
        repo,
        "c.txt",
        "3\n",
        ("orbit[claude-opus-5-5]", "claude@orbit.local"),
        ("orbit", "orbit@orbit.local"),
        "feat: third [ORB-50]\n\nOrbit-Task: ORB-50",
    );
    // 4. Reviewer repair authored under legacy orbit.local.
    raw_commit(
        repo,
        "d.txt",
        "4\n",
        ("orbit[haiku]", "claude-reviewer@orbit.local"),
        ("orbit", "orbit@orbit.local"),
        "feat: repair [ORB-50]\n\nOrbit-Task: ORB-50\nOrbit-Review-Attempt: a1",
    );
    // 5. Recovery repair authored under legacy orbit.local.
    raw_commit(
        repo,
        "e.txt",
        "5\n",
        ("orbit[gpt-6.1-sol]", "orbit-recovery@orbit.local"),
        ("orbit", "orbit@orbit.local"),
        "feat: recovery [ORB-50]\n\nOrbit-Task: ORB-50\nOrbit-Recovery-Run: run-1",
    );
    // 6. Orbit-authored commit under legacy orbit.local.
    raw_commit(
        repo,
        "f.txt",
        "6\n",
        ("orbit", "orbit@orbit.local"),
        ("orbit", "orbit@orbit.local"),
        "feat: aggregate [ORB-50]\n\nOrbit-Task: ORB-50",
    );
    // 7. Human co-author with independent email AND human co-author whose email
    //    matches the configured implementer_email (must NOT be rewritten to orbit).
    raw_commit(
        repo,
        "g.txt",
        "7\n",
        ("Daniel", "daniel@example.com"),
        ("Daniel", "daniel@example.com"),
        &format!(
            "feat: human touch [ORB-50]\n\nOrbit-Task: ORB-50\n\
             Co-authored-by: Alex <{impl_email}>"
        ),
    );
    let head = git_output(repo, &["rev-parse", "HEAD"]).unwrap();

    let task = task_with_file(
        "ORB-50",
        "Multi-author delivery",
        "a.txt",
        "gemini-helium-high",
    );
    let all_four = pr_config_with(CommitEmails {
        implementer: Some(impl_email.to_string()),
        reviewer: Some(rev_email.to_string()),
        recovery: Some(rec_email.to_string()),
        committer: Some(orbit_email.to_string()),
    });
    let squash = orbit_engine::compose_squash_merge_message(
        &orbit_common::EnvSnapshot::capture(),
        repo,
        std::slice::from_ref(&task),
        &all_four,
        Some(&base),
        &head,
        500,
    );
    let rendered = format!("{}\n\n{}", squash.title, squash.body);
    validate(&rendered).expect("squash message meets standard");

    let co_authors: Vec<&str> = rendered
        .lines()
        .filter(|line| line.starts_with("Co-authored-by: "))
        .collect();
    assert_eq!(
        co_authors,
        vec![
            format!("Co-authored-by: orbit[gemini-helium-high] <{impl_email}>"),
            format!("Co-authored-by: orbit[claude-opus-5-5] <{impl_email}>"),
            format!("Co-authored-by: orbit[haiku] <{rev_email}>"),
            format!("Co-authored-by: orbit[gpt-6.1-sol] <{rec_email}>"),
            format!("Co-authored-by: orbit <{orbit_email}>"),
            format!("Co-authored-by: Alex <{impl_email}>"),
            "Co-authored-by: Daniel <daniel@example.com>".to_string(),
        ],
        "unexpected co-authors:\n{rendered}"
    );
    assert!(!rendered.contains("@orbit.local"), "{rendered}");
    assert!(!rendered.contains("@orbit.invalid"), "{rendered}");

    // Partial configuration: only implementer_email configured; unset roles keep
    // their <role>@orbit.invalid addresses.
    let partial = pr_config_with(CommitEmails {
        implementer: Some(impl_email.to_string()),
        ..CommitEmails::default()
    });
    let partial_squash = orbit_engine::compose_squash_merge_message(
        &orbit_common::EnvSnapshot::capture(),
        repo,
        std::slice::from_ref(&task),
        &partial,
        Some(&base),
        &head,
        501,
    );
    let partial_rendered = format!("{}\n\n{}", partial_squash.title, partial_squash.body);
    assert!(
        partial_rendered.contains(&format!(
            "Co-authored-by: orbit[gemini-helium-high] <{impl_email}>"
        )),
        "{partial_rendered}"
    );
    assert!(
        partial_rendered.contains("Co-authored-by: orbit[haiku] <reviewer@orbit.invalid>"),
        "{partial_rendered}"
    );
    assert!(
        partial_rendered.contains("Co-authored-by: orbit[gpt-6.1-sol] <recovery@orbit.invalid>"),
        "{partial_rendered}"
    );
    assert!(
        partial_rendered.contains("Co-authored-by: orbit <orbit@orbit.invalid>"),
        "{partial_rendered}"
    );
    assert!(
        partial_rendered.contains(&format!("Co-authored-by: Alex <{impl_email}>")),
        "{partial_rendered}"
    );
    assert!(
        partial_rendered.contains("Co-authored-by: Daniel <daniel@example.com>"),
        "{partial_rendered}"
    );
}

#[test]
fn squash_message_preserves_configured_override_overlapping_builtin_or_legacy_role_address() {
    if !crate::admission_audit::run_isolated(concat!(
        module_path!(),
        "::squash_message_preserves_configured_override_overlapping_builtin_or_legacy_role_address"
    )) {
        return;
    }

    let rev_email = "reviewer@example.org";
    let rec_email = "recovery@example.org";
    let orbit_email = "committer@example.org";

    // Case 1: configured implementer_email overlaps Reviewer's built-in
    // `reviewer@orbit.invalid` address while reviewer_email is separate.
    {
        let temp = initialized_git_repo();
        let repo = temp.path();
        let base = git_output(repo, &["rev-parse", "HEAD"]).unwrap();
        let overlap = "reviewer@orbit.invalid";

        // Implementer commit using the admitted overlapping address, carrying a
        // human co-author trailer at that same address.
        raw_commit(
            repo,
            "a.txt",
            "1\n",
            ("orbit[gemini]", overlap),
            ("orbit", orbit_email),
            &format!(
                "feat: impl [ORB-51]\n\nOrbit-Task: ORB-51\n\
                 Co-authored-by: Alex <{overlap}>"
            ),
        );
        // Duplicate model authored under default implementer@orbit.invalid must
        // normalize to the configured implementer address and deduplicate.
        raw_commit(
            repo,
            "b.txt",
            "2\n",
            ("orbit[gemini]", "implementer@orbit.invalid"),
            ("orbit", "orbit@orbit.invalid"),
            "feat: dup [ORB-51]\n\nOrbit-Task: ORB-51",
        );
        // Distinct historical implementer under legacy orbit.local normalizes to
        // the configured implementer address.
        raw_commit(
            repo,
            "c.txt",
            "3\n",
            ("orbit[claude-opus-5-5]", "claude@orbit.local"),
            ("orbit", "orbit@orbit.local"),
            "feat: other model [ORB-51]\n\nOrbit-Task: ORB-51",
        );
        // Historical reviewer under legacy orbit.local (not configured) still
        // normalizes to reviewer_email.
        raw_commit(
            repo,
            "d.txt",
            "4\n",
            ("orbit[haiku]", "claude-reviewer@orbit.local"),
            ("orbit", "orbit@orbit.local"),
            "feat: repair [ORB-51]\n\nOrbit-Task: ORB-51\nOrbit-Review-Attempt: a1",
        );
        // Historical recovery under legacy orbit.local normalizes to recovery_email.
        raw_commit(
            repo,
            "e.txt",
            "5\n",
            ("orbit[gpt-6.1-sol]", "orbit-recovery@orbit.local"),
            ("orbit", "orbit@orbit.local"),
            "feat: recovery [ORB-51]\n\nOrbit-Task: ORB-51\nOrbit-Recovery-Run: run-1",
        );
        // Historical Orbit author under legacy orbit.local normalizes to committer_email.
        raw_commit(
            repo,
            "f.txt",
            "6\n",
            ("orbit", "orbit@orbit.local"),
            ("orbit", "orbit@orbit.local"),
            "feat: aggregate [ORB-51]\n\nOrbit-Task: ORB-51",
        );
        // Human author sharing the overlapping built-in address stays untouched.
        raw_commit(
            repo,
            "g.txt",
            "7\n",
            ("Daniel", overlap),
            ("Daniel", overlap),
            "feat: human [ORB-51]\n\nOrbit-Task: ORB-51",
        );
        let head = git_output(repo, &["rev-parse", "HEAD"]).unwrap();

        let task = task_with_file("ORB-51", "Overlap builtin", "a.txt", "gemini");
        let emails = pr_config_with(CommitEmails {
            implementer: Some(overlap.to_string()),
            reviewer: Some(rev_email.to_string()),
            recovery: Some(rec_email.to_string()),
            committer: Some(orbit_email.to_string()),
        });
        let squash = orbit_engine::compose_squash_merge_message(
            &orbit_common::EnvSnapshot::capture(),
            repo,
            std::slice::from_ref(&task),
            &emails,
            Some(&base),
            &head,
            502,
        );
        let rendered = format!("{}\n\n{}", squash.title, squash.body);
        validate(&rendered).expect("squash message meets standard");

        let co_authors: Vec<&str> = rendered
            .lines()
            .filter(|line| line.starts_with("Co-authored-by: "))
            .collect();
        assert_eq!(
            co_authors,
            vec![
                format!("Co-authored-by: Alex <{overlap}>"),
                format!("Co-authored-by: orbit[gemini] <{overlap}>"),
                format!("Co-authored-by: orbit[claude-opus-5-5] <{overlap}>"),
                format!("Co-authored-by: orbit[haiku] <{rev_email}>"),
                format!("Co-authored-by: orbit[gpt-6.1-sol] <{rec_email}>"),
                format!("Co-authored-by: orbit <{orbit_email}>"),
                format!("Co-authored-by: Daniel <{overlap}>"),
            ],
            "unexpected co-authors:\n{rendered}"
        );
        assert!(!rendered.contains("@orbit.local"), "{rendered}");
    }

    // Case 2: configured implementer_email overlaps Reviewer's legacy
    // `claude-reviewer@orbit.local` address while reviewer_email is separate.
    {
        let temp = initialized_git_repo();
        let repo = temp.path();
        let base = git_output(repo, &["rev-parse", "HEAD"]).unwrap();
        let legacy_overlap = "claude-reviewer@orbit.local";

        raw_commit(
            repo,
            "a.txt",
            "1\n",
            ("orbit[gemini]", legacy_overlap),
            ("orbit", orbit_email),
            &format!(
                "feat: impl [ORB-52]\n\nOrbit-Task: ORB-52\n\
                 Co-authored-by: Alex <{legacy_overlap}>"
            ),
        );
        // Same model with built-in implementer@orbit.invalid normalizes to the
        // configured legacy address and deduplicates.
        raw_commit(
            repo,
            "b.txt",
            "2\n",
            ("orbit[gemini]", "implementer@orbit.invalid"),
            ("orbit", "orbit@orbit.invalid"),
            "feat: dup [ORB-52]\n\nOrbit-Task: ORB-52",
        );
        // Built-in reviewer@orbit.invalid (not configured) still normalizes to
        // reviewer_email.
        raw_commit(
            repo,
            "c.txt",
            "3\n",
            ("orbit[haiku]", "reviewer@orbit.invalid"),
            ("orbit", "orbit@orbit.invalid"),
            "feat: repair [ORB-52]\n\nOrbit-Task: ORB-52\nOrbit-Review-Attempt: a2",
        );
        let head = git_output(repo, &["rev-parse", "HEAD"]).unwrap();

        let task = task_with_file("ORB-52", "Overlap legacy", "a.txt", "gemini");
        let emails = pr_config_with(CommitEmails {
            implementer: Some(legacy_overlap.to_string()),
            reviewer: Some(rev_email.to_string()),
            recovery: Some(rec_email.to_string()),
            committer: Some(orbit_email.to_string()),
        });
        let squash = orbit_engine::compose_squash_merge_message(
            &orbit_common::EnvSnapshot::capture(),
            repo,
            std::slice::from_ref(&task),
            &emails,
            Some(&base),
            &head,
            503,
        );
        let rendered = format!("{}\n\n{}", squash.title, squash.body);
        validate(&rendered).expect("squash message meets standard");

        let co_authors: Vec<&str> = rendered
            .lines()
            .filter(|line| line.starts_with("Co-authored-by: "))
            .collect();
        assert_eq!(
            co_authors,
            vec![
                format!("Co-authored-by: Alex <{legacy_overlap}>"),
                format!("Co-authored-by: orbit[gemini] <{legacy_overlap}>"),
                format!("Co-authored-by: orbit[haiku] <{rev_email}>"),
            ],
            "unexpected co-authors:\n{rendered}"
        );
    }
}

#[test]
fn squash_message_normalizes_historical_model_free_identities_and_deduplicates() {
    if !crate::admission_audit::run_isolated(concat!(
        module_path!(),
        "::squash_message_normalizes_historical_model_free_identities_and_deduplicates"
    )) {
        return;
    }

    let impl_email = "claude-reviewer@orbit.local";
    let rev_email = "reviewer@example.org";
    let rec_email = "recovery@example.org";
    let orbit_email = "committer@example.org";

    let temp = initialized_git_repo();
    let repo = temp.path();
    let base = git_output(repo, &["rev-parse", "HEAD"]).unwrap();

    // Historical implementers (family and slug) and a historical recovery
    // co-author. Their emails are not configured, so each becomes `orbit` at
    // the effective role address and duplicates collapse.
    raw_commit(
        repo,
        "a.txt",
        "1\n",
        ("codex", "codex@orbit.local"),
        ("orbit", "orbit@orbit.local"),
        "feat: historical implementer [ORB-53]\n\nOrbit-Task: ORB-53\n\
         Co-authored-by: gemini <gemini@orbit.local>\n\
         Co-authored-by: grok <grok@orbit.local>\n\
         Co-authored-by: orbit-recovery <orbit-recovery@orbit.local>",
    );
    // Historical reviewers, as an author and a co-author trailer, normalize
    // to one model-free reviewer identity.
    raw_commit(
        repo,
        "b.txt",
        "2\n",
        ("codex-reviewer", "codex-reviewer@orbit.local"),
        ("orbit", "orbit@orbit.local"),
        "feat: historical reviewer [ORB-53]\n\nOrbit-Task: ORB-53\n\
         Co-authored-by: gemini-reviewer <gemini-reviewer@orbit.local>",
    );
    // A slug implementer and a current model-free recovery both meet an
    // identity already produced above.
    raw_commit(
        repo,
        "c.txt",
        "3\n",
        ("orbit", "recovery@orbit.invalid"),
        ("orbit", "orbit@orbit.invalid"),
        "feat: current recovery [ORB-53]\n\nOrbit-Task: ORB-53\n\
         Co-authored-by: my-custom-agent <my-custom-agent@orbit.local>",
    );
    // Current Orbit and implementer identities. The legacy committer address
    // normalizes to committer_email; the default implementer address takes
    // the configured overlap.
    raw_commit(
        repo,
        "d.txt",
        "4\n",
        ("orbit[gemini]", "implementer@orbit.invalid"),
        ("orbit", "orbit@orbit.invalid"),
        "feat: current implementer [ORB-53]\n\nOrbit-Task: ORB-53\n\
         Co-authored-by: orbit <orbit@orbit.local>",
    );
    // The same model written at the configured overlap deduplicates. A
    // current reviewer at an unconfigured legacy address keeps its model.
    raw_commit(
        repo,
        "e.txt",
        "5\n",
        ("orbit[haiku]", "codex-reviewer@orbit.local"),
        ("orbit", "orbit@orbit.invalid"),
        &format!(
            "feat: current reviewer [ORB-53]\n\nOrbit-Task: ORB-53\n\
             Co-authored-by: orbit[gemini] <{impl_email}>"
        ),
    );
    // A current recovery keeps its model. An Orbit name at the configured
    // overlap stays on that address instead of moving to the reviewer role.
    raw_commit(
        repo,
        "f.txt",
        "6\n",
        ("orbit[haiku]", impl_email),
        ("orbit", orbit_email),
        "feat: model recovery [ORB-53]\n\nOrbit-Task: ORB-53\n\
         Co-authored-by: orbit[gpt-6.1-sol] <orbit-recovery@orbit.local>",
    );
    // The historical reviewer name at the configured overlap stays written:
    // a configured address wins over historical normalization.
    raw_commit(
        repo,
        "g.txt",
        "7\n",
        ("claude-reviewer", impl_email),
        ("orbit", orbit_email),
        "feat: configured historical name [ORB-53]\n\nOrbit-Task: ORB-53",
    );
    // Humans at a built-in role address, an unconfigured legacy address and
    // the configured overlap stay as written.
    raw_commit(
        repo,
        "h.txt",
        "8\n",
        ("Daniel", "reviewer@orbit.invalid"),
        ("Daniel", "reviewer@orbit.invalid"),
        &format!(
            "feat: humans [ORB-53]\n\nOrbit-Task: ORB-53\n\
             Co-authored-by: Alex <codex-reviewer@orbit.local>\n\
             Co-authored-by: Sam <{impl_email}>"
        ),
    );
    // A non-role orbit.invalid address is not a historical role identity.
    raw_commit(
        repo,
        "i.txt",
        "9\n",
        ("orbit[claude-opus-5-5]", "agent@orbit.invalid"),
        ("orbit", "orbit@orbit.invalid"),
        "feat: other local part [ORB-53]\n\nOrbit-Task: ORB-53",
    );
    let head = git_output(repo, &["rev-parse", "HEAD"]).unwrap();

    let task = task_with_file("ORB-53", "Historical identities", "a.txt", "codex");
    let emails = pr_config_with(CommitEmails {
        implementer: Some(impl_email.to_string()),
        reviewer: Some(rev_email.to_string()),
        recovery: Some(rec_email.to_string()),
        committer: Some(orbit_email.to_string()),
    });
    let squash = orbit_engine::compose_squash_merge_message(
        &orbit_common::EnvSnapshot::capture(),
        repo,
        std::slice::from_ref(&task),
        &emails,
        Some(&base),
        &head,
        504,
    );
    let rendered = format!("{}\n\n{}", squash.title, squash.body);
    validate(&rendered).expect("squash message meets standard");

    let co_authors: Vec<&str> = rendered
        .lines()
        .filter(|line| line.starts_with("Co-authored-by: "))
        .collect();
    assert_eq!(
        co_authors,
        vec![
            format!("Co-authored-by: orbit <{impl_email}>"),
            format!("Co-authored-by: orbit <{rec_email}>"),
            format!("Co-authored-by: orbit <{rev_email}>"),
            format!("Co-authored-by: orbit <{orbit_email}>"),
            format!("Co-authored-by: orbit[gemini] <{impl_email}>"),
            format!("Co-authored-by: orbit[haiku] <{rev_email}>"),
            format!("Co-authored-by: orbit[gpt-6.1-sol] <{rec_email}>"),
            format!("Co-authored-by: orbit[haiku] <{impl_email}>"),
            format!("Co-authored-by: claude-reviewer <{impl_email}>"),
            "Co-authored-by: Alex <codex-reviewer@orbit.local>".to_string(),
            format!("Co-authored-by: Sam <{impl_email}>"),
            "Co-authored-by: Daniel <reviewer@orbit.invalid>".to_string(),
            "Co-authored-by: orbit[claude-opus-5-5] <agent@orbit.invalid>".to_string(),
        ],
        "unexpected co-authors:\n{rendered}"
    );
    assert!(
        !rendered.contains("codex@orbit.local")
            && !rendered.contains("gemini@orbit.local")
            && !rendered.contains("grok@orbit.local")
            && !rendered.contains("orbit-recovery@orbit.local")
            && !rendered.contains("gemini-reviewer@orbit.local")
            && !rendered.contains("my-custom-agent@orbit.local"),
        "historical role addresses must be normalized:\n{rendered}"
    );
}

#[test]
fn squash_message_preserves_mixed_case_human_name_matching_historical_local_part() {
    if !crate::admission_audit::run_isolated(concat!(
        module_path!(),
        "::squash_message_preserves_mixed_case_human_name_matching_historical_local_part"
    )) {
        return;
    }

    let impl_email = "implementer@example.org";
    let rev_email = "reviewer@example.org";
    let rec_email = "recovery@example.org";
    let orbit_email = "committer@example.org";

    let temp = initialized_git_repo();
    let repo = temp.path();
    let base = git_output(repo, &["rev-parse", "HEAD"]).unwrap();

    // A human author named Claude at the legacy implementer address. The
    // historical writer emitted the lowercase name `claude`, so this display
    // name is not a historical model-free identity.
    raw_commit(
        repo,
        "a.txt",
        "1\n",
        ("Claude", "claude@orbit.local"),
        ("Claude", "claude@orbit.local"),
        "feat: human author [ORB-54]\n\nOrbit-Task: ORB-54",
    );
    // The same mixed-case identity supplied through an existing trailer,
    // beside a trailer-only mixed-case human at another legacy address.
    let trailer_head = raw_commit(
        repo,
        "b.txt",
        "2\n",
        ("orbit[gemini]", impl_email),
        ("orbit", orbit_email),
        "feat: trailer humans [ORB-54]\n\nOrbit-Task: ORB-54\n\
         Co-authored-by: Claude <claude@orbit.local>\n\
         Co-authored-by: Codex <codex@orbit.local>",
    );
    // The genuine lowercase historical implementer at the same address.
    let historical_head = raw_commit(
        repo,
        "c.txt",
        "3\n",
        ("claude", "claude@orbit.local"),
        ("orbit", "orbit@orbit.local"),
        "feat: historical implementer [ORB-54]\n\nOrbit-Task: ORB-54",
    );
    let head = git_output(repo, &["rev-parse", "HEAD"]).unwrap();

    let task = task_with_file("ORB-54", "Mixed-case humans", "a.txt", "gemini");
    let unconfigured = pr_config_with(CommitEmails {
        implementer: Some(impl_email.to_string()),
        reviewer: Some(rev_email.to_string()),
        recovery: Some(rec_email.to_string()),
        committer: Some(orbit_email.to_string()),
    });
    let squash = orbit_engine::compose_squash_merge_message(
        &orbit_common::EnvSnapshot::capture(),
        repo,
        std::slice::from_ref(&task),
        &unconfigured,
        Some(&base),
        &head,
        505,
    );
    let rendered = format!("{}\n\n{}", squash.title, squash.body);
    validate(&rendered).expect("squash message meets standard");

    let co_authors: Vec<&str> = rendered
        .lines()
        .filter(|line| line.starts_with("Co-authored-by: "))
        .collect();
    assert_eq!(
        co_authors,
        vec![
            "Co-authored-by: Claude <claude@orbit.local>".to_string(),
            "Co-authored-by: Codex <codex@orbit.local>".to_string(),
            format!("Co-authored-by: orbit[gemini] <{impl_email}>"),
            format!("Co-authored-by: orbit <{impl_email}>"),
        ],
        "unexpected co-authors:\n{rendered}"
    );

    // Configuring the legacy address itself preserves every name at it as
    // written, including the genuinely lowercase historical name. That name
    // shares the mixed-case human's address, so the case-insensitive trailer
    // deduplication keeps only the first spelling; a lost configured bypass
    // would instead surface as a distinct rewritten `orbit` trailer.
    let configured = pr_config_with(CommitEmails {
        implementer: Some("claude@orbit.local".to_string()),
        reviewer: Some(rev_email.to_string()),
        recovery: Some(rec_email.to_string()),
        committer: Some(orbit_email.to_string()),
    });
    let configured_squash = orbit_engine::compose_squash_merge_message(
        &orbit_common::EnvSnapshot::capture(),
        repo,
        std::slice::from_ref(&task),
        &configured,
        Some(&base),
        &head,
        506,
    );
    let configured_rendered = format!("{}\n\n{}", configured_squash.title, configured_squash.body);
    validate(&configured_rendered).expect("squash message meets standard");

    let configured_co_authors: Vec<&str> = configured_rendered
        .lines()
        .filter(|line| line.starts_with("Co-authored-by: "))
        .collect();
    assert_eq!(
        configured_co_authors,
        vec![
            "Co-authored-by: Claude <claude@orbit.local>".to_string(),
            "Co-authored-by: Codex <codex@orbit.local>".to_string(),
            format!("Co-authored-by: orbit[gemini] <{impl_email}>"),
        ],
        "unexpected co-authors:\n{configured_rendered}"
    );

    // Isolated to the historical commit alone, the configured bypass keeps
    // the lowercase name as written instead of rewriting it to `orbit`.
    let isolated_squash = orbit_engine::compose_squash_merge_message(
        &orbit_common::EnvSnapshot::capture(),
        repo,
        std::slice::from_ref(&task),
        &configured,
        Some(&trailer_head),
        &historical_head,
        507,
    );
    let isolated_rendered = format!("{}\n\n{}", isolated_squash.title, isolated_squash.body);
    let isolated_co_authors: Vec<&str> = isolated_rendered
        .lines()
        .filter(|line| line.starts_with("Co-authored-by: "))
        .collect();
    assert_eq!(
        isolated_co_authors,
        vec!["Co-authored-by: claude <claude@orbit.local>".to_string()],
        "unexpected co-authors:\n{isolated_rendered}"
    );
}
