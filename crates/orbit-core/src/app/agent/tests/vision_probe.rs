//! The probe report records a finished run from that run's canary check.
//! A miss stays `image_not_seen` when the probe run itself succeeded, and a
//! returned code stays `seen`. One crew's result does not rewrite the other.

use orbit_types::workflow::StepFailureCode;

use crate::app::agent::vision_probe::{VisionProbeResult, classify};
use crate::app::run::PipelineWaitStatus;

const MISS_MESSAGE: &str = "[image_not_seen] provider `codex` finished without returning the \
                            canary code in `result.canary` (it returned a different code)";

#[test]
fn successful_run_without_the_code_is_image_not_seen_and_a_returned_code_is_seen() {
    let (miss, miss_detail) = classify(&PipelineWaitStatus::Success, None, None, Some(false));
    assert_eq!(miss, VisionProbeResult::ImageNotSeen);
    assert_eq!(
        miss_detail.as_deref(),
        Some("finished without returning the canary code"),
        "a completed probe that did not return the code is image_not_seen"
    );

    let (seen, seen_detail) = classify(&PipelineWaitStatus::Success, None, None, Some(true));
    assert_eq!(seen, VisionProbeResult::Seen);
    assert!(
        seen_detail.is_none(),
        "a returned canary code is seen, got {seen_detail:?}"
    );
    assert_ne!(
        miss, seen,
        "one crew's miss must not replace another crew's seen result"
    );

    let (verified, verified_detail) = classify(
        &PipelineWaitStatus::Failed,
        Some(MISS_MESSAGE),
        Some(&StepFailureCode::ImageNotSeen),
        None,
    );
    assert_eq!(verified, VisionProbeResult::ImageNotSeen);
    assert_eq!(
        verified_detail.as_deref(),
        Some(MISS_MESSAGE),
        "the diagnostic text is kept as the row's detail"
    );

    let (text_only, _) = classify(&PipelineWaitStatus::Failed, Some(MISS_MESSAGE), None, None);
    assert_eq!(
        text_only,
        VisionProbeResult::Failed,
        "display text alone is never matched: only the typed code is a verified miss"
    );

    let (unrelated, _) = classify(
        &PipelineWaitStatus::Failed,
        Some("image_not_seen: agent declared it"),
        Some(&StepFailureCode::Other(
            "agent_invocation_failed".to_string(),
        )),
        None,
    );
    assert_eq!(unrelated, VisionProbeResult::Failed);

    let (failed, _) = classify(
        &PipelineWaitStatus::Failed,
        Some("provider exited before the canary check"),
        None,
        Some(true),
    );
    assert_eq!(
        failed,
        VisionProbeResult::Failed,
        "a run that failed after the code was returned stays failed"
    );
}
