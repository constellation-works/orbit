//! A required validation command that fails on the candidate's base exactly
//! as it fails on the candidate [ORB-14258].
//!
//! The integration branch has no merge gates of its own, so a check can be red
//! on the base every delivery starts from. A candidate that inherits that
//! failure did not cause it, and no repair of the candidate fixes it: step and
//! final recovery skip it, no `[BLOCKED]` PR is opened, and the task is held in
//! the backlog (a claimed leaf releases its claim) until the base moves to a
//! commit where the command passes.
//!
//! The failure text carries the typed [`BaselineRedHold`], written as JSON
//! straight after [`BASELINE_RED_MARKER`], so failure handoff, run
//! finalization and claim settlement read the hold from the step error they
//! already have. The hold's task-history entry records it as its
//! [`TaskDecision::BaselineRedHold`] beside a note of the same text, which
//! older readers and entries written before typed decisions still use;
//! history readers go through [`BaselineRedHold::from_entry`].
//!
//! [ORB-15374] The hold also names what fails on the base
//! ([`BaselineRedFailures`]), so the hold text, its verdicts and the
//! readiness detail say what is red, and the owner can file one repair task
//! per red base failure.
//!
//! [ORB-15375] A candidate whose failing tests all fail on the base too
//! introduced none of them, so it is not held: it proceeds, and the run, the
//! task and the pull request record those tests as known red
//! ([`KnownRedValidation`]).

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::diagnostic;
use super::failure_classification_text;
use crate::identity::lower_hex;
use crate::task::{TaskDecision, TaskHistoryEntry};

/// Error code of a required validation failure the base shares.
pub const BASELINE_RED_ERROR_CODE: &str = "baseline_red";

/// The bracketed marker form of [`BASELINE_RED_ERROR_CODE`].
pub const BASELINE_RED_MARKER: &str = "[baseline_red]";

/// Task history event that moves a task to `backlog` under a
/// [`BaselineRedHold`]. Admission withholds the task while the hold stands.
pub const BASELINE_RED_HOLD_EVENT: &str = "baseline_red_hold";

/// Task history event recording the latest check of a standing
/// [`BaselineRedHold`]. Its decision is the [`BaselineHoldVerdict`]; its note
/// is the verdict as JSON. It changes no status.
pub const BASELINE_RED_HOLD_VERDICT_EVENT: &str = "baseline_red_hold_verdict";

/// Task history event recording a required command a candidate failed only
/// with tests its base fails too [ORB-15375]. Its decision is the
/// [`KnownRedValidation`]; its note is the record's text.
pub const KNOWN_RED_VALIDATION_EVENT: &str = "known_red_validation";

/// The marker a [`KnownRedValidation`] note starts with.
pub const KNOWN_RED_MARKER: &str = "[known_red]";

/// Most failure identities a hold displays; the rest are counted and hashed.
const MAX_BASELINE_RED_FAILURES: usize = 20;

/// Lines of output a hold keeps when the base run names no failure.
const BASELINE_RED_TAIL_LINES: usize = 5;

/// Longest failure identity or output line a hold keeps, in bytes.
const MAX_BASELINE_RED_LINE_BYTES: usize = 240;

/// Failures the one-line description names before counting the rest.
const DESCRIBED_FAILURES: usize = 5;

/// Prefix of the synthetic identity a guard or diagnostic fingerprint stands
/// in with when the output names no failure by itself.
const DIAGNOSTIC_FINGERPRINT_PREFIX: &str = "diagnostic fingerprint sha256:";

/// Line prefixes of the bookkeeping a guard runner prints after its findings:
/// the `ci-guardrails-phase:` timing records, make's recipe-exit footer
/// (`make: *** [Makefile:9: target] Error 1`) and make's parallel-run notice
/// (`make: *** Waiting for unfinished jobs....`). The tail skips them so it
/// ends on the failing guard's output [ORB-30432]. Make's other `make: ***`
/// lines (`No rule to make target`, `missing separator`) are the failure
/// itself and stay. The recipe-exit footer stays too when it is the only
/// diagnostic: a silent failed recipe prints nothing else [ORB-30536].
const TAIL_BOOKKEEPING_PREFIXES: [&str; 3] = [
    "ci-guardrails-phase:",
    MAKE_RECIPE_FOOTER_PREFIX,
    "make: *** Waiting for unfinished jobs",
];

/// Start of make's recipe-exit footer (`make: *** [Makefile:9: target] Error 1`).
const MAKE_RECIPE_FOOTER_PREFIX: &str = "make: *** [";

/// Which base a required command failed on, and the command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BaselineRedHold {
    /// The ref the run synchronized onto (`origin/agent-main`, say). The hold
    /// lifts only after this ref points at a new commit where the command
    /// passes. Empty when the run did not report it; admission keeps the hold
    /// until the base ref can be resolved.
    #[serde(default)]
    pub base_ref: String,
    /// The base commit the command failed on.
    pub base_sha: String,
    /// The required command, as configured.
    pub command: String,
    /// The run that observed the failure.
    #[serde(default)]
    pub run_id: String,
    /// What the failing run reported testing, for a command that selects its
    /// own tests [ORB-15131]. A moved base is checked on this selection, so a
    /// tip that would select nothing of its own cannot lift the hold. Absent
    /// for a command that reports no selection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<serde_json::Value>,
    /// What the base run named as failing [ORB-15374]. Empty for a hold
    /// recorded before holds kept it.
    #[serde(default, skip_serializing_if = "BaselineRedFailures::is_empty")]
    pub failures: BaselineRedFailures,
}

impl BaselineRedHold {
    /// `detail` prefixed with the marker and this hold, the form both the
    /// step failure and the hold note use.
    #[must_use]
    pub fn text(&self, detail: &str) -> String {
        let hold = serde_json::to_string(self).unwrap_or_else(|_| "{}".to_string());
        format!("{BASELINE_RED_MARKER} {hold} {}", detail.trim())
    }

    /// `; failing: ...` naming the hold's failures, or nothing for a hold
    /// that records none, to end a sentence about the hold.
    #[must_use]
    pub fn failures_clause(&self) -> String {
        self.failures
            .describe()
            .map(|described| format!("; {described}"))
            .unwrap_or_default()
    }

    /// The hold a [`BASELINE_RED_HOLD_EVENT`] history entry records: its
    /// decision, or for an entry written before typed decisions, its note.
    /// Any other entry records none, even when its note quotes a step
    /// failure's hold text.
    #[must_use]
    pub fn from_entry(entry: &TaskHistoryEntry) -> Option<Self> {
        match &entry.decision {
            Some(TaskDecision::BaselineRedHold(hold)) => Some(hold.clone()),
            Some(_) => None,
            None if entry.event == BASELINE_RED_HOLD_EVENT => {
                Self::from_text(entry.note.as_deref()?)
            }
            None => None,
        }
        .filter(Self::valid)
    }

    /// Whether the hold names the base commit and command it holds for.
    fn valid(&self) -> bool {
        !self.base_sha.trim().is_empty() && !self.command.trim().is_empty()
    }

    /// The hold a step failure message carries, if any. History entries are
    /// read with [`Self::from_entry`].
    #[must_use]
    pub fn from_text(text: &str) -> Option<Self> {
        let text = failure_classification_text(text);
        let (_, rest) = text.split_once(BASELINE_RED_MARKER)?;
        serde_json::Deserializer::from_str(rest.trim_start())
            .into_iter::<Self>()
            .next()?
            .ok()
            .filter(Self::valid)
    }
}

/// What a red base run named as failing, bounded so the persisted hold stays
/// small [ORB-15374].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BaselineRedFailures {
    /// SHA-256 of the complete normalized identity set, before display bounds.
    /// Absent for older holds and output-only failures. Repair deduplication
    /// uses this digest so omitted or shortened identities remain distinct.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_digest: Option<String>,
    /// Each failure the run's output names, sorted: a failed test
    /// (`test <binary-id> <test>` for nextest, `test <name>` for libtest) or
    /// a compiler or lint error at its location. At most 20.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub identities: Vec<String>,
    /// Identities the run named beyond those kept.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub omitted: usize,
    /// The last non-blank output lines, at most 5, kept only when it names no
    /// failure, or only synthetic `diagnostic fingerprint sha256:` identities
    /// that carry no readable text of their own [F2026-12-223]. It never
    /// enters `identity_digest`, so repair deduplication ignores it. Trailing
    /// guard phase records and make's recipe-error footer are omitted when
    /// another line in the five-line tail is diagnostic.
    /// A colonless `FAIL` header counts as diagnostic; ordinary progress and
    /// GNU Make directory banners do not. Otherwise the footer stays, taking
    /// a slot in the five-line limit.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tail: Vec<String>,
}

impl BaselineRedFailures {
    /// The failures `identities` names, as a run's output parses them, or
    /// the tail of `output` when there are none.
    ///
    /// nextest also echoes each failed test's libtest line, whose bare name
    /// the qualified `test <binary-id> <test>` identity already covers, so
    /// the bare one is dropped.
    #[must_use]
    pub fn new(identities: impl IntoIterator<Item = String>, output: &str) -> Self {
        let identities = identities
            .into_iter()
            .map(|identity| identity.trim().to_string())
            .filter(|identity| !identity.is_empty())
            .collect::<std::collections::BTreeSet<_>>();
        let qualified = identities
            .iter()
            .filter_map(|identity| identity.strip_prefix("test ")?.split_once(' '))
            .map(|(_, test)| format!("test {test}"))
            .collect::<std::collections::BTreeSet<_>>();
        let identities = identities
            .into_iter()
            .filter(|identity| !qualified.contains(identity))
            .collect::<Vec<_>>();
        if identities.is_empty() {
            return Self {
                tail: output_tail(output),
                ..Self::default()
            };
        }
        // Frame each sorted identity by its byte length: embedded delimiters
        // cannot make two different sets share the same digest input.
        let mut digest = Sha256::new();
        digest.update(b"baseline-red-failures-v1\0");
        for identity in &identities {
            digest.update((identity.len() as u64).to_be_bytes());
            digest.update(identity.as_bytes());
        }
        let omitted = identities.len().saturating_sub(MAX_BASELINE_RED_FAILURES);
        // A diagnostic fingerprint is an opaque hash: the output's tail is the
        // only readable evidence the hold has of what failed.
        let tail = if identities
            .iter()
            .all(|identity| identity.starts_with(DIAGNOSTIC_FINGERPRINT_PREFIX))
        {
            output_tail(output)
        } else {
            Vec::new()
        };
        Self {
            identity_digest: Some(lower_hex(digest.finalize())),
            identities: identities
                .into_iter()
                .take(MAX_BASELINE_RED_FAILURES)
                .map(|identity| bounded_line(&identity))
                .collect(),
            omitted,
            tail,
        }
    }

    /// Whether the run named nothing, or the hold predates the record.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.identities.is_empty() && self.tail.is_empty()
    }

    /// One line naming the failures (`failing: ...`), or `None` when there
    /// are none.
    #[must_use]
    pub fn describe(&self) -> Option<String> {
        if !self.identities.is_empty() {
            let shown = self
                .identities
                .iter()
                .take(DESCRIBED_FAILURES)
                .map(|identity| {
                    let display = identity.strip_prefix("test ").unwrap_or(identity);
                    format!(
                        "`{}`",
                        diagnostic::neutralize_control_plane_markers(display)
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            let more = self.identities.len().saturating_sub(DESCRIBED_FAILURES) + self.omitted;
            return Some(if more == 0 {
                format!("failing: {shown}")
            } else {
                format!("failing: {shown} and {more} more")
            });
        }
        (!self.tail.is_empty()).then(|| {
            format!(
                "no failing test named; the output ends {}",
                self.tail
                    .iter()
                    .map(|line| format!("`{}`", diagnostic::neutralize_control_plane_markers(line)))
                    .collect::<Vec<_>>()
                    .join(" / ")
            )
        })
    }
}

/// A check of a standing [`BaselineRedHold`], recorded on a
/// [`BASELINE_RED_HOLD_VERDICT_EVENT`] entry as its
/// [`TaskDecision::BaselineHoldVerdict`] and, as JSON, its note.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BaselineHoldVerdict {
    /// The command passed on a new base tip, so admission may hand the task out.
    pub lifted: bool,
    /// Why, naming the base tip checked and the command.
    pub reason: String,
}

impl BaselineHoldVerdict {
    /// The verdict's note text: the verdict as JSON, which readers written
    /// before typed decisions parse.
    #[must_use]
    pub fn text(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".to_string())
    }

    /// The verdict a [`BASELINE_RED_HOLD_VERDICT_EVENT`] history entry
    /// records: its decision, or for an entry written before typed decisions,
    /// its note. Any other entry records none.
    #[must_use]
    pub fn from_entry(entry: &TaskHistoryEntry) -> Option<Self> {
        match &entry.decision {
            Some(TaskDecision::BaselineHoldVerdict(verdict)) => Some(verdict.clone()),
            Some(_) => None,
            None if entry.event == BASELINE_RED_HOLD_VERDICT_EVENT => {
                serde_json::from_str(entry.note.as_deref()?).ok()
            }
            None => None,
        }
    }
}

/// A required command a candidate failed only with tests its base fails too
/// [ORB-15375]. The candidate introduced none of them, so delivery proceeds,
/// and this record says which tests were known red on the run, the task's
/// history ([`KNOWN_RED_VALIDATION_EVENT`]) and the pull request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownRedValidation {
    /// The required command, as configured.
    pub command: String,
    /// The base commit the same tests fail on.
    pub base_sha: String,
    /// The candidate commit validated.
    pub tested_head: String,
    /// The run that validated it.
    pub run_id: String,
    /// The candidate's failing tests, every one also failing on the base.
    pub failures: BaselineRedFailures,
}

impl KnownRedValidation {
    /// `detail` prefixed with the marker and this record, the task history
    /// note's form.
    #[must_use]
    pub fn text(&self, detail: &str) -> String {
        let record = serde_json::to_string(self).unwrap_or_else(|_| "{}".to_string());
        format!("{KNOWN_RED_MARKER} {record} {}", detail.trim())
    }

    /// The record a history entry carries: its decision, or for an entry
    /// written before typed decisions, its note.
    #[must_use]
    pub fn from_entry(entry: &TaskHistoryEntry) -> Option<Self> {
        match &entry.decision {
            Some(TaskDecision::KnownRedValidation(record)) => Some(record.clone()),
            Some(_) => None,
            None => Self::from_legacy_note(entry.note.as_deref()?),
        }
        .filter(|record| !record.command.trim().is_empty())
    }

    /// Legacy reader: the record a note written before typed decisions
    /// carries after the marker.
    fn from_legacy_note(text: &str) -> Option<Self> {
        let text = failure_classification_text(text);
        let (_, rest) = text.split_once(KNOWN_RED_MARKER)?;
        serde_json::Deserializer::from_str(rest.trim_start())
            .into_iter::<Self>()
            .next()?
            .ok()
    }

    /// Every failure kept, as a markdown list item each, then a count of
    /// those omitted.
    #[must_use]
    pub fn failure_lines(&self) -> Vec<String> {
        let mut lines = self
            .failures
            .identities
            .iter()
            .map(|identity| format!("`{}`", identity.strip_prefix("test ").unwrap_or(identity)))
            .collect::<Vec<_>>();
        if self.failures.omitted > 0 {
            lines.push(format!("and {} more", self.failures.omitted));
        }
        lines
    }
}

/// Whether a step failure says its required validation is red on the base.
#[must_use]
pub fn is_baseline_red_failure(error_code: Option<&str>, message: Option<&str>) -> bool {
    error_code == Some(BASELINE_RED_ERROR_CODE)
        || message.is_some_and(|message| {
            failure_classification_text(message).contains(BASELINE_RED_MARKER)
        })
}

fn is_zero(count: &usize) -> bool {
    *count == 0
}

/// Whether `line` is trailing bookkeeping, not a finding.
fn is_tail_bookkeeping(line: &str) -> bool {
    TAIL_BOOKKEEPING_PREFIXES
        .iter()
        .any(|prefix| line.starts_with(prefix))
}

/// Whether `line` reads as a diagnostic (`tool: message`, `FAIL ...`)
/// rather than progress text such as `checking prerequisites` or GNU Make's
/// entering/leaving directory banners.
fn is_tail_diagnostic(line: &str) -> bool {
    (line.contains(": ") && !is_make_directory_banner(line))
        || line == "FAIL"
        || line.starts_with("FAIL ")
}

/// Whether `line` is a GNU Make entering/leaving directory progress banner.
fn is_make_directory_banner(line: &str) -> bool {
    let Some((program, message)) = line.split_once(": ") else {
        return false;
    };
    let is_make = ["make", "gmake"].iter().any(|name| {
        program == *name
            || program
                .strip_prefix(name)
                .and_then(|suffix| suffix.strip_prefix('['))
                .and_then(|depth| depth.strip_suffix(']'))
                .is_some_and(|depth| {
                    !depth.is_empty() && depth.chars().all(|ch| ch.is_ascii_digit())
                })
    });
    is_make
        && (message.starts_with("Entering directory ") || message.starts_with("Leaving directory "))
}

/// The last [`BASELINE_RED_TAIL_LINES`] non-blank lines of `output` without
/// the trailing bookkeeping of [`TAIL_BOOKKEEPING_PREFIXES`], color codes
/// dropped and each line bounded. Make's recipe-exit footer stays when no
/// other kept line is a diagnostic, so a silent failed recipe still names its
/// target and exit status, taking one of the five slots even after progress or
/// directory banners. A diagnostic in the last five findings, including a
/// colonless `FAIL` header, outranks the footer. Output made only of
/// bookkeeping keeps its unfiltered tail.
fn output_tail(output: &str) -> Vec<String> {
    let all = output
        .lines()
        .map(|line| strip_ansi(line).trim().to_string())
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>();
    let mut findings = all
        .iter()
        .filter(|line| !is_tail_bookkeeping(line))
        .cloned()
        .collect::<Vec<_>>();
    let retained = &findings[findings.len().saturating_sub(BASELINE_RED_TAIL_LINES)..];
    if !findings.is_empty() && !retained.iter().any(|line| is_tail_diagnostic(line)) {
        findings = all
            .iter()
            .filter(|line| {
                line.starts_with(MAKE_RECIPE_FOOTER_PREFIX) || !is_tail_bookkeeping(line)
            })
            .cloned()
            .collect();
    }
    let lines = if findings.is_empty() { all } else { findings };
    lines[lines.len().saturating_sub(BASELINE_RED_TAIL_LINES)..]
        .iter()
        .map(|line| bounded_line(&diagnostic::neutralize_control_plane_markers(line)))
        .collect()
}

/// `text` without its ANSI escape sequences (`ESC [ ... <letter>`).
fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch != '\u{1b}' {
            out.push(ch);
            continue;
        }
        if chars.next() == Some('[') {
            for next in chars.by_ref() {
                if next.is_ascii_alphabetic() {
                    break;
                }
            }
        }
    }
    out
}

/// `line` cut to [`MAX_BASELINE_RED_LINE_BYTES`] on a character boundary.
fn bounded_line(line: &str) -> String {
    if line.len() <= MAX_BASELINE_RED_LINE_BYTES {
        return line.to_string();
    }
    let mut cut = MAX_BASELINE_RED_LINE_BYTES;
    while !line.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}…", &line[..cut])
}
