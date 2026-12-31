use serde_json::{Value, json};

use super::support::{Fixture, Server, isolated, json_ok, spawn_server};

#[derive(serde::Deserialize)]
struct Rendered {
    message_html: String,
}

fn visible_text(html: &str) -> String {
    let mut in_tag = false;
    html.chars()
        .filter(|ch| match ch {
            '<' => {
                in_tag = true;
                false
            }
            '>' => {
                in_tag = false;
                false
            }
            _ => !in_tag,
        })
        .collect()
}

#[test]
fn rendered_context_shortens_paths_without_losing_full_values_or_html_safety() {
    isolated(
        "log_render::rendered_context_shortens_paths_without_losing_full_values_or_html_safety",
        || {
            let fixture = Fixture::new();
            // Keep HOME independent from TMPDIR: managed checkouts place test
            // scratch below .orbit/state/worktrees/orbit-..., which would make
            // the home-lookalike also a valid worktree path.
            let home = "/orbit-http-fixture-home".to_string();
            let server = spawn_server(
                &fixture.path(""),
                false,
                false,
                false,
                &fixture.path("process.log"),
                None,
                &[("HOME", std::ffi::OsStr::new(&home))],
            );
            let worktree =
                "/srv/project/.orbit/state/worktrees/orbit-jrun-20261007-0722-c12/src/lib.rs";
            for (value, short) in [
                (
                    format!("{home}/workspace/<file>\".rs"),
                    "~/workspace/<file>\".rs".to_string(),
                ),
                (home.clone(), "~".to_string()),
                (
                    worktree.to_string(),
                    "jrun-20261007-0722-c12/src/lib.rs".to_string(),
                ),
                (
                    format!(
                        "/srv/project/.orbit/state/worktrees/orbit-jrun-outer/.orbit/tmp/fixture{worktree}"
                    ),
                    "jrun-20261007-0722-c12/src/lib.rs".to_string(),
                ),
                (
                    format!("{home}-other/file.rs"),
                    format!("{home}-other/file.rs"),
                ),
                (
                    "/srv/other/file.rs".to_string(),
                    "/srv/other/file.rs".to_string(),
                ),
                (
                    format!(r#"{{"path":"{worktree}"}}"#),
                    format!(r#"{{"path":"{worktree}"}}"#),
                ),
            ] {
                let rendered = snapshot_render(
                    &fixture,
                    &server,
                    &json!({
                        "target": "orbit.other",
                        "fields": {"cwd": value, "job_run_id": "jrun-20261007-0722-c12", "message": "worker ready", "a": 1}
                    }),
                );
                let html = &rendered.message_html;
                assert!(
                    visible_text(html).starts_with("worker ready a=1 cwd="),
                    "human message must precede structured context: {html}"
                );
                let escape = |s: &str| {
                    s.replace('&', "&amp;")
                        .replace('<', "&lt;")
                        .replace('>', "&gt;")
                        .replace('"', "&quot;")
                };
                assert!(
                    html.contains(&format!(">{}</code>", escape(&short))),
                    "visible path should shorten only at a path boundary: {html}"
                );
                if value != short {
                    assert!(
                        html.contains(&format!("title=\"{}\"", escape(&value))),
                        "shortened paths must retain a safely escaped full-value title: {html}"
                    );
                }
                assert!(
                    !html.contains("<file>"),
                    "log path markup must be escaped: {html}"
                );
            }
        },
    );
}

fn snapshot_render(fixture: &Fixture, server: &Server, event: &Value) -> Rendered {
    std::fs::write(fixture.path("process.log"), format!("{event}\n")).unwrap();
    let snapshot = json_ok(server.get("/api/log?limit=1"));
    let events = snapshot["events"].as_array().unwrap();
    assert_eq!(
        events.len(),
        1,
        "the existing rendering case must reach the snapshot: {snapshot}"
    );
    serde_json::from_value(events[0].clone()).unwrap()
}
