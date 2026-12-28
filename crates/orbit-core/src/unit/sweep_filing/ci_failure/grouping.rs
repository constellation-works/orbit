//! Grouping current failures by root cause, and the identities a cluster keys on.

use orbit_engine::ci_log_signature::LineKind;
use orbit_tools::github_cli::strip_ansi_sequences;
use orbit_types::task::CiFailureSource;
use orbit_types::workflow::{BoundCiDiagnosticUnit, CiFailureRow};
use std::collections::{BTreeMap, BTreeSet};

use super::cluster::{FailureCluster, job_log_source};
use super::evidence::{CapturedFailure, selected_diagnostic, selected_diagnostic_unit};
use super::fields::text;
use super::log_signature::{
    classify_log_lines, compiler_cause, error_signature, is_libtest_stdout_header,
    legacy_signature, legacy_temp_name_error_signature, signature_payload,
};
use crate::unit::sweep_filing::digest;

/// Group current failures by root cause.
///
/// Preserves the order collection chose (integration head first, then release,
/// then pull requests), so the filing cap spends itself on the heads that gate
/// delivery.
pub(super) fn cluster_failures(failures: &[CapturedFailure]) -> Vec<FailureCluster> {
    let mut order: Vec<String> = Vec::new();
    let mut grouped: BTreeMap<String, FailureCluster> = BTreeMap::new();

    for failure in failures {
        let row = &failure.row;
        // A listed-but-uninvestigated failure carries no job, step, or log —
        // only a run URL. Filing a task from it would produce a task whose
        // evidence section is empty, which is worse than reporting it as an
        // unfiled bound. `truncation` already names how many there were.
        if row.run.investigated != Some(true) {
            continue;
        }
        let workflow = text(row.run.workflow.as_deref()).to_owned();
        let (job, step) = failing_job_and_step(row);
        let selected = selected_diagnostic_unit(failure);
        let raw_excerpt = selected
            .map(BoundCiDiagnosticUnit::text)
            .unwrap_or_else(|| text(row.log_excerpt.as_deref()));
        let log_excerpt = strip_ansi_sequences(raw_excerpt);
        let signature = error_signature(&log_excerpt, &step);
        // Tasks filed before temp-directory names were collapsed keep the old
        // text and the keys digested from it.
        let prior_signature = Some(legacy_temp_name_error_signature(&log_excerpt, &step).text)
            .filter(|prior| *prior != signature.text);
        let test_names = failure_test_names(failure);
        let test_identity = test_names.join("\u{1f}");
        let grouping_identity = if test_identity.is_empty() {
            format!("signature:{}", signature.text)
        } else {
            format!("test:{test_identity}:{}", signature.text)
        };
        let tested_commit = tested_commit(row);

        let regions = selected.and_then(BoundCiDiagnosticUnit::as_failure_regions);
        // Partial command retention cannot prove an exhaustive compiler set.
        let compiler_cause = regions
            .is_none()
            .then(|| compiler_cause(&log_excerpt))
            .flatten();
        let legacy_key = (compiler_cause.is_some() || !test_identity.is_empty()).then(|| {
            let lines = classify_log_lines(&log_excerpt);
            let legacy = legacy_signature(&lines, &step);
            digest(&[&workflow, &job, &step, &legacy])
        });
        // Cross-job consolidation requires the complete compiler diagnostic
        // set, exact source locations and the same observed checkout. Generic
        // step wrappers and shared paths are never sufficient.
        let test_keyed =
            compiler_cause.is_none() && !test_identity.is_empty() && !signature.step_fallback;
        let test_key = |text: &str| digest(&[&workflow, "test", &test_identity, text]);
        let job_key = |text: &str| digest(&[&workflow, &job, &step, text]);
        let failure_key = match &compiler_cause {
            Some(cause) => digest(&["compiler", cause, &tested_commit]),
            None if test_keyed => test_key(&signature.text),
            None => job_key(&signature.text),
        };
        let cluster_key = if compiler_cause.is_some() || test_keyed {
            digest(&[&failure_key, &tested_commit])
        } else {
            digest(&[&workflow, &step, &grouping_identity, &tested_commit])
        };

        let per_job_key = job_key(&signature.text);
        let mut prior_keys = Vec::new();
        if let Some(prior) = &prior_signature {
            prior_keys.push(job_key(prior));
            if test_keyed {
                prior_keys.push(test_key(prior));
            }
        }
        let cluster = grouped.entry(cluster_key.clone()).or_insert_with(|| {
            order.push(cluster_key.clone());
            FailureCluster {
                failure_key,
                cluster_key: cluster_key.clone(),
                workflow,
                job: job.clone(),
                jobs: BTreeSet::new(),
                step,
                tested_commit,
                signature: signature.text,
                prior_signatures: BTreeSet::new(),
                compiler_cause,
                legacy_keys: BTreeSet::new(),
                signature_is_step_fallback: signature.step_fallback,
                log_excerpt,
                failure_region_note: regions.map(|regions| {
                    // Same marker diagnostic.rs emits. Absent, the sentence
                    // below is unchanged from the pre-cut note.
                    let cut_sentence = if regions.has_cut_block() {
                        " A block cut short of its end is marked in the text and is not complete context."
                    } else {
                        ""
                    };
                    format!(
                        "_Failure regions from a completely scanned command; the full command was not retained. {} of {} source bytes omitted, including {} assertion payload bytes. All {} recognized failure anchors and bounded context are retained (64 KiB selection limit).{cut_sentence}_\n\n",
                        regions.omitted_bytes,
                        regions.command_bytes,
                        regions.assertion_payload_omitted_bytes,
                        regions.failure_anchor_count,
                    )
                }),
                log_truncated: row.log_truncated.unwrap_or(false),
                log_source_job: job_log_source(row),
                runs: Vec::new(),
                sources: Vec::new(),
            }
        });
        if !job.is_empty() {
            cluster.jobs.insert(job);
        }
        if let Some(key) = legacy_key {
            cluster.legacy_keys.insert(key);
        }
        cluster.legacy_keys.extend(prior_keys);
        cluster.prior_signatures.extend(prior_signature);
        // Preserve shipped per-job ownership after the test-key migration.
        // These tags are exact identities, not broader material fingerprints.
        if per_job_key != cluster.failure_key {
            cluster.legacy_keys.insert(per_job_key);
        }
        cluster.sources.push(failure_source(row));
        cluster.runs.push(failure.clone());
    }

    order
        .into_iter()
        .filter_map(|key| grouped.remove(&key))
        .collect()
}

/// The single job and step whose evidence passed registration.
fn failing_job_and_step(failure: &CiFailureRow) -> (String, String) {
    let Some(job) = failure.failed_jobs.as_ref().and_then(|jobs| jobs.first()) else {
        return (String::new(), String::new());
    };
    let step = job
        .failed_steps
        .as_ref()
        .and_then(|steps| steps.first())
        .and_then(|step| step.name.as_deref());
    (text(job.name.as_deref()).to_owned(), text(step).to_owned())
}

/// The observed checkout, validated before clustering. Event and PR heads
/// are never substitutes for the commit the supplying job tested.
pub(super) fn tested_commit(failure: &CiFailureRow) -> String {
    failure
        .run
        .actual_checkout_shas
        .as_ref()
        .and_then(|shas| shas.first())
        .cloned()
        .unwrap_or_default()
}

/// Extract stable test identities from the diagnostic or an explicit
/// collector field. These are intentionally separate from the normalized
/// error signature: a manual task may name the test without copying the CI
/// wrapper labels or the exact diagnostic wording.
pub(super) fn failure_test_names(failure: &CapturedFailure) -> Vec<String> {
    let row = &failure.row;
    let mut names = BTreeSet::new();
    names.extend(
        [
            row.test_name.as_ref(),
            row.failing_test.as_ref(),
            row.failed_test.as_ref(),
        ]
        .into_iter()
        .flatten()
        .chain(
            [&row.test_names, &row.failing_tests, &row.failed_tests]
                .into_iter()
                .flatten()
                .flatten(),
        )
        .map(|name| name.trim())
        .filter(|name| !name.is_empty())
        .map(ToOwned::to_owned),
    );

    let log = selected_diagnostic(failure).unwrap_or_else(|| text(row.log_excerpt.as_deref()));
    let log = strip_ansi_sequences(log);
    let mut after_failures_header = false;
    for (kind, line) in classify_log_lines(&log) {
        if matches!(
            kind,
            LineKind::RunCommand | LineKind::CommandBody | LineKind::ParamDump | LineKind::EndGroup
        ) {
            after_failures_header = false;
            continue;
        }
        let payload = signature_payload(line);
        let line = payload.trim().to_string();
        if line == "failures:" || line == "errors:" {
            after_failures_header = true;
            continue;
        }
        if is_libtest_stdout_header(&line) || line.starts_with("test result:") {
            after_failures_header = false;
        }
        if let Some(rest) = line.strip_prefix("test ")
            && let Some((name, suffix)) = rest.split_once(" ... ")
            && matches!(suffix.split_whitespace().next(), Some("failed"))
            && !name.trim().is_empty()
        {
            names.insert(name.trim().to_string());
        }
        if let Some(rest) = line.strip_prefix("thread '")
            && let Some((name, suffix)) = rest.split_once("' panicked")
            && !name.trim().is_empty()
            && !matches!(name.trim(), "main" | "<unnamed>")
            && !suffix.trim().is_empty()
        {
            names.insert(name.trim().to_string());
        }
        if let Some(rest) = line.strip_prefix("thread \"")
            && let Some((name, suffix)) = rest.split_once("\" panicked")
            && !name.trim().is_empty()
            && !matches!(name.trim(), "main" | "<unnamed>")
            && !suffix.trim().is_empty()
        {
            names.insert(name.trim().to_string());
        }
        if let Some(rest) = line.strip_prefix("fail [")
            && let Some((_, name)) = rest.split_once(']')
            && !name.trim().is_empty()
        {
            names.insert(name.trim().to_string());
        }
        if after_failures_header
            && (payload.starts_with(' ') || payload.starts_with('\t'))
            && !line.contains(' ')
            && !line.starts_with("----")
            && !line.starts_with("thread")
            && !line.starts_with("error")
            && !line.starts_with("assertion")
        {
            names.insert(line.trim().to_string());
        }
    }
    names.into_iter().collect()
}

/// Parse supplying provenance at the snapshot boundary, before dedupe comparisons.
fn failure_source(run: &CiFailureRow) -> CiFailureSource {
    CiFailureSource {
        run_id: run.run.run_id.display(),
        job_id: run.job_id.display(),
        checkout: tested_commit(run),
    }
}
