//! Relative path filters: globs that admit paths, and `!`-prefixed globs that
//! exclude them.

use super::path_glob::RelativePathGlob;
use crate::OrbitError;

/// A list of [`RelativePathGlob`] patterns in which a pattern written with a
/// leading `!` excludes what it matches. A path passes when some including
/// pattern matches it and no excluding pattern does, whatever their order.
#[derive(Debug, Clone, Default)]
pub struct PathFilter {
    include: Vec<RelativePathGlob>,
    exclude: Vec<RelativePathGlob>,
}

impl PathFilter {
    /// Compile `patterns`, refusing one that is not a confined relative glob.
    /// `key` names the setting the patterns come from in the refusal.
    pub fn new(key: &str, patterns: &[String]) -> Result<Self, OrbitError> {
        let mut filter = Self::default();
        for pattern in patterns {
            let (excluded, glob) = match pattern.strip_prefix('!') {
                Some(glob) => (true, glob),
                None => (false, pattern.as_str()),
            };
            // A bare `**` names every path; `RelativePathGlob` refuses an
            // all-globstar pattern (it would name the root for filesystem
            // traversal), so spell it as the equivalent `**/*` here, where
            // matching every changed path is the point.
            let glob = if glob.split('/').all(|part| part == "**") && !glob.is_empty() {
                "**/*"
            } else {
                glob
            };
            let glob = RelativePathGlob::new(glob)
                .map_err(|error| OrbitError::InvalidInput(format!("{key}: {error}")))?;
            if excluded {
                filter.exclude.push(glob);
            } else {
                filter.include.push(glob);
            }
        }
        Ok(filter)
    }

    /// Whether `path`, slash-separated and relative, passes the filter.
    #[must_use]
    pub fn matches(&self, path: &str) -> bool {
        self.includes(path) && !self.excludes(path)
    }

    /// Whether an including pattern matches `path`, excluded or not.
    #[must_use]
    pub fn includes(&self, path: &str) -> bool {
        self.include.iter().any(|glob| glob.matches(path))
    }

    /// Whether one including pattern matches everything below the folder `path`.
    #[must_use]
    pub fn includes_everything_below(&self, path: &str) -> bool {
        self.include
            .iter()
            .any(|glob| glob.covers_everything_below(path))
    }

    /// Whether an excluding pattern matches `path`.
    #[must_use]
    pub fn excludes(&self, path: &str) -> bool {
        self.exclude.iter().any(|glob| glob.matches(path))
    }

    /// Whether an excluding pattern could match something below `path`. An
    /// absolute path could hold any of them.
    #[must_use]
    pub fn may_exclude_below(&self, path: &str) -> bool {
        let path = if path == "." { "" } else { path };
        self.exclude
            .iter()
            .any(|glob| path.starts_with('/') || glob.may_match_descendant(path))
    }

    /// The paths among `paths` that do not pass, in their order.
    #[must_use]
    pub fn outside<'a>(&self, paths: &'a [String]) -> Vec<&'a str> {
        paths
            .iter()
            .map(String::as_str)
            .filter(|path| !self.matches(path))
            .collect()
    }
}
