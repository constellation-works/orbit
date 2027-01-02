//! Standing acts (operator acts §5.1): command lines the operator approves
//! ahead of time, the word reader and the matcher.
//!
//! An entry names a pattern, the directory it runs in and who may use it.
//! A `free_form` act's line matches when it is plain and its words match the
//! pattern word by word in exactly the entry's directory. The host keeps the
//! entries in its own store; this module checks and matches them wherever they
//! come from, and [`admit_act_allow`] still reads the deprecated
//! `[[acts.allow]]` list of the global configuration.

mod pattern;
mod word;

use orbit_common::OrbitError;
use orbit_types::task::FREE_FORM_MAX_TIMEOUT_SECONDS;
use serde::Deserialize;
use std::path::{Component, Path, PathBuf};

use pattern::LinePattern;

pub use word::{NotPlain, read_plain_words, read_shell_words};

/// The dotted key of the deprecated list, for messages.
pub const ACTS_ALLOW_KEY: &str = "acts.allow";

/// What an operator writes for one standing act, before its checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActAllowFields {
    /// What messages and a settled act's citation call the entry.
    pub name: String,
    /// The line pattern.
    pub line: String,
    /// The directory a matching act must name.
    pub cwd: String,
    /// The branch the checkout must be on, when set.
    pub branch: Option<String>,
    /// Only a resident mandate of the checkout's workspace may use it.
    pub resident_only: bool,
    /// Each use waits for its own approval.
    pub require_approval: bool,
    /// Seconds a matched line may run, when set.
    pub timeout_seconds: Option<i64>,
}

/// One admitted standing act.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActAllowEntry {
    /// What messages and a settled act's citation call it.
    pub name: String,
    /// The pattern as written.
    pub line: String,
    /// The directory a matching act must name, matched exactly.
    pub cwd: PathBuf,
    /// The branch the checkout must be on, clean, when set.
    pub branch: Option<String>,
    /// Only a caller whose envelope names a resident mandate in the
    /// checkout's workspace may use it; false admits any caller that may
    /// raise an act there.
    pub resident_only: bool,
    /// Each use waits for its own approval; false makes the entry the
    /// operator's standing consent.
    pub require_approval: bool,
    /// Seconds a matched line may run, when set.
    pub timeout_seconds: Option<u64>,
    pattern: LinePattern,
}

impl ActAllowEntry {
    /// Check `fields` and build the entry, or say what is wrong with them.
    pub fn admit(fields: ActAllowFields) -> Result<Self, String> {
        let line = fields.line.trim();
        if line.is_empty() {
            return Err("has no `line`, the command line it approves".to_string());
        }
        let pattern = LinePattern::parse(line).map_err(|why| format!("`{line}`: {why}"))?;
        let cwd = fields.cwd.trim();
        if cwd.is_empty() {
            return Err("has no `cwd`; an entry names the directory it runs in".to_string());
        }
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
        let branch = match fields.branch.as_deref().map(str::trim) {
            None => None,
            Some("") => return Err("has an empty `branch`".to_string()),
            Some(branch) => Some(branch.to_string()),
        };
        let timeout_seconds = match fields.timeout_seconds {
            None => None,
            Some(seconds) => match u64::try_from(seconds) {
                Ok(seconds) if (1..=FREE_FORM_MAX_TIMEOUT_SECONDS).contains(&seconds) => {
                    Some(seconds)
                }
                _ => {
                    return Err(format!(
                        "has `timeout_seconds` {seconds}; it is from 1 to \
                         {FREE_FORM_MAX_TIMEOUT_SECONDS}"
                    ));
                }
            },
        };
        Ok(Self {
            name: fields.name,
            line: line.to_string(),
            cwd: cwd_path.to_path_buf(),
            branch,
            resident_only: fields.resident_only,
            require_approval: fields.require_approval,
            timeout_seconds,
            pattern,
        })
    }

    /// Why `words` do not match this entry's pattern; `None` when they do.
    fn mismatch(&self, words: &[String]) -> Option<String> {
        self.pattern.mismatch(words)
    }
}

/// Standing acts in the order a line is matched against them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActAllowList {
    entries: Vec<ActAllowEntry>,
}

impl ActAllowList {
    /// A list that matches `entries` in order.
    pub fn new(entries: Vec<ActAllowEntry>) -> Self {
        Self { entries }
    }

    /// Every entry, in match order.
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
                    "the line is not plain: {why}; only a plain line can match a standing act"
                ));
                return check;
            }
        };
        check.words = Some(words.clone());
        if self.entries.is_empty() {
            check.reason = Some("no standing act is on".to_string());
            return check;
        }
        for entry in self.entries.iter().filter(|entry| entry.cwd == cwd) {
            match entry.mismatch(&words) {
                None => {
                    check.entry = Some(entry.clone());
                    return check;
                }
                Some(reason) => check.misses.push(ActAllowMiss {
                    entry: entry.name.clone(),
                    line: entry.line.clone(),
                    reason,
                }),
            }
        }
        check.reason = Some(if check.misses.is_empty() {
            format!("no standing act names the directory '{}'", cwd.display())
        } else {
            "the line matches no standing act for its directory".to_string()
        });
        check
    }
}

/// An entry in the line's directory that the line does not match, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActAllowMiss {
    /// The entry's name.
    pub entry: String,
    /// Its pattern as written.
    pub line: String,
    /// Why the line does not match it.
    pub reason: String,
}

/// What `orbit decision act check` reports for one line in one directory.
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

/// One deprecated `[[acts.allow]]` table as written.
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

/// Admit the deprecated `acts.allow` list. An entry that breaks a rule fails
/// the load, named by its 1-based place (`acts.allow[2]`). Unset approves
/// nothing. `by` and `approval` become the two switches that replaced them:
/// any council threshold makes each use wait for its own approval.
pub(crate) fn admit_act_allow(
    raw: Option<Vec<RawActAllowEntry>>,
) -> Result<ActAllowList, OrbitError> {
    let entries = raw
        .unwrap_or_default()
        .into_iter()
        .enumerate()
        .map(|(position, raw)| {
            let name = format!("{ACTS_ALLOW_KEY}[{}]", position + 1);
            admit_raw_entry(name.clone(), raw)
                .map_err(|why| OrbitError::InvalidInput(format!("{name} {why}")))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(ActAllowList { entries })
}

fn admit_raw_entry(name: String, raw: RawActAllowEntry) -> Result<ActAllowEntry, String> {
    let resident_only = match raw.by.as_deref().map(str::trim) {
        None | Some("resident") => true,
        Some("any") => false,
        Some(other) => {
            return Err(format!(
                "has `by` '{other}'; expected one of: resident, any"
            ));
        }
    };
    let require_approval = match raw.approval.as_deref().map(str::trim) {
        None | Some("none") => false,
        Some("single" | "quorum" | "all") => true,
        Some(other) => {
            return Err(format!(
                "has `approval` '{other}'; expected one of: none, single, quorum, all"
            ));
        }
    };
    ActAllowEntry::admit(ActAllowFields {
        name,
        line: raw.line.unwrap_or_default(),
        cwd: raw.cwd.unwrap_or_default(),
        branch: raw.branch,
        resident_only,
        require_approval,
        timeout_seconds: raw.timeout_seconds,
    })
}
