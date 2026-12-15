//! Canonical selector parsing and filesystem-anchor helpers.
//!
//! This is the single implementation of the stable selector grammar
//! (`dir:` / `file:` / `symbol:` / `module:` / `command:`) shared by task
//! scopes and context-file selectors.

use serde::Serialize;
use std::fmt::{Display, Formatter};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use thiserror::Error;

use super::physical::canonicalize_existing_prefix;
use crate::OrbitError;

/// Error returned when a selector or legacy path-like scope cannot be parsed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Error)]
#[error("invalid selector `{input}`: {reason}")]
pub struct SelectorParseError {
    /// The original selector input.
    pub input: String,
    /// Human-readable parse failure reason.
    pub reason: String,
}

/// Canonical selector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selector {
    /// Directory selector anchored at a workspace-relative or absolute path.
    Dir {
        /// Directory anchor path.
        path: String,
    },
    /// File selector anchored at a workspace-relative or absolute path.
    File {
        /// File anchor path.
        path: String,
    },
    /// Symbol selector anchored at a source path and symbol identity.
    Symbol {
        /// File anchor path.
        path: String,
        /// Opaque symbol name or qualified symbol path.
        symbol: String,
        /// Symbol kind, such as `function`, `method`, or `trait`.
        kind: String,
    },
    /// Module selector addressed by qualified module name.
    Module {
        /// Qualified module name.
        qualified: String,
    },
    /// Command selector addressed by CLI command name.
    Command {
        /// Command name.
        name: String,
    },
}

impl Selector {
    /// Return the filesystem anchor path for this selector, or an empty string
    /// for selector forms that do not carry filesystem anchors.
    pub fn path(&self) -> &str {
        self.anchor_path().unwrap_or("")
    }

    /// Return the filesystem anchor path for this selector when it has one.
    pub fn anchor_path(&self) -> Option<&str> {
        match self {
            Self::Dir { path } | Self::File { path } | Self::Symbol { path, .. } => Some(path),
            Self::Module { .. } | Self::Command { .. } => None,
        }
    }

    fn with_path(&self, path: String) -> Self {
        match self {
            Self::Dir { .. } => Self::Dir { path },
            Self::File { .. } => Self::File { path },
            Self::Symbol { symbol, kind, .. } => Self::Symbol {
                path,
                symbol: symbol.clone(),
                kind: kind.clone(),
            },
            Self::Module { qualified } => Self::Module {
                qualified: qualified.clone(),
            },
            Self::Command { name } => Self::Command { name: name.clone() },
        }
    }

    fn kind(&self) -> ParsedScopeKind {
        match self {
            Self::Dir { .. } => ParsedScopeKind::Dir,
            Self::File { .. } => ParsedScopeKind::File,
            Self::Symbol { .. } => ParsedScopeKind::Symbol,
            Self::Module { .. } => ParsedScopeKind::Module,
            Self::Command { .. } => ParsedScopeKind::Command,
        }
    }
}

impl Display for Selector {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Dir { path } => write!(f, "dir:{path}"),
            Self::File { path } => write!(f, "file:{path}"),
            Self::Symbol { path, symbol, kind } => write!(f, "symbol:{path}#{symbol}:{kind}"),
            Self::Module { qualified } => write!(f, "module:{qualified}"),
            Self::Command { name } => write!(f, "command:{name}"),
        }
    }
}

impl FromStr for Selector {
    type Err = SelectorParseError;

    fn from_str(selector: &str) -> Result<Self, Self::Err> {
        // Anchored paths may carry meaningful leading/trailing whitespace in
        // a filename, so only leading selector whitespace is discarded.
        let trimmed = selector.trim_start();
        if let Some(path) = trimmed.strip_prefix("dir:") {
            return Ok(Self::Dir {
                path: normalize_selector_path(selector, path)?,
            });
        }

        if let Some(path) = trimmed.strip_prefix("file:") {
            return Ok(Self::File {
                path: normalize_selector_path(selector, path)?,
            });
        }

        if let Some(remainder) = trimmed.strip_prefix("symbol:") {
            let (location, kind) =
                remainder
                    .rsplit_once(':')
                    .ok_or_else(|| SelectorParseError {
                        input: selector.to_string(),
                        reason: "symbol selectors must use `symbol:<path>#<symbol>:<kind>`"
                            .to_string(),
                    })?;
            if location.is_empty() || kind.is_empty() {
                return Err(SelectorParseError {
                    input: selector.to_string(),
                    reason: "symbol selectors must include both a location and kind".to_string(),
                });
            }
            let (path, symbol) = location.split_once('#').ok_or_else(|| SelectorParseError {
                input: selector.to_string(),
                reason: "symbol selectors must include `#<symbol>`".to_string(),
            })?;
            let path = normalize_selector_path(selector, path)?;
            let symbol = symbol.trim();
            let kind = kind.trim();
            if path.is_empty() || symbol.is_empty() || kind.is_empty() {
                return Err(SelectorParseError {
                    input: selector.to_string(),
                    reason: "symbol selectors must include non-empty path, symbol, and kind"
                        .to_string(),
                });
            }
            return Ok(Self::Symbol {
                path,
                symbol: symbol.to_string(),
                kind: kind.to_string(),
            });
        }

        if let Some(qualified) = trimmed.strip_prefix("module:") {
            let qualified = qualified.trim();
            if qualified.is_empty() {
                return Err(SelectorParseError {
                    input: selector.to_string(),
                    reason: "module selectors must include a qualified module".to_string(),
                });
            }
            return Ok(Self::Module {
                qualified: qualified.to_string(),
            });
        }

        if let Some(name) = trimmed.strip_prefix("command:") {
            let name = name.trim();
            if name.is_empty() {
                return Err(SelectorParseError {
                    input: selector.to_string(),
                    reason: "command selectors must include a command name".to_string(),
                });
            }
            return Ok(Self::Command {
                name: name.to_string(),
            });
        }

        Err(SelectorParseError {
            input: selector.to_string(),
            reason:
                "selectors must start with `dir:`, `file:`, `symbol:`, `module:`, or `command:`"
                    .to_string(),
        })
    }
}

/// One side of an [`overlaps`] comparison, parsed once.
///
/// [`overlaps`] parses both selectors on every call, which is fine for a
/// single comparison and quadratic for a scheduler comparing every requested
/// selector against every held one. Parsing each side once — and keying an
/// index on the anchor ([`super::overlap_index::OverlapIndex`]) — turns that
/// scan into a prefix lookup with the same answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OverlapScope {
    /// Anchored at a normalized filesystem path. `contains_descendants` is
    /// true for `dir:` and legacy raw paths, which overlap everything beneath
    /// their anchor; `file:` and `symbol:` overlap only their own anchor.
    Anchored {
        /// Normalized anchor path, as [`anchor_path`] would return it.
        path: String,
        /// Whether selectors anchored strictly beneath `path` overlap it.
        contains_descendants: bool,
    },
    /// `module:` / `command:` — overlaps only on exact textual equality.
    Exact(String),
}

impl OverlapScope {
    /// Parse a selector or legacy path-like input. `None` when it does not
    /// parse, which [`overlaps`] treats as overlapping nothing.
    pub fn parse(selector: &str) -> Option<Self> {
        let parsed = ParsedScope::parse(selector).ok()?;
        Some(match parsed.anchor_path() {
            Some(path) => Self::Anchored {
                path: path.to_string(),
                contains_descendants: parsed.can_contain_descendants(),
            },
            None => Self::Exact(selector.trim().to_string()),
        })
    }

    /// The same answer as [`overlaps`] on the two selectors these were parsed
    /// from.
    pub fn overlaps(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::Anchored {
                    path: left,
                    contains_descendants: left_contains,
                },
                Self::Anchored {
                    path: right,
                    contains_descendants: right_contains,
                },
            ) => {
                left == right
                    || (*left_contains && is_path_ancestor(left, right))
                    || (*right_contains && is_path_ancestor(right, left))
            }
            (Self::Exact(left), Self::Exact(right)) => left == right,
            // An anchored selector never reads as the same text as an
            // anchor-less one, so the mixed case is the textual-equality
            // branch with a known-false answer.
            _ => false,
        }
    }

    /// Where two overlapping anchored scopes meet: the common anchor when
    /// they are equal, else the narrower (descendant) one. `None` when either
    /// side is anchor-less or they do not overlap.
    pub fn overlap_point<'a>(&'a self, other: &'a Self) -> Option<&'a str> {
        match (self, other) {
            (Self::Anchored { path: left, .. }, Self::Anchored { path: right, .. })
                if self.overlaps(other) =>
            {
                // Overlapping unequal anchors are an ancestor and its
                // descendant; the descendant is the narrower one.
                Some(if is_path_ancestor(left, right) {
                    right.as_str()
                } else {
                    left.as_str()
                })
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParsedScopeKind {
    Dir,
    File,
    Symbol,
    Module,
    Command,
    Legacy,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ParsedScope {
    Selector(Selector),
    LegacyPath { path: String, is_dir_hint: bool },
}

impl ParsedScope {
    fn parse(input: &str) -> Result<Self, SelectorParseError> {
        if input.trim().is_empty() {
            return Err(SelectorParseError {
                input: input.to_string(),
                reason: "selector input must not be empty".to_string(),
            });
        }

        let start = input.trim_start();
        if start.starts_with("dir:")
            || start.starts_with("file:")
            || start.starts_with("symbol:")
            || start.starts_with("module:")
            || start.starts_with("command:")
        {
            return Ok(Self::Selector(start.parse()?));
        }
        let trimmed = input.trim();

        let (path_like, _had_position_suffix) = strip_position_suffix(trimmed);
        let path = normalize_path_text(path_like).map_err(|reason| SelectorParseError {
            input: input.to_string(),
            reason,
        })?;
        let is_dir_hint = trimmed.ends_with('/') || matches!(path.as_str(), "." | "..");
        Ok(Self::LegacyPath { path, is_dir_hint })
    }

    fn anchor_path(&self) -> Option<&str> {
        match self {
            Self::Selector(selector) => selector.anchor_path(),
            Self::LegacyPath { path, .. } => Some(path),
        }
    }

    fn kind(&self) -> ParsedScopeKind {
        match self {
            Self::Selector(selector) => selector.kind(),
            Self::LegacyPath { .. } => ParsedScopeKind::Legacy,
        }
    }

    fn can_contain_descendants(&self) -> bool {
        matches!(self.kind(), ParsedScopeKind::Dir | ParsedScopeKind::Legacy)
    }
}

/// Translate a [`SelectorParseError`] into the workspace-public [`OrbitError`]
/// surface at crate boundaries.
///
/// A parse failure is always caller input, so it maps to
/// [`OrbitError::InvalidInput`]. Callers translate with
/// `.map_err(selector_error_to_orbit)?` per
/// `docs/design-patterns/error_translation.md` [ORB-10013].
pub fn selector_error_to_orbit(error: SelectorParseError) -> OrbitError {
    OrbitError::InvalidInput(format!("invalid selector: {error}"))
}

/// Convert a selector or legacy path-like input into canonical selector form.
///
/// Accepted inputs are canonical selectors (`file:`, `dir:`, `symbol:`,
/// `module:`, `command:`), raw paths, and raw `path:line` / `path:start-end`
/// references. Legacy path references canonicalize to `file:<path>` unless
/// they end with `/` or point at `.` / `..`, in which case they canonicalize
/// to `dir:<path>`.
pub fn canonical_selector(input: &str) -> Result<String, SelectorParseError> {
    Ok(match ParsedScope::parse(input)? {
        ParsedScope::Selector(selector) => selector.to_string(),
        ParsedScope::LegacyPath { path, is_dir_hint } => {
            if is_dir_hint {
                format!("dir:{path}")
            } else {
                format!("file:{path}")
            }
        }
    })
}

/// Canonicalize a selector or legacy path against a workspace root.
///
/// This is stricter than [`canonical_selector`]: absolute anchors inside the
/// workspace are rewritten to workspace-relative form, and legacy paths that
/// resolve to directories on disk canonicalize to `dir:<path>`.
pub fn canonical_selector_in_workspace(
    input: &str,
    workspace: &Path,
) -> Result<String, SelectorParseError> {
    let parsed = ParsedScope::parse(input)?;
    match parsed {
        ParsedScope::Selector(selector) => {
            if let Some(anchor) = selector.anchor_path() {
                let (path, _) = normalize_workspace_anchor(anchor, workspace)?;
                Ok(selector.with_path(path).to_string())
            } else {
                Ok(selector.to_string())
            }
        }
        ParsedScope::LegacyPath { path, is_dir_hint } => {
            // Use the already-validated, canonicalized anchor for the
            // filesystem check instead of re-deriving a path from the
            // caller-provided string: that avoids a second, unchecked
            // filesystem access built from tainted input.
            let (path, resolved) = normalize_workspace_anchor(path.as_str(), workspace)?;
            if is_dir_hint || resolved.is_dir() {
                Ok(format!("dir:{path}"))
            } else {
                Ok(format!("file:{path}"))
            }
        }
    }
}

/// Extract the unnormalized path from a context-file selector without allocating.
///
/// The boolean is true only for `dir:` selectors. Pathless `module:` and
/// `command:` selectors, and symbols without a nonempty path followed by `#`,
/// return `None`. Bare paths are returned unchanged. This is extraction, not
/// full selector validation; file and directory paths may be empty.
pub fn selector_path(selector: &str) -> Option<(&str, bool)> {
    if let Some(path) = selector.strip_prefix("file:") {
        Some((path, false))
    } else if let Some(path) = selector.strip_prefix("dir:") {
        Some((path, true))
    } else if let Some(remainder) = selector.strip_prefix("symbol:") {
        let (path, _) = remainder.split_once('#')?;
        if path.is_empty() {
            None
        } else {
            Some((path, false))
        }
    } else if selector.starts_with("module:") || selector.starts_with("command:") {
        None
    } else {
        Some((selector, false))
    }
}

/// Return the filesystem anchor path for a selector or legacy path-like input.
///
/// For `symbol:` selectors this strips the symbol metadata and returns only the
/// backing file path. Legacy `path:line` references are reduced to their file
/// path anchor. `module:` / `command:` selectors have no filesystem anchor and
/// return an error.
pub fn anchor_path(selector: &str) -> Result<PathBuf, SelectorParseError> {
    let parsed = ParsedScope::parse(selector)?;
    parsed
        .anchor_path()
        .map(PathBuf::from)
        .ok_or_else(|| SelectorParseError {
            input: selector.to_string(),
            reason: "selector has no filesystem anchor".to_string(),
        })
}

/// Return whether a selector's filesystem anchor exists in the given workspace.
///
/// Relative anchors are resolved against `workspace`; absolute anchors are
/// checked as-is. Invalid selector strings and anchor-less selectors return
/// `false`. For `symbol:` this is the backing file only; the `#name:kind`
/// half is not looked up.
pub fn exists_in_workspace(selector: &str, workspace: &Path) -> bool {
    let Ok(anchor) = anchor_path(selector) else {
        return false;
    };
    let Ok(workspace) = workspace.canonicalize() else {
        return false;
    };
    let Ok(resolved) = resolve_workspace_path(&workspace, anchor.as_path()).canonicalize() else {
        return false;
    };
    resolved.starts_with(workspace)
}

/// Return whether two selector/path scopes overlap on the same filesystem
/// anchor or on an ancestor/descendant boundary.
///
/// `symbol:file.rs#one:function` overlaps `symbol:file.rs#two:function` and
/// `file:file.rs`. `dir:src` overlaps any selector anchored under `src/`.
/// Legacy raw paths are treated conservatively and may overlap descendants.
/// Anchor-less selectors (`module:` / `command:`) overlap only on exact
/// textual equality.
pub fn overlaps(a: &str, b: &str) -> bool {
    match (OverlapScope::parse(a), OverlapScope::parse(b)) {
        (Some(left), Some(right)) => left.overlaps(&right),
        _ => false,
    }
}

fn normalize_selector_path(
    original_input: &str,
    raw_path: &str,
) -> Result<String, SelectorParseError> {
    normalize_path_text(raw_path).map_err(|reason| SelectorParseError {
        input: original_input.to_string(),
        reason,
    })
}

/// Validate a selector anchor against a workspace root.
///
/// Returns both the workspace-relative anchor string and the canonicalized,
/// containment-checked absolute path it resolved to. Callers that need to
/// touch the filesystem (e.g. an `is_dir()` probe) must use the returned
/// [`PathBuf`] rather than re-joining the relative string themselves, so the
/// only path ever handed to a filesystem call is one that already passed the
/// workspace-containment check below.
fn normalize_workspace_anchor(
    path: &str,
    workspace: &Path,
) -> Result<(String, PathBuf), SelectorParseError> {
    let normalized = normalize_path_text(path).map_err(|reason| SelectorParseError {
        input: path.to_string(),
        reason,
    })?;
    let workspace = workspace
        .canonicalize()
        .map_err(|error| SelectorParseError {
            input: path.to_string(),
            reason: format!(
                "workspace root `{}` cannot be canonicalized: {error}",
                workspace.display()
            ),
        })?;
    let anchor = PathBuf::from(&normalized);
    if anchor
        .components()
        .any(|component| component == std::path::Component::ParentDir)
    {
        return Err(SelectorParseError {
            input: path.to_string(),
            reason: format!(
                "selector anchor `{normalized}` must remain inside workspace `{}`",
                workspace.display()
            ),
        });
    }
    let resolved = if anchor.is_absolute() {
        anchor
    } else {
        workspace.join(&anchor)
    };
    // Canonicalize the candidate the same way as the workspace root so macOS
    // `/var` → `/private/var` aliases compare equal. Walk to the nearest
    // existing ancestor when the leaf is not yet on disk.
    let contained = canonicalize_existing_prefix(&resolved);
    if !contained.starts_with(&workspace) {
        return Err(SelectorParseError {
            input: path.to_string(),
            reason: format!(
                "selector anchor `{}` must remain inside workspace `{}`",
                resolved.display(),
                workspace.display()
            ),
        });
    }
    // The workspace itself strips to an empty path, which `dir:` cannot
    // parse back; spell it `.` like every other relative workspace root.
    let relative = contained
        .strip_prefix(&workspace)
        .map(|path| match path.to_string_lossy().replace('\\', "/") {
            relative if relative.is_empty() => ".".to_string(),
            relative => relative,
        })
        .map_err(|_| SelectorParseError {
            input: path.to_string(),
            reason: format!(
                "selector anchor `{}` must remain inside workspace `{}`",
                resolved.display(),
                workspace.display()
            ),
        })?;
    Ok((relative, contained))
}

fn normalize_path_text(raw: &str) -> Result<String, String> {
    // Filename whitespace is meaningful; do not trim the path.
    let normalized = raw.replace('\\', "/");
    if normalized.is_empty() {
        return Err("selector path must not be empty".to_string());
    }

    let is_absolute = normalized.starts_with('/');
    let mut parts = Vec::new();
    for part in normalized.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if let Some(last) = parts.last()
                    && *last != ".."
                {
                    parts.pop();
                } else if !is_absolute {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }

    if is_absolute {
        return Ok(if parts.is_empty() {
            "/".to_string()
        } else {
            format!("/{}", parts.join("/"))
        });
    }

    Ok(if parts.is_empty() {
        ".".to_string()
    } else {
        parts.join("/")
    })
}

fn resolve_workspace_path(workspace: &Path, anchor: &Path) -> PathBuf {
    if anchor.is_absolute() {
        anchor.to_path_buf()
    } else {
        workspace.join(anchor)
    }
}

fn strip_position_suffix(input: &str) -> (&str, bool) {
    let mut candidate = input;
    let mut stripped = false;

    loop {
        let Some((base, suffix)) = candidate.rsplit_once(':') else {
            return (candidate, stripped);
        };
        if is_position_segment(suffix) {
            candidate = base;
            stripped = true;
            continue;
        }
        return (candidate, stripped);
    }
}

fn is_position_segment(segment: &str) -> bool {
    is_numeric(segment)
        || segment
            .split_once('-')
            .is_some_and(|(start, end)| is_numeric(start) && is_numeric(end))
}

fn is_numeric(input: &str) -> bool {
    !input.is_empty() && input.chars().all(|ch| ch.is_ascii_digit())
}

/// Whether normalized `parent` strictly contains normalized `child`.
///
/// The roots are the two anchors a `/`-boundary prefix cannot express: `.`
/// contains every relative path that stays inside it, and `/` contains every
/// other absolute path.
fn is_path_ancestor(parent: &str, child: &str) -> bool {
    match parent {
        "." => child != "." && !child.starts_with('/') && !is_parent_relative(child),
        "/" => child != "/" && child.starts_with('/'),
        _ => child
            .strip_prefix(parent)
            .is_some_and(|suffix| suffix.starts_with('/')),
    }
}

fn is_parent_relative(path: &str) -> bool {
    path == ".." || path.starts_with("../")
}

/// The root anchor that contains `path` when `path` is not itself that root:
/// `/` for absolute paths, `.` for relative paths inside the workspace.
pub(super) fn root_ancestor(path: &str) -> Option<&'static str> {
    let root = if path.starts_with('/') { "/" } else { "." };
    is_path_ancestor(root, path).then_some(root)
}

/// Whether a new path is one an owner can accept from a claimed run: no
/// traversal, Git or `.orbit` metadata, or environment-secret path (including
/// `.envrc`). Protected names and environment patterns ignore ASCII case on
/// every host, since a candidate may later be checked out on a filesystem
/// that ignores case. Any other path widens the claim's footprint at handoff
/// acceptance.
pub fn claim_new_path_is_safe(path: &str) -> bool {
    !path.split('/').any(|part| {
        let part = part.to_ascii_lowercase();
        part.is_empty()
            || matches!(part.as_str(), "." | ".." | ".git" | ".orbit" | ".envrc")
            || part.contains('\\')
            || part.contains(':')
            || part == ".env"
            || part.starts_with(".env.")
            || part.ends_with(".env")
            || part.contains(".env.")
    })
}
