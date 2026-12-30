use orbit_common::OrbitError;
use serde::Serialize;
use std::str::FromStr;

use super::{DEFAULT_LIMIT, MAX_LIMIT};
use crate::runtime::workspace::catalog::WorkspaceScope;

const DEFAULT_STATUS_FILTER_PREFIX: &str = "default status filter (";

const DEFAULT_STATUS_FILTER_TOOL_SUFFIX: &str = "; pass `all: true` to include every status.";

const DEFAULT_STATUS_FILTER_CLI_SUFFIX: &str = "; pass `--all` to include every status.";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum GlobalSearchKind {
    Task,
    Friction,
    Decision,
    #[default]
    All,
}

impl GlobalSearchKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Task => "task",
            Self::Friction => "friction",
            Self::Decision => "decision",
            Self::All => "all",
        }
    }

    pub(super) fn includes_tasks(self) -> bool {
        matches!(self, Self::Task | Self::All)
    }

    pub(super) fn includes_frictions(self) -> bool {
        matches!(self, Self::Friction | Self::All)
    }

    pub(super) fn includes_decisions(self) -> bool {
        matches!(self, Self::Decision | Self::All)
    }
}

impl FromStr for GlobalSearchKind {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "task" => Ok(Self::Task),
            "friction" => Ok(Self::Friction),
            "decision" => Ok(Self::Decision),
            "all" => Ok(Self::All),
            other => Err(format!(
                "invalid search kind `{other}`; expected one of: task, friction, decision, all"
            )),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct GlobalSearchParams {
    pub query: Option<String>,
    pub kind: GlobalSearchKind,
    pub limit: usize,
    /// AND-filter by tag. Repeat for multi-tag AND semantics. Applies to
    /// task and friction (and `all`); decision requests carry no tags.
    pub tags: Vec<String>,
    /// Drop hits carrying any of these tags. An entry ending in `:*` drops
    /// every tag in that namespace. Composes with `tags`; applies where
    /// `tags` applies.
    pub exclude_tags: Vec<String>,
    /// Include normally-hidden statuses for the queried kind(s). Mutually
    /// overridden by `status`.
    pub all: bool,
    /// Explicit per-kind status override (set semantics). When non-empty,
    /// takes precedence over the `all` widener.
    pub status: Vec<String>,
    /// Task applicability filter using selector-mapping against `context_files`.
    pub path: Option<String>,
    /// Which workspaces this query covers. Defaults to
    /// [`WorkspaceScope::Current`], the untouched single-workspace path
    /// [ORB-11027].
    pub workspaces: WorkspaceScope,
}

impl GlobalSearchParams {
    /// The validated `exclude_tags`, refused when an entry is malformed or
    /// repeats a required tag.
    pub(super) fn exclusion(&self) -> Result<super::filter::ExcludeTags, OrbitError> {
        super::filter::ExcludeTags::parse(&self.tags, &self.exclude_tags)
    }

    /// The requested limit, capped at `MAX_LIMIT`. Zero means unset: a
    /// friction listing then returns up to the cap, any other search
    /// `DEFAULT_LIMIT`.
    pub fn normalized_limit(&self) -> usize {
        match self.limit {
            0 if self.is_friction_listing() => MAX_LIMIT,
            0 => DEFAULT_LIMIT,
            limit => limit.min(MAX_LIMIT),
        }
    }

    /// A `kind: friction` call with no query and no path lists the friction
    /// records the status and tag filters admit, in `created_at` then ID
    /// order, across every status unless a `friction:` status narrows it.
    pub fn is_friction_listing(&self) -> bool {
        self.kind == GlobalSearchKind::Friction
            && self.path.is_none()
            && self
                .query
                .as_deref()
                .is_none_or(|query| query.trim().is_empty())
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct GlobalSearchResponse {
    pub mode: &'static str,
    pub kind: GlobalSearchKind,
    pub results: Vec<GlobalSearchHit>,
    pub notes: Vec<String>,
    /// Kinds a `--path` query could not apply to (frictions are not
    /// path-filtered). Mirrors the "branch skipped" note in `notes`, but as a
    /// structured field an agent can check without parsing prose, so an empty
    /// `results` from a path query is not misread as "nothing relevant"
    /// [ORB-12259].
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skipped_kinds: Vec<String>,
    /// Per-workspace outcome of a federated query. Empty — and omitted from
    /// JSON — for the default single-workspace scope, so an existing caller
    /// sees the same response shape it always did.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub workspaces: Vec<WorkspaceSearchReport>,
}

/// What one workspace contributed to a federated query.
///
/// A workspace that answered nothing still appears here with `hits: 0` and a
/// `note`, so "returned no matches" is distinguishable from "was never asked".
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorkspaceSearchReport {
    pub workspace_id: String,
    pub name: String,
    pub hits: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Which workspace a hit came from.
///
/// Load-bearing, not decorative: task IDs are globally unique and resolve
/// through the host registry, but friction and job-run IDs are allocated per
/// workspace, so the same ID names a different record in each. F2026-08-046
/// records a near-miss write to the wrong record from exactly that ambiguity
/// in a merged result set [ORB-11027].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HitWorkspace {
    pub workspace_id: String,
    pub name: String,
    pub repo_root: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct GlobalSearchHit {
    pub kind: String,
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// A friction hit's canonical hub ID, which new links and follow-up
    /// lookups use. `id` keeps the workspace-scoped monthly ID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub canonical_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snippet: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matched_by: Option<Vec<String>>,
    /// Set only on a federated query. `None` on the single-workspace path
    /// keeps that response byte-identical to before [ORB-11027].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<HitWorkspace>,
    /// The full friction record, set only on a friction listing so a caller
    /// triaging the set reads tags, reporter, task and disposition without a
    /// second lookup per hit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub record: Option<serde_json::Value>,
}

/// The next-step note for a multi-word query with no hits, or with partial
/// hits. The matching rules live in the orbit skill's search reference, so the
/// note names only the next step and points there.
pub(crate) fn whitespace_query_note(query: &str, results_empty: bool) -> Option<String> {
    let trimmed = query.trim();
    if trimmed.split_whitespace().count() < 2 {
        return None;
    }
    let outcome = if results_empty {
        "no hit"
    } else {
        "some hits match only some terms"
    };
    Some(format!(
        "query {trimmed:?}: {outcome}; retry one distinctive term (matching rules: the orbit skill's search reference)."
    ))
}

/// Note telling a caller that a default status filter hid matching records.
pub(super) fn default_status_filter_note(hidden_defaults: &[&str]) -> Option<String> {
    if hidden_defaults.is_empty() {
        return None;
    }
    Some(format!(
        "{DEFAULT_STATUS_FILTER_PREFIX}{}) hid matching record(s){DEFAULT_STATUS_FILTER_TOOL_SUFFIX}",
        hidden_defaults.join("; ")
    ))
}

/// Rewrite a default-status-filter note from tool phrasing (`all: true`) to
/// CLI phrasing (`--all`), leaving every other note untouched.
pub fn default_status_filter_note_for_cli(note: &str) -> std::borrow::Cow<'_, str> {
    let body_start = note
        .strip_prefix('[')
        .and_then(|rest| rest.find("] ").map(|idx| idx + 3))
        .unwrap_or(0);
    let (prefix, body) = note.split_at(body_start);
    if let Some(head) = body.strip_suffix(DEFAULT_STATUS_FILTER_TOOL_SUFFIX)
        && head.starts_with(DEFAULT_STATUS_FILTER_PREFIX)
    {
        return std::borrow::Cow::Owned(format!(
            "{prefix}{head}{DEFAULT_STATUS_FILTER_CLI_SUFFIX}"
        ));
    }
    std::borrow::Cow::Borrowed(note)
}
