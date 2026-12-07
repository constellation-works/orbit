use crate::workflow::run::is_github_rate_limit_failure;

#[test]
fn graphql_and_rest_rate_limits_on_delivery_actions_match() {
    assert!(is_github_rate_limit_failure(
        "pr_open",
        "execution failed: private automation VCS PR list failed: \
         GraphQL: API rate limit already exceeded for user ID 270255973."
    ));
    assert!(is_github_rate_limit_failure(
        "pr_open",
        "execution failed: private automation VCS PR list failed: \
         GraphQL: API rate limit already exceeded for installation ID 42."
    ));
    assert!(is_github_rate_limit_failure(
        "pr_complete",
        "auto_fix_stopped: pull request #42 cannot be repaired automatically \
         (execution failed: private automation VCS PR list failed: \
          GraphQL: API rate limit already exceeded for user ID 270255973.); \
         no repair agent runs"
    ));
    assert!(is_github_rate_limit_failure(
        "pr_complete",
        "execution failed: private automation VCS workflow prerequisite read \
         repos/o/r failed: gh: API rate limit exceeded for user ID 270255973. (HTTP 403)"
    ));
    assert!(is_github_rate_limit_failure(
        "pr_complete",
        "execution failed: private automation VCS workflow prerequisite read \
         repos/o/r failed: gh: API rate limit exceeded for installation ID 42. (HTTP 429)"
    ));
    assert!(is_github_rate_limit_failure(
        "pr_complete",
        "execution failed: private automation VCS workflow prerequisite read \
         repos/o/r failed: gh: You have exceeded a secondary rate limit. (HTTP 429)"
    ));
}

#[test]
fn non_delivery_quoted_unauthenticated_and_unrelated_errors_do_not_match() {
    assert!(!is_github_rate_limit_failure(
        "pr_open",
        "required validation 'cargo test' did not pass on candidate head: \
         GraphQL: API rate limit already exceeded for user ID 270255973."
    ));
    assert!(!is_github_rate_limit_failure(
        "work",
        "execution failed: private automation VCS PR list failed: \
         GraphQL: API rate limit already exceeded for user ID 270255973."
    ));
    assert!(!is_github_rate_limit_failure(
        "review_reconciliation_validate",
        "execution failed: private automation VCS PR list failed: \
         GraphQL: API rate limit already exceeded for user ID 270255973."
    ));
    assert!(!is_github_rate_limit_failure(
        "pr_open",
        "execution failed: private automation VCS PR list failed: \
         GraphQL: API rate limit already exceeded for 203.0.113.9."
    ));
    assert!(!is_github_rate_limit_failure(
        "pr_open",
        "execution failed: private automation VCS PR list failed: \
         GraphQL: API rate limit already exceeded for user ID ."
    ));
    assert!(!is_github_rate_limit_failure(
        "pr_open",
        "execution failed: private automation VCS PR list failed: quota exceeded"
    ));
    assert!(!is_github_rate_limit_failure(
        "pr_open",
        "execution failed: private automation VCS PR list failed: \
         GraphQL: Something went wrong while executing your query."
    ));
}
