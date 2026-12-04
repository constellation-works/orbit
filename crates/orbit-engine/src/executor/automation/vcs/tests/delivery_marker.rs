use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

use crate::executor::automation::vcs::delivery_marker::{commits_matching_ids, delivery_markers};

struct GitCommandCount(Arc<AtomicUsize>);

impl<S: tracing::Subscriber> Layer<S> for GitCommandCount {
    fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
        if event.metadata().target() == "orbit.engine.git" {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }
}

fn git(repo: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .current_dir(repo)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("utf8")
        .trim()
        .to_string()
}

/// The bounded fast path skips newer `Fixes:` trailer quotes so an owned
/// delivery is found in one bounded `git log` invocation without falling back
/// to a full-history scan, while still preserving subject-line `Fixes:` hits
/// and rejecting trailer-only quotes.
#[test]
fn bounded_delivery_scan_skips_quoted_fixes_without_falling_back_and_preserves_subject_fixes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    git(repo, &["init"]);
    git(repo, &["commit", "--allow-empty", "-m", "chore: root"]);
    git(
        repo,
        &[
            "commit",
            "--allow-empty",
            "-m",
            "feat: owned delivery [ORB-100]",
            "-m",
            "Orbit-Task: ORB-100",
        ],
    );
    let owned_sha = git(repo, &["rev-parse", "HEAD"]);
    git(
        repo,
        &[
            "commit",
            "--allow-empty",
            "-m",
            "Fixes: subject starting with Fixes [ORB-200]",
        ],
    );
    let subject_fixes_sha = git(repo, &["rev-parse", "HEAD"]);
    for (followup, trailer_target) in [("ORB-101", "ORB-100"), ("ORB-102", "ORB-100")] {
        git(
            repo,
            &[
                "commit",
                "--allow-empty",
                "-m",
                &format!("fix: follow-up [{followup}]"),
                "-m",
                &format!(
                    "Orbit-Task: {followup}\nFixes: {owned_sha} (\"feat: owned delivery [{trailer_target}]\")\nFixes: deadbeef (\"feat: quoted only [ORB-300]\")"
                ),
            ],
        );
    }
    let head = git(repo, &["rev-parse", "HEAD"]);
    let env = orbit_common::Env::capture();

    let calls = Arc::new(AtomicUsize::new(0));
    let subscriber = tracing_subscriber::registry().with(GitCommandCount(Arc::clone(&calls)));
    tracing::subscriber::with_default(subscriber, || {
        let matched = commits_matching_ids(
            &env,
            repo,
            &BTreeSet::from(["ORB-100".to_string()]),
            &[head.as_str()],
            1,
        )
        .expect("scan ORB-100");
        assert_eq!(matched.get("ORB-100"), Some(&vec![owned_sha.clone()]));
        assert_eq!(
            calls.swap(0, Ordering::Relaxed),
            1,
            "owned delivery behind quoted Fixes trailers must resolve in one bounded git log"
        );

        let subject_matched = commits_matching_ids(
            &env,
            repo,
            &BTreeSet::from(["ORB-200".to_string()]),
            &[head.as_str()],
            1,
        )
        .expect("scan ORB-200");
        assert_eq!(
            subject_matched.get("ORB-200"),
            Some(&vec![subject_fixes_sha.clone()]),
            "fallback must preserve a commit whose subject itself starts with Fixes:"
        );

        let quoted_only = commits_matching_ids(
            &env,
            repo,
            &BTreeSet::from(["ORB-300".to_string()]),
            &[head.as_str()],
            1,
        )
        .expect("scan ORB-300");
        assert!(
            !quoted_only.contains_key("ORB-300"),
            "Fixes: trailer quote alone must never count as an owned delivery"
        );
    });
}

// Parser edge cases meet the combinatorial pure-logic unit-test criterion.
#[test]
fn delivery_markers_preserve_valid_inner_candidates_and_marker_grammar() {
    let cases: &[(&str, &[&str])] = &[
        ("fix: buf[i [ORB-5]", &["[ORB-5]"]),
        ("feat: ... [see ORB-1… [ORB-5]", &["[ORB-5]"]),
        ("fix: [[[[ORB-5]]]]", &["[ORB-5]"]),
        ("fix: [buf[i [ORB-5] tail]", &["[ORB-5]"]),
        ("fix: é[備考 [ORB-5]", &["[ORB-5]"]),
        (
            "[ORB-5] [broken [T20260430-31B] [ORB-5]\n[GITHUB-PR-902]",
            &["[ORB-5]", "[T20260430-31B]", "[GITHUB-PR-902]"],
        ),
        (
            "[] [123] [letters] [ORB 5] [ORB\n5] [ORB\u{a0}5] [ORB-5",
            &[],
        ),
        ("ORB-5] plain text [unfinished", &[]),
        ("", &[]),
        (
            "fix: repair [ORB-21300]\n\nFixes: 5cac195ba9ab (\"feat: original [ORB-21284]\")\nRegression-From: ORB-21284",
            &["[ORB-21300]"],
        ),
        ("fix: x\n\n  Fixes: abc (\"feat: y [ORB-1]\")", &[]),
        (
            "feat(dashboard): drain card [ORB-20509, ORB-20510] (#7304)",
            &["[ORB-20509]", "[ORB-20510]"],
        ),
        (
            "fix: a long bundle subject [ORB-1]\n\nBody.\n\nOrbit-Task: ORB-1\nOrbit-Task: ORB-2",
            &["[ORB-1]", "[ORB-2]"],
        ),
    ];
    for (message, expected) in cases {
        assert_eq!(delivery_markers(message), *expected, "message: {message:?}");
    }

    for (length, accepted) in [(64, true), (65, false)] {
        let token = format!("A{}5", "x".repeat(length - 2));
        let marker = format!("[{token}]");
        let message = format!("[unfinished {marker} [ORB-5]");
        let expected = if accepted {
            vec![marker.as_str(), "[ORB-5]"]
        } else {
            vec!["[ORB-5]"]
        };
        assert_eq!(
            delivery_markers(&message),
            expected,
            "token length: {length}"
        );
    }
}
