//! Shared parsing of positive validation-tool requirements. Prose is evidence,
//! never tool authority; quoted examples and expected refusals are excluded.

use orbit_types::task::Task;

/// Lowercase wording that marks a sentence as expecting a refusal rather than
/// requiring a call. A negative test names the tool it expects to be denied,
/// which is a correct criterion, not a contradiction.
const DENIAL_MARKERS: &[&str] = &[
    "deny",
    "denie",
    "denial",
    "reject",
    "refus",
    "unavailable",
    "not granted",
    "not in the allowlist",
    "must not",
    "cannot",
];

/// Words that, immediately before a tool mention, ask the implementer to
/// call that tool to produce evidence: an invocation verb (`run`, `call`,
/// `invoke`, `execute`, `use`) or a route/evidence preposition (`via`,
/// `through`, `with`, `from`, `by`). A validation verb alone (`validate
/// `tool``) does not count: it may only describe checking the tool's own
/// behaviour, and silence is preferred over inventing a requirement.
///
/// A cue that only names where a value came from is not one of these calls:
/// `` returned by `tool` `` and `` from `tool`'s output ``. `run` followed
/// by `parameter` names that parameter.
const INVOCATION_CUES: &[&str] = &[
    "run",
    "runs",
    "running",
    "call",
    "calls",
    "calling",
    "called",
    "invoke",
    "invokes",
    "invoking",
    "invoked",
    "execute",
    "executes",
    "executing",
    "executed",
    "use",
    "uses",
    "using",
    "used",
    "via",
    "through",
    "with",
    "from",
    "by",
];

/// Verbs that make a following `by` describe where a value came from
/// (`` returned by `tool` ``) rather than a call.
const PROVENANCE_RETURN_VERBS: &[&str] = &["return", "returns", "returned", "returning"];

/// Nouns that, immediately after `run`, show it names a parameter
/// (`` the `run` parameter of `tool` ``) rather than an imperative.
const RUN_PARAMETER_NOUNS: &[&str] = &["parameter", "param", "parameters", "params"];

/// Passive verbs that, after a tool mention, still ask for a call:
/// `` `tool` is invoked to … ``.
const INVOKED_VERBS: &[&str] = &[
    "run", "running", "called", "calling", "invoked", "invoking", "executed", "used",
];

/// Nouns that make a clause's subject an automated test: `A unit test …`,
/// `The regression tests …`.
const TEST_NOUNS: &[&str] = &["test", "tests"];

/// Words that open a subject noun phrase. A determiner also ends a run of
/// modifiers, so `the agent runs the test` has no test subject.
const SUBJECT_DETERMINERS: &[&str] = &["a", "an", "the", "any", "each", "every", "this"];

/// Words that cannot sit inside a test-subject noun phrase, so `a task to
/// test …` or `a report of the test …` is not read as one.
const SUBJECT_BREAKERS: &[&str] = &[
    "to", "of", "for", "that", "which", "who", "with", "in", "on", "at", "by", "from", "and", "or",
    "is", "are", "be",
];

/// Conjunctions that may open a new clause: `A unit test passes and run …`.
const COORDINATORS: &[&str] = &["and", "then", "but", "or"];

/// Base-form invocation verbs. After a coordinator they give an imperative to
/// the implementer rather than continue the test's own predicate.
const IMPERATIVE_CUES: &[&str] = &["run", "call", "invoke", "execute", "use"];

#[derive(Clone, Copy)]
enum Quoting {
    None,
    Fence,
    Double,
}

/// The one-based criterion and exact registered tool positively required by it.
pub(crate) fn positive_validation_tools<'a>(
    task: &Task,
    registered: &'a [String],
) -> Vec<(usize, &'a str)> {
    let mut requirements = Vec::new();
    for (criterion, sentence) in positive_validation_sentences(task) {
        for tool in registered {
            if names_tool(&sentence, tool) && !requirements.contains(&(criterion, tool.as_str())) {
                requirements.push((criterion, tool.as_str()));
            }
        }
    }
    requirements
}

/// The unquoted text of each 1-based acceptance criterion alongside its positive
/// sentences, preserving fenced quoting across criteria split into lines by
/// task input normalization.
pub(crate) fn positive_criterion_sentences(task: &Task) -> Vec<(usize, String, Vec<String>)> {
    positive_criteria_sentences(&task.acceptance_criteria)
}

/// Pair each positive, masked sentence with the corresponding original text.
/// Count characters rather than bytes because masking replaces quoted Unicode
/// characters with single-byte spaces.
pub(crate) fn positive_sentences_with_raw(task: &Task) -> Vec<(String, String)> {
    let mut result = Vec::new();
    for (index, criterion, _) in positive_criterion_sentences(task) {
        let raw = &task.acceptance_criteria[index - 1];
        let mut offset = 0;
        for sentence in sentences(&criterion) {
            if let Some(relative) = criterion[offset..].find(sentence) {
                let start = offset + relative;
                let end = start + sentence.len();
                let start_chars = criterion[..start].chars().count();
                let length = sentence.chars().count();
                let original = raw.chars().skip(start_chars).take(length).collect();
                offset = end;
                if !expects_denial(sentence) {
                    result.push((sentence.to_string(), original));
                }
            }
        }
    }
    result
}

/// The unquoted text of each 1-based criterion string alongside its positive
/// sentences, preserving fenced quoting across criteria split into lines.
pub(crate) fn positive_criteria_sentences(
    acceptance_criteria: &[String],
) -> Vec<(usize, String, Vec<String>)> {
    let combined = acceptance_criteria.join("\n");
    let blanked = blank_quoted_regions(&combined);
    let mut characters = blanked.chars();
    let mut criteria = Vec::with_capacity(acceptance_criteria.len());
    for (index, raw) in acceptance_criteria.iter().enumerate() {
        let criterion: String = characters.by_ref().take(raw.chars().count()).collect();
        characters.next();
        let positive = sentences(&criterion)
            .into_iter()
            .filter(|sentence| !expects_denial(sentence))
            .map(str::to_string)
            .collect::<Vec<_>>();
        if !positive.is_empty() {
            criteria.push((index + 1, criterion, positive));
        }
    }
    criteria
}

/// Preserve fenced quoting across criteria split into lines by task input
/// normalization. Otherwise a copied tool name between two fence-only
/// criteria would look like a positive requirement at admission.
pub(crate) fn positive_validation_sentences(task: &Task) -> Vec<(usize, String)> {
    positive_criterion_sentences(task)
        .into_iter()
        .flat_map(|(criterion_index, _, sentences)| {
            sentences
                .into_iter()
                .map(move |sentence| (criterion_index, sentence))
        })
        .collect()
}

/// Blank the regions a criterion uses to quote something rather than to
/// require it: fenced code blocks and double-quoted strings.
///
/// A tool name inside a copied transcript or an expected error message is an
/// example of what the work will observe, not a call the lane has to support.
/// Inline single backticks are deliberately left alone: canonical tool names
/// are conventionally written that way, so masking them would blind the check
/// to nearly every real criterion.
///
/// Blanking preserves length and line structure so the sentence split below
/// still sees the surrounding prose as the author wrote it.
pub(in crate::app::task) fn blank_quoted_regions(text: &str) -> String {
    const FENCE: &str = "```";

    let mut blanked = String::with_capacity(text.len());
    let mut quoting = Quoting::None;
    let mut chars = text.char_indices();
    while let Some((index, character)) = chars.next() {
        if matches!(quoting, Quoting::None | Quoting::Fence) && text[index..].starts_with(FENCE) {
            blanked.push_str("   ");
            // The scanner already consumed the first backtick.
            chars.next();
            chars.next();
            quoting = match quoting {
                Quoting::Fence => Quoting::None,
                _ => Quoting::Fence,
            };
            continue;
        }
        match (quoting, character) {
            (Quoting::None, '"') => {
                quoting = Quoting::Double;
                blanked.push(' ');
            }
            // An unterminated quote ends at the line break, so a stray `"`
            // cannot blank the rest of the criterion.
            (Quoting::Double, '"' | '\n') => {
                quoting = Quoting::None;
                blanked.push(blank(character));
            }
            (Quoting::None, _) => blanked.push(character),
            _ => blanked.push(blank(character)),
        }
    }
    blanked
}

fn blank(character: char) -> char {
    if character == '\n' { '\n' } else { ' ' }
}

/// Split into sentences at a terminator followed by whitespace, or at a line
/// break. Requiring the trailing whitespace keeps a canonical tool name's own
/// dots inside one sentence.
pub(in crate::app::task) fn sentences(text: &str) -> Vec<&str> {
    let mut split = Vec::new();
    let mut start = 0;
    for (index, character) in text.char_indices() {
        let terminates = matches!(character, '.' | ';' | '!' | '?')
            && text[index + character.len_utf8()..]
                .chars()
                .next()
                .is_none_or(char::is_whitespace);
        if character == '\n' || terminates {
            split.push(&text[start..index]);
            start = index + character.len_utf8();
        }
    }
    split.push(&text[start..]);
    split.retain(|sentence| !sentence.trim().is_empty());
    split
}

fn expects_denial(sentence: &str) -> bool {
    let lowered = sentence.to_ascii_lowercase();
    DENIAL_MARKERS.iter().any(|marker| lowered.contains(marker))
}

/// Whether `sentence` names exactly `tool`, rather than containing it inside a
/// longer dotted name. Dots count as name characters so `orbit.task.artifact`
/// does not match inside `orbit.task.artifact.get`.
pub(crate) fn names_tool(sentence: &str, tool: &str) -> bool {
    sentence.match_indices(tool).any(|(index, _)| {
        let before = sentence[..index].chars().next_back();
        let after = sentence[index + tool.len()..].chars().next();
        !before.is_some_and(is_tool_name_char) && !after.is_some_and(is_tool_name_char)
    })
}

fn is_tool_name_char(character: char) -> bool {
    character.is_ascii_alphanumeric() || matches!(character, '_' | '-' | '.')
}

/// Whether `sentence` asks the implementer to call `tool`, rather than
/// naming it as the subject whose behaviour, schema or documentation the
/// task changes.
///
/// Only a cue in the few words around the mention counts — before it an
/// invocation verb or route preposition, after it a passive invocation —
/// so a subject mention such as "An `orbit.workflow` action auto call …"
/// or "… name mode resize on `orbit.workflow` …" stays silent. A clause
/// whose subject is an automated test (`A runtime test calls …`, `Tests
/// run …`) describes what the test code calls, so its cues do not count;
/// an imperative after a coordinator (`… and run …`) opens a new clause for
/// the implementer. A provenance cue (`` returned by `tool` ``,
/// `` from `tool`'s output ``) and a `run` that names a parameter do not
/// count.
/// When no cue is present the distinction cannot be drawn, and silence is
/// preferred over inventing a requirement (see `tools_named_in`).
pub(crate) fn sentence_requires_tool_invocation(sentence: &str, tool: &str) -> bool {
    let lowered = sentence.to_ascii_lowercase();
    lowered.match_indices(tool).any(|(index, _)| {
        let before = sentence[..index].chars().next_back();
        let after = sentence[index + tool.len()..].chars().next();
        if before.is_some_and(is_tool_name_char) || after.is_some_and(is_tool_name_char) {
            return false;
        }
        // Only the clause holding the mention counts, so a cue in an
        // earlier clause of the same sentence cannot invent a call.
        let clause = lowered[..index]
            .rsplit([';', ','])
            .next()
            .unwrap_or_default();
        let clause_words: Vec<&str> = clause.split_whitespace().map(normalize_cue_word).collect();
        let before_words = imperative_clause(&clause_words);
        let after_tool = &lowered[index + tool.len()..];
        // A test subject's own predicate describes the test code's calls, so a
        // cue there asks the implementer for nothing.
        if !starts_with_test_subject(before_words)
            && preceding_cue_asks_for_call(before_words, after_tool)
        {
            return true;
        }
        // A closing backtick leaves an empty word before the verb, so drop
        // the words that normalize to nothing.
        let after_words: Vec<&str> = lowered[index + tool.len()..]
            .split_whitespace()
            .map(normalize_cue_word)
            .filter(|word| !word.is_empty())
            .collect();
        // Where the participle sits: directly after the auxiliary, as in
        // `` `tool` is invoked to validate … ``, or after a modal and its
        // `be`, as in `` `tool` must be invoked to validate … ``. A modal
        // is only a passive auxiliary with that `be`.
        let participle_at = match after_words.first().copied() {
            Some("must" | "shall" | "should") if after_words.get(1).copied() == Some("be") => 2,
            Some("is" | "are" | "was" | "were" | "must" | "shall" | "should" | "be" | "been") => 1,
            _ => return false,
        };
        // `` `tool` is invoked to validate … ``, but not `` `tool` is
        // called with … ``: the latter describes a call a user makes,
        // whose behaviour the task may be fixing.
        after_words
            .get(participle_at)
            .is_some_and(|word| INVOKED_VERBS.contains(word))
            && after_words.get(participle_at + 1).copied() == Some("to")
    })
}

/// Trim quoting and punctuation around a cue word without splitting it, so
/// `tools/call` never reads as the invocation verb `call`.
fn normalize_cue_word(word: &str) -> &str {
    word.trim_matches(|character: char| {
        !character.is_ascii_alphanumeric() && !matches!(character, '/' | '_' | '-')
    })
}

/// Whether one of the four words before the mention asks for a call.
///
/// Provenance is not a call: `` returned by `tool` `` and
/// `` from `tool`'s output `` say where a value came from.
/// `` the `run` parameter `` names that parameter; an imperative
/// `` run `tool` `` has no parameter noun between the verb and the tool,
/// so it still counts.
fn preceding_cue_asks_for_call(before_words: &[&str], after_tool: &str) -> bool {
    let start = before_words.len().saturating_sub(4);
    before_words
        .iter()
        .enumerate()
        .skip(start)
        .any(|(position, word)| cue_asks_for_call(before_words, position, word, after_tool))
}

fn cue_asks_for_call(words: &[&str], position: usize, word: &str, after_tool: &str) -> bool {
    INVOCATION_CUES.contains(&word)
        && !is_provenance_cue(words, position, word, after_tool)
        && !(word == "run" && run_names_a_parameter(words, position))
}

fn is_provenance_cue(words: &[&str], position: usize, word: &str, after_tool: &str) -> bool {
    match word {
        "by" => position.checked_sub(1).is_some_and(|previous| {
            words
                .get(previous)
                .is_some_and(|prior| PROVENANCE_RETURN_VERBS.contains(prior))
        }),
        // The opening backtick of `` `tool` `` is its own whitespace token in
        // the prefix and normalizes to an empty word, so `from` is not the
        // vector's last entry even when it immediately introduces the tool.
        "from" => {
            words[position + 1..].iter().all(|word| word.is_empty())
                && names_possessive_output(after_tool)
        }
        _ => false,
    }
}

/// `` `tool`'s output `` immediately after the mention: the cue `from`
/// introduces the value's source, not a route to a call.
fn names_possessive_output(after_tool: &str) -> bool {
    let rest = after_tool.trim_start();
    let rest = rest.strip_prefix('`').unwrap_or(rest).trim_start();
    rest.starts_with("'s output") || rest.starts_with("\u{2019}s output")
}

fn run_names_a_parameter(words: &[&str], position: usize) -> bool {
    words
        .get(position + 1)
        .is_some_and(|next| RUN_PARAMETER_NOUNS.contains(next))
}

/// The words from a clause's last coordinator that opens an imperative
/// (`and run`, `then call`). Those words start a new implementer clause, so
/// a test subject before the coordinator does not govern them.
fn imperative_clause<'a>(words: &'a [&'a str]) -> &'a [&'a str] {
    words
        .windows(2)
        .rposition(|pair| COORDINATORS.contains(&pair[0]) && IMPERATIVE_CUES.contains(&pair[1]))
        .map_or(words, |position| &words[position + 1..])
}

/// Whether a clause's grammatical subject is an automated test: `Tests …`,
/// or a determiner, up to three plain modifiers, then `test` or `tests`
/// (`A runtime test …`). A bare singular `Test` is the imperative verb, as in
/// `Test by calling …`, so only the plural counts without a determiner.
fn starts_with_test_subject(words: &[&str]) -> bool {
    match words.split_first() {
        Some((first, _)) if *first == "tests" => true,
        Some((first, rest)) if SUBJECT_DETERMINERS.contains(first) => {
            for word in rest.iter().take(4) {
                if TEST_NOUNS.contains(word) {
                    return true;
                }
                if !is_plain_modifier(word) {
                    return false;
                }
            }
            false
        }
        _ => false,
    }
}

/// A word that may modify a subject noun: alphanumeric with hyphens, and
/// neither a determiner nor a word that ends a noun phrase.
fn is_plain_modifier(word: &str) -> bool {
    !word.is_empty()
        && word
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '-')
        && !SUBJECT_DETERMINERS.contains(&word)
        && !SUBJECT_BREAKERS.contains(&word)
}
