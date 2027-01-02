//! Workspace delivery conventions through the public `pr_open` action: a body
//! template read at the base revision, agent-filled sections from the task
//! artifact, the required-section gap, and the screenshot section published
//! from the task's evidence ref.

use orbit_common::security::release::sha256_hex;
use orbit_engine::RunLifecycle;
use orbit_types::task::names_task_delivery_pull_request;
use orbit_types::workflow::{
    DeliveryConventions, MissingSectionPolicy, PR_SECTION_GAP_EVENT, PR_SECTIONS_ARTIFACT,
    PrBodyTemplateSource, ScreenshotSection, default_branch_template,
};

use super::*;

const TEMPLATE_PATH: &str = ".github/PULL_REQUEST_TEMPLATE.md";

const TEMPLATE: &str = "## Summary\n\n{{title}} ({{task_id}})\n\n## Risk\n\n<!-- describe the risk -->\n\n## Rollback\n\n<!-- how to roll back -->\n";

/// A tilde line sits inside a backtick fence. The `Rollback` heading after the
/// fence closes is still a real, required section.
const TILDE_IN_BACKTICK_FENCE: &str =
    "## Summary\n\n{{title}}\n\n```text\n~~~\n```\n\n## Rollback\n\n<!-- required rollback -->\n";

/// The fenced sample is a four-backtick block holding a three-backtick line,
/// which is shorter, and a tilde line, which is another kind, plus a `Risk`
/// heading. The sample stays literal, the real `Risk` heading takes the filled
/// content, and the real `Rollback` heading is still required.
const FENCED_SAMPLE_HEADINGS: &str = "## Summary\n\n{{title}}\n\n````markdown\n```\n~~~\n## Risk\n<!-- sample risk -->\n```\n````\n\n## Risk\n\n<!-- describe the risk -->\n\n## Rollback\n\n<!-- how to roll back -->\n";

const EVIDENCE_REF: &str = "refs/orbit/evidence/T-LANDING";

const SCREENSHOTS: [&str; 3] = [
    "screenshots/a-dark-1440-before.png",
    "screenshots/a-dark-1440-after.png",
    "screenshots/a-dark-375.png",
];

/// A candidate rebased onto a base carrying the repository template, whose
/// own commit rewrites that template: only the base revision may publish.
fn templated(sandbox: &Path, policy: MissingSectionPolicy) -> (Fixture, DeliveryHost) {
    let mut fx = Fixture::new(sandbox);
    fx.commit_on_base(TEMPLATE_PATH, TEMPLATE);
    fx.rebase_candidate();
    fx.candidate = fx.commit(TEMPLATE_PATH, "## Candidate rewrite {{title}}\n");
    let host = DeliveryHost::new(&fx.repo, TaskStatus::InProgress);
    host.set_conventions(DeliveryConventions {
        pr_body: Some(PrBodyTemplateSource::Repository),
        agent_sections: vec!["Risk".into()],
        required_sections: vec!["Rollback".into()],
        missing_section: policy,
        labels: vec!["corp".into()],
        reviewers: vec!["octo".into()],
        ..DeliveryConventions::default()
    });
    host.put_artifact(
        TASK_ID,
        PR_SECTIONS_ARTIFACT,
        r#"{"sections": {"risk": "Low: one fixture file."}}"#,
    );
    (fx, host)
}

fn gap_notes(host: &DeliveryHost) -> Vec<String> {
    host.history(TASK_ID)
        .into_iter()
        .filter(|entry| entry.event == PR_SECTION_GAP_EVENT)
        .filter_map(|entry| entry.note)
        .collect()
}

#[test]
fn pr_open_renders_the_base_template_and_drafts_an_unfilled_required_section() {
    isolated(
        "conventions::pr_open_renders_the_base_template_and_drafts_an_unfilled_required_section",
        |sandbox| {
            let (fx, host) = templated(sandbox, MissingSectionPolicy::Draft);
            let opened = open_ok(&fx, &host);
            assert_eq!(opened["pr_created"], true);
            assert_eq!(opened["draft"], true);
            assert_eq!(opened["missing_required_sections"], json!(["Rollback"]));
            let body = fx.forge_state("pr-body").unwrap();
            assert!(
                body.starts_with(&format!(
                    "## Summary\n\nLand the reviewed candidate ({TASK_ID})\n\n## Risk\n\nLow: one fixture file.\n\n## Rollback\n\n> **Missing required section.**"
                )),
                "{body}"
            );
            assert!(!body.contains("describe the risk"), "{body}");
            assert!(!body.contains("Candidate rewrite"), "{body}");
            assert!(!body.contains("{{"), "{body}");
            assert!(fx.forge_state("pr-draft").is_some());
            assert_eq!(fx.forge_lines("pr-labels"), ["corp"]);
            assert_eq!(fx.forge_lines("pr-reviewers"), ["octo"]);
            let notes = gap_notes(&host);
            assert_eq!(notes.len(), 1, "{notes:?}");
            assert!(
                notes[0].contains("`Rollback`") && notes[0].contains("draft"),
                "{notes:?}"
            );
            // The note renders the typed decision, which binds the gap to the
            // exact body the create published.
            let [gap] = host.section_gap_decisions(TASK_ID).try_into().unwrap();
            assert_eq!(gap.missing_sections, ["Rollback"]);
            assert_eq!(gap.action, MissingSectionPolicy::Draft);
            assert_eq!(gap.run_id, RUN_ID);
            let published = fs::read_to_string(fx.forge.join("pr-body")).unwrap();
            let publication = gap.publication.as_ref().unwrap();
            assert_eq!(
                Some(publication.head_branch.as_str()),
                fx.forge_state("pr-head").as_deref()
            );
            assert_eq!(publication.body_sha256, sha256_hex(published.as_bytes()));

            // Without conventions the same candidate opens ready, unlabelled.
            let (fx, host) = fx_host(sandbox);
            let opened = open_ok(&fx, &host);
            assert_eq!(opened["draft"], false);
            assert!(fx.forge_state("pr-draft").is_none());
            assert!(fx.forge_state("pr-labels").is_none());
            assert!(gap_notes(&host).is_empty());
        },
    );
}

#[test]
fn pr_open_refuses_an_unfilled_required_section_or_an_unknown_template_placeholder() {
    isolated(
        "conventions::pr_open_refuses_an_unfilled_required_section_or_an_unknown_template_placeholder",
        |sandbox| {
            let (fx, host) = templated(sandbox, MissingSectionPolicy::Refuse);
            let error = action(
                &host,
                "pr_open",
                &fx.open_input(&fx.candidate, &fx.base_sha),
            )
            .unwrap_err()
            .to_string();
            assert!(
                error.contains("pr_required_section_missing") && error.contains("`Rollback`"),
                "{error}"
            );
            assert!(!fx.forge_calls().iter().any(|call| call == "pr create"));
            let notes = gap_notes(&host);
            assert!(
                notes.iter().any(|note| note.contains("refuses")),
                "{notes:?}"
            );
            // A refusal publishes nothing, so it binds no publication.
            let [gap] = host.section_gap_decisions(TASK_ID).try_into().unwrap();
            assert_eq!(gap.action, MissingSectionPolicy::Refuse);
            assert_eq!(gap.missing_sections, ["Rollback"]);
            assert_eq!(gap.publication, None);

            let mut fx = Fixture::new(sandbox);
            fx.commit_on_base(TEMPLATE_PATH, "## Summary\n\n{{ticket}}\n");
            fx.rebase_candidate();
            let host = DeliveryHost::new(&fx.repo, TaskStatus::InProgress);
            host.set_conventions(DeliveryConventions {
                pr_body: Some(PrBodyTemplateSource::Repository),
                ..DeliveryConventions::default()
            });
            let error = action(
                &host,
                "pr_open",
                &fx.open_input(&fx.candidate, &fx.base_sha),
            )
            .unwrap_err()
            .to_string();
            assert!(
                error.contains("pr.body_template") && error.contains("{{ticket}}"),
                "{error}"
            );
            assert!(!fx.forge_calls().iter().any(|call| call == "pr create"));
        },
    );
}

/// A repository template whose `Rollback` heading is the one required section,
/// with no filled content behind it. `Risk` is an optional agent section.
fn unfilled_template(
    sandbox: &Path,
    template: &str,
    policy: MissingSectionPolicy,
) -> (Fixture, DeliveryHost) {
    let mut fx = Fixture::new(sandbox);
    fx.commit_on_base(TEMPLATE_PATH, template);
    fx.rebase_candidate();
    let host = DeliveryHost::new(&fx.repo, TaskStatus::InProgress);
    host.set_conventions(DeliveryConventions {
        pr_body: Some(PrBodyTemplateSource::Repository),
        agent_sections: vec!["Risk".into()],
        required_sections: vec!["Rollback".into()],
        missing_section: policy,
        ..DeliveryConventions::default()
    });
    (fx, host)
}

#[test]
fn pr_open_drafts_for_a_required_heading_after_a_tilde_line_in_a_backtick_fence() {
    isolated(
        "conventions::pr_open_drafts_for_a_required_heading_after_a_tilde_line_in_a_backtick_fence",
        |sandbox| {
            let (fx, host) = unfilled_template(
                sandbox,
                TILDE_IN_BACKTICK_FENCE,
                MissingSectionPolicy::Draft,
            );
            let opened = open_ok(&fx, &host);
            assert_eq!(opened["draft"], true, "{opened}");
            assert_eq!(opened["missing_required_sections"], json!(["Rollback"]));
            let body = fx.forge_state("pr-body").unwrap();
            assert!(
                body.contains("## Rollback\n\n> **Missing required section.**"),
                "{body}"
            );
            assert!(!body.contains("required rollback"), "{body}");
            assert!(fx.forge_state("pr-draft").is_some());
            let notes = gap_notes(&host);
            assert_eq!(notes.len(), 1, "{notes:?}");
            assert!(
                notes[0].contains("`Rollback`") && notes[0].contains("draft"),
                "{notes:?}"
            );
            // The note renders the typed decision, which binds the gap to the
            // exact body the create published.
            let [gap] = host.section_gap_decisions(TASK_ID).try_into().unwrap();
            assert_eq!(gap.missing_sections, ["Rollback"]);
            assert_eq!(gap.action, MissingSectionPolicy::Draft);
            assert_eq!(gap.run_id, RUN_ID);
            let published = fs::read_to_string(fx.forge.join("pr-body")).unwrap();
            let publication = gap.publication.as_ref().unwrap();
            assert_eq!(
                Some(publication.head_branch.as_str()),
                fx.forge_state("pr-head").as_deref()
            );
            assert_eq!(publication.body_sha256, sha256_hex(published.as_bytes()));
        },
    );
}

#[test]
fn pr_open_refuses_for_a_required_heading_after_a_tilde_line_in_a_backtick_fence() {
    isolated(
        "conventions::pr_open_refuses_for_a_required_heading_after_a_tilde_line_in_a_backtick_fence",
        |sandbox| {
            let (fx, host) = unfilled_template(
                sandbox,
                TILDE_IN_BACKTICK_FENCE,
                MissingSectionPolicy::Refuse,
            );
            let error = action(
                &host,
                "pr_open",
                &fx.open_input(&fx.candidate, &fx.base_sha),
            )
            .unwrap_err()
            .to_string();
            assert!(
                error.contains("pr_required_section_missing") && error.contains("`Rollback`"),
                "{error}"
            );
            assert!(!fx.forge_calls().iter().any(|call| call == "pr create"));
            let notes = gap_notes(&host);
            assert!(
                notes.iter().any(|note| note.contains("refuses")),
                "{notes:?}"
            );
            // A refusal publishes nothing, so it binds no publication.
            let [gap] = host.section_gap_decisions(TASK_ID).try_into().unwrap();
            assert_eq!(gap.action, MissingSectionPolicy::Refuse);
            assert_eq!(gap.missing_sections, ["Rollback"]);
            assert_eq!(gap.publication, None);
        },
    );
}

#[test]
fn pr_open_keeps_fenced_sample_headings_literal_and_drafts_the_real_required_heading() {
    isolated(
        "conventions::pr_open_keeps_fenced_sample_headings_literal_and_drafts_the_real_required_heading",
        |sandbox| {
            let (fx, host) =
                unfilled_template(sandbox, FENCED_SAMPLE_HEADINGS, MissingSectionPolicy::Draft);
            host.put_artifact(
                TASK_ID,
                PR_SECTIONS_ARTIFACT,
                r#"{"sections": {"risk": "Low: one fixture file."}}"#,
            );
            let opened = open_ok(&fx, &host);
            assert_eq!(opened["missing_required_sections"], json!(["Rollback"]));
            let body = fx.forge_state("pr-body").unwrap();
            let sample = "````markdown\n```\n~~~\n## Risk\n<!-- sample risk -->\n```\n````";
            assert!(
                body.contains(&format!(
                    "{sample}\n\n## Risk\n\nLow: one fixture file.\n\n## Rollback\n\n> **Missing required section.**"
                )),
                "{body}"
            );
            assert!(!body.contains("describe the risk"), "{body}");
            assert!(!body.contains("how to roll back"), "{body}");
            assert_eq!(gap_notes(&host).len(), 1);
        },
    );
}

/// A repository template with no task placeholder still publishes the task
/// id, and that body is what supersession recognizes. Author and branch
/// checks stay in force, and a body with no whole-token id is left open.
#[test]
fn pr_open_publishes_task_identity_when_the_repository_template_omits_it() {
    isolated(
        "conventions::pr_open_publishes_task_identity_when_the_repository_template_omits_it",
        |sandbox| {
            let mut fx = Fixture::new(sandbox);
            fx.commit_on_base(TEMPLATE_PATH, "## Summary\n\n{{title}}\n");
            fx.rebase_candidate();
            fx.candidate = fx.commit(TEMPLATE_PATH, "## Candidate rewrite {{task_id}}\n");
            let host = DeliveryHost::new(&fx.repo, TaskStatus::InProgress);
            host.set_conventions(DeliveryConventions {
                pr_body: Some(PrBodyTemplateSource::Repository),
                signature: false,
                pr_orchestration_trailer: false,
                ..DeliveryConventions::default()
            });
            host.set_delivery_identity(&["orbit"], true);

            let identity = format!("<!-- orbit-delivery-task: {TASK_ID} -->");
            let rendered = format!("## Summary\n\nLand the reviewed candidate\n\n{identity}");
            let bare = "## Summary\n\nLand the reviewed candidate";
            let lookalike = format!(
                "## Summary\n\nLand the reviewed candidate\n\n<!-- orbit-delivery-task: {TASK_ID}0 -->"
            );
            let delivery_branch = format!("orbit/{TASK_ID}-0123abcd");
            let listed = json!([
                {
                    "number": 7,
                    "title": "Earlier",
                    "headRefName": delivery_branch,
                    "author": {"login": "orbit"},
                    "body": rendered,
                },
                {
                    "number": 8,
                    "title": "Human",
                    "headRefName": format!("orbit/{TASK_ID}-aaaaaaaa"),
                    "author": {"login": "alice"},
                    "body": rendered,
                },
                {
                    "number": 9,
                    "title": "Other branch",
                    "headRefName": format!("orbit/{TASK_ID}0-bbbbbbbb"),
                    "author": {"login": "orbit"},
                    "body": rendered,
                },
                {
                    "number": 10,
                    "title": "No identity",
                    "headRefName": format!("orbit/{TASK_ID}-cccccccc"),
                    "author": {"login": "orbit"},
                    "body": bare,
                },
                {
                    "number": 11,
                    "title": "Lookalike",
                    "headRefName": format!("orbit/{TASK_ID}-dddddddd"),
                    "author": {"login": "orbit"},
                    "body": lookalike,
                },
            ]);
            std::fs::write(fx.forge.join("open-prs.json"), listed.to_string()).unwrap();

            let opened = open_ok(&fx, &host);
            assert_eq!(opened["pr_created"], true, "{opened}");
            let body = fx.forge_state("pr-body").unwrap();
            assert_eq!(body, rendered);
            assert!(!body.contains("Candidate rewrite"), "{body}");
            assert!(!body.contains("{{"), "{body}");
            let branch = default_branch_template();
            assert!(names_task_delivery_pull_request(
                &branch,
                &delivery_branch,
                &body,
                TASK_ID
            ));
            assert!(
                !names_task_delivery_pull_request(&branch, BRANCH, &body, TASK_ID),
                "a branch the template does not name is not this delivery"
            );
            assert!(
                !names_task_delivery_pull_request(&branch, &delivery_branch, bare, TASK_ID),
                "template text alone does not name the task"
            );

            let closed = opened["closed_stale_pull_requests"].as_array().unwrap();
            assert_eq!(closed.len(), 1, "{opened}");
            assert_eq!(closed[0]["number"], "7", "{opened}");
            assert_eq!(closed[0]["task_id"], TASK_ID, "{opened}");
            assert_eq!(closed[0]["decision"], "closed", "{opened}");
            assert_eq!(
                fx.forge_calls()
                    .iter()
                    .filter(|call| *call == "pr close")
                    .count(),
                1,
                "only the earlier delivery pull request is closed: {:?}",
                fx.forge_calls()
            );
        },
    );
}

/// A tiny distinct PNG per name: the signature, then the name.
fn png(name: &str) -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    bytes.extend_from_slice(name.as_bytes());
    bytes
}

fn tag_ui(host: &DeliveryHost) {
    locked(&host.tasks).get_mut(TASK_ID).unwrap().tags = vec!["ui".into()];
}

/// [ORB-18351] acceptance criterion 7 asks for this delivery-boundary check:
/// a `ui` task's screenshots are committed to its permanent evidence ref, the
/// body's table pins that commit, a rerun reuses it, and the section stays
/// out of an untagged task's body and refs.
#[test]
fn pr_open_publishes_ui_screenshots_to_the_evidence_ref_and_renders_the_table() {
    isolated(
        "conventions::pr_open_publishes_ui_screenshots_to_the_evidence_ref_and_renders_the_table",
        |sandbox| {
            let (fx, host) = fx_host(sandbox);
            tag_ui(&host);
            for path in SCREENSHOTS {
                host.put_artifact_bytes(TASK_ID, path, &png(path));
            }
            host.put_artifact_bytes(TASK_ID, "screenshots/notes-dark-1440.txt", b"text");
            let opened = open_ok(&fx, &host);
            assert_eq!(opened["draft"], false, "{opened}");
            let commit = fx.remote_parse(EVIDENCE_REF);
            let files = fx.remote_git(&["ls-tree", "-r", "--name-only", &commit]);
            let mut expected = SCREENSHOTS.to_vec();
            expected.sort_unstable();
            assert_eq!(files.lines().collect::<Vec<_>>(), expected);
            for path in SCREENSHOTS {
                let size = fx.remote_git(&["cat-file", "-s", &format!("{commit}:{path}")]);
                assert_eq!(size, png(path).len().to_string(), "{path}");
            }

            let body = fx.forge_state("pr-body").unwrap();
            let url = |file: &str, width: u32| {
                format!(
                    "<img src=\"https://github.com/orbit/test/blob/{commit}/screenshots/{file}?raw=true\" width=\"{width}\" alt=\"{file}\">"
                )
            };
            let table = format!(
                "## Screenshots\n\n| | Before | After |\n|---|---|---|\n| a, 1440 | {} | {} |\n| a, 375 | — | {} |\n\n## Execution Summary",
                url("a-dark-1440-before.png", 420),
                url("a-dark-1440-after.png", 420),
                url("a-dark-375.png", 200),
            );
            assert!(body.contains(&table), "{body}");
            assert!(!body.contains("notes-dark"), "{body}");
            assert!(!body.contains(EVIDENCE_REF), "images link by sha: {body}");

            // A rerun with the same artifacts reuses the evidence commit.
            open_ok(&fx, &host);
            assert_eq!(fx.remote_parse(EVIDENCE_REF), commit);
            assert_eq!(fx.remote_git(&["rev-list", "--count", EVIDENCE_REF]), "1");

            // Changed artifacts chain a new commit onto it; the old stays reachable.
            host.put_artifact_bytes(TASK_ID, SCREENSHOTS[2], &png("retaken"));
            open_ok(&fx, &host);
            assert_eq!(fx.remote_parent(EVIDENCE_REF), commit);

            // An untagged task under `auto` and any task under `off` render
            // the same body and push no evidence ref.
            let bodies = [ScreenshotSection::Auto, ScreenshotSection::Off].map(|section| {
                let (fx, host) = fx_host(sandbox);
                host.set_conventions(DeliveryConventions {
                    screenshot_section: section,
                    ..DeliveryConventions::default()
                });
                if section == ScreenshotSection::Off {
                    tag_ui(&host);
                }
                host.put_artifact_bytes(TASK_ID, SCREENSHOTS[0], &png(SCREENSHOTS[0]));
                open_ok(&fx, &host);
                assert_eq!(fx.remote_git(&["for-each-ref", "refs/orbit/evidence"]), "");
                assert!(!fx.forge_calls().iter().any(|call| call == "repo view"));
                fx.forge_state("pr-body").unwrap()
            });
            assert_eq!(bodies[0], bodies[1]);
            assert!(!bodies[0].contains("Screenshots"), "{}", bodies[0]);
        },
    );
}

/// With `auto` enabled for a `ui` task, no screenshots are an optional section
/// under either missing-section policy. The body stays ready and no gap is
/// recorded.
#[test]
fn pr_open_does_not_block_when_a_ui_task_has_no_screenshots() {
    isolated(
        "conventions::pr_open_does_not_block_when_a_ui_task_has_no_screenshots",
        |sandbox| {
            for policy in [MissingSectionPolicy::Draft, MissingSectionPolicy::Refuse] {
                let (fx, host) = fx_host(sandbox);
                host.set_conventions(DeliveryConventions {
                    screenshot_section: ScreenshotSection::Auto,
                    missing_section: policy,
                    ..DeliveryConventions::default()
                });
                tag_ui(&host);
                let opened = open_ok(&fx, &host);
                assert_eq!(opened["pr_created"], true, "{opened}");
                assert_eq!(opened["draft"], false, "{policy:?}: {opened}");
                assert_eq!(opened["missing_required_sections"], json!([]));
                let body = fx.forge_state("pr-body").unwrap();
                assert!(
                    body.contains("## Screenshots\n\nNo screenshots attached."),
                    "{body}"
                );
                assert!(gap_notes(&host).is_empty());
                assert_eq!(fx.remote_git(&["for-each-ref", "refs/orbit/evidence"]), "");
            }
        },
    );
}

/// Attached screenshots still fill a template heading or append after a
/// template that has no screenshots heading.
#[test]
fn pr_open_fills_a_template_screenshots_heading_with_attached_shots() {
    isolated(
        "conventions::pr_open_fills_a_template_screenshots_heading_with_attached_shots",
        |sandbox| {
            let identity = format!("<!-- orbit-delivery-task: {TASK_ID} -->");
            for (template, expected) in [
                (
                    "## Summary\n\n{{title}}\n\n## Screenshots\n\n<!-- shots -->\n\n## Notes\n\nkeep\n",
                    "## Summary\n\nLand the reviewed candidate\n\n## Screenshots\n\n| | Before | After |",
                ),
                (
                    "## Summary\n\n{{title}}\n",
                    "## Summary\n\nLand the reviewed candidate\n\n## Screenshots\n\n| | Before | After |",
                ),
            ] {
                let mut fx = Fixture::new(sandbox);
                fx.commit_on_base(TEMPLATE_PATH, template);
                fx.rebase_candidate();
                let host = DeliveryHost::new(&fx.repo, TaskStatus::InProgress);
                host.set_conventions(DeliveryConventions {
                    pr_body: Some(PrBodyTemplateSource::Repository),
                    signature: false,
                    pr_orchestration_trailer: false,
                    ..DeliveryConventions::default()
                });
                tag_ui(&host);
                host.put_artifact_bytes(TASK_ID, SCREENSHOTS[2], &png(SCREENSHOTS[2]));
                let opened = open_ok(&fx, &host);
                assert_eq!(opened["draft"], false, "{opened}");
                let body = fx.forge_state("pr-body").unwrap();
                assert!(body.starts_with(expected), "{body}");
                assert!(body.contains("| a, 375 | — | <img "), "{body}");
                assert!(!body.contains("<!-- shots -->"), "{body}");
                assert_eq!(
                    body.contains("## Notes\n\nkeep"),
                    template.contains("Notes")
                );
                assert!(body.ends_with(&format!("\n\n{identity}")), "{body}");
            }
        },
    );
}

/// Reproduce a resumed required-section gap through the provider boundary.
#[test]
fn pr_open_recovers_only_section_gap_drafts_on_resume() {
    isolated(
        "conventions::pr_open_recovers_only_section_gap_drafts_on_resume",
        |sandbox| {
            for case in [
                "recovered",
                "configured",
                "manual",
                "missing",
                "ready_failure",
                "edit_failure",
                "human_after_failure",
                "other_reason",
                "legacy",
                "legacy_quoted",
                "edited",
            ] {
                let (fx, host) = fx_host(sandbox);
                host.set_conventions(DeliveryConventions {
                    agent_sections: vec!["Rollback".into()],
                    required_sections: vec!["Rollback".into()],
                    screenshot_section: if case == "other_reason" {
                        ScreenshotSection::Off
                    } else {
                        ScreenshotSection::Auto
                    },
                    draft: case == "configured",
                    ..DeliveryConventions::default()
                });
                if case != "other_reason" {
                    tag_ui(&host);
                } else {
                    host.put_artifact(
                        TASK_ID,
                        PR_SECTIONS_ARTIFACT,
                        r#"{"sections":{"Rollback":"The change can be reverted."}}"#,
                    );
                }
                assert_eq!(open_ok(&fx, &host)["draft"], case != "other_reason");
                if case == "other_reason" {
                    fx.write_forge("pr-draft", "");
                }
                let original_body = fx.forge_state("pr-body").unwrap();
                if case.starts_with("legacy") {
                    // History and body as a build before the typed decision
                    // published them: only the body's note marks the gap.
                    host.as_legacy_section_gap_history();
                }
                let edited_body = match case {
                    "manual" => Some("Human draft body".to_string()),
                    // A quoted sample of the note is not an unfilled section.
                    "legacy_quoted" => Some(format!(
                        "## Human notes\n\n```markdown\n{original_body}\n```"
                    )),
                    // A human edit that keeps the note no longer matches the
                    // typed publication, and the prose cannot override it.
                    "edited" => Some(format!("{original_body}\n\nReviewer note.")),
                    _ => None,
                };
                if let Some(edited) = &edited_body {
                    fx.write_forge("pr-body", edited);
                }
                if case != "missing" && case != "other_reason" {
                    host.put_artifact(
                        TASK_ID,
                        PR_SECTIONS_ARTIFACT,
                        r#"{"sections":{"Rollback":"The change can be reverted."}}"#,
                    );
                    host.put_artifact_bytes(TASK_ID, SCREENSHOTS[2], &png(SCREENSHOTS[2]));
                }
                if case == "edit_failure" {
                    // A description that could not be replaced leaves a draft.
                    fx.write_forge("edit-failure", "");
                    let error = action_err(
                        &host,
                        "pr_open",
                        &fx.open_input(&fx.candidate, &fx.base_sha),
                    );
                    assert!(error.to_string().contains("Forbidden"), "{error}");
                    assert!(fx.forge_state("pr-draft").is_some());
                    assert_eq!(fx.forge_state("pr-body").unwrap(), original_body);
                    assert!(!fx.forge_calls().iter().any(|call| call == "pr ready"));

                    // The REST edit spends `core`: only a fresh answer that
                    // `core` is exhausted names its reset, never `graphql`'s.
                    fx.write_forge(
                        "edit-failure",
                        "gh: API rate limit exceeded for user ID 270255973. (HTTP 403)\n",
                    );
                    let now = u64::try_from(chrono::Utc::now().timestamp()).unwrap();
                    let (core_reset, graphql_reset) = (now + 600, now + 1_800);
                    let bucket = |remaining: u64, reset: u64| {
                        json!({
                            "limit": 5000,
                            "remaining": remaining,
                            "reset": reset,
                        })
                    };
                    for (core_left, known) in [(4_000, None), (0, Some(core_reset))] {
                        let resources = json!({
                            "core": bucket(core_left, core_reset),
                            "graphql": bucket(0, graphql_reset),
                        });
                        let limits = json!({"resources": resources}).to_string();
                        fx.write_forge("merge-quota-limit", limits);
                        let error = action_err(
                            &host,
                            "pr_open",
                            &fx.open_input(&fx.candidate, &fx.base_sha),
                        );
                        let throttle = error
                            .private_vcs_failure()
                            .and_then(|failure| failure.read_throttle.as_ref())
                            .unwrap_or_else(|| panic!("expected a typed throttle: {error}"));
                        assert_eq!(throttle.resource.as_deref(), Some("core"), "{error}");
                        assert_eq!(throttle.reset_epoch_seconds, known, "{error}");
                    }
                    continue;
                }
                if matches!(case, "ready_failure" | "human_after_failure") {
                    fx.write_forge("ready-failure", "");
                    let error = action_err(
                        &host,
                        "pr_open",
                        &fx.open_input(&fx.candidate, &fx.base_sha),
                    );
                    assert!(error.to_string().contains("forbidden"), "{error}");
                    assert!(fx.forge_state("pr-draft").is_some());
                    fs::remove_file(fx.forge.join("ready-failure")).unwrap();
                    if case == "human_after_failure" {
                        fx.write_forge("pr-body", "Human edit after failed ready");
                    }
                }
                let reused = open_ok(&fx, &host);
                assert_eq!(reused["pr_reused"], true);
                let ready = fx.forge_calls().iter().any(|call| call == "pr ready");
                assert_eq!(
                    ready,
                    matches!(
                        case,
                        "recovered" | "ready_failure" | "human_after_failure" | "legacy"
                    ),
                    "{case}: {:?}",
                    fx.forge_calls()
                );
                let decision = host
                    .history(TASK_ID)
                    .into_iter()
                    .rev()
                    .find(|entry| entry.event == orbit_types::workflow::PR_DRAFT_RECOVERY_EVENT)
                    .and_then(|entry| entry.decision)
                    .unwrap();
                let orbit_types::task::TaskDecision::PrDraftRecovery(record) = decision else {
                    panic!("{decision:?}")
                };
                use orbit_types::workflow::PrDraftRecoveryOutcome;
                assert_eq!(
                    record.outcome,
                    match case {
                        "configured" => PrDraftRecoveryOutcome::ConfiguredDraft,
                        "manual"
                        | "other_reason"
                        | "human_after_failure"
                        | "legacy_quoted"
                        | "edited" => PrDraftRecoveryOutcome::UnrelatedDraft,
                        "missing" => PrDraftRecoveryOutcome::MissingSections,
                        _ => PrDraftRecoveryOutcome::Ready,
                    },
                    "{case}"
                );
                let body = fx.forge_state("pr-body").unwrap();
                if matches!(case, "recovered" | "ready_failure" | "legacy") {
                    assert!(
                        body.contains("## Screenshots\n\n| | Before | After |"),
                        "{body}"
                    );
                    assert!(!body.contains("Missing required section"), "{body}");
                    assert!(fx.forge_state("pr-draft").is_none());
                    host.set_status(TASK_ID, TaskStatus::Review);
                    let completed = action_ok(&host, "pr_complete", &fx.complete_input());
                    assert_eq!(completed["merge"]["merged"], true, "{completed}");
                } else {
                    assert!(fx.forge_state("pr-draft").is_some(), "{case}");
                    assert_eq!(
                        body,
                        if case == "human_after_failure" {
                            "Human edit after failed ready"
                        } else {
                            edited_body.as_deref().unwrap_or(&original_body)
                        }
                    );
                    assert_eq!(
                        fx.forge_calls()
                            .iter()
                            .filter(|call| call.starts_with("PATCH "))
                            .count(),
                        usize::from(case == "human_after_failure"),
                        "{case}"
                    );
                }
            }
        },
    );
}

/// Task labels join the ones the pull request has; losing them costs no delivery.
#[test]
fn pr_open_adds_task_labels_and_survives_their_failure() {
    isolated(
        "conventions::pr_open_adds_task_labels_and_survives_their_failure",
        |sandbox| {
            for fails in [false, true] {
                let (fx, host) = fx_host(sandbox);
                host.set_conventions(DeliveryConventions {
                    labels: vec!["orbit".into()],
                    task_tag_labels: vec!["ui".into()],
                    ..DeliveryConventions::default()
                });
                tag_ui(&host);
                if fails {
                    fx.write_forge("label-failure", "");
                }
                let opened = open_ok(&fx, &host);
                assert_eq!(opened["pr_number"], "42", "{opened}");
                let labels = fx.forge_state("pr-labels").unwrap();
                if fails {
                    assert_eq!(opened["task_labels"]["applied"], json!([]));
                    assert_eq!(opened["task_labels"]["failed"][0]["label"], "ui");
                    assert_eq!(labels, "orbit");
                } else {
                    assert_eq!(opened["task_labels"]["applied"], json!(["ui"]));
                    assert_eq!(labels, "orbit\nui");
                }
            }
        },
    );
}

/// A task held for a person is published by its title and execution summary;
/// its description and criteria stay on the task, whatever the layout.
#[test]
fn pr_open_leaves_out_the_text_of_a_task_with_a_withheld_tag() {
    const DESCRIPTION: &str = "The description stays on the task.";
    const CRITERION: &str = "The criterion stays on the task.";
    const SUMMARY: &str = "Tightened the check.";
    isolated(
        "conventions::pr_open_leaves_out_the_text_of_a_task_with_a_withheld_tag",
        |sandbox| {
            for repository_template in [false, true] {
                for tag in ["Security", "ui-copy"] {
                    let mut fx = Fixture::new(sandbox);
                    if repository_template {
                        fx.commit_on_base(
                            TEMPLATE_PATH,
                            "{{title}}\n\n{{description}}\n\n{{acceptance_criteria}}\n\n\
                             {{execution_summary}}\n",
                        );
                        fx.rebase_candidate();
                    }
                    let host = DeliveryHost::new(&fx.repo, TaskStatus::InProgress);
                    host.set_conventions(DeliveryConventions {
                        pr_body: repository_template.then_some(PrBodyTemplateSource::Repository),
                        withheld_text_tags: vec!["security".into()],
                        ..DeliveryConventions::default()
                    });
                    host.set_delivery_identity(&["orbit"], true);
                    {
                        let mut tasks = locked(&host.tasks);
                        let task = tasks.get_mut(TASK_ID).unwrap();
                        task.tags = vec![tag.into()];
                        task.description = DESCRIPTION.into();
                        task.acceptance_criteria = vec![CRITERION.into()];
                        task.execution_summary = SUMMARY.into();
                    }
                    open_ok(&fx, &host);
                    let body = fx.forge_state("pr-body").unwrap();
                    let withheld = tag == "Security";
                    for text in [DESCRIPTION, CRITERION] {
                        assert_eq!(body.contains(text), !withheld, "{tag}: {body}");
                    }
                    for text in ["Land the reviewed candidate", SUMMARY] {
                        assert!(body.contains(text), "{tag}: {body}");
                    }
                }
            }
        },
    );
}

/// Historical external references are preserved but do not supply the PR's
/// task link, which uses the configured stable URL or the plain task ID.
#[test]
fn fresh_pr_task_links_use_stable_task_urls_or_plain_ids() {
    isolated(
        "conventions::fresh_pr_task_links_use_stable_task_urls_or_plain_ids",
        |sandbox| {
            for template in [None, Some("https://tasks.example/task/{task_id}")] {
                let (fx, host) = fx_host(sandbox);
                let historical = vec![
                    ExternalRef {
                        system: "other".into(),
                        id: "old".into(),
                        url: Some("https://unrelated.example/old".into()),
                    },
                    ExternalRef {
                        system: "github-pr".into(),
                        id: "12".into(),
                        url: Some("https://github.com/owner/repository/pull/12".into()),
                    },
                ];
                locked(&host.tasks).get_mut(TASK_ID).unwrap().external_refs = historical.clone();
                locked(&host.pr_config).task_url_template = template.map(String::from);
                let opened = open_ok(&fx, &host);
                assert_eq!(opened["pr_created"], true);
                let body = fx.forge_state("pr-body").unwrap();
                let expected = template.map_or_else(
                    || TASK_ID.to_string(),
                    |template| format!("[{TASK_ID}]({})", template.replace("{task_id}", TASK_ID)),
                );
                assert!(
                    body.starts_with(&format!("## Task\n\n{expected} —")),
                    "{body}"
                );
                assert!(!body.contains("https://unrelated.example/old"), "{body}");
                assert!(
                    !body.contains("https://github.com/owner/repository/pull/12"),
                    "{body}"
                );
                assert_eq!(host.get_task(TASK_ID).unwrap().external_refs, historical);
            }
        },
    );
}

fn evidence_fields() -> Vec<String> {
    ["Cases", "Coverage", "Cost", "Validation"]
        .into_iter()
        .map(String::from)
        .collect()
}

fn completed_evidence_summary() -> String {
    "\
Outcome: success
Changes:
- Added line-oriented field checks.
Cases: 4 offline fixtures reproducing missing, commented, combined and placeholder bodies.
Coverage: parser, config admission, pr_open draft/refuse, and draft recovery.
Cost: <1s offline tests.
Validation: cargo test -p orbit-cli -p orbit-engine --test engine pr_landing::conventions passed."
        .to_string()
}

#[test]
fn pr_open_checks_opt_in_fields_under_draft_and_refuse() {
    isolated(
        "conventions::pr_open_checks_opt_in_fields_under_draft_and_refuse",
        |sandbox| {
            check_evidence_followup(sandbox);

            // Unconfigured workspace is unchanged: missing evidence fields still open ready.
            let (fx, host) = fx_host(sandbox);
            let opened = open_ok(&fx, &host);
            assert_eq!(opened["draft"], false);
            assert!(opened.get("missing_required_fields").is_none());
            assert!(fx.forge_state("pr-draft").is_none());
            assert!(gap_notes(&host).is_empty());

            // Configured Draft policy catches missing fields on Orbit's generated body.
            let (fx, host) = fx_host(sandbox);
            host.set_conventions(DeliveryConventions {
                required_fields: evidence_fields(),
                missing_section: MissingSectionPolicy::Draft,
                ..DeliveryConventions::default()
            });
            let opened = open_ok(&fx, &host);
            assert_eq!(opened["draft"], true);
            assert_eq!(
                opened["missing_required_fields"],
                json!(["Cases", "Coverage", "Cost", "Validation"])
            );
            assert!(fx.forge_state("pr-draft").is_some());
            let notes = gap_notes(&host);
            assert_eq!(notes.len(), 1, "{notes:?}");
            for field in ["`Cases`", "`Coverage`", "`Cost`", "`Validation`"] {
                assert!(notes[0].contains(field), "{notes:?}");
            }
            let [gap] = host.section_gap_decisions(TASK_ID).try_into().unwrap();
            assert!(gap.missing_sections.is_empty());
            assert_eq!(gap.missing_fields, evidence_fields());
            assert_eq!(gap.action, MissingSectionPolicy::Draft);
            let published = fs::read_to_string(fx.forge.join("pr-body")).unwrap();
            let publication = gap.publication.as_ref().unwrap();
            assert_eq!(publication.body_sha256, sha256_hex(published.as_bytes()));

            // Combined fields on one line leave the remaining three keys missing.
            let (fx, host) = fx_host(sandbox);
            locked(&host.tasks)
                .get_mut(TASK_ID)
                .unwrap()
                .execution_summary =
                "Cases: 3 tests; Coverage: parser; Cost: <1s; Validation: cargo test".into();
            host.set_conventions(DeliveryConventions {
                required_fields: evidence_fields(),
                missing_section: MissingSectionPolicy::Draft,
                ..DeliveryConventions::default()
            });
            let opened = open_ok(&fx, &host);
            assert_eq!(opened["draft"], true);
            assert_eq!(
                opened["missing_required_fields"],
                json!(["Coverage", "Cost", "Validation"])
            );

            // Explicit PR bodies are also validated before ready publication.
            let (fx, host) = fx_host(sandbox);
            host.set_conventions(DeliveryConventions {
                required_fields: evidence_fields(),
                missing_section: MissingSectionPolicy::Draft,
                ..DeliveryConventions::default()
            });
            let mut explicit_input = fx.open_input(&fx.candidate, &fx.base_sha);
            explicit_input["body"] = json!("## Summary\n\nCases: TBD\n");
            let opened = action_ok(&host, "pr_open", &explicit_input);
            assert_eq!(opened["draft"], true);
            assert_eq!(
                opened["missing_required_fields"],
                json!(["Cases", "Coverage", "Cost", "Validation"])
            );

            // Configured Refuse policy refuses PR creation and names the missing fields.
            let (fx, host) = fx_host(sandbox);
            host.set_conventions(DeliveryConventions {
                required_fields: evidence_fields(),
                missing_section: MissingSectionPolicy::Refuse,
                ..DeliveryConventions::default()
            });
            let error = action(
                &host,
                "pr_open",
                &fx.open_input(&fx.candidate, &fx.base_sha),
            )
            .unwrap_err()
            .to_string();
            assert!(
                error.contains("pr_required_section_missing")
                    && error.contains("`Cases`")
                    && error.contains("`Validation`"),
                "{error}"
            );
            assert!(!fx.forge_calls().iter().any(|call| call == "pr create"));
            let [gap] = host.section_gap_decisions(TASK_ID).try_into().unwrap();
            assert_eq!(gap.action, MissingSectionPolicy::Refuse);
            assert_eq!(gap.missing_fields, evidence_fields());
            assert_eq!(gap.publication, None);

            // Complete multiline body opens ready with no gap recorded.
            let (fx, host) = fx_host(sandbox);
            locked(&host.tasks)
                .get_mut(TASK_ID)
                .unwrap()
                .execution_summary = completed_evidence_summary();
            host.set_conventions(DeliveryConventions {
                required_fields: evidence_fields(),
                missing_section: MissingSectionPolicy::Refuse,
                ..DeliveryConventions::default()
            });
            let opened = open_ok(&fx, &host);
            assert_eq!(opened["draft"], false);
            assert_eq!(opened["missing_required_fields"], json!([]));
            assert!(fx.forge_state("pr-draft").is_none());
            assert!(gap_notes(&host).is_empty());
        },
    );
}

#[test]
fn pr_open_recovers_matching_field_drafts_and_keeps_edits() {
    isolated(
        "conventions::pr_open_recovers_matching_field_drafts_and_keeps_edits",
        |sandbox| {
            for case in ["recovered", "still_missing", "human_edited", "manual_draft"] {
                let (fx, host) = fx_host(sandbox);
                host.set_conventions(DeliveryConventions {
                    required_fields: evidence_fields(),
                    missing_section: MissingSectionPolicy::Draft,
                    ..DeliveryConventions::default()
                });
                if case == "manual_draft" {
                    locked(&host.tasks)
                        .get_mut(TASK_ID)
                        .unwrap()
                        .execution_summary = completed_evidence_summary();
                    assert_eq!(open_ok(&fx, &host)["draft"], false);
                    fx.write_forge("pr-draft", "");
                    fx.write_forge("pr-body", "Human manual draft body");
                } else {
                    assert_eq!(open_ok(&fx, &host)["draft"], true);
                }
                let original_body = fx.forge_state("pr-body").unwrap();
                let edited_body = if case == "human_edited" {
                    let edited = format!("{original_body}\n\nHuman reviewer note.");
                    fx.write_forge("pr-body", &edited);
                    Some(edited)
                } else {
                    None
                };
                match case {
                    "recovered" | "human_edited" => {
                        locked(&host.tasks)
                            .get_mut(TASK_ID)
                            .unwrap()
                            .execution_summary = completed_evidence_summary();
                    }
                    "still_missing" => {
                        locked(&host.tasks)
                            .get_mut(TASK_ID)
                            .unwrap()
                            .execution_summary =
                            "Cases: 3 tests\nCoverage: parser\nCost: <1s\nValidation: TBD".into();
                    }
                    "manual_draft" => {}
                    _ => unreachable!(),
                }
                let reused = open_ok(&fx, &host);
                assert_eq!(reused["pr_reused"], true, "{case}");
                let decision = host
                    .history(TASK_ID)
                    .into_iter()
                    .rev()
                    .find(|entry| entry.event == orbit_types::workflow::PR_DRAFT_RECOVERY_EVENT)
                    .and_then(|entry| entry.decision)
                    .unwrap();
                let orbit_types::task::TaskDecision::PrDraftRecovery(record) = decision else {
                    panic!("{decision:?}")
                };
                use orbit_types::workflow::PrDraftRecoveryOutcome;
                assert_eq!(
                    record.outcome,
                    match case {
                        "recovered" => PrDraftRecoveryOutcome::Ready,
                        "still_missing" => PrDraftRecoveryOutcome::MissingSections,
                        "human_edited" | "manual_draft" => PrDraftRecoveryOutcome::UnrelatedDraft,
                        _ => unreachable!(),
                    },
                    "{case}"
                );
                let live_body = fx.forge_state("pr-body").unwrap();
                if case == "recovered" {
                    assert!(fx.forge_state("pr-draft").is_none());
                    assert!(
                        live_body.contains("Cases: 4 offline fixtures"),
                        "{live_body}"
                    );
                    host.set_status(TASK_ID, TaskStatus::Review);
                    let completed = action_ok(&host, "pr_complete", &fx.complete_input());
                    assert_eq!(completed["merge"]["merged"], true, "{completed}");
                } else {
                    assert!(fx.forge_state("pr-draft").is_some(), "{case}");
                    assert_eq!(
                        live_body,
                        edited_body.as_deref().unwrap_or(&original_body),
                        "{case}: human or existing draft body must be preserved"
                    );
                    assert!(
                        !fx.forge_calls()
                            .iter()
                            .any(|call| call.starts_with("PATCH ") || call == "pr ready"),
                        "{case}: {:?}",
                        fx.forge_calls()
                    );
                }
            }
        },
    );
}

#[test]
fn only_required_evidence_failure_routes_to_source_repair() {
    isolated(
        "conventions::only_required_evidence_failure_routes_to_source_repair",
        |sandbox| {
            for case in ["optional_clean", "optional_blocked", "required_failure"] {
                let (fx, host) = fx_host(sandbox);
                open_review(&fx, &host);
                host.script("ci.prerequisite_evidence", json!({"evidence": null}));
                let mut input = fx.complete_ungated_input();
                input["auto_fix"] = json!(true);
                input["completion"] = json!("review");
                let required_conclusion = if case == "required_failure" {
                    "FAILURE"
                } else {
                    "SUCCESS"
                };
                let policy = json!({"headRefOid": fx.candidate, "commits": {"nodes": [{"commit": {
                    "oid": fx.candidate,
                    "statusCheckRollup": {"contexts": {
                        "pageInfo": {"hasNextPage": false},
                        "nodes": [
                            {
                                "name": "test",
                                "isRequired": true,
                                "status": "COMPLETED",
                                "conclusion": required_conclusion
                            },
                            {
                                "name": "coverage",
                                "isRequired": false,
                                "status": "COMPLETED",
                                "conclusion": "FAILURE"
                            }
                        ]
                    }}
                }}]}});
                fs::write(
                    fx.forge.join("required-policy"),
                    serde_json::to_vec(&json!({"data": {"repository": {"pullRequest": policy}}}))
                        .unwrap(),
                )
                .unwrap();

                match case {
                    "optional_clean" => {
                        fx.script_checks(&["mixed_success"]);
                        let completed = action_ok(&host, "pr_complete", &input);
                        assert_eq!(completed["merge"]["reason"], "auto_fix_mergeable");
                        assert!(
                            pr_auto_fix_attempts(&host.history(TASK_ID), PR_NUMBER)
                                .unwrap()
                                .is_empty(),
                            "optional evidence failure must not spend source repair budget"
                        );
                    }
                    "optional_blocked" => {
                        fx.script_checks(&["mixed_pending"]);
                        let error = action(&host, "pr_complete", &input)
                            .expect_err("optional-only failure under BLOCKED must stop")
                            .to_string();
                        assert!(error.contains("only optional checks failed"), "{error}");
                        assert!(
                            pr_auto_fix_attempts(&host.history(TASK_ID), PR_NUMBER)
                                .unwrap()
                                .is_empty(),
                            "optional evidence failure must not spend source repair budget"
                        );
                    }
                    "required_failure" => {
                        fx.script_checks(&["mixed_failure"]);
                        host.script(
                            "ci.commit_jobs",
                            json!({
                                "jobs": [{
                                    "name": "test",
                                    "conclusion": "failure",
                                    "run_id": 10,
                                    "job_id": 11,
                                    "failed_step": "compile"
                                }]
                            }),
                        );
                        host.script(
                            "ci.job_log",
                            json!({"log": "error[E0433]: cannot find module `broken`"}),
                        );
                        let error = action(&host, "pr_complete", &input)
                            .expect_err("required failure must route to repair")
                            .to_string();
                        assert!(
                            orbit_types::workflow::is_pr_auto_fix_check_repair(&error),
                            "required failure must retain normal repair routing: {error}"
                        );
                        assert_eq!(
                            pr_auto_fix_attempts(&host.history(TASK_ID), PR_NUMBER)
                                .unwrap()
                                .len(),
                            1
                        );
                    }
                    _ => unreachable!(),
                }
            }
        },
    );
}

// The implementer returned the evidence inline. Drive both the provider and
// forge boundaries to distinguish a repaired publication from a manual ready.
fn check_evidence_followup(sandbox: &Path) {
    for case in [
        "filled",
        "missing",
        "refuse",
        "complete",
        "over_limit",
        "over_limit_backtick_fence",
        "over_limit_tilde_fence",
        "over_limit_html_comment",
        "over_limit_midline_comment_backtick",
        "over_limit_midline_comment_tilde",
    ] {
        let is_over_limit = case.starts_with("over_limit");
        let (fx, host) = fx_host(sandbox);
        let root = fx.repo.parent().unwrap();
        let provider = root.join("claude");
        let reply = if case == "filled" || is_over_limit {
            json!({"fields":"Coverage: renderer\nCost: one fixture\nValidation: passed",
                   "sections":{"Rollback":"Revert the patch."}})
        } else {
            json!({})
        };
        let first = json!({
            "type":"result", "subtype":"success",
            "session_id": if case == "missing" {None} else {Some("delivery-session")},
            "structured_output":{"schemaVersion":1,"status":"success","result":{"summary":"done"}}
        });
        fs::write(
            &provider,
            format!(
                r#"#!/bin/sh
set -eu
root=$(dirname "$0")
echo "$*" >> "$root/calls"
if test -f "$root/first"; then
    cat > "$root/followup"
    printf '%s\n' '{{"schemaVersion":1,"status":"success","result":{reply}}}'
else
    cat > "$root/first"
    printf '%s\n' '{first}'
fi
"#
            ),
        )
        .unwrap();
        fs::set_permissions(&provider, fs::Permissions::from_mode(0o755)).unwrap();
        host.set_conventions(DeliveryConventions {
            required_fields: evidence_fields(),
            required_sections: vec!["Rollback".into()],
            missing_section: if case == "refuse" {
                MissingSectionPolicy::Refuse
            } else {
                MissingSectionPolicy::Draft
            },
            ..DeliveryConventions::default()
        });
        locked(&host.tasks)
            .get_mut(TASK_ID)
            .unwrap()
            .execution_summary = if case == "complete" {
            host.put_artifact(
                TASK_ID,
                PR_SECTIONS_ARTIFACT,
                r#"{"sections":{"Rollback":"Revert."}}"#,
            );
            completed_evidence_summary()
        } else if case == "over_limit" {
            // Past GitHub's 65,536-byte body limit: appending the follow-up
            // fields after this summary must not truncate them away.
            format!("Cases: one fixture\n\n{}", "x ".repeat(35_000))
        } else if case == "over_limit_backtick_fence" {
            // Four-backtick fence holding a shorter three-backtick line across
            // the truncation point: the closer must match the opener's run.
            format!(
                "Cases: one fixture\n\n````text\n```\n{}\n````",
                "x ".repeat(35_000)
            )
        } else if case == "over_limit_tilde_fence" {
            format!(
                "Cases: one fixture\n\n~~~text\n{}\n~~~",
                "x ".repeat(35_000)
            )
        } else if case == "over_limit_html_comment" {
            format!("Cases: one fixture\n\n<!-- {}\n-->", "x ".repeat(35_000))
        } else if case == "over_limit_midline_comment_backtick" {
            format!(
                "Cases: one fixture\n\nfoo <!-- note -->```text\n    <!-- note -->```text\nfoo <!--\nbar\n-->```text\n{}",
                "x ".repeat(35_000)
            )
        } else if case == "over_limit_midline_comment_tilde" {
            format!(
                "Cases: one fixture\n\nfoo <!-- note -->~~~text\n<!-- a -->    <!-- b -->~~~text\n{}",
                "x ".repeat(35_000)
            )
        } else {
            "Cases: one fixture Coverage: renderer Cost: one fixture Validation: passed".into()
        };
        let mut job = job_asset(json!([
            {"id":"implement_one","target":"activity:agent_implement",
                "default_input":{"task_id":TASK_ID}},
            {"id":"pr_open","target":"activity:pr_open",
                "default_input":fx.open_input(&fx.candidate,&fx.base_sha)}
        ]));
        let mut catalog = activity_catalog(&["pr_open"]);
        let mut activity = load_activity_asset(&asset_text(
            "crates/orbit-core/assets/activities",
            "agent_implement.yaml",
        ))
        .unwrap();
        activity.spec.spec = ActivityV2Spec::AgentLoop(Default::default());
        catalog.insert(activity.name, activity.spec);
        resolve_job_catalog_refs_for_execution(&mut job, &catalog).unwrap();
        if case == "refuse" {
            let error = run_job(&host, &job).unwrap_err();
            assert!(error.contains("pr_required_section_missing"), "{error}");
            assert!(!fx.forge_calls().iter().any(|call| call == "pr create"));
        } else {
            run_job(&host, &job).unwrap();
        }
        if case == "filled" || case == "missing" || is_over_limit {
            job.steps.remove(0);
            run_job(&host, &job).unwrap();
        }
        let expected = if case == "complete" { 1 } else { 2 };
        assert_eq!(
            fs::read_to_string(root.join("calls"))
                .unwrap()
                .lines()
                .count(),
            expected,
            "{case}"
        );
        let history = host.history(TASK_ID);
        let events: Vec<_> = history
            .iter()
            .filter(|entry| entry.event == "pr_evidence_followup")
            .collect();
        assert_eq!(events.len(), if case == "complete" { 0 } else { 2 });
        if case != "complete" {
            assert_eq!(
                fs::read_to_string(root.join("calls"))
                    .unwrap()
                    .contains("--resume delivery-session"),
                case != "missing"
            );
            let prompt = fs::read_to_string(root.join("followup")).unwrap();
            let envelope: Value =
                serde_json::from_str(prompt.split_once("Execution envelope:\n").unwrap().1.trim())
                    .unwrap();
            assert_eq!(
                envelope["input"]["missing_fields"],
                json!(["Coverage", "Cost", "Validation"])
            );
            assert_eq!(envelope["input"]["missing_sections"], json!(["Rollback"]));
            assert_eq!(envelope["input"]["field_format"][0], "Coverage: <value>");
            assert_eq!(envelope["tools"], json!([]));
            let Some(TaskDecision::PrEvidenceFollowup(record)) = &events[1].decision else {
                panic!("missing evidence outcome");
            };
            assert_eq!(
                record.outcome,
                if case == "filled" || is_over_limit {
                    orbit_types::workflow::PrEvidenceOutcome::Filled
                } else {
                    orbit_types::workflow::PrEvidenceOutcome::StillMissing
                },
                "{case}"
            );
        }
        assert_eq!(
            fx.forge_state("pr-draft").is_some(),
            case == "missing",
            "{case}: {history:?}"
        );
        assert_eq!(
            gap_notes(&host).is_empty(),
            case == "complete" || case == "filled" || is_over_limit,
            "{case}"
        );
        if case == "filled" {
            let body = fs::read_to_string(fx.forge.join("pr-body")).unwrap();
            assert!(body.contains("## Rollback\n\nRevert the patch."), "{body}");
            assert!(body.contains("\nCoverage: renderer\n"), "{body}");
        }
        if is_over_limit {
            let body = fs::read_to_string(fx.forge.join("pr-body")).unwrap();
            assert!(
                fx.forge_calls().iter().any(|call| call == "pr create"),
                "{case}: no pull request was opened"
            );
            assert!(body.len() <= 65_536, "{case}: {} bytes", body.len());
            assert!(body.contains("\nCoverage: renderer\n"), "{case}: {body}");
            assert!(body.contains("\nCost: one fixture\n"), "{case}: {body}");
            assert!(body.contains("\nValidation: passed"), "{case}: {body}");
            let expected_closer = match case {
                "over_limit_backtick_fence" => Some("\n````\n\n> **Audit note:**"),
                "over_limit_tilde_fence" => Some("\n~~~\n\n> **Audit note:**"),
                "over_limit_html_comment" => Some("\n-->\n\n> **Audit note:**"),
                _ => None,
            };
            if let Some(closer) = expected_closer {
                assert!(
                    body.contains(closer),
                    "{case}: missing closer before audit note"
                );
            }
            let forbidden_closer = match case {
                "over_limit_midline_comment_backtick" => Some("\n```\n\n> **Audit note:**"),
                "over_limit_midline_comment_tilde" => Some("\n~~~\n\n> **Audit note:**"),
                _ => None,
            };
            if let Some(closer) = forbidden_closer {
                assert!(
                    !body.contains(closer),
                    "{case}: emitted a spurious closer before audit note"
                );
            }
        }
    }
}

fn blocked_handoff_input(fx: &Fixture, message: &str) -> Value {
    let mut input = failure_input(fx, "validate", "pipeline_step_failed", message);
    input["job_input"]["base_branch"] = json!(BASE);
    input["job_input"]["base_sync"] = json!("local");
    input["pipeline"]["prepare_branch"] =
        json!({"head": BRANCH, "head_sha": fx.candidate, "base_sha": fx.base_sha});
    input
}

#[test]
fn pr_failure_handoff_honors_draft_and_evidence_policy() {
    isolated(
        "conventions::pr_failure_handoff_honors_draft_and_evidence_policy",
        |sandbox| {
            // 1. Failed candidate, no matching PR, required_fields configured,
            // missing_required_section = "draft", blocked body missing evidence.
            let (fx, host) = fx_host(sandbox);
            host.set_conventions(DeliveryConventions {
                required_fields: evidence_fields(),
                missing_section: MissingSectionPolicy::Draft,
                ..DeliveryConventions::default()
            });
            let handoff = action_ok(
                &host,
                "pr_failure_handoff",
                &blocked_handoff_input(&fx, "validation failed on candidate"),
            );
            assert_eq!(handoff["decision"], "blocked_failure_pr", "{handoff}");
            assert_eq!(handoff["pr_created"], true, "{handoff}");
            assert_eq!(handoff["draft"], true, "{handoff}");
            assert_eq!(
                handoff["missing_required_fields"],
                json!(["Cases", "Coverage", "Cost", "Validation"])
            );
            let payloads = host.pr_create_payloads();
            assert_eq!(payloads.len(), 1, "{payloads:?}");
            assert_eq!(
                payloads[0].get("draft"),
                Some(&json!(true)),
                "blocked PR create payload must send draft=true when evidence fields are missing: {}",
                payloads[0]
            );
            assert!(fx.forge_state("pr-draft").is_some());
            let published = fs::read_to_string(fx.forge.join("pr-body")).unwrap();
            assert!(published.contains(TASK_ID), "{published}");
            assert!(published.contains(RUN_ID), "{published}");
            assert!(published.contains("pipeline_step_failed"), "{published}");
            assert!(
                published.contains("validation failed on candidate"),
                "{published}"
            );
            assert!(
                !published.contains("Cases:"),
                "must never fabricate evidence: {published}"
            );
            assert_eq!(host.status(TASK_ID), TaskStatus::Blocked);
            let comment = host.comments(TASK_ID).last().unwrap().message.clone();
            assert!(
                comment.contains(&format!("orbit run show {RUN_ID} --json")),
                "{comment}"
            );
            let notes = gap_notes(&host);
            assert_eq!(notes.len(), 1, "{notes:?}");
            assert!(
                notes[0].contains("pr_failure_handoff opens the pull request as a draft"),
                "{notes:?}"
            );
            let [gap] = host.section_gap_decisions(TASK_ID).try_into().unwrap();
            assert!(gap.missing_sections.is_empty());
            assert_eq!(gap.missing_fields, evidence_fields());
            assert_eq!(gap.action, MissingSectionPolicy::Draft);
            assert_eq!(
                gap.publication.as_ref().unwrap().body_sha256,
                sha256_hex(published.as_bytes())
            );

            // 2. Refuse policy creates no PR, records missing evidence, keeps
            // the branch pushed, and blocks the task with actionable recovery.
            let (fx, host) = fx_host(sandbox);
            host.set_conventions(DeliveryConventions {
                required_fields: evidence_fields(),
                missing_section: MissingSectionPolicy::Refuse,
                draft: true,
                ..DeliveryConventions::default()
            });
            let handoff = action_ok(
                &host,
                "pr_failure_handoff",
                &blocked_handoff_input(&fx, "validation failed under refuse"),
            );
            assert_eq!(handoff["decision"], "blocked_pr_refused", "{handoff}");
            assert_eq!(handoff["pr_created"], false, "{handoff}");
            assert_eq!(handoff["candidate_preserved"], true, "{handoff}");
            assert_eq!(handoff["pr_refused_reason"], "pr_required_section_missing");
            assert_eq!(
                handoff["missing_required_fields"],
                json!(["Cases", "Coverage", "Cost", "Validation"])
            );
            assert!(host.pr_create_payloads().is_empty());
            assert!(!fx.forge_calls().iter().any(|call| call == "pr create"));
            assert_eq!(host.status(TASK_ID), TaskStatus::Blocked);
            assert!(host.task(TASK_ID).external_refs.is_empty());
            assert_eq!(
                fx.remote_tip(BRANCH),
                handoff["head_sha"].as_str().unwrap(),
                "candidate commit must remain pushed for recovery"
            );
            let comment = host.comments(TASK_ID).last().unwrap().message.clone();
            for expected in [
                "pr.missing_required_section = \"refuse\"",
                "`Cases`",
                "`Validation`",
                BRANCH,
                "pipeline_step_failed",
                "validate",
                &format!("orbit run show {RUN_ID} --json"),
            ] {
                assert!(
                    comment.contains(expected),
                    "missing {expected} in {comment}"
                );
            }
            let (_, _, status_note, _) = locked(&host.status_events).last().cloned().unwrap();
            let status_note = status_note.unwrap();
            assert!(
                !status_note.starts_with("failure handoff published PR #"),
                "{status_note}"
            );
            let decoded =
                orbit_types::workflow::FailureHandoffHistoryNote::decode(Some(&status_note));
            assert_eq!(
                decoded.failed_step,
                Some(orbit_types::workflow::FailureHandoffStep::Other(
                    "validate".into()
                ))
            );
            assert!(decoded.conflicting_paths.is_empty(), "{decoded:?}");
            let [gap] = host.section_gap_decisions(TASK_ID).try_into().unwrap();
            assert_eq!(gap.action, MissingSectionPolicy::Refuse);
            assert_eq!(gap.missing_fields, evidence_fields());
            assert_eq!(gap.publication, None);
            assert!(
                gap_notes(&host)[0].contains("pr_failure_handoff refuses to open the pull request")
            );

            // 3. Unconfigured controls honor explicit draft = false / true.
            for explicit_draft in [false, true] {
                let (fx, host) = fx_host(sandbox);
                host.set_conventions(DeliveryConventions {
                    draft: explicit_draft,
                    ..DeliveryConventions::default()
                });
                let handoff = action_ok(
                    &host,
                    "pr_failure_handoff",
                    &blocked_handoff_input(&fx, "unconfigured control"),
                );
                assert_eq!(handoff["decision"], "blocked_failure_pr", "{handoff}");
                assert_eq!(handoff["pr_created"], true, "{handoff}");
                assert_eq!(handoff["draft"], explicit_draft, "{handoff}");
                assert!(handoff.get("missing_required_fields").is_none());
                let payloads = host.pr_create_payloads();
                assert_eq!(payloads.len(), 1, "{payloads:?}");
                assert_eq!(payloads[0].get("draft"), Some(&json!(explicit_draft)));
                assert_eq!(fx.forge_state("pr-draft").is_some(), explicit_draft);
                assert!(gap_notes(&host).is_empty());
            }

            // 4. Ordinary publication control honors explicit draft = true even
            // with complete evidence.
            let (fx, host) = fx_host(sandbox);
            locked(&host.tasks)
                .get_mut(TASK_ID)
                .unwrap()
                .execution_summary = completed_evidence_summary();
            host.set_conventions(DeliveryConventions {
                required_fields: evidence_fields(),
                missing_section: MissingSectionPolicy::Refuse,
                draft: true,
                ..DeliveryConventions::default()
            });
            let opened = open_ok(&fx, &host);
            assert_eq!(opened["draft"], true);
            assert_eq!(opened["missing_required_fields"], json!([]));
            assert_eq!(host.pr_create_payloads()[0]["draft"], true);
            assert!(fx.forge_state("pr-draft").is_some());
            assert!(gap_notes(&host).is_empty());

            // 5. Existing matching PR is reused untouched (no duplicate create,
            // no promotion, no overwriting human edits) under Draft and Refuse.
            for policy in [MissingSectionPolicy::Draft, MissingSectionPolicy::Refuse] {
                let (fx, host) = fx_host(sandbox);
                let human_body = "Human-edited blocked PR body.";
                fx.write_forge("pr-head", BRANCH);
                fx.write_forge("pr-base", BASE);
                fx.write_forge("pr-body", human_body);
                fx.write_forge("pr-draft", "");
                host.set_conventions(DeliveryConventions {
                    required_fields: evidence_fields(),
                    missing_section: policy,
                    draft: true,
                    ..DeliveryConventions::default()
                });
                let handoff = action_ok(
                    &host,
                    "pr_failure_handoff",
                    &blocked_handoff_input(&fx, "retry after existing PR"),
                );
                assert_eq!(
                    handoff["decision"], "blocked_failure_pr",
                    "{policy:?}: {handoff}"
                );
                assert_eq!(handoff["pr_created"], false, "{policy:?}: {handoff}");
                assert!(host.pr_create_payloads().is_empty(), "{policy:?}");
                assert!(
                    !fx.forge_calls().iter().any(|call| {
                        call.starts_with("PATCH ")
                            || matches!(call.as_str(), "pr create" | "pr ready")
                    }),
                    "{policy:?}: {:?}",
                    fx.forge_calls()
                );
                assert_eq!(fx.forge_state("pr-body").as_deref(), Some(human_body));
                assert!(fx.forge_state("pr-draft").is_some());
                assert!(gap_notes(&host).is_empty());
            }

            // 6. Existing head/base check still refuses a PR targeting another base.
            let (fx, host) = fx_host(sandbox);
            fx.write_forge("pr-head", BRANCH);
            fx.write_forge("pr-base", "other-base");
            let error = action(
                &host,
                "pr_failure_handoff",
                &blocked_handoff_input(&fx, "wrong base PR"),
            )
            .unwrap_err()
            .to_string();
            assert!(
                error.contains("targets base 'other-base'"),
                "expected base mismatch refusal, got: {error}"
            );
            assert!(host.pr_create_payloads().is_empty());
        },
    );
}

/// A step's error message can repeat task text. The blocked pull request of a
/// task whose text stays off the forge names the step, the code and the run
/// that holds the message; an ordinary task's prints the message.
#[test]
fn pr_failure_handoff_withholds_the_message_of_a_task_whose_text_is_withheld() {
    const MESSAGE: &str = "validation failed: synthetic protected detail";
    isolated(
        "conventions::pr_failure_handoff_withholds_the_message_of_a_task_whose_text_is_withheld",
        |sandbox| {
            // `withhold_all_task_text` is what a claimed delivery runs with
            // when the owner's settings are missing or unreadable.
            for (case, tag, withhold_all, withheld) in [
                ("held task", "owner-hold", false, true),
                ("owner settings unknown", "ordinary", true, true),
                ("ordinary task", "ordinary", false, false),
            ] {
                let (fx, host) = fx_host(sandbox);
                locked(&host.tasks).get_mut(TASK_ID).unwrap().tags = vec![tag.to_string()];
                host.set_conventions(DeliveryConventions {
                    withheld_text_tags: vec!["owner-hold".into()],
                    withhold_all_task_text: withhold_all,
                    ..DeliveryConventions::default()
                });
                let handoff = action_ok(
                    &host,
                    "pr_failure_handoff",
                    &blocked_handoff_input(&fx, MESSAGE),
                );
                assert_eq!(handoff["pr_created"], true, "{case}: {handoff}");
                let body = fx.forge_state("pr-body").unwrap();
                assert_eq!(body.contains(MESSAGE), !withheld, "{case}: {body}");
                assert_eq!(
                    body.contains(&format!("orbit run show {RUN_ID} --json")),
                    withheld,
                    "{case}: {body}"
                );
                for fact in [
                    "- Failed step: `validate`",
                    "- Error code: `pipeline_step_failed`",
                ] {
                    assert!(body.contains(fact), "{case}: {body}");
                }
            }
        },
    );
}
