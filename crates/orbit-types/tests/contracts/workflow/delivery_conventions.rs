//! Readers of a delivery branch find its task under the workspace's
//! `branch.name_template`, and never a task whose id only prefixes it.

use orbit_types::task::names_task_delivery_pull_request;
use orbit_types::workflow::{
    ConventionTemplate, DEFAULT_BRANCH_PREFIX, DeliveryConventions, Placeholder,
    default_branch_template, missing_required_pr_fields,
};

fn is_orb_id(candidate: &str) -> bool {
    candidate
        .strip_prefix("ORB-")
        .is_some_and(|digits| !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()))
}

#[test]
fn branch_readers_find_the_task_under_default_and_custom_templates() {
    let default = default_branch_template();
    let custom = ConventionTemplate::parse_branch(
        "branch.name_template",
        "feature/{{ext.jira}}-{{task_id}}-{{hash}}",
    )
    .expect("custom template");
    let body = "Delivers ORB-10.";
    let cases = [
        (&default, "orbit/ORB-10-0123abcd"),
        (&custom, "feature/PROJ-7-ORB-10-0123abcd"),
        (&custom, "feature/-ORB-10-0123abcd"),
    ];
    for (template, branch) in cases {
        let owner = template.branch_task_id(branch, DEFAULT_BRANCH_PREFIX, &is_orb_id);
        assert_eq!(owner.as_deref(), Some("ORB-10"), "{branch}");
        assert!(
            template.branch_names_task(branch, DEFAULT_BRANCH_PREFIX, "ORB-10"),
            "{branch}"
        );
        assert!(
            !template.branch_names_task(branch, DEFAULT_BRANCH_PREFIX, "ORB-1"),
            "{branch}"
        );
        assert!(
            names_task_delivery_pull_request(template, branch, body, "ORB-10"),
            "{branch}"
        );
        assert!(
            !names_task_delivery_pull_request(template, branch, body, "ORB-1"),
            "{branch}"
        );
    }

    // A branch another template shapes is not this template's delivery.
    for (template, branch) in [
        (&default, "feature/PROJ-7-ORB-10-0123abcd"),
        (&custom, "orbit/ORB-10-0123abcd"),
    ] {
        assert_eq!(
            template.branch_task_id(branch, DEFAULT_BRANCH_PREFIX, &is_orb_id),
            None
        );
        assert!(
            !names_task_delivery_pull_request(template, branch, body, "ORB-10"),
            "{branch}"
        );
    }
}

fn assert_rendered_branch_owner(source: &str, external_ref: &str) {
    let template = ConventionTemplate::parse_branch("branch.name_template", source).unwrap();
    let branch = template.render(|placeholder| match placeholder {
        Placeholder::TaskId => "ORB-10".to_string(),
        Placeholder::Hash => "0123abcd".to_string(),
        Placeholder::ExternalRef(_) => external_ref.to_string(),
        _ => DEFAULT_BRANCH_PREFIX.to_string(),
    });
    assert_eq!(
        template
            .branch_task_id(&branch, DEFAULT_BRANCH_PREFIX, &is_orb_id)
            .as_deref(),
        Some("ORB-10"),
        "{branch}"
    );
    for (id, owns) in [("ORB-10", true), ("ORB-1", false)] {
        assert_eq!(
            template.branch_names_task(&branch, DEFAULT_BRANCH_PREFIX, id),
            owns,
            "{branch}: {id}"
        );
        assert_eq!(
            names_task_delivery_pull_request(
                &template,
                &branch,
                "Delivers ORB-10; follows ORB-1.",
                id
            ),
            owns,
            "{branch}: {id}"
        );
    }
}

#[test]
fn branch_readers_round_trip_an_adjacent_hash() {
    assert_rendered_branch_owner("feature/{{task_id}}{{hash}}", "");
}

#[test]
fn branch_readers_round_trip_an_alphanumeric_literal_after_the_task() {
    assert_rendered_branch_owner("feature/{{task_id}}0{{hash}}", "");
}

#[test]
fn branch_readers_ignore_a_sibling_token_in_an_external_ref() {
    assert_rendered_branch_owner("feature/{{ext.jira}}-{{task_id}}-{{hash}}", "X-ORB-1");
}

#[test]
fn branch_readers_round_trip_an_external_ref_suffix_containing_a_slash() {
    assert_rendered_branch_owner("feature/{{task_id}}-{{hash}}-{{ext.jira}}", "team/ISSUE-1");
}

#[test]
fn branch_readers_round_trip_an_external_ref_containing_a_slash_before_the_task() {
    assert_rendered_branch_owner("feature/{{ext.jira}}-{{task_id}}-{{hash}}", "team/ISSUE-1");
}

#[test]
fn branch_readers_round_trip_a_repeated_task_placeholder() {
    assert_rendered_branch_owner("feature/{{task_id}}/{{task_id}}-{{hash}}", "");
}

/// [ORB-24053] Under a repeated task placeholder, a branch whose occurrences
/// disagree named ORB-20 by capture while the exact matcher refused both ids,
/// so CI-failure routing attached it to a task it does not name. Every
/// captured owner must also own the branch exactly; disagreeing ids own none.
#[test]
fn branch_readers_refuse_disagreeing_repeated_task_ids() {
    let template = ConventionTemplate::parse_branch(
        "branch.name_template",
        "feature/{{task_id}}/{{task_id}}-{{hash}}",
    )
    .unwrap();
    let body = "Delivers ORB-10 and ORB-20.";
    for branch in [
        "feature/ORB-10/ORB-20-0123abcd",
        "feature/ORB-1/ORB-10-0123abcd",
        "feature/ORB-10/ORB-1-0123abcd",
    ] {
        assert_eq!(
            template.branch_task_id(branch, DEFAULT_BRANCH_PREFIX, &is_orb_id),
            None,
            "{branch}"
        );
        for id in ["ORB-1", "ORB-10", "ORB-20"] {
            assert!(
                !template.branch_names_task(branch, DEFAULT_BRANCH_PREFIX, id),
                "{branch}: {id}"
            );
            assert!(
                !names_task_delivery_pull_request(&template, branch, body, id),
                "{branch}: {id}"
            );
        }
    }
}

#[test]
fn pr_required_fields_validate_missing_commented_combined_placeholder_and_multiline_bodies() {
    let fields: Vec<String> = ["Cases", "Coverage", "Cost", "Validation"]
        .into_iter()
        .map(String::from)
        .collect();

    // Unconfigured workspaces perform no field validation.
    assert!(missing_required_pr_fields("## Task\n\nNo fields here.\n", &[]).is_empty());

    // Outcome 1 (e.g. default Orbit body without evidence lines): all four missing.
    let orbit_default_body = "\
## Task

ORB-38396 — Update evidence handling

## Execution Summary

<details>
<summary>Click to expand</summary>

Outcome: success
Changes:
- Updated handler.

</details>

## Validation

- Not reported

## Branch Freshness

- Base ref: `agent-main`
";
    assert_eq!(
        missing_required_pr_fields(orbit_default_body, &fields),
        fields
    );

    // Outcome 2 (commented-out template examples and fenced samples): ignored, all four missing.
    let commented_and_fenced = "\
<!--
Cases: example case
Coverage: example coverage
Cost: example cost
Validation: example validation
-->
<!-- Cases: inline comment -->

```markdown
Cases: fenced sample
Coverage: fenced sample
Cost: fenced sample
Validation: fenced sample
```

~~~text
Cases: tilde fenced sample
~~~

> Cases: quoted sample should not match
## Validation: heading should not match
";
    assert_eq!(
        missing_required_pr_fields(commented_and_fenced, &fields),
        fields
    );

    // Outcome 3 (combined fields on the Cases line): only Cases is matched.
    let combined_line = "\
## Test evidence

Cases: 3 parser tests; Coverage: all paths; Cost: <1s; Validation: cargo test
";
    assert_eq!(
        missing_required_pr_fields(combined_line, &fields),
        vec!["Coverage", "Cost", "Validation"]
    );

    // Placeholders and empty values are rejected.
    for placeholder_body in [
        "Cases: \nCoverage: TBD\nCost: N/A\nValidation: Not reported\n",
        "Cases: <!-- cases -->\nCoverage: <coverage>\nCost: [TODO]\nValidation: {{validation}}\n",
        "Cases: -\nCoverage: ...\nCost: none\nValidation: TODO: fill later\n",
        "Cases: *pending*\nCoverage: `tbd`\nCost: —\nValidation: ???\n",
    ] {
        assert_eq!(
            missing_required_pr_fields(placeholder_body, &fields),
            fields,
            "{placeholder_body}"
        );
    }

    // The external checker compares the literal prefix before the first colon.
    let decorated = "- Cases: tests\n**Coverage**: all\n`Cost`: 1s\n_Validation:_ passed";
    assert_eq!(missing_required_pr_fields(decorated, &fields), fields);
    let joined = "Cases: tests<!-- hidden\nline -->Coverage: parser\nCost: 1s\nValidation: passed";
    assert_eq!(
        missing_required_pr_fields(joined, &fields),
        vec!["Coverage"]
    );

    let completed = "\
## Test evidence

<!-- keep comments out of the parsed fields -->
Cases: 4 offline fixtures covering missing, commented, combined and placeholder bodies.
Coverage: parser, config admission, pr_open draft/refuse, and draft recovery.
Cost: <1s offline unit and integration tests ($0 external API).
Validation: `cargo test -p orbit-cli -p orbit-types --test contracts` passed.
";
    assert!(missing_required_pr_fields(completed, &fields).is_empty());
}

#[test]
fn implement_instruction_carries_required_fields_and_preserves_unconfigured_none() {
    let default = DeliveryConventions::default();
    assert_eq!(default.implement_instruction(), None);

    let fields_only = DeliveryConventions {
        required_fields: vec![
            "Cases".into(),
            "Coverage".into(),
            "Cost".into(),
            "Validation".into(),
        ],
        ..DeliveryConventions::default()
    };
    let text = fields_only
        .implement_instruction()
        .expect("required_fields emits instruction");
    for needle in [
        "Required pull request fields",
        "`Cases: <value>`",
        "`Coverage: <value>`",
        "`Cost: <value>`",
        "`Validation: <value>`",
        "never combine multiple keys on one line",
        "execution summary",
    ] {
        assert!(text.contains(needle), "missing {needle:?} in {text}");
    }
    assert!(!text.contains("pr-sections.json"), "{text}");

    let both = DeliveryConventions {
        required_sections: vec!["Test evidence".into()],
        required_fields: vec!["Cases".into(), "Validation".into()],
        ..DeliveryConventions::default()
    };
    let combined = both
        .implement_instruction()
        .expect("sections and fields emit instruction");
    assert!(combined.contains("Pull request sections"), "{combined}");
    assert!(combined.contains("pr-sections.json"), "{combined}");
    assert!(
        combined.contains("Required pull request fields"),
        "{combined}"
    );
    assert!(combined.contains("`Cases: <value>`"), "{combined}");
    assert!(combined.contains("`Validation: <value>`"), "{combined}");
}
