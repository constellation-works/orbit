//! A surface difference a stop rule reaches and the description does not enumerate.

use super::markdown::{normalize_whitespace, sentences};
use super::text::{ceil_char, floor_char, truncate_chars};

const STOP_WINDOW_CHARS: usize = 160;

const UNLISTED_CUES: [&str; 9] = [
    "unlisted",
    "does not enumerate",
    "do not enumerate",
    "not enumerated",
    "does not list",
    "do not list",
    "not listed",
    "does not name",
    "do not name",
];

const SURFACE_CUES: [&str; 4] = [
    "surface",
    "behavioural difference",
    "behavioral difference",
    "difference table",
];

/// A sentence that already says what an unnamed difference does. The
/// code-health stop-and-report ("not a judgement call") is the specified
/// handling, and a table that keeps current behavior for unnamed fields is
/// a resolved surface [ORB-21174].
const RESOLUTION_CUES: [&str; 12] = [
    "does not stop",
    "do not stop",
    "keeps its current",
    "keep its current",
    "keeps their current",
    "keep their current",
    "retains current",
    "retain current",
    "preserve unspecified",
    "preserves unspecified",
    "not a judgement call",
    "not a judgment call",
];

/// A stop rule that reaches an unlisted surface, plus a concrete omission,
/// and no sentence that already resolves unnamed differences.
pub(super) fn surface_subject(description: &str) -> Option<String> {
    let split = sentences(description);
    if surface_resolved(&split) {
        return None;
    }
    let flat = split.join(" ").to_ascii_lowercase();
    if !stop_rule_reaches_unlisted_surface(&flat) {
        return None;
    }
    let subject = first_omission(&split)?;
    usable_subject(&subject).then_some(subject)
}

/// A resolution cue settles unnamed differences only in a sentence that also
/// names the unlisted surface. "Any field the table does not name keeps its
/// current behavior" does; "The retry timeout retains current behavior" is
/// about something else and leaves the omitted surface open [ORB-23275].
fn surface_resolved(sentences: &[String]) -> bool {
    sentences.iter().any(|sentence| {
        let lower = sentence.to_ascii_lowercase();
        RESOLUTION_CUES.iter().any(|cue| lower.contains(cue))
            && (lower.contains("unnamed")
                || SURFACE_CUES.iter().any(|cue| lower.contains(cue))
                || UNLISTED_CUES.iter().any(|cue| lower.contains(cue)))
    })
}

fn stop_rule_reaches_unlisted_surface(lower: &str) -> bool {
    let mut from = 0;
    while let Some(relative) = lower[from..].find("stop") {
        let at = from + relative;
        let start = floor_char(lower, at.saturating_sub(STOP_WINDOW_CHARS));
        let end = ceil_char(
            lower,
            (at + "stop".len() + STOP_WINDOW_CHARS).min(lower.len()),
        );
        let window = &lower[start..end];
        let unlisted = UNLISTED_CUES.iter().any(|cue| window.contains(cue));
        let surface = SURFACE_CUES.iter().any(|cue| window.contains(cue));
        if unlisted && surface {
            return true;
        }
        from = at + "stop".len();
        if from >= lower.len() {
            break;
        }
    }
    false
}

/// The subject of the first omission phrase, read from the first sentence that
/// has one, so a phrase wrapped over lines keeps its subject.
fn first_omission(sentences: &[String]) -> Option<String> {
    sentences
        .iter()
        .find_map(|sentence| omission_subject(sentence))
}

/// The subject of the first omission phrase in one sentence. The subject ends
/// at a markdown table cell separator `|`, so a table row yields only the cell
/// that holds the phrase [ORB-25039].
fn omission_subject(sentence: &str) -> Option<String> {
    let lower = sentence.to_ascii_lowercase();
    let mut best: Option<(usize, &str)> = None;
    for cue in ["omits ", "omitted ", "missing from"] {
        if let Some(at) = lower.find(cue)
            && best.is_none_or(|(previous, _)| at < previous)
        {
            best = Some((at, cue));
        }
    }
    let (at, cue) = best?;
    let subject = if cue == "missing from" {
        subject_before(sentence, at)
    } else {
        subject_after(sentence, at + cue.len())
    };
    Some(normalize_whitespace(&subject))
}

fn subject_after(sentence: &str, start: usize) -> String {
    let rest = &sentence[start..];
    let end = rest.find('|').unwrap_or(rest.len());
    truncate_chars(rest[..end].trim(), 120)
}

fn subject_before(sentence: &str, cue_at: usize) -> String {
    let before = &sentence[..cue_at];
    let start = before.rfind('|').map_or(0, |index| index + 1);
    let mut subject = before[start..].trim().to_string();
    let lower = subject.to_ascii_lowercase();
    for suffix in [" is", " are", " was", " were"] {
        if lower.ends_with(suffix) {
            subject.truncate(subject.len() - suffix.len());
            subject = subject.trim().to_string();
            break;
        }
    }
    if subject.chars().count() > 120 {
        let skip = subject.chars().count() - 120;
        subject = subject.chars().skip(skip).collect();
        if let Some(space) = subject.find(' ') {
            subject = subject[space + 1..].to_string();
        }
    }
    subject
}

fn usable_subject(subject: &str) -> bool {
    let lower = subject.to_ascii_lowercase();
    lower.chars().count() >= 3
        && lower != "nothing"
        && lower != "none"
        && !lower.starts_with("nothing ")
}
