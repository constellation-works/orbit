//! The `name[:weight]` pool grammar, admitted once for configuration,
//! `orbit config set` and CLI overrides alike [ORB-12604].

use orbit_types::identity::{Crew, CrewAssignment};
use std::collections::BTreeMap;

use crate::canonical_crew_pool;

const SETTING: &str = "workflow.medium_complexity_crews";

fn crews() -> BTreeMap<String, Crew> {
    ["grok", "opus", "sol", "terra"]
        .into_iter()
        .map(|name| {
            (
                name.to_string(),
                Crew {
                    name: name.to_string(),
                    assignment: CrewAssignment {
                        model: format!("{name}-model"),
                        provider: "claude".to_string(),
                        effort: None,
                    },
                    description: None,
                    tags: Vec::new(),
                    env: Vec::new(),
                    enabled: true,
                    vision: true,
                },
            )
        })
        .collect()
}

fn pool(entries: &[&str]) -> Result<Vec<String>, String> {
    let entries: Vec<String> = entries.iter().map(ToString::to_string).collect();
    canonical_crew_pool(&entries, &crews(), SETTING)
        .map(|pool| pool.to_setting_value())
        .map_err(|error| error.to_string())
}

#[test]
fn malformed_pools_name_the_setting_they_came_from() {
    for (entries, expected) in [
        (vec!["grok:50", "terra"], "all bare crew names"),
        (vec!["grok", "terra:50"], "all bare crew names"),
        (vec!["grok:50", "grok:20"], "more than once"),
        (vec!["grok:-1"], "non-negative whole number"),
        (vec!["grok:2.5"], "non-negative whole number"),
        (vec!["grok:"], "non-negative whole number"),
        (vec!["grok:70", "terra:"], "non-negative whole number"),
        (vec!["grok:0", "terra:0"], "weight above 0"),
        (vec![":50"], "non-empty crew names"),
        (vec!["missing:50"], "is not defined in [crews.*]"),
        (vec!["argon:50"], "built-in crew 'argon' was removed"),
        (vec!["argon"], "neon"),
        (
            vec!["gemini-flash"],
            "built-in crew 'gemini-flash' was removed",
        ),
        (vec!["gemini-flash:30"], "neon"),
    ] {
        let error = pool(&entries).expect_err(&format!("{entries:?} must be rejected"));
        assert!(error.contains(SETTING), "{error}");
        assert!(error.contains(expected), "{error}");
    }

    let mut custom = crews();
    custom.insert(
        "argon".to_string(),
        Crew {
            name: "argon".to_string(),
            assignment: CrewAssignment {
                model: "gemini-4-argon-high".to_string(),
                provider: "antigravity".to_string(),
                effort: None,
            },
            description: None,
            tags: Vec::new(),
            env: Vec::new(),
            enabled: true,
            vision: true,
        },
    );
    let accepted = canonical_crew_pool(&["argon:50".to_string()], &custom, SETTING)
        .expect("explicit custom [crews.argon] still works in pools");
    assert_eq!(accepted.to_setting_value(), vec!["argon:50"]);
}
