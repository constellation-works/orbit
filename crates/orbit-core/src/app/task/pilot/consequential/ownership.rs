//! An ownership or policy choice the description leaves open.

use std::ops::Range;

use super::markdown::{blocks, resolve_underscores, split_sentences};
use super::text::{contains_term, joins_after, joins_before};

const OPEN_MARKERS: [&str; 9] = [
    "choose whether",
    "undecided",
    "left open",
    "unsettled",
    "not decided",
    "must choose",
    "does not choose",
    "do not choose",
    "decision required",
];

/// Phrases that cancel an ownership or policy reading in their clause.
/// "ordinary implementation" keeps a naming policy that the spec already
/// classifies as an implementer choice from holding.
const OWNERSHIP_NEGATIONS: [&str; 7] = [
    "no ownership",
    "no policy",
    "no policies",
    "not an ownership",
    "not a policy",
    "not undecided",
    "ordinary implementation",
];

/// Later-sentence verbs that state which ownership or policy to keep.
/// A same-sentence open marker still wins. A negated verb ("do not
/// preserve", "doesn't keep") is not a resolution [ORB-23274]. "not only ...
/// but also ..." affirms the verb.
const OWNERSHIP_RESOLUTION_VERBS: [&str; 9] = [
    "preserve",
    "preserves",
    "preserving",
    "keep",
    "keeps",
    "keeping",
    "retain",
    "retains",
    "retaining",
];

/// Ownership or policy left open in one sentence, unless a later sentence
/// resolves that same choice. An open marker wins over settlement words in
/// that sentence: "choose whether to preserve the current ownership policy"
/// is still undecided. A later sentence that only says "undecided" does not
/// attach the choice named in a different sentence. A later keep, preserve
/// or retain of the same choice clears it when that sentence has no open
/// marker [ORB-23274]. A resolution that precedes the open marker does not,
/// and a negated verb ("do not preserve") is not a resolution. "not only ...
/// but also ..." affirms the verb and does resolve the choice.
pub(super) fn ownership_name(description: &str) -> Option<&'static str> {
    let mut open = Vec::new();
    for block in blocks(description) {
        let resolved = resolve_underscores(&block);
        let text_sentences = split_sentences(&resolved.text);
        let scan_sentences = split_sentences(&resolved.scan);
        debug_assert_eq!(text_sentences.len(), scan_sentences.len());
        for (text_sentence, scan_sentence) in text_sentences.into_iter().zip(scan_sentences) {
            let text_lower = text_sentence.to_ascii_lowercase();
            let scan_lower = scan_sentence.to_ascii_lowercase();
            debug_assert_eq!(text_lower.len(), scan_lower.len());
            // Split only to scope a negation. An ordinary comma can separate
            // a choice from its open marker ("the retry policy, still unsettled").
            let has_negation = ownership_negated(&scan_lower);
            let ranges: Vec<_> = if has_negation {
                clause_ranges(&scan_lower)
                    .into_iter()
                    .filter(|range| !ownership_negated(&scan_lower[range.clone()]))
                    .collect()
            } else {
                std::iter::once(0..scan_lower.len()).collect()
            };
            let sentence_is_open = ranges
                .iter()
                .any(|range| sentence_has_open_marker(&scan_lower[range.clone()]));
            for range in ranges {
                let scan_clause = &scan_lower[range.clone()];
                let text_clause = &text_lower[range];
                let Some(name) = ownership_choice_name(scan_clause) else {
                    continue;
                };
                let choice = (name, ownership_choice_identity(text_clause, name));
                if sentence_has_open_marker(scan_clause) {
                    if !open.contains(&choice) {
                        open.push(choice);
                    }
                } else if !sentence_is_open && ownership_resolution(scan_clause) {
                    open.retain(|current| *current != choice);
                }
            }
        }
    }
    open.into_iter()
        .max_by_key(|(name, _)| rank(name))
        .map(|(name, _)| name)
}

fn clause_ranges(lower: &str) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let mut start = 0;
    for (at, character) in lower.char_indices() {
        if matches!(character, ',' | ';' | '—') {
            ranges.push(start..at);
            start = at + character.len_utf8();
        }
    }
    ranges.push(start..lower.len());
    ranges
}

fn ownership_negated(lower: &str) -> bool {
    OWNERSHIP_NEGATIONS.iter().any(|cue| lower.contains(cue))
}

/// Match open markers on word boundaries. Wording that leaves the marker's
/// relation to the ownership or policy choice unclear keeps the hold.
fn sentence_has_open_marker(lower: &str) -> bool {
    OPEN_MARKERS.iter().any(|cue| contains_term(lower, cue))
}

/// Retain the policy's modifiers independently from its user-facing label.
/// An unqualified policy only resolves another unqualified policy; ambiguity
/// should leave a hold in place rather than clear a potentially different one.
/// An internal or literal edge underscore stays, so identifiers remain distinct
/// from digits. Adjacent inline delimiters (such as a closing backtick and the
/// following space) do not reset modifiers; clause punctuation still does.
fn ownership_choice_identity(lower: &str, name: &str) -> String {
    if name == "the ownership choice" {
        return name.to_string();
    }
    let mut modifiers = Vec::new();
    let mut start = 0;
    let mut last_end = 0;
    while start < lower.len() {
        let Some(offset) =
            lower[start..].find(|c: char| c.is_alphanumeric() || c == '_' || c == '-')
        else {
            break;
        };
        let word_start = start + offset;
        if lower[last_end..word_start].contains([',', ';', ':', '—', '(', ')']) {
            modifiers.clear();
        }
        let word_len = lower[word_start..]
            .find(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
            .unwrap_or(lower.len() - word_start);
        let word = &lower[word_start..word_start + word_len];
        start = word_start + word_len;
        last_end = start;
        if matches!(word, "policy" | "policies") {
            break;
        }
        if matches!(
            word,
            "the"
                | "a"
                | "an"
                | "current"
                | "existing"
                | "preserve"
                | "preserves"
                | "preserving"
                | "keep"
                | "keeps"
                | "keeping"
                | "retain"
                | "retains"
                | "retaining"
                | "whether"
                | "to"
                | "is"
        ) {
            modifiers.clear();
        } else {
            modifiers.push(word);
        }
    }
    modifiers.join(" ")
}

fn ownership_choice_name(lower: &str) -> Option<&'static str> {
    let ownership = contains_term(lower, "ownership");
    let policy = contains_term(lower, "policy") || contains_term(lower, "policies");
    if !ownership && !policy {
        return None;
    }
    Some(if lower.contains("ownership policy") {
        "the ownership policy"
    } else if ownership {
        "the ownership choice"
    } else {
        "the policy choice"
    })
}

/// A keep, preserve or retain that is not itself negated. "do not preserve"
/// and "doesn't keep" leave the choice open. "not only preserve ... but also ..."
/// affirms the verb and resolves the choice.
fn ownership_resolution(lower: &str) -> bool {
    OWNERSHIP_RESOLUTION_VERBS
        .iter()
        .any(|verb| resolution_verb_applies(lower, verb))
}

fn resolution_verb_applies(lower: &str, verb: &str) -> bool {
    let mut from = 0;
    while let Some(relative) = lower[from..].find(verb) {
        let at = from + relative;
        let end = at + verb.len();
        let word = !joins_before(lower, at) && !joins_after(lower, end);
        if word && !resolution_verb_negated(lower, at) {
            return true;
        }
        from = end;
        if from >= lower.len() {
            break;
        }
    }
    false
}

fn resolution_verb_negated(lower: &str, verb_at: usize) -> bool {
    // Walk back over any intervening adverbs ("do not automatically
    // preserve", "never automatically keep"); a negation within that
    // short window negates the verb, an unrelated word ends the scan so
    // an affirmative verb preceded by an adverb still resolves.
    // "only" ends in "ly", so the walk reaches "not" in "not only
    // preserve ... but also ...". That correlative affirms the verb.
    // A typographic apostrophe ("don’t") reads as the ASCII one, and "no"
    // negates only as "no longer".
    let prefix = lower[..verb_at].trim_end();
    let mut scanned = 0;
    let mut only_in_window = false;
    let mut after_longer = false;
    for token in prefix.rsplit(|c: char| c.is_whitespace()) {
        let token = token
            .trim_matches(|c: char| !c.is_alphanumeric() && c != '\'' && c != '\u{2019}')
            .replace('\u{2019}', "'");
        let token = token.as_str();
        if token.is_empty() {
            continue;
        }
        scanned += 1;
        if scanned > 4 {
            break;
        }
        let no_longer = token == "no" && after_longer;
        after_longer = token == "longer";
        if no_longer
            || token == "not"
            || token == "never"
            || token == "cannot"
            || token.ends_with("n't")
        {
            if token == "not" && only_in_window && not_only_but_also_in_sentence(lower, verb_at) {
                only_in_window = false;
                continue;
            }
            return true;
        }
        if token == "only" {
            only_in_window = true;
        }
        if token.ends_with("ly")
            || matches!(
                token,
                "ever"
                    | "just"
                    | "also"
                    | "always"
                    | "even"
                    | "still"
                    | "longer"
                    | "now"
                    | "again"
                    | "or"
                    | "and"
            )
            || OWNERSHIP_RESOLUTION_VERBS.contains(&token)
        {
            continue;
        }
        break;
    }
    false
}

/// "not only <verb> ... but also ..." affirms the verb. The correlative has to
/// sit in the same sentence; a later sentence's "but also" does not.
fn not_only_but_also_in_sentence(lower: &str, verb_at: usize) -> bool {
    let start = lower[..verb_at]
        .rfind(['.', '!', '?', '\n'])
        .map_or(0, |index| index + 1);
    let end = lower[verb_at..]
        .find(['.', '!', '?', '\n'])
        .map_or(lower.len(), |index| verb_at + index);
    contains_term(&lower[start..end], "but also")
}

fn rank(name: &str) -> u8 {
    match name {
        "the ownership policy" => 3,
        "the ownership choice" => 2,
        _ => 1,
    }
}
