//! Declared context that takes no context lock: `workflow.unlocked_context_paths`
//! and the files `workflow.generated_paths` regenerates.
//!
//! Every check that admits or defers work on a footprint reads this one policy,
//! in the owner's store as in its scheduler, so admission never selects a task
//! that the work-start guard then refuses.

use super::path_filter::PathFilter;
use super::path_glob::RelativePathGlob;
use super::selector::{OverlapScope, canonical_selector, overlaps};
use crate::OrbitError;

/// The setting that lists the unlocked globs.
pub const UNLOCKED_CONTEXT_PATHS_KEY: &str = "workflow.unlocked_context_paths";

/// The setting's value when no config file sets it: Markdown anywhere.
pub const DEFAULT_UNLOCKED_CONTEXT_PATHS: &[&str] = &["**/*.md"];

/// The admitted policy.
///
/// A matching `context_files` entry stays in the task's context, and the agent
/// still receives and reads it, but it is left out of the task's lock surface.
/// Two tasks that share only such a path are admitted together and a text merge
/// reconciles them. A task whose every entry matches (a docs-only task) keeps
/// them all: two rewrites of one document are where a merge can silently
/// produce contradictory text. The default locks every entry.
#[derive(Clone, Debug, Default)]
pub struct UnlockedContextPaths {
    patterns: Vec<String>,
    listed: PathFilter,
    generated: Vec<RelativePathGlob>,
}

impl UnlockedContextPaths {
    /// Admit the configured `patterns`, where a leading `!` keeps a path
    /// locked, and the globs of the `generated` paths.
    pub fn new<'a>(
        patterns: &[String],
        generated: impl IntoIterator<Item = &'a String>,
    ) -> Result<Self, OrbitError> {
        Ok(Self {
            patterns: patterns.to_vec(),
            listed: PathFilter::new(UNLOCKED_CONTEXT_PATHS_KEY, patterns)?,
            generated: generated
                .into_iter()
                .map(|glob| RelativePathGlob::new(glob))
                .collect::<Result<_, _>>()?,
        })
    }

    /// The patterns as configured, without the generated paths.
    #[must_use]
    pub fn patterns(&self) -> &[String] {
        &self.patterns
    }

    /// The selectors of one task's canonical footprint that take a lock. Never
    /// pass the merged footprint of several tasks: a docs-only task among them
    /// would lose its lock.
    #[must_use]
    pub fn lock_surface(&self, footprint: &[String]) -> Vec<String> {
        self.locked(footprint)
            .into_iter()
            .map(str::to_string)
            .collect()
    }

    /// Whether two tasks' footprints overlap where both take a lock. Either
    /// side may be a whole footprint or one already reduced to its lock surface.
    #[must_use]
    pub fn footprints_block(&self, left: &[String], right: &[String]) -> bool {
        let right = self.locked(right);
        self.locked(left)
            .iter()
            .any(|a| right.iter().any(|b| overlaps(a, b)))
    }

    /// Whether `selector` takes no lock beside an entry that does. A folder does
    /// only when one pattern covers everything below it, as `docs/**` does for
    /// `dir:docs` and a plain `docs` does not. A selector with no path
    /// (`module:`, `command:`) always locks, and so does one that contains a
    /// path a `!` pattern could match.
    #[must_use]
    pub fn unlocks(&self, selector: &str) -> bool {
        let Some(OverlapScope::Anchored {
            path,
            contains_descendants,
        }) = OverlapScope::parse(selector)
        else {
            return false;
        };
        // A bare path with no trailing slash reads as a file, as it does when a
        // footprint is made canonical.
        let folder =
            canonical_selector(selector).is_ok_and(|canonical| canonical.starts_with("dir:"));
        let included = if folder {
            self.listed.includes_everything_below(&path)
                || self
                    .generated
                    .iter()
                    .any(|glob| glob.covers_everything_below(&path))
        } else {
            self.listed.includes(&path) || self.generated.iter().any(|glob| glob.matches(&path))
        };
        included
            && !self.listed.excludes(&path)
            && !(contains_descendants && self.listed.may_exclude_below(&path))
    }

    fn locked<'a>(&self, footprint: &'a [String]) -> Vec<&'a str> {
        let selectors = || footprint.iter().map(String::as_str);
        let locked = selectors()
            .filter(|selector| !self.unlocks(selector))
            .collect::<Vec<_>>();
        if locked.is_empty() {
            selectors().collect()
        } else {
            locked
        }
    }
}
