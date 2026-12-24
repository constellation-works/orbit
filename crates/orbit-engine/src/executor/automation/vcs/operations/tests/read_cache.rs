use orbit_tools::github_quota::FixtureGh;
use serde_json::{Value, json};
use std::time::Instant;

use crate::executor::automation::vcs::operations::read_cache::{
    IDENTITY_TTL, MAX_CACHED_READS, identities,
};

#[test]
fn rerun_snapshots_prune_expired_and_bound_fresh_worktree_identities() {
    let root = tempfile::tempdir().unwrap();
    let gh = FixtureGh::create(root.path(), false).unwrap();
    let env = orbit_common::EnvSnapshot::from_vars([
        (
            "PATH".to_owned(),
            format!("{}:/usr/bin:/bin", root.path().display()),
        ),
        ("HOME".to_owned(), root.path().display().to_string()),
    ]);
    let stale = root.path().join("gone");
    for full in [false, true] {
        let workspace = root.path().join(if full { "second" } else { "first" });
        std::fs::create_dir(&workspace).unwrap();
        {
            let mut cache = identities().lock().unwrap();
            if full {
                for index in cache.len()..MAX_CACHED_READS {
                    cache.insert(
                        root.path().join(index.to_string()),
                        (Instant::now(), Value::Null),
                    );
                }
            } else {
                cache.insert(stale.clone(), (Instant::now() - IDENTITY_TTL, Value::Null));
            }
        }
        // The provider answers {}, ending the public read just after identity lookup.
        let input = json!({"workspace_path":workspace,"pr":"42","head_sha":"a".repeat(40),
            "head_branch":"topic","base_branch":"main","accepted_base":"b".repeat(40),
            "deadline_ms":u64::MAX,"run_id":1,
            "roots":[{"job_id":2,"check":"ci","classification":"flaky","signature":"test"}]});
        crate::run_private_vcs_operation(&env, "ci.rerun_plan", &input).unwrap_err();
        let cache = identities().lock().unwrap();
        assert!(cache.contains_key(&workspace));
        assert!(!cache.contains_key(&stale));
        assert!(cache.len() <= MAX_CACHED_READS);
    }
    assert_eq!(gh.calls(), vec!["api repos/{owner}/{repo}"; 2]);
}
