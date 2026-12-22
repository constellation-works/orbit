use orbit_common::OrbitError;
use serde_json::json;
use std::path::Path;

use crate::context::ClaimExecutionContext;
use crate::executor::automation::vcs::candidate::Identity;
use crate::executor::automation::vcs::candidate::checkout::Observation;
use crate::executor::automation::vcs::candidate::claim::validation::claimed_base_ref_for_tests;
use crate::git::Reader;

struct ReadOnly<'a> {
    base_ref: &'a str,
    dirty: bool,
}

impl Reader for ReadOnly<'_> {
    fn revision(&self, path: &Path, reference: &str) -> Result<String, OrbitError> {
        assert_eq!(path, Path::new("checkout"));
        Ok(match reference {
            "HEAD" => "candidate",
            name if name == self.base_ref => "base",
            _ => panic!("unexpected ref {reference}"),
        }
        .into())
    }

    fn status(&self, _: &Path) -> Result<Vec<u8>, OrbitError> {
        Ok(if self.dirty { vec![0xff, 0] } else { vec![] })
    }

    fn changed_paths(&self, _: &Path, _: &str, _: &str) -> Result<Vec<String>, OrbitError> {
        panic!("a claim summary reads no changed paths")
    }

    fn remote_ref(&self, _: &Path, _: &str, _: &str) -> Result<Option<String>, OrbitError> {
        panic!("a claim summary reads no remote ref")
    }
}

// No host or writer. The base and the judgment must remain usable after the
// reader and checkout have gone out of scope.
fn assert_read_only_summary(context: &ClaimExecutionContext, base_ref: &str) {
    let path = Path::new("checkout");
    let tasks = std::slice::from_ref(&context.task_id);
    let base;
    let summary = {
        let mut reader = ReadOnly {
            base_ref,
            dirty: false,
        };
        base = reader.revision(path, base_ref).unwrap();
        assert!(
            Observation::new(&reader, path, "stale")
                .verify("candidate")
                .is_err()
        );
        reader.dirty = true;
        assert!(
            Observation::new(&reader, path, "candidate")
                .verify("candidate")
                .is_err()
        );
        reader.dirty = false;
        Observation::new(&reader, path, "candidate")
            .verify("candidate")
            .unwrap();
        Identity::new("candidate", Some(&base), &context.run_id, tasks).judged("passed")
    };
    assert_eq!(summary.revision(), "candidate");
    assert_eq!(summary.base(), Some("base"));
    assert_eq!(summary.run_id(), "run");
    assert_eq!(summary.tasks(), ["task"]);
    assert_eq!(summary.decision(), "passed");
}

// Admission: combinatorial pure ref-selection logic. The public claim action
// refuses invalid sync modes during observation, before its red-base hold
// path; it cannot expose this helper's former silent error-to-local fallback.
#[test]
fn claimed_base_ref_preserves_valid_refs_and_propagates_invalid_modes() {
    for ship_mode in ["local", "pr", "unknown"] {
        let context = ClaimExecutionContext {
            footprint: vec![],
            workspace_id: String::new(),
            task_id: "task".into(),
            claim_id: String::new(),
            machine_id: String::new(),
            run_id: "run".into(),
            ship_mode: ship_mode.into(),
            base_branch: "origin/main".into(),
            landing_branch: "main".into(),
            required_commands: vec![],
        };
        for (input, expected) in [
            (json!({"base_sync": " local "}), Some("main")),
            (json!({"base_sync": "remote"}), Some("origin/main")),
            (json!({"base_sync": ""}), Some("origin/main")),
            (json!({"base_sync": "unknown"}), None),
            (
                json!({}),
                match ship_mode {
                    "local" => Some("main"),
                    "pr" => Some("origin/main"),
                    _ => None,
                },
            ),
        ] {
            let result = claimed_base_ref_for_tests(&context, &input);
            match expected {
                Some(expected) => {
                    let selected = result.unwrap();
                    assert_eq!(selected, expected);
                    assert_read_only_summary(&context, &selected);
                }
                None => assert!(
                    result.is_err(),
                    "invalid input must not select a local base"
                ),
            }
        }
    }
}
