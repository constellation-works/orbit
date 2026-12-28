//! Public CI signature and bounded evidence regressions.

use orbit_engine::ci_log_signature::{
    LineKind, classify_log_lines, diagnostic_excerpt, error_signature,
};

#[test]
fn guard_timings_do_not_hide_the_supply_chain_diagnostic() {
    let diagnostic = "error[vulnerability]: Multiple timing variability issues";
    let log = format!(
        "ci-guardrails: check-error-translation.sh 5.785 s\n{}\n{diagnostic}\n\
         ci-guardrails-phase: supply-chain wall_seconds=4 exit=1\n\
         ##[error]Process completed with exit code 1.\n",
        "passing guard output\n".repeat(830),
    );
    let signature = error_signature(&log, "Run CI guardrails");
    assert_eq!(signature.text, diagnostic.to_ascii_lowercase());
    assert!(!signature.step_fallback);
    assert!(diagnostic_excerpt(&log, 1024).contains(diagnostic));

    // Success output after a real error must not become the nearest marker.
    for noise in [
        "ci-guardrails: check-error-translation.sh 5.785 s",
        "SCCACHE_IGNORE_SERVER_IO_ERROR: 1",
        "scripts/error/check.sh",
        r"C:\error\check.sh",
        "error.log",
        "--no-fail-fast",
    ] {
        assert!(
            classify_log_lines(noise)
                .iter()
                .all(|(kind, _)| *kind == LineKind::Content),
            "identifier/path/option is not emitted diagnostic evidence: {noise}"
        );
        let log =
            format!("error: actual failure\n{noise}\n##[error]Process completed with exit code 1.");
        assert_eq!(
            error_signature(&log, "guardrails").text,
            "error: actual failure"
        );
    }
}

#[test]
fn nearest_diagnostic_keeps_compiler_test_and_annotation_precedence() {
    let ranks = [
        "error[E0062]: duplicate field `owner`",
        "test failing_case ... FAILED",
        "##[error]specific runner diagnostic",
        "error[vulnerability]: timing variability",
        "error: actual failure",
    ];
    for (index, strongest) in ranks.iter().enumerate() {
        for weaker in &ranks[index + 1..] {
            let log =
                format!("{strongest}\n{weaker}\n##[error]Process completed with exit code 1.");
            assert_eq!(
                error_signature(&log, "CI").text,
                orbit_engine::ci_log_signature::normalize_signature(
                    &strongest.to_ascii_lowercase()
                )
            );
        }
    }
    for (first, last) in [
        ("error[E0062]: first", "error[E0063]: last"),
        ("test first_case ... FAILED", "test last_case ... FAILED"),
        (
            "thread 'first' panicked at tests/a.rs:1:1:",
            "thread 'last' panicked at tests/b.rs:1:1:",
        ),
        ("##[error]first annotation", "##[error]last annotation"),
        ("error[vulnerability]: first", "error[license]: last"),
        ("error: first", "fatal: last"),
    ] {
        let log = format!("{first}\n{last}\n##[error]Process completed with exit code 1.");
        assert_eq!(
            error_signature(&log, "CI").text,
            orbit_engine::ci_log_signature::normalize_signature(&last.to_ascii_lowercase())
        );
        let with_cleanup = format!("{log}\nerror[E0001]: cleanup failure");
        assert_eq!(
            error_signature(&with_cleanup, "CI").text,
            error_signature(&log, "CI").text,
            "post-exit cleanup must not replace the failing process's diagnostic"
        );
    }
}

#[test]
fn ci_await_timeout_keeps_identity_through_api_bookkeeping_and_runner_trailer() {
    let timeout = "ci-await: timed out after 2400 s waiting for test (in_progress)";
    let log = format!(
        "{timeout}\nci-await-api: listings=1 not_modified=0 paginated=false\n\
         ##[error]Process completed with exit code 1."
    );
    let signature = error_signature(&log, "Wait");
    assert_eq!(
        signature.text,
        orbit_engine::ci_log_signature::normalize_signature(timeout)
    );
    assert!(!signature.step_fallback);
    assert!(diagnostic_excerpt(&log, 1024).contains(timeout));

    // Bookkeeping alone is not a signature.
    let bookkeeping_only = "ci-await-api: listings=1 not_modified=0 paginated=false\n##[error]Process completed with exit code 1.";
    let signature = error_signature(bookkeeping_only, "Wait");
    assert_eq!(signature.text, "wait");
    assert!(signature.step_fallback);

    // Stronger diagnostics keep their precedence over the waiter timeout.
    for strongest in [
        "error[E0062]: duplicate field `owner`",
        "test failing_case ... FAILED",
        "##[error]specific runner diagnostic",
        "error[vulnerability]: timing variability",
        "error: actual failure",
    ] {
        let log = format!(
            "{timeout}\nci-await-api: listings=1 not_modified=0 paginated=false\n{strongest}\n\
             ##[error]Process completed with exit code 1."
        );
        assert_eq!(
            error_signature(&log, "Wait").text,
            orbit_engine::ci_log_signature::normalize_signature(&strongest.to_ascii_lowercase()),
            "stronger diagnostic keeps precedence: {strongest}"
        );
    }
}

#[test]
fn ci_await_success_reports_are_not_failure_signatures() {
    let successes = "ci-await: Test failure recovery succeeded started=2026-01-01\n\
                     ci-await: Test partition 11 succeeded started=2026-01-01\n\
                     ci-await: Test build step 'Upload' succeeded started=2026-01-01\n\
                     ci-await: all 2 awaited jobs succeeded\n";
    let trailer = "ci-await-api: listings=1 not_modified=0 paginated=false\n\
                   ##[error]Process completed with exit code 1.";
    let signature = error_signature(&format!("{successes}{trailer}"), "Wait for tests");
    assert_eq!(signature.text, "wait for tests");
    assert!(signature.step_fallback);

    let failure = "ci-await: Test partition 6 concluded failure: https://example.invalid/job";
    let signature = error_signature(
        &format!("{successes}{failure}\n{trailer}"),
        "Wait for tests",
    );
    assert_eq!(
        signature.text,
        orbit_engine::ci_log_signature::normalize_signature(&failure.to_ascii_lowercase())
    );
    assert!(!signature.step_fallback);
}

#[test]
fn tap_success_output_with_marker_words_is_not_selected_as_diagnostic() {
    let subtest = "# Subtest: failed rename leaves the final path absent and removes the temp file";
    let passing_result =
        "ok 4 - failed rename leaves the final path absent and removes the temp file";
    let skipped = "ok 5 # SKIP failed rename is unsupported";
    let todo = "ok 6 # TODO error recovery is pending";

    let log = format!(
        "{subtest}\n{passing_result}\n# fail 0\ntest-installer-security: ok\n\
         ##[error]Process completed with exit code 1."
    );
    assert_eq!(
        error_signature(&log, "Run CI guardrails").text,
        "test-installer-security: ok"
    );
    let excerpt = diagnostic_excerpt(&log, 80);
    assert!(excerpt.contains("test-installer-security: ok"));
    assert!(!excerpt.contains("# Subtest: failed rename"));
    assert!(!excerpt.contains("ok 4 - failed rename"));

    for status in [subtest, passing_result, skipped, todo] {
        assert!(
            matches!(classify_log_lines(status)[0].0, LineKind::Content),
            "TAP status output is not diagnostic evidence: {status}"
        );
    }

    let failure = "not ok 7 - failed rename leaves the final path absent";
    assert!(
        matches!(classify_log_lines(failure)[0].0, LineKind::Marker),
        "a failing TAP result remains diagnostic evidence"
    );
    assert_eq!(
        error_signature(
            &format!("{failure}\n##[error]Process completed with exit code 1."),
            "CI"
        )
        .text,
        orbit_engine::ci_log_signature::normalize_signature(&failure.to_ascii_lowercase())
    );
}

#[test]
fn node_checkmark_success_with_failure_word_is_not_selected_as_diagnostic() {
    let diagnostic = "architecture ratchet: driver_writer_outside_transaction_files is 14, above its baseline of 13; remove or move the new occurrence (--list shows each counted location)";
    let passing =
        "✔ failed rename leaves the final path absent and removes the temp file (0.691811ms)";
    let log = format!("{diagnostic}\n{passing}\n##[error]Process completed with exit code 1.");
    let signature = error_signature(&log, "Run CI guardrails");
    assert_eq!(
        signature.text,
        orbit_engine::ci_log_signature::normalize_signature(&diagnostic.to_ascii_lowercase())
    );
    assert!(!signature.step_fallback);
    let excerpt = diagnostic_excerpt(&log, 80);
    assert!(excerpt.contains("architecture ratchet: driver_writer"));
    assert!(!excerpt.contains("failed rename leaves the final path"));

    for status in [
        passing,
        "✓ failed rename leaves the final path absent and removes the temp file (0.691811ms)",
    ] {
        assert!(
            matches!(classify_log_lines(status)[0].0, LineKind::Bookkeeping),
            "Node success output is not diagnostic evidence: {status}"
        );
    }

    // A passing checkmark alone never becomes the signature.
    let passing_only = error_signature(
        &format!("{passing}\n##[error]Process completed with exit code 1."),
        "Run CI guardrails",
    );
    assert_eq!(passing_only.text, "run ci guardrails");
    assert!(passing_only.step_fallback);

    let failure =
        "✖ failed rename leaves the final path absent and removes the temp file (0.691811ms)";
    assert!(
        matches!(classify_log_lines(failure)[0].0, LineKind::Marker),
        "a failing Node result remains diagnostic evidence"
    );
    assert_eq!(
        error_signature(
            &format!("{failure}\n##[error]Process completed with exit code 1."),
            "CI"
        )
        .text,
        orbit_engine::ci_log_signature::normalize_signature(&failure.to_ascii_lowercase())
    );
}

#[test]
fn random_temp_directory_names_do_not_change_the_signature() {
    let signature = |path: &str| error_signature(&format!("error: no such file {path}"), "CI").text;
    // Names of either tool, including all-letter, all-digit and hex-like ones.
    for (first, second, expected) in [
        (
            "/tmp/.tmpAbc1x9/out",
            "/tmp/.tmpqwerty/out",
            "/tmp/.tmp<rand>/out",
        ),
        (
            "/tmp/tmp.a1B2c3/out",
            "/tmp/tmp.123456/out",
            "/tmp/tmp.<rand>/out",
        ),
        (
            "/tmp/tmp.abcdef1234/out",
            "/tmp/tmp.QwErTyUiOp/out",
            "/tmp/tmp.<rand>/out",
        ),
        (
            "`/tmp/.tmpabc1x9`",
            "`/tmp/.tmpq7rzk2`",
            "`/tmp/.tmp<rand>`",
        ),
        (
            r"C:\Temp\.tmpabc1x9\out",
            r"C:\Temp\.tmpq7rzk2\out",
            r"c:\temp\.tmp<rand>\out",
        ),
    ] {
        assert_eq!(signature(first), format!("error: no such file {expected}"));
        assert_eq!(signature(first), signature(second));
    }

    // What lies below the directory still tells failures apart.
    assert_ne!(
        signature("/tmp/.tmpabc1x9/out"),
        signature("/tmp/.tmpabc1x9/other")
    );
    // Chosen names that only resemble the generated form are kept.
    for path in [
        "/etc/tmp.config.json",
        "/srv/.tmpfoobar-cache/out",
        "/srv/.tmpfiles/out",
        "/srv/app.tmpabcdef/out",
        "tmp.config",
    ] {
        assert_eq!(signature(path), format!("error: no such file {path}"));
    }
}
