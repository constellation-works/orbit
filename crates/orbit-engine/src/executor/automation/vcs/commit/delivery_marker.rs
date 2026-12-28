//! "Did this work actually reach that commit?", asked from local Git history.
//!
//! Every Orbit commit names its task ids in `Orbit-Task` trailers and, room
//! permitting, as bracketed subject markers (see `vcs::commit::message`); both
//! survive merge, squash and rebase.
//! So delivery is decided by "is a *message match* reachable from this commit",
//! never by "is a particular sha reachable" — a squash merge rewrites the sha
//! and keeps the marker.
//!
//! `admission::dependency_delivery` asks the question about a dependency's
//! commits; `delivery::base::obsolescence` asks the same question about the commits a base
//! branch carries (ORB-10644). The rule lives here once so the two cannot
//! drift.

use orbit_common::OrbitError;
use orbit_types::workflow::{Trailer, TrailerKey};
use regex::RegexSet;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::context::VcsEnvironment;
use crate::executor::automation::vcs::git::git_output;

/// Task-id markers are short, bracketed, whitespace-free, and mix letters with
/// digits (`[ORB-10644]`, `[T20260430-31B]`, `[GITHUB-PR-902]`). The bound
/// keeps an unrelated bracketed prose fragment out of the marker set.
const MAX_MARKER_LEN: usize = 64;

/// Commits whose message names `marker` (brackets included) within `scope`:
/// as a bracketed marker, as one id of an older comma-separated bracket list
/// (`[ORB-1, ORB-2]`), or as an `Orbit-Task` trailer value. Quoted `Fixes:`
/// attribution is excluded, and `max_count` limits only accepted deliveries.
pub(in crate::executor::automation::vcs) fn commits_matching(
    process_env: &dyn VcsEnvironment,
    repo_root: &Path,
    marker: &str,
    scope: &[&str],
    max_count: Option<usize>,
) -> Result<Vec<String>, OrbitError> {
    if max_count == Some(0) {
        return Ok(Vec::new());
    }
    let id = marker
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(marker);
    let escaped_id = escape_extended_regex(id);
    let grep = delivery_grep(&escaped_id, "[^][]");
    let parse_owned = |history: &str| -> (usize, Vec<String>) {
        let mut fields = history.split_terminator('\0');
        let mut emitted = 0usize;
        let mut commits = Vec::new();
        while let Some((sha, message)) = fields.next().zip(fields.next()) {
            emitted += 1;
            let mut owned = false;
            // Known ids need not satisfy the conservative discovery grammar.
            visit_owned_delivery_tokens(message, |token| owned |= token == id);
            if owned {
                commits.push(sha.to_string());
                if max_count.is_some_and(|limit| commits.len() >= limit) {
                    break;
                }
            }
        }
        (emitted, commits)
    };
    if let Some(limit) = max_count {
        let fast_grep = if limit == 1 {
            non_fixes_delivery_grep(&escaped_id, "[^][]")
        } else {
            grep.clone()
        };
        let history = matching_messages(process_env, repo_root, &fast_grep, scope, Some(limit))?;
        let (emitted, commits) = parse_owned(&history);
        // When `limit == 1`, `non_fixes_delivery_grep` skips quoted `Fixes:`
        // lines so follow-up fixes do not exhaust `--max-count=1`; any
        // accepted hit is already verified by `visit_owned_delivery_tokens`.
        // For `limit > 1`, `fast_grep` equals `grep`, so `emitted < limit`
        // proves Git already walked the entire history.
        if commits.len() >= limit || (limit > 1 && emitted < limit) {
            return Ok(commits);
        }
    }
    let history = matching_messages(process_env, repo_root, &grep, scope, None)?;
    Ok(parse_owned(&history).1)
}

/// The newest commit reachable from `scope` whose message delivers task `id`.
/// Reads local history only.
pub fn delivery_commit(
    process_env: &dyn VcsEnvironment,
    repo_root: &Path,
    id: &str,
    scope: &[&str],
) -> Result<Option<String>, OrbitError> {
    let commits = commits_matching(process_env, repo_root, id, scope, Some(1))?;
    Ok(commits.into_iter().next())
}

/// Search for several known ids in one history walk per batch. Keep each
/// id's independent grep and ownership test, and keep Git's evidence order.
pub(in crate::executor::automation::vcs) fn commits_matching_ids(
    process_env: &dyn VcsEnvironment,
    repo_root: &Path,
    ids: &BTreeSet<String>,
    scope: &[&str],
    max_count: usize,
) -> Result<BTreeMap<String, Vec<String>>, OrbitError> {
    if max_count == 0 {
        return Ok(BTreeMap::new());
    }
    // Bound the regex and retained Git output for an unusually large backlog.
    const IDS_PER_WALK: usize = 32;
    let ids = ids.iter().collect::<Vec<_>>();
    let mut by_id = BTreeMap::<String, Vec<String>>::new();
    for batch in ids.chunks(IDS_PER_WALK) {
        let bound = batch.len().saturating_mul(max_count);
        let skip_fixes_fast = max_count == 1;
        let (emitted, bounded) = collect_batch_matches(
            process_env,
            repo_root,
            batch,
            scope,
            max_count,
            Some(bound),
            skip_fixes_fast,
        )?;
        if !skip_fixes_fast && emitted < bound {
            for (id, commits) in bounded {
                by_id.insert(id, commits);
            }
            continue;
        }
        // Every id that already accumulated `max_count` owned commits from the
        // bounded prefix has its verified deliveries (and exact Git order for
        // `max_count > 1`). Only ids short of `max_count` need the exact
        // unbounded walk.
        let mut remaining = Vec::new();
        for id in batch {
            match bounded.get(id.as_str()) {
                Some(commits) if commits.len() >= max_count => {
                    by_id.insert((*id).clone(), commits.clone());
                }
                _ => remaining.push(*id),
            }
        }
        if !remaining.is_empty() {
            let (_, full) = collect_batch_matches(
                process_env,
                repo_root,
                &remaining,
                scope,
                max_count,
                None,
                false,
            )?;
            for (id, commits) in full {
                by_id.insert(id, commits);
            }
        }
    }
    Ok(by_id)
}

fn collect_batch_matches(
    process_env: &dyn VcsEnvironment,
    repo_root: &Path,
    batch: &[&String],
    scope: &[&str],
    max_count: usize,
    git_max_count: Option<usize>,
    skip_fixes_lines: bool,
) -> Result<(usize, BTreeMap<String, Vec<String>>), OrbitError> {
    let alternatives = batch
        .iter()
        .map(|id| escape_extended_regex(id))
        .collect::<Vec<_>>();
    let joined = format!("({})", alternatives.join("|"));
    let grep = if skip_fixes_lines {
        non_fixes_delivery_grep(&joined, "[^][]")
    } else {
        delivery_grep(&joined, "[^][]")
    };
    let per_id = RegexSet::new(
        alternatives
            .iter()
            .map(|id| format!("(?m:{})", delivery_grep(id, r"[^\[\]\n]"))),
    )
    .map_err(|error| OrbitError::Execution(format!("compile delivery marker lookup: {error}")))?;
    let history = matching_messages(process_env, repo_root, &grep, scope, git_max_count)?;
    if !history.is_empty() && !history.ends_with('\0') {
        return Err(OrbitError::Execution(
            "incomplete Git delivery history".into(),
        ));
    }
    let mut emitted = 0usize;
    let mut by_id = BTreeMap::<String, Vec<String>>::new();
    let mut fields = history.split_terminator('\0');
    while let Some((sha, message)) = fields.next().zip(fields.next()) {
        emitted += 1;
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
    Ok((emitted, by_id))
}

fn delivery_grep(escaped_id: &str, list_item: &str) -> String {
    // Anchor the comma-list alternative inside brackets: an id is a list
    // member only between `[` and the matching `]`, with no other `[` in
    // between (each `[` opens its own candidate, as in `delivery_markers`),
    // never in prose such as `Related work: ORB-111, ORB-222, ORB-333`.
    format!(r"\[({list_item}*, ?)?{escaped_id}(, ?{list_item}*)?\]|^Orbit-Task: {escaped_id}$")
}

/// Fast-path variant of [`delivery_grep`] that excludes lines starting with
/// `Fixes:` in Git's own grep prefilter, so follow-up `Fixes:` trailers do not
/// consume a `--max-count` budget before the real delivery commit is reached.
/// Any id not satisfied by this fast path still falls back to [`delivery_grep`].
fn non_fixes_delivery_grep(escaped_id: &str, list_item: &str) -> String {
    format!(
        r"^[[:space:]]*((F|Fi|Fix|Fixe|Fixes)?\[|([^F[:space:]]|F[^i]|Fi[^x]|Fix[^e]|Fixe[^s]|Fixes[^:]).*\[)({list_item}*, ?)?{escaped_id}(, ?{list_item}*)?\]|^Orbit-Task: {escaped_id}$"
    )
}

fn matching_messages(
    process_env: &dyn VcsEnvironment,
    repo_root: &Path,
    grep: &str,
    scope: &[&str],
    git_max_count: Option<usize>,
) -> Result<String, OrbitError> {
    let grep = format!("--grep={grep}");
    let max_count_arg = git_max_count.map(|limit| format!("--max-count={limit}"));
    let mut args = vec![
        "log",
        "--no-color",
        "-z",
        "--format=%H%x00%B",
        "--extended-regexp",
        &grep,
    ];
    if let Some(arg) = max_count_arg.as_deref() {
        args.push(arg);
    }
    args.extend_from_slice(scope);
    // Git's grep is only a candidate prefilter: it also sees quoted Fixes
    // subjects. Keep messages paired with their SHAs using NUL separators,
    // then apply the shared ownership parser before counting matches.
    // Callers may pass a bounded `git_max_count` as a fast path and fall back
    // to an unbounded walk whenever quoted matches leave any id short.
    git_output(process_env, repo_root, &args)
}

/// Whether any commit reachable from `from` carries `marker`.
pub(in crate::executor::automation::vcs) fn marker_reachable(
    process_env: &dyn VcsEnvironment,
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
pub(in crate::executor::automation::vcs) fn delivery_markers(message: &str) -> Vec<String> {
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
