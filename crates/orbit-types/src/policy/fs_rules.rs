//! Compiled evaluation of a resolved profile's filesystem rules.
//!
//! [`PolicyDef::check_path`] and other multi-path policy consumers use this
//! type to apply the same last-match-wins precedence and `matched_rule`
//! explanation without recompiling each rule for every path.

use regex::Regex;
use std::path::Path;

use crate::policy::PolicyError;
use crate::policy::dotenv::{is_dotenv_sidecar_glob, is_rustdoc_env_page, path_basename};
use crate::policy::glob::{compile_glob_regex, normalize_glob_path, render_glob_path};
use crate::policy::policy_def::FsCheckResult;

/// `matched_rule` reported when rules exist but none matched the path.
const NO_MATCHING_RULE: &str = "<no matching rule>";

/// `matched_rule` reported when the rule set cannot allow anything.
const EMPTY_RULESET: &str = "[]";

/// A resolved profile's rule set for one operation, compiled for reuse.
#[derive(Debug)]
pub struct CompiledFsRules {
    rules: Vec<CompiledFsRule>,
}

impl CompiledFsRules {
    /// Compile `rules` as produced by
    /// [`PolicyDef::effective_profile`](crate::policy::PolicyDef::effective_profile),
    /// strictly enforcing every rule without the stock rustdoc `Env` exception.
    ///
    /// `label` names the rule set in error messages.
    pub fn compile(rules: &[String], label: &str) -> Result<Self, PolicyError> {
        Self::compile_with_rustdoc_env(rules, label, false)
    }

    /// Compile `rules` with `skip_rustdoc_env_pages` from [`ResolvedFsProfile`].
    pub(crate) fn compile_with_rustdoc_env(
        rules: &[String],
        label: &str,
        skip_rustdoc_env_pages: bool,
    ) -> Result<Self, PolicyError> {
        let compiled = rules
            .iter()
            .map(|rule| CompiledFsRule::compile(rule, label, skip_rustdoc_env_pages))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self { rules: compiled })
    }

    /// True when no path can ever be allowed, because the rule set is empty or
    /// contains only exclusions. A caller walking a tree can stop immediately.
    pub fn grants_nothing(&self) -> bool {
        self.rules.iter().all(|rule| rule.negated)
    }

    /// True when an exclusion could carve a denied path out of an allowed
    /// subtree. Without one, an allowed subtree needs no further inspection.
    pub fn has_exclusion(&self) -> bool {
        self.exclusions().next().is_some()
    }

    /// The exclusion patterns, normalized and in declaration order.
    pub fn exclusions(&self) -> impl Iterator<Item = &str> {
        self.rules
            .iter()
            .filter(|rule| rule.negated)
            .map(|rule| rule.pattern.as_str())
    }

    /// Decide `path`, reporting the rule that settled it.
    ///
    /// `path` is normalized here, so callers may pass either the `./a/b` or
    /// `a/b` spelling of a workspace-relative path.
    pub fn evaluate(&self, path: &str) -> Result<FsCheckResult, PolicyError> {
        let normalized = normalize_glob_path(path)?;
        Ok(self.evaluate_normalized(&normalized))
    }

    /// Decide an already-anchored `path` against compiled absolute rules,
    /// without workspace-relative containment rejection.
    pub fn evaluate_absolute(&self, path: &Path) -> FsCheckResult {
        let rendered = render_glob_path(path);
        let normalized = if rendered.len() > 1 {
            rendered.trim_end_matches('/')
        } else {
            rendered.as_str()
        };
        self.evaluate_normalized(normalized)
    }

    /// Decide `path`, discarding the explanation.
    pub fn allows(&self, path: &str) -> Result<bool, PolicyError> {
        Ok(self.evaluate(path)?.allowed)
    }

    /// Last matching rule wins: a later exclusion overrides an earlier grant,
    /// which is how `denyRead` is appended to a profile's own read rules.
    fn evaluate_normalized(&self, normalized: &str) -> FsCheckResult {
        let mut decision = None;
        for rule in &self.rules {
            if rule.matches(normalized) {
                decision = Some(rule.decision());
            }
        }

        decision.unwrap_or_else(|| FsCheckResult {
            allowed: false,
            matched_rule: if self.grants_nothing() {
                EMPTY_RULESET.to_string()
            } else {
                NO_MATCHING_RULE.to_string()
            },
        })
    }
}

#[derive(Debug)]
struct CompiledFsRule {
    negated: bool,
    /// The rule as written, minus any `!` prefix — the deny form reports the
    /// bare pattern while the allow form reports the rule itself.
    pattern: String,
    matcher: Regex,
    skip_rustdoc_env_pages: bool,
}

impl CompiledFsRule {
    fn compile(rule: &str, label: &str, skip_rustdoc_env_pages: bool) -> Result<Self, PolicyError> {
        let (negated, body) = rule
            .strip_prefix('!')
            .map(|rest| (true, rest))
            .unwrap_or((false, rule));
        let mut pattern = if body.starts_with('/') && !cfg!(windows) {
            body.to_string()
        } else {
            body.replace('\\', "/")
        };
        while let Some(stripped) = pattern.strip_prefix("./") {
            pattern = stripped.to_string();
        }
        if pattern.is_empty() {
            pattern = ".".to_string();
        }

        let skip_rustdoc_env_pages =
            negated && skip_rustdoc_env_pages && is_dotenv_sidecar_glob(&pattern);
        let matcher = compile_glob_regex(&pattern).map_err(|error| {
            PolicyError::Invalid(format!(
                "{label} rule `{rule}` is not a valid filesystem glob: {error}"
            ))
        })?;
        Ok(Self {
            negated,
            pattern,
            matcher,
            skip_rustdoc_env_pages,
        })
    }

    fn matches(&self, path: &str) -> bool {
        self.matcher.is_match(path)
            && !(self.skip_rustdoc_env_pages && is_rustdoc_env_page(path_basename(path)))
    }

    fn decision(&self) -> FsCheckResult {
        FsCheckResult {
            allowed: !self.negated,
            matched_rule: self.pattern.clone(),
        }
    }
}
