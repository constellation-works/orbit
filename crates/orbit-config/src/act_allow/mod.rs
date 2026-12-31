//! `[[acts.allow]]` (operator acts §5.1): command lines the operator approves
//! ahead of time, the word reader and the matcher.
//!
//! An entry names a pattern, the directory it runs in and who may use it.
//! A `free_form` act's line matches when it is plain and its words match the
//! pattern word by word in exactly the entry's directory. The list lives in
//! the host's global configuration only: a workspace file refuses `[acts]`.
//! The registry row `acts.allow` admits it through [`admit_act_allow`].

mod pattern;
mod word;

use orbit_common::OrbitError;
use orbit_types::task::{ActApproval, FREE_FORM_MAX_TIMEOUT_SECONDS};
use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};

use pattern::LinePattern;

pub use word::{NotPlain, read_plain_words, read_shell_words};

/// The dotted key of the list, for messages.
pub const ACTS_ALLOW_KEY: &str = "acts.allow";

/// Who may use an entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AllowBy {
    /// A caller whose envelope names a resident mandate in the checkout's
    /// workspace (the default).
    Resident,
    /// Any caller that may raise an act there.
    Any,
}

impl AllowBy {
    /// The spellings `by` admits.
    pub const NAMES: &'static [&'static str] = &["resident", "any"];

    /// The configured spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Resident => "resident",
            Self::Any => "any",
        }
    }
}

/// Who approves each use of an entry: nobody (`none`, the default) or a
/// council at a threshold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AllowApproval {
    /// The entry is the operator's standing consent.
    None,
    /// A council reads each use at this threshold.
    Council(ActApproval),
}

impl AllowApproval {
    /// The spellings `approval` admits.
    pub const NAMES: &'static [&'static str] = &["none", "single", "quorum", "all"];

    /// The configured spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Council(approval) => approval.as_str(),
        }
    }
}

impl Serialize for AllowApproval {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

/// One admitted `[[acts.allow]]` entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ActAllowEntry {
    /// Its 1-based place in the list, which names it (`acts.allow[1]`).
    #[serde(skip)]
    pub index: usize,
    /// The pattern as written.
    pub line: String,
    /// The directory a matching act must name, matched exactly.
    pub cwd: PathBuf,
    /// The branch the checkout must be on, clean, when set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Who may use it.
    pub by: AllowBy,
    /// Who approves each use.
    pub approval: AllowApproval,
    /// Seconds a matched line may run, when set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<u64>,
    #[serde(skip)]
    pattern: LinePattern,
}

impl ActAllowEntry {
    /// The name messages give the entry: `acts.allow[<n>]`, 1-based.
    pub fn name(&self) -> String {
        format!("{ACTS_ALLOW_KEY}[{}]", self.index)
    }

    /// The stable inspection JSON shape shared by `orbit act check`,
    /// `orbit act show` and `orbit.act.show`. Optional fields stay present
    /// as `null` when unset.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "name": self.name(),
            "line": self.line,
            "cwd": self.cwd,
            "branch": self.branch,
            "by": self.by.as_str(),
            "approval": self.approval.as_str(),
            "timeout_seconds": self.timeout_seconds,
        })
    }

    /// Why `words` do not match this entry's pattern; `None` when they do.
    fn mismatch(&self, words: &[String]) -> Option<String> {
        self.pattern.mismatch(words)
    }
}

/// The admitted `[[acts.allow]]` list, in file order.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct ActAllowList {
    entries: Vec<ActAllowEntry>,
}

impl ActAllowList {
    /// Every entry, in file order.
    pub fn entries(&self) -> &[ActAllowEntry] {
        &self.entries
    }

    /// Whether the list is empty.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The first entry `line`, run in `cwd`, matches, or why it matches
    /// none. `cwd` is compared exactly with each entry's directory.
    pub fn check(&self, line: &str, cwd: &Path) -> ActAllowCheck {
        let mut check = ActAllowCheck {
            line: line.to_string(),
            cwd: cwd.to_path_buf(),
            words: None,
            entry: None,
            reason: None,
            misses: Vec::new(),
        };
        let words = match read_plain_words(line) {
            Ok(words) => words,
            Err(why) => {
                check.reason = Some(format!(
                    "the line is not plain: {why}; only a plain line can match an entry"
                ));
                return check;
            }
        };
        check.words = Some(words.clone());
        if self.entries.is_empty() {
            check.reason = Some("no [[acts.allow]] entry is configured".to_string());
            return check;
        }
        for entry in self.entries.iter().filter(|entry| entry.cwd == cwd) {
            match entry.mismatch(&words) {
                None => {
                    check.entry = Some(entry.clone());
                    return check;
                }
                Some(reason) => check.misses.push(ActAllowMiss {
                    entry: entry.name(),
                    line: entry.line.clone(),
                    reason,
                }),
            }
        }
        check.reason = Some(if check.misses.is_empty() {
            format!(
                "no [[acts.allow]] entry names the directory '{}'",
                cwd.display()
            )
        } else {
            "the line matches no entry for its directory".to_string()
        });
        check
    }
}

/// An entry in the line's directory that the line does not match, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActAllowMiss {
    /// The entry's name, `acts.allow[<n>]`.
    pub entry: String,
    /// Its pattern as written.
    pub line: String,
    /// Why the line does not match it.
    pub reason: String,
}

/// What `orbit act check` reports for one line in one directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActAllowCheck {
    /// The line as given.
    pub line: String,
    /// The directory as matched.
    pub cwd: PathBuf,
    /// The words the line would run, when it is plain.
    pub words: Option<Vec<String>>,
    /// The first entry the line matches.
    pub entry: Option<ActAllowEntry>,
    /// Why the line matches no entry; absent on a match.
    pub reason: Option<String>,
    /// Each entry in the directory the line does not match, in list order.
    pub misses: Vec<ActAllowMiss>,
}

impl ActAllowCheck {
    /// Whether the line matched an entry.
    pub fn matched(&self) -> bool {
        self.entry.is_some()
    }
}

/// One `[[acts.allow]]` table as written.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawActAllowEntry {
    line: Option<String>,
    cwd: Option<String>,
    branch: Option<String>,
    by: Option<String>,
    approval: Option<String>,
    timeout_seconds: Option<i64>,
}

/// Admit `acts.allow`. An entry that breaks a rule fails the load, named by
/// its 1-based place (`acts.allow[2]`). Unset approves nothing.
pub(crate) fn admit_act_allow(
    raw: Option<Vec<RawActAllowEntry>>,
) -> Result<ActAllowList, OrbitError> {
    let entries = raw
        .unwrap_or_default()
        .into_iter()
        .enumerate()
        .map(|(position, raw)| {
            let index = position + 1;
            admit_entry(index, raw)
                .map_err(|why| OrbitError::InvalidInput(format!("{ACTS_ALLOW_KEY}[{index}] {why}")))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(ActAllowList { entries })
}

fn admit_entry(index: usize, raw: RawActAllowEntry) -> Result<ActAllowEntry, String> {
    let line = raw
        .line
        .as_deref()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .ok_or("has no `line`, the command line it approves")?;
    let pattern = LinePattern::parse(line).map_err(|why| format!("`{line}`: {why}"))?;
    let cwd = raw
        .cwd
        .as_deref()
        .map(str::trim)
        .filter(|cwd| !cwd.is_empty())
        .ok_or("has no `cwd`; an entry names the directory it runs in")?;
    let cwd_path = Path::new(cwd);
    if !cwd_path.is_absolute()
        || cwd_path
            .components()
            .any(|component| matches!(component, Component::ParentDir | Component::CurDir))
    {
        return Err(format!(
            "has `cwd` '{cwd}'; it must be an absolute path with no '.' or '..'"
        ));
    }
    let branch = match raw.branch.as_deref().map(str::trim) {
        None => None,
        Some("") => return Err("has an empty `branch`".to_string()),
        Some(branch) => Some(branch.to_string()),
    };
    let by = match raw.by.as_deref().map(str::trim) {
        None | Some("resident") => AllowBy::Resident,
        Some("any") => AllowBy::Any,
        Some(other) => {
            return Err(format!(
                "has `by` '{other}'; expected one of: {}",
                AllowBy::NAMES.join(", ")
            ));
        }
    };
    let approval = match raw.approval.as_deref().map(str::trim) {
        None | Some("none") => AllowApproval::None,
        Some(other) => ActApproval::parse_table(other)
            .map(AllowApproval::Council)
            .ok_or_else(|| {
                format!(
                    "has `approval` '{other}'; expected one of: {}",
                    AllowApproval::NAMES.join(", ")
                )
            })?,
    };
    let timeout_seconds = match raw.timeout_seconds {
        None => None,
        Some(seconds) => match u64::try_from(seconds) {
            Ok(seconds) if (1..=FREE_FORM_MAX_TIMEOUT_SECONDS).contains(&seconds) => Some(seconds),
            _ => {
                return Err(format!(
                    "has `timeout_seconds` {seconds}; it is from 1 to \
                     {FREE_FORM_MAX_TIMEOUT_SECONDS}"
                ));
            }
        },
    };
    Ok(ActAllowEntry {
        index,
        line: line.to_string(),
        cwd: cwd_path.to_path_buf(),
        branch,
        by,
        approval,
        timeout_seconds,
        pattern,
    })
}
