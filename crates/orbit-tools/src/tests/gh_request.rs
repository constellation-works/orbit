use crate::gh_request::{probe_limited_account, read_throttle};

#[test]
fn limited_account_extracts_graphql_and_rest_numeric_ids() {
    assert_eq!(
        probe_limited_account(
            "GraphQL: API rate limit already exceeded for user ID 270255973.",
            "user ID "
        )
        .as_deref(),
        Some("user ID 270255973")
    );
    assert_eq!(
        probe_limited_account(
            "GraphQL: API rate limit already exceeded for installation ID 42.",
            "installation ID "
        )
        .as_deref(),
        Some("installation ID 42")
    );
    assert_eq!(
        probe_limited_account(
            "gh: API rate limit exceeded for user ID 270255973. (HTTP 403)",
            "user ID "
        )
        .as_deref(),
        Some("user ID 270255973")
    );
    assert_eq!(
        probe_limited_account(
            "GraphQL: API rate limit already exceeded for 203.0.113.9.",
            "user ID "
        ),
        None
    );
    assert_eq!(
        probe_limited_account(
            "GraphQL: API rate limit already exceeded for user ID .",
            "user ID "
        ),
        None
    );
    assert_eq!(
        probe_limited_account("GraphQL: Something went wrong", "user ID "),
        None
    );
}

#[test]
fn read_throttle_attributes_graphql_and_rejects_unauthenticated_or_unrelated() {
    let graphql = read_throttle("GraphQL: API rate limit already exceeded for user ID 270255973.")
        .expect("GraphQL rate limit attributes user ID");
    assert_eq!(graphql.principal.as_deref(), Some("user ID 270255973"));

    let installation =
        read_throttle("GraphQL: API rate limit already exceeded for installation ID 42.")
            .expect("GraphQL rate limit attributes installation ID");
    assert_eq!(
        installation.principal.as_deref(),
        Some("installation ID 42")
    );

    assert_eq!(
        read_throttle("GraphQL: API rate limit already exceeded for 203.0.113.9."),
        None
    );
    assert_eq!(
        read_throttle("GraphQL: API rate limit already exceeded for user ID ."),
        None
    );
    assert_eq!(read_throttle("GraphQL: Something went wrong"), None);
}
