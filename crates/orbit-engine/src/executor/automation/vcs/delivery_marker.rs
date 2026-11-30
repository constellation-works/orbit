//! "Did this work actually reach that commit?", asked from local Git history.
//!
//! Every Orbit commit names its task ids in `Orbit-Task` trailers and, room
//! permitting, as bracketed subject markers (see `vcs::commit::message`); both
//! survive merge, squash and rebase.
//! So delivery is decided by "is a *message match* reachable from this commit",
//! never by "is a particular sha reachable" — a squash merge rewrites the sha
//! and keeps the marker.
//!
//! `worktree::dependency_delivery` asks the question about a dependency's
//! commits; `base::obsolescence` asks the same question about the commits a base
//! branch carries (ORB-10644). The rule lives here once so the two cannot
//! drift.

use orbit_common::OrbitError;
use orbit_types::workflow::{Trailer, TrailerKey};
use regex::RegexSet;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::git::git_output;

/// Task-id markers are short, bracketed, whitespace-free, and mix letters with
/// digits (`[ORB-10644]`, `[T20260430-31B]`, `[GITHUB-PR-902]`). The bound
/// keeps an unrelated bracketed prose fragment out of the marker set.
const MAX_MARKER_LEN: usize = 64;

/// Commits whose message names `marker` (brackets included) within `scope`:
/// as a bracketed marker, as one id of an older comma-separated bracket list
/// (`[ORB-1, ORB-2]`), or as an `Orbit-Task` trailer value. Quoted `Fixes:`
/// attribution is excluded, and `max_count` limits only accepted deliveries.
pub(super) fn commits_matching(
    process_env: &orbit_common::Env,
    repo_root: &Path,
    marker: &str,
    scope: &[&str],
    max_count: Option<usize>,
) -> Result<Vec<String>, OrbitError> {
    let id = marker
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(marker);
    let grep = delivery_grep(&escape_extended_regex(id), "[^][]");
    let history = matching_messages(process_env, repo_root, &grep, scope)?;
    let mut fields = history.split_terminator('\0');
    Ok(std::iter::from_fn(|| fields.next().zip(fields.next()))
        .filter(|(_, message)| {
            let mut owned = false;
            // Known ids need not satisfy the conservative discovery grammar.
            visit_owned_delivery_tokens(message, |token| owned |= token == id);
            owned
        })
        .take(max_count.unwrap_or(usize::MAX))
        .map(|(sha, _)| sha.to_string())
        .collect())
}

/// Search for several known ids in one history walk per batch. Keep each
/// id's independent grep and ownership test, and keep Git's evidence order.
pub(super) fn commits_matching_ids(
    process_env: &orbit_common::Env,
    repo_root: &Path,
    ids: &BTreeSet<String>,
    scope: &[&str],
    max_count: usize,
) -> Result<BTreeMap<String, Vec<String>>, OrbitError> {
    // Bound the regex and retained Git output for an unusually large backlog.
    const IDS_PER_WALK: usize = 32;
    let ids = ids.iter().collect::<Vec<_>>();
    let mut by_id = BTreeMap::<String, Vec<String>>::new();
    for batch in ids.chunks(IDS_PER_WALK) {
        let alternatives = batch
            .iter()
            .map(|id| escape_extended_regex(id))
            .collect::<Vec<_>>();
        let grep = delivery_grep(&format!("({})", alternatives.join("|")), "[^][]");
        let per_id = RegexSet::new(
            alternatives
                .iter()
                .map(|id| format!("(?m:{})", delivery_grep(id, r"[^\[\]\n]"))),
        )
        .map_err(|error| {
            OrbitError::Execution(format!("compile delivery marker lookup: {error}"))
        })?;
        let history = matching_messages(process_env, repo_root, &grep, scope)?;
        if !history.is_empty() && !history.ends_with('\0') {
            return Err(OrbitError::Execution(
                "incomplete Git delivery history".into(),
            ));
        }
        let mut fields = history.split_terminator('\0');
        while let Some((sha, message)) = fields.next().zip(fields.next()) {
            // A message selected for one id might name another in a form
            // that its own Git grep would skip. Retest each id independently.
            let matches = per_id.matches(message);
            visit_owned_delivery_tokens(message, |token| {
                if let Ok(index) = batch.binary_search_by(|id| id.as_str().cmp(token))
                    && matches.matched(index)
                {
                    let commits = by_id.entry(token.to_string()).or_default();
                    if commits.len() < max_count && commits.last().is_none_or(|last| last != sha) {
                        commits.push(sha.to_string());
                    }
                }
            });
        }
    }
    Ok(by_id)
}

fn delivery_grep(escaped_id: &str, list_item: &str) -> String {
    // Anchor the comma-list alternative inside brackets: an id is a list
    // member only between `[` and the matching `]`, with no other `[` in
    // between (each `[` opens its own candidate, as in `delivery_markers`),
    // never in prose such as `Related work: ORB-111, ORB-222, ORB-333`.
    format!(r"\[({list_item}*, ?)?{escaped_id}(, ?{list_item}*)?\]|^Orbit-Task: {escaped_id}$")
}

fn matching_messages(
    process_env: &orbit_common::Env,
    repo_root: &Path,
    grep: &str,
    scope: &[&str],
) -> Result<String, OrbitError> {
    let grep = format!("--grep={grep}");
    let mut args = vec![
        "log",
        "--no-color",
        "-z",
        "--format=%H%x00%B",
        "--extended-regexp",
        &grep,
    ];
    args.extend_from_slice(scope);
    // Git's grep is only a candidate prefilter: it also sees quoted Fixes
    // subjects. Keep messages paired with their SHAs using NUL separators,
    // then apply the shared ownership parser before counting matches. Passing
    // --max-count to Git would let newer quotes hide an older owned delivery.
    git_output(process_env, repo_root, &args)
}

/// Whether any commit reachable from `from` carries `marker`.
pub(super) fn marker_reachable(
    process_env: &orbit_common::Env,
    repo_root: &Path,
    marker: &str,
    from: &str,
) -> Result<bool, OrbitError> {
    Ok(!commits_matching(process_env, repo_root, marker, &[from], Some(1))?.is_empty())
}

/// The bracketed delivery markers a commit message carries, in first-seen
/// order and including their brackets so they can be grepped verbatim.
///
/// Deliberately conservative: a token that is not shaped like an id (no digit,
/// no letter, embedded whitespace, over-long) is dropped. Each opening bracket
/// starts a new candidate, so an unmatched bracket in prose or a truncated
/// title cannot hide a later delivery marker.
///
/// A `Fixes:` trailer quotes the subject of the commit a repair fixes, so any
/// marker inside it names someone else's delivery. Trailer lines after the
/// subject are skipped; only the commit's own subject and body carry ownership.
///
/// An `Orbit-Task: <id>` trailer yields `[<id>]`, so a bundle whose subject
/// had no room for every id still reports each one. An older subject's
/// comma-separated list (`[ORB-1, ORB-2]`) yields one marker per id.
pub(super) fn delivery_markers(message: &str) -> Vec<String> {
    let mut markers: Vec<String> = Vec::new();
    visit_owned_delivery_tokens(message, |token| {
        if is_marker(token) {
            let marker = format!("[{token}]");
            if !markers.contains(&marker) {
                markers.push(marker);
            }
        }
    });
    markers
}

/// Share attribution and token boundaries between known-id searches and
/// conservative discovery; only discovery imposes the marker-shape grammar.
fn visit_owned_delivery_tokens(message: &str, mut visit: impl FnMut(&str)) {
    let owned = owned_text(message);
    for candidate in owned.split('[').skip(1) {
        let Some((token, _)) = candidate.split_once(']') else {
            continue;
        };
        if token.contains(',') {
            token.split(',').map(str::trim).for_each(&mut visit);
        } else {
            visit(token);
        }
    }
    for line in owned.lines().skip(1) {
        if let Some(trailer) = Trailer::parse_line(line)
            && trailer.key == TrailerKey::OrbitTask
        {
            visit(trailer.value.trim());
        }
    }
}

/// `text` with every POSIX extended-regex metacharacter escaped.
fn escape_extended_regex(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        if r"\.[]()*+?{}|^$".contains(character) {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

/// `message` without its quoted-attribution trailers (`Fixes: <sha> ("<subject>")`).
/// The first line is the subject and is always kept.
fn owned_text(message: &str) -> String {
    message
        .split('\n')
        .enumerate()
        .filter(|(index, line)| *index == 0 || !line.trim_start().starts_with("Fixes:"))
        .map(|(_, line)| line)
        .collect::<Vec<_>>()
        .join("\n")
}

fn is_marker(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= MAX_MARKER_LEN
        && !token.contains(char::is_whitespace)
        && !token.contains('[')
        && token.chars().any(|character| character.is_ascii_digit())
        && token
            .chars()
            .any(|character| character.is_ascii_alphabetic())
}
