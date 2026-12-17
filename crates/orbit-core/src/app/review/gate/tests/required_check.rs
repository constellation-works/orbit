//! Which forge check a reviewer's hosted-CI requirement names [ORB-34688].

use orbit_types::workflow::{ReviewEvidenceKind, ReviewEvidenceRequirement};

use crate::app::review::gate::required_check::names_check;

fn hosted(name: &str, hosted_check: Option<&str>) -> ReviewEvidenceRequirement {
    ReviewEvidenceRequirement {
        kind: ReviewEvidenceKind::HostedCi,
        name: name.into(),
        command: "make ci".into(),
        artifact: "validation/macos-make-ci.json".into(),
        os: None,
        hosted_check: hosted_check.map(Into::into),
    }
}

/// A requirement answers only the required check it names whole: never a
/// shorter check whose name it merely contains, or the matrix parent of the
/// job it names, which would let landing skip a job no required check covers.
#[test]
fn a_hosted_ci_requirement_names_only_the_whole_check() {
    let macos = "GitHub Actions ci (macos-latest) for candidate d9284d8c";
    for (name, hosted_check, check, names) in [
        (macos, None, "ci (macos-latest)", true),
        (macos, None, "CI (macOS-latest)", true),
        (macos, None, "ci", false),
        (macos, None, "macos", false),
        (macos, None, "ci (ubuntu-latest)", false),
        ("ci / build on macOS", None, "ci", false),
        ("ci / build on macOS", None, "ci / build", true),
        ("circle-ci macOS job", None, "ci", false),
        ("msrv", None, "msrv", true),
        ("", None, "", false),
        (macos, Some("ci (macos-latest)"), "ci (macos-latest)", true),
        (macos, Some("ci (macos-14)"), "ci (macos-latest)", false),
    ] {
        assert_eq!(
            names_check(&hosted(name, hosted_check), check),
            names,
            "requirement {name:?} (hosted_check {hosted_check:?}) against check {check:?}"
        );
    }
}
