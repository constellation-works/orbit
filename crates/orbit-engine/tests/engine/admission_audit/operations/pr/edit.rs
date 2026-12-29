//! The description and label edits of an open pull request, as `gh` receives them.

use orbit_engine::run_private_vcs_operation as run_private_operation;
use orbit_tools::github_quota::{
    self, GithubQuotaPolicy, GithubQuotaStore, RESOURCE_CORE, RESOURCE_GRAPHQL,
};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use super::test_support::{shell_quote, with_named_stub_path, write_executable};

const PATCH: [&str; 6] = [
    "api",
    "repos/{owner}/{repo}/pulls/42",
    "--method",
    "PATCH",
    "--silent",
    "--raw-field",
];

/// Run `operation` with `resource` exhausted for this host's credential.
fn run_exhausted(
    fixture: &Path,
    resource: &str,
    operation: &str,
    input: &Value,
) -> Result<Value, orbit_common::OrbitError> {
    let store = GithubQuotaStore::new(fixture.join(format!("quota-{operation}-{resource}")));
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let env = orbit_common::Env::capture();
    store.record_throttle(
        &GithubQuotaPolicy::default(),
        &github_quota::inherited_account_key(&env),
        resource,
        &orbit_common::ProviderReadThrottle {
            reset_epoch_seconds: Some(now + 300),
            ..Default::default()
        },
        now,
    );
    github_quota::with_scoped_guard(store, GithubQuotaPolicy::default(), || {
        run_private_operation(&env, operation, input)
    })
}

/// Both edits send each value as it is and spend the `core` quota only.
#[test]
fn pull_request_edits_send_raw_values_and_spend_core_quota() {
    with_named_stub_path(
        "pr edits",
        concat!(
            module_path!(),
            "::pull_request_edits_send_raw_values_and_spend_core_quota"
        ),
        |fixture| {
            // Each call's arguments, NUL-terminated; `gh pr` no longer works.
            let calls = fixture.join("calls");
            write_executable(
                &fixture.join("bin/gh"),
                &format!(
                    "#!/bin/sh\n[ \"$1\" != pr ] || exit 1\n[ \"$2\" != rate_limit ] || exit 1\n\
                     printf '%s\\0' \"$@\" >> {}\n",
                    shell_quote(&calls)
                ),
            );
            let sent = || {
                let text = fs::read_to_string(&calls).unwrap_or_default();
                let _ = fs::remove_file(&calls);
                text.split_terminator('\0')
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            };

            for body in ["@octocat wrote this", "First line\n\n- a = b\n@next"] {
                let input = json!({"pr": "42", "workspace_path": fixture, "body": body});
                run_exhausted(fixture, RESOURCE_GRAPHQL, "pr.edit_body", &input).unwrap();
                let mut expected = PATCH.map(str::to_string).to_vec();
                expected.push(format!("body={body}"));
                assert_eq!(sent(), expected);
            }

            let input = json!({
                "pr": "42", "workspace_path": fixture, "labels": ["area: a, b", "say \"hi\""],
            });
            let added = run_exhausted(fixture, RESOURCE_GRAPHQL, "pr.add_labels", &input).unwrap();
            assert_eq!(added["applied"], input["labels"]);
            // The label endpoint's POST adds; its PUT would replace.
            let expected = [
                "api",
                "repos/{owner}/{repo}/issues/42/labels",
                "--method",
                "POST",
                "--silent",
                "--raw-field",
                "labels[]=area: a, b",
                "--raw-field",
                "labels[]=say \"hi\"",
            ];
            assert!(sent().ends_with(&expected.map(str::to_string)));

            let body = json!({"pr": "42", "workspace_path": fixture, "body": "text"});
            run_exhausted(fixture, RESOURCE_CORE, "pr.edit_body", &body).unwrap_err();
            let refused = run_exhausted(fixture, RESOURCE_CORE, "pr.add_labels", &input).unwrap();
            assert_eq!(refused["applied"], json!([]));
            assert_eq!(sent(), Vec::<String>::new(), "no refused call is sent");
        },
    );
}
