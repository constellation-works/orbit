//! Prose clause scanning for credential-free runs and MCP transport mentions.

use crate::app::task::validation_tool::names_tool;

/// MCP protocol operations. These stay substring matches: a criterion that
/// drives a tool through `tools/call` or `tools/list` is naming the transport.
const MCP_PROTOCOL_MARKERS: &[&str] = &["tools/call", "tools/list"];

/// Connectors that open a clause about something other than the sentence's
/// subject, such as `and that its log output contains no credentials`. Wording
/// after one describes that other subject, not the call.
const SUBJECT_SHIFT_CONNECTORS: &[&str] = &[
    " and that ",
    " and its ",
    " and their ",
    " and the ",
    " whose ",
];

pub(super) struct ClauseToken {
    pub(super) clause: usize,
    pub(super) word: String,
}

/// Whether the clause of `sentence` that names `tool` states that the run
/// needs no `credential`. Only that clause counts: credential wording in
/// another clause describes something else, and wording in another sentence
/// of the criterion is never read here [ORB-25975].
pub(super) fn invocation_states_credential_free_run(
    sentence: &str,
    tool: &str,
    credential: &str,
) -> bool {
    invocation_clauses(sentence)
        .into_iter()
        .filter(|clause| names_tool(clause, tool))
        .any(|clause| states_credential_free_run(clause, credential))
}

/// Split `sentence` at subject-shifting connectors. Commas and parentheses do
/// not split, so a list of credential-free wordings still reads as one clause.
fn invocation_clauses(sentence: &str) -> Vec<&str> {
    let lowered = sentence.to_ascii_lowercase();
    let mut cuts: Vec<usize> = SUBJECT_SHIFT_CONNECTORS
        .iter()
        .flat_map(|connector| lowered.match_indices(connector).map(|(index, _)| index))
        .collect();
    cuts.sort_unstable();
    cuts.dedup();

    let mut clauses = Vec::with_capacity(cuts.len() + 1);
    let mut start = 0;
    for cut in cuts {
        clauses.push(&sentence[start..cut]);
        start = cut;
    }
    clauses.push(&sentence[start..]);
    clauses
}

/// Whether `clause` states that the run needs no `credential` — for example,
/// no authentication/credentials needed, no live API call, or an isolated
/// fake/stub/mock executable or fixture.
fn states_credential_free_run(clause: &str, credential: &str) -> bool {
    let padded = format!(" {} ", normalize_prose(clause));
    let credential = normalize_prose(credential);

    let no_credential_phrases = [
        format!(" no {credential} "),
        format!(" without {credential} "),
        format!(" not need {credential} "),
        format!(" not require {credential} "),
        format!(" {credential} is not needed "),
        format!(" {credential} is not required "),
    ];
    if no_credential_phrases
        .iter()
        .any(|phrase| affirmed_by(&padded, phrase))
    {
        return true;
    }

    const CREDENTIAL_FREE_PHRASES: &[&str] = &[
        " no github auth ",
        " without github auth ",
        " not need github auth ",
        " not require github auth ",
        " no authentication ",
        " without authentication ",
        " not need authentication ",
        " not require authentication ",
        " authentication is not needed ",
        " authentication is not required ",
        " no auth ",
        " without auth ",
        " no credentials ",
        " without credentials ",
        " not need credentials ",
        " not require credentials ",
        " credentials are not needed ",
        " credentials are not required ",
        " credential free ",
        " auth free ",
        " no live api ",
        " no live github ",
        " no live call ",
        " no live calls ",
        " no live network ",
        " no live service ",
        " without live api ",
        " without a live api ",
        " without live github ",
        " without calling live ",
        " without hitting live ",
        " without network ",
        " not call live ",
        " not hit live ",
        " not touch live ",
        " not make live ",
        " not make a live ",
        " never calls live ",
        " never hits live ",
        " never makes live ",
        " offline mode ",
        " offline test ",
        " offline fixture ",
        " offline harness ",
        " runs offline ",
        " run offline ",
        " canned response ",
        " canned fixture ",
        " recorded response ",
        " recorded fixture ",
        " golden fixture ",
    ];
    if CREDENTIAL_FREE_PHRASES
        .iter()
        .any(|phrase| affirmed_by(&padded, phrase))
    {
        return true;
    }

    const FAKE_EXECUTABLE_PHRASES: &[&str] = &[
        " fake gh ",
        " fake executable ",
        " fake binary ",
        " fake cli ",
        " fake tool ",
        " fake script ",
        " fake command ",
        " stub gh ",
        " stubbed gh ",
        " stub executable ",
        " stub binary ",
        " stub cli ",
        " mock gh ",
        " mocked gh ",
        " mock executable ",
        " mock binary ",
        " mock cli ",
        " mock server ",
        " mock github ",
        " mocked api ",
        " gh fixture ",
        " fixture gh ",
        " fixture binary ",
        " fixture executable ",
        " fixture script ",
        " fixture response ",
        " fixture data ",
    ];
    FAKE_EXECUTABLE_PHRASES
        .iter()
        .any(|phrase| affirmed_by(&padded, phrase))
}

/// Whether `phrase` occurs in the padded clause as a statement about the run,
/// not inside a negated or requiring predicate.
fn affirmed_by(padded: &str, phrase: &str) -> bool {
    padded
        .match_indices(phrase)
        .any(|(index, _)| !negated_before(&padded[..index]))
}

/// Whether `not` or `never` falls within the three words before a match, so
/// the match negates or requires its own predicate. `must not run without
/// authentication` asks for authentication; it does not state a credential-free
/// run.
fn negated_before(prefix: &str) -> bool {
    prefix
        .split_whitespace()
        .rev()
        .take(3)
        .any(|word| matches!(word, "not" | "never"))
}

/// Normalize prose to lowercase ASCII alphanumeric words separated by single
/// spaces, expanding `n't` contractions so negated requirements match cleanly.
pub(super) fn normalize_prose(text: &str) -> String {
    let lowered = text.to_ascii_lowercase().replace("n't", " not");
    let mut normalized = String::with_capacity(lowered.len());
    let mut prev_space = true;
    for ch in lowered.chars() {
        if ch.is_ascii_alphanumeric() {
            normalized.push(ch);
            prev_space = false;
        } else if !prev_space {
            normalized.push(' ');
            prev_space = true;
        }
    }
    if normalized.ends_with(' ') {
        normalized.pop();
    }
    normalized
}

/// Split `sentence` into clause-tagged normalized words at `,`, `;`, `(`, `)`,
/// and `: ` (keeping `crate:symbol` or `path:line` intact).
pub(super) fn prose_clause_tokens(sentence: &str) -> Vec<ClauseToken> {
    let mut tokens = Vec::new();
    let (mut clause, mut chunk_start, bytes) = (0usize, 0usize, sentence.as_bytes());
    let mut push = |chunk: &str, id: usize| {
        for word in normalize_prose(chunk).split_whitespace() {
            tokens.push(ClauseToken {
                clause: id,
                word: word.to_string(),
            });
        }
    };
    for (idx, ch) in sentence.char_indices() {
        let colon_sep = ch == ':'
            && bytes
                .get(idx + 1)
                .is_none_or(|byte| byte.is_ascii_whitespace());
        if matches!(ch, ',' | ';' | '(' | ')') || colon_sep {
            push(&sentence[chunk_start..idx], clause);
            clause += 1;
            chunk_start = idx + ch.len_utf8();
        }
    }
    push(&sentence[chunk_start..], clause);
    tokens
}

pub(super) fn names_mcp_transport(sentence: &str) -> bool {
    let lowered = sentence.to_ascii_lowercase();
    MCP_PROTOCOL_MARKERS
        .iter()
        .any(|marker| lowered.contains(marker))
        || mcp_transport_word(&lowered)
}

/// `mcp` is the transport only as its own word (`over MCP`, `via MCP`,
/// `over MCP/JSON-RPC`). Inside a path or identifier (`orbit-mcp`,
/// `orbit_mcp`, `crates/orbit-mcp/...`, `mcp/mod.rs`) it names the crate.
/// A `/` before `mcp` still marks a path segment; a `/` after it marks a
/// path too, except for the slash-delimited transport label `MCP/JSON-RPC`.
fn mcp_transport_word(lowered: &str) -> bool {
    lowered.match_indices("mcp").any(|(index, matched)| {
        let before = lowered[..index].chars().next_back();
        if before.is_some_and(is_path_or_identifier_char) {
            return false;
        }
        let rest = &lowered[index + matched.len()..];
        match rest.chars().next() {
            None => true,
            Some('/') => is_mcp_slash_transport_label(rest),
            Some(character) => !is_mcp_trailing_char(character),
        }
    })
}

fn is_path_or_identifier_char(character: char) -> bool {
    character.is_ascii_alphanumeric() || matches!(character, '_' | '-' | '.' | '/')
}

/// Characters that continue `mcp` as a path or identifier. Unlike
/// [`is_path_or_identifier_char`], `/` is excluded: it is handled by
/// [`is_mcp_slash_transport_label`], while a crate path still fails on
/// the separator before `mcp` (`crates/orbit-mcp/...`).
fn is_mcp_trailing_char(character: char) -> bool {
    character.is_ascii_alphanumeric() || matches!(character, '_' | '-' | '.')
}

/// A `/` after `mcp` is the transport only for the `MCP/JSON-RPC` label
/// (`/json-rpc`, `/jsonrpc`). Any other slash continuation
/// (`mcp/mod.rs`, `mcp/server/...`) is a relative path, not a transport.
fn is_mcp_slash_transport_label(rest: &str) -> bool {
    let Some(suffix) = rest.strip_prefix('/') else {
        return false;
    };
    suffix.starts_with("json-rpc") || suffix.starts_with("jsonrpc")
}
