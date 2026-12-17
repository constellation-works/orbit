use orbit_types::workflow::BaselineRedFailures;

const FINDING: &str = "check-source-style-diff.py: crates/x/src/lib.rs STD-12 R27 too wide";

fn tail(output: &str) -> Vec<String> {
    BaselineRedFailures::new(Vec::new(), output).tail
}

#[test]
fn the_tail_skips_trailing_guard_phase_records_and_make_errors() {
    let output = format!(
        "checking\nmake: Entering directory '/workspace'\n{FINDING}\n\
         make[1]: Leaving directory '/workspace/subdir'\n\
         ci-guardrails-phase: lint wall_seconds=3 exit=0\n\
         ci-guardrails-phase: style wall_seconds=1 exit=1\n\
         make: *** [Makefile:9: ci-guards] Error 1\n"
    );
    assert_eq!(
        tail(&output),
        vec![
            "checking".to_string(),
            "make: Entering directory '/workspace'".to_string(),
            FINDING.to_string(),
            "make[1]: Leaving directory '/workspace/subdir'".to_string(),
        ]
    );
}

#[test]
fn the_tail_keeps_a_primary_make_error_beside_progress_output() {
    let error = "make: *** No rule to make target 'missing-input'.  Stop.";
    assert_eq!(
        tail(&format!("checking prerequisites\n{error}\n")),
        vec!["checking prerequisites".to_string(), error.to_string()]
    );
    let output = format!(
        "checking prerequisites\n{error}\n\
         make: *** [Makefile:9: ci-guards] Error 2\n"
    );
    assert_eq!(
        tail(&output),
        vec!["checking prerequisites".to_string(), error.to_string()]
    );
}

#[test]
fn the_tail_keeps_the_recipe_footer_when_it_is_the_only_diagnostic() {
    let footer = "make: *** [Makefile:2: all] Error 7";
    assert_eq!(
        tail(&format!("checking prerequisites\n{footer}\n")),
        vec!["checking prerequisites".to_string(), footer.to_string()]
    );
    let output = format!(
        "checking prerequisites\nci-guardrails-phase: style wall_seconds=1 exit=7\n\
         {footer}\nmake: *** Waiting for unfinished jobs....\n"
    );
    assert_eq!(
        tail(&output),
        vec!["checking prerequisites".to_string(), footer.to_string()]
    );

    let output = format!(
        "make: Entering directory '/workspace'\n\
         make[1]: Entering directory '/workspace/subdir'\n\
         make[1]: Leaving directory '/workspace/subdir'\n\
         make: Leaving directory '/workspace'\n\
         {footer}\n"
    );
    let failures = BaselineRedFailures::new(Vec::new(), &output);
    let summary = failures.describe().expect("failure tail summary");
    assert!(summary.contains("Makefile:2: all"), "{summary}");
    assert!(summary.contains("Error 7"), "{summary}");
    assert_eq!(
        failures.tail,
        [
            "make: Entering directory '/workspace'",
            "make[1]: Entering directory '/workspace/subdir'",
            "make[1]: Leaving directory '/workspace/subdir'",
            "make: Leaving directory '/workspace'",
            footer,
        ]
        .map(String::from)
        .to_vec()
    );
    assert!(failures.tail.len() <= 5, "{:?}", failures.tail);

    let output = format!(
        "checking toolchain\nchecking manifests\nchecking inputs\n\
         checking prerequisites\nchecking build directory\n{footer}\n"
    );
    assert_eq!(
        tail(&output),
        [
            "checking manifests",
            "checking inputs",
            "checking prerequisites",
            "checking build directory",
            footer,
        ]
        .map(String::from)
        .to_vec()
    );
}

#[test]
fn the_tail_keeps_a_colonless_guard_header_ahead_of_the_recipe_footer() {
    let output = "FAIL manifest verification rejected the digest\n\
         manifest application\nexpected hash 9\nobserved hash 8\n\
         remediation regenerate manifest\n\
         make: *** [colonless_guard.mk:2: all] Error 7\n";
    assert_eq!(
        tail(output),
        [
            "FAIL manifest verification rejected the digest",
            "manifest application",
            "expected hash 9",
            "observed hash 8",
            "remediation regenerate manifest",
        ]
        .map(String::from)
        .to_vec()
    );
}

#[test]
fn the_tail_skips_make_waiting_for_unfinished_jobs_notice() {
    let output = "guard: first diagnostic\ndetail 1\ndetail 2\ndetail 3\ndetail 4\n\
         make: *** [Makefile:9: ci-guards] Error 7\n\
         make: *** Waiting for unfinished jobs....\n";
    assert_eq!(
        tail(output),
        [
            "guard: first diagnostic",
            "detail 1",
            "detail 2",
            "detail 3",
            "detail 4"
        ]
        .map(String::from)
        .to_vec()
    );
}

#[test]
fn output_made_only_of_bookkeeping_keeps_its_unfiltered_tail() {
    let output = "ci-guardrails-phase: style wall_seconds=1 exit=1\n\
                  make: *** [Makefile:9: ci-guards] Error 1\n";
    assert_eq!(
        tail(output),
        vec![
            "ci-guardrails-phase: style wall_seconds=1 exit=1".to_string(),
            "make: *** [Makefile:9: ci-guards] Error 1".to_string(),
        ]
    );
}

#[test]
fn the_filtered_tail_stays_bounded_and_neutralized() {
    let mut output = String::new();
    for index in 0..8 {
        output.push_str(&format!("finding {index}\n"));
    }
    output.push_str("[baseline_red] quoted marker\n");
    output.push_str(&"x".repeat(1000));
    output.push_str("\nci-guardrails-phase: style wall_seconds=1 exit=1\n");
    let lines = tail(&output);
    assert_eq!(lines.len(), 5, "{lines:?}");
    assert!(lines.iter().all(|line| line.len() <= 244), "{lines:?}");
    assert!(
        lines
            .iter()
            .any(|line| line.contains("[\u{200d}baseline_red]")),
        "{lines:?}"
    );
    assert!(
        lines.iter().all(|line| !line.contains("[baseline_red]")),
        "{lines:?}"
    );
    assert!(
        lines
            .iter()
            .all(|line| !line.starts_with("ci-guardrails-phase:"))
    );
}

#[test]
fn diagnostic_fingerprints_keep_the_tail_without_changing_the_repair_key() {
    let fingerprint = "diagnostic fingerprint sha256:abc123".to_string();
    let output = format!("checking\n{FINDING}\n");
    let with_output = BaselineRedFailures::new(vec![fingerprint.clone()], &output);
    let without_output = BaselineRedFailures::new(vec![fingerprint.clone()], "");
    assert_eq!(
        with_output.tail,
        vec!["checking".to_string(), FINDING.to_string()]
    );
    assert!(without_output.tail.is_empty());
    assert_eq!(with_output.identities, vec![fingerprint]);
    assert_eq!(with_output.identities, without_output.identities);
    assert_eq!(with_output.identity_digest, without_output.identity_digest);
    assert_eq!(with_output.omitted, without_output.omitted);
}

#[test]
fn named_failures_drop_the_tail() {
    let named = BaselineRedFailures::new(
        vec!["test suite::broken".to_string()],
        &format!("{FINDING}\n"),
    );
    assert!(named.tail.is_empty(), "{named:?}");
    let mixed = BaselineRedFailures::new(
        vec![
            "diagnostic fingerprint sha256:abc123".to_string(),
            "test suite::broken".to_string(),
        ],
        &format!("{FINDING}\n"),
    );
    assert!(mixed.tail.is_empty(), "{mixed:?}");
}
