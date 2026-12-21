//! A delivery rebase keeps the candidate's author and the configured Orbit
//! committer when the repository's Git user identity differs.
//!
//! The clean `git_rebase` path and the host continuation of a resolved
//! conflict (`rebase --continue`, then a follow-up onto a base that advanced
//! again) both record that committer only on the Git process. Local Git
//! identity settings stay as the fixture left them.

use orbit_types::workflow::CommitEmails;

use super::*;

const LOCAL_NAME: &str = "Local Operator";

const LOCAL_EMAIL: &str = "local@example.com";

const AUTHOR_NAME: &str = "orbit[gemini]";

const AUTHOR_EMAIL: &str = "implementer@example.com";

const CONFIGURED_COMMITTER: &str = "workflow@example.com";

const DEFAULT_COMMITTER: &str = "orbit@orbit.invalid";

fn set_repo_identity(repo: &Path) {
    git(repo, &["config", "user.name", LOCAL_NAME]);
    git(repo, &["config", "user.email", LOCAL_EMAIL]);
}

fn identities(repo: &Path, revision: &str) -> String {
    git(
        repo,
        &["log", "-1", "--format=%an <%ae>|%cn <%ce>", revision],
    )
}

fn local_config(repo: &Path) -> String {
    git(repo, &["config", "--local", "--list"])
}

fn configure_committer(host: &LifecycleHost, email: Option<&str>) {
    host.pr_config.lock().unwrap().conventions.commit_emails = CommitEmails {
        committer: email.map(str::to_string),
        ..CommitEmails::default()
    };
}

/// Commit `file` with an explicit author and committer, ignoring repository
/// `user.name` / `user.email`.
fn commit_as(
    repo: &Path,
    file: &str,
    contents: &str,
    author: (&str, &str),
    committer: (&str, &str),
) -> String {
    fs::write(repo.join(file), contents).unwrap();
    git(repo, &["add", "--", file]);
    let output = crate::git_test_support::command()
        .args(["commit", "-q", "-m", &format!("write {file}")])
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
    git(repo, &["rev-parse", "HEAD"])
}

fn candidate_on_divergent_repo(
    run_id: &str,
    candidate_file: &str,
    base_file: &str,
) -> PreparedRebase {
    PreparedRebase::with_edits(
        run_id,
        |checkout| {
            set_repo_identity(checkout);
            commit_as(
                checkout,
                candidate_file,
                "candidate\n",
                (AUTHOR_NAME, AUTHOR_EMAIL),
                ("orbit", CONFIGURED_COMMITTER),
            )
        },
        |repo| {
            set_repo_identity(repo);
            commit_file(repo, base_file, "target\n")
        },
    )
}

fn assert_rewritten_candidate(checkout: &Path, committer_email: &str) {
    assert_eq!(
        identities(checkout, "HEAD"),
        format!("{AUTHOR_NAME} <{AUTHOR_EMAIL}>|orbit <{committer_email}>")
    );
}

fn assert_base_keeps_repo_identity(checkout: &Path) {
    assert_eq!(
        identities(checkout, BASE),
        format!("{LOCAL_NAME} <{LOCAL_EMAIL}>|{LOCAL_NAME} <{LOCAL_EMAIL}>")
    );
}

fn clean_rebase_keeps_the_author_and_configured_committer() {
    let prepared =
        candidate_on_divergent_repo("jrun-rebase-committer", "candidate.txt", "base.txt");
    configure_committer(&prepared.host, Some(CONFIGURED_COMMITTER));
    let checkout = &prepared.checkout.path;
    let config_before = local_config(checkout);
    let rebased = prepared.rebase().expect("non-overlapping rebase");
    assert_eq!(rebased["decision"], "performed", "{rebased:#}");
    assert_ne!(prepared.head(), prepared.candidate);
    assert!(is_ancestor(checkout, &prepared.target, "HEAD"));
    assert_rewritten_candidate(checkout, CONFIGURED_COMMITTER);
    assert_base_keeps_repo_identity(checkout);
    assert_eq!(local_config(checkout), config_before);
    assert_eq!(read(checkout.join("candidate.txt")), "candidate\n");
}

fn clean_rebase_uses_the_default_committer_when_unset() {
    let prepared =
        candidate_on_divergent_repo("jrun-rebase-committer-default", "candidate.txt", "base.txt");
    let checkout = &prepared.checkout.path;
    let config_before = local_config(checkout);
    let rebased = prepared.rebase().expect("non-overlapping rebase");
    assert_eq!(rebased["decision"], "performed", "{rebased:#}");
    assert_rewritten_candidate(checkout, DEFAULT_COMMITTER);
    assert_eq!(local_config(checkout), config_before);
}

fn conflict_continuation_keeps_the_author_and_configured_committer() {
    let prepared =
        candidate_on_divergent_repo("jrun-rebase-committer-conflict", "README.md", "README.md");
    configure_committer(&prepared.host, Some(CONFIGURED_COMMITTER));
    let checkout = &prepared.checkout.path;
    let config_before = local_config(checkout);
    let conflict = stopped_conflict(&prepared);
    let host = prepared.with_provider("printf 'candidate and target\\n' > README.md");
    // The base advances with a non-overlapping commit while the conflict is
    // open, so continuation rebases onto that tip after `rebase --continue`.
    let advanced = commit_file(&prepared.fixture.repo, "extra.txt", "extra\n");
    let outcome = prepared
        .recover_conflict(&host, &conflict)
        .expect("checkpointed rebase is recovered");
    assert!(outcome.success, "{:?}", outcome.message);
    assert!(!rebase_in_progress(checkout));
    assert!(is_ancestor(checkout, &advanced, "HEAD"));
    assert_eq!(read(checkout.join("README.md")), "candidate and target\n");
    assert_rewritten_candidate(checkout, CONFIGURED_COMMITTER);
    assert_base_keeps_repo_identity(checkout);
    assert_eq!(local_config(checkout), config_before);
    assert_eq!(local_config(&prepared.fixture.repo), config_before);
}

#[test]
fn rebase_committer_contracts() {
    isolated_in(module_path!(), "rebase_committer_contracts", || {
        crate::git_fixture::run_scenarios(&[
            (
                "clean_rebase_keeps_the_author_and_configured_committer",
                clean_rebase_keeps_the_author_and_configured_committer,
            ),
            (
                "clean_rebase_uses_the_default_committer_when_unset",
                clean_rebase_uses_the_default_committer_when_unset,
            ),
            (
                "conflict_continuation_keeps_the_author_and_configured_committer",
                conflict_continuation_keeps_the_author_and_configured_committer,
            ),
        ]);
    });
}
