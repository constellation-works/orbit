use orbit_common::OrbitError;
use orbit_common::fs::unlocked_paths::{
    DEFAULT_UNLOCKED_CONTEXT_PATHS, UNLOCKED_CONTEXT_PATHS_KEY,
};
use orbit_types::workspace::DEFAULT_WORKTREE_RECLAIM_PATTERNS;
use std::collections::BTreeMap;

/// `workflow.test_paths` default: test directories and test-file naming
/// conventions shared across languages, not one toolchain's layout.
const DEFAULT_TEST_PATHS: &[&str] = &[
    "**/test/**",
    "**/tests/**",
    "**/__tests__/**",
    "**/spec/**",
    "**/testdata/**",
    "**/*_test.*",
    "**/*.test.*",
    "**/test_*.*",
    "**/*_spec.*",
    "**/*.spec.*",
];

/// `workflow.non_code_paths` default: prose, configuration, data and media.
const DEFAULT_NON_CODE_PATHS: &[&str] = &[
    "docs/**",
    "**/*.md",
    "**/*.mdx",
    "**/*.rst",
    "**/*.txt",
    "**/*.json",
    "**/*.yaml",
    "**/*.yml",
    "**/*.toml",
    "**/*.lock",
    "**/*.csv",
    "**/*.golden",
    "**/*.png",
    "**/*.jpg",
    "**/*.jpeg",
    "**/*.gif",
    "**/*.webp",
    "**/*.svg",
    "**/*.ico",
    "**/LICENSE*",
];

/// Admit relative path globs, each checked by `RelativePathGlob::new`. Unset
/// takes `default`; a refused pattern is reported under `key`.
fn resolve_relative_path_globs(
    raw: Option<Vec<String>>,
    key: &str,
    default: &[&str],
) -> Result<Vec<String>, OrbitError> {
    let patterns = raw.unwrap_or_else(|| {
        default
            .iter()
            .map(|pattern| (*pattern).to_string())
            .collect()
    });
    for pattern in &patterns {
        orbit_common::fs::path_glob::RelativePathGlob::new(pattern)
            .map_err(|error| OrbitError::InvalidInput(format!("{key}: {error}")))?;
    }
    Ok(patterns)
}

pub(in crate::registry::settings) fn resolve_reclaim(
    raw: Option<Vec<String>>,
) -> Result<Vec<String>, OrbitError> {
    // Cargo output, and the build directories and base checkouts agents leave
    // under run scratch [ORB-15613].
    resolve_relative_path_globs(raw, "worktree.reclaim", DEFAULT_WORKTREE_RECLAIM_PATTERNS)
}

/// `workflow.unlocked_context_paths`: unset is Markdown anywhere in the
/// workspace; `[]` locks every declared entry but the generated paths.
pub(in crate::registry::settings) fn resolve_unlocked_context_paths(
    raw: Option<Vec<String>>,
) -> Result<Vec<String>, OrbitError> {
    resolve_path_filter_default(
        UNLOCKED_CONTEXT_PATHS_KEY,
        raw,
        DEFAULT_UNLOCKED_CONTEXT_PATHS,
    )
}

/// `workflow.light_delivery_paths`: unset is Orbit's documentation and CI
/// default; `[]` lets no candidate keep a light-delivery tag [ORB-16855].
pub(in crate::registry::settings) fn resolve_light_delivery_paths(
    raw: Option<Vec<String>>,
) -> Result<Vec<String>, OrbitError> {
    resolve_path_filter_default(
        orbit_types::task::LIGHT_DELIVERY_PATHS_KEY,
        raw,
        orbit_types::task::DEFAULT_LIGHT_DELIVERY_PATHS,
    )
}

fn resolve_path_filter_default(
    key: &str,
    raw: Option<Vec<String>>,
    default: &[&str],
) -> Result<Vec<String>, OrbitError> {
    let patterns = raw.unwrap_or_else(|| {
        default
            .iter()
            .map(|pattern| (*pattern).to_string())
            .collect()
    });
    orbit_common::fs::path_filter::PathFilter::new(key, &patterns)?;
    Ok(patterns)
}

/// `workflow.test_paths`: unset is [`DEFAULT_TEST_PATHS`]; `[]` counts no
/// path as a test.
pub(in crate::registry::settings) fn resolve_test_paths(
    raw: Option<Vec<String>>,
) -> Result<Vec<String>, OrbitError> {
    resolve_path_filter_default("workflow.test_paths", raw, DEFAULT_TEST_PATHS)
}

/// `workflow.non_code_paths`: unset is [`DEFAULT_NON_CODE_PATHS`]; `[]`
/// counts every path that is not a test as code.
pub(in crate::registry::settings) fn resolve_non_code_paths(
    raw: Option<Vec<String>>,
) -> Result<Vec<String>, OrbitError> {
    resolve_path_filter_default("workflow.non_code_paths", raw, DEFAULT_NON_CODE_PATHS)
}

/// `workflow.non_reviewable_paths`: unset and `[]` exclude nothing. The
/// default is empty so Orbit does not hard-code a toolchain's generated
/// files; docs and config stay reviewable until a workspace lists them.
pub(in crate::registry::settings) fn resolve_non_reviewable_paths(
    raw: Option<Vec<String>>,
) -> Result<Vec<String>, OrbitError> {
    resolve_path_filter_default("workflow.non_reviewable_paths", raw, &[])
}

/// `workflow.unlocked_path_validation_commands`: blank entries are dropped,
/// so a list of only blanks keeps full validation like an unset key.
pub(in crate::registry::settings) fn resolve_unlocked_path_validation_commands(
    raw: Option<Vec<String>>,
) -> Result<Vec<String>, OrbitError> {
    Ok(raw
        .unwrap_or_default()
        .into_iter()
        .map(|command| command.trim().to_string())
        .filter(|command| !command.is_empty())
        .collect())
}

/// `workflow.generated_paths`: each key a relative path glob, each value a
/// non-empty command. Unset regenerates nothing.
pub(in crate::registry::settings) fn resolve_generated_paths(
    raw: Option<BTreeMap<String, String>>,
) -> Result<BTreeMap<String, String>, OrbitError> {
    let mut resolved = BTreeMap::new();
    for (pattern, command) in raw.unwrap_or_default() {
        orbit_common::fs::path_glob::RelativePathGlob::new(&pattern).map_err(|error| {
            OrbitError::InvalidInput(format!("workflow.generated_paths: {error}"))
        })?;
        let command = command.trim();
        if command.is_empty() {
            return Err(OrbitError::InvalidInput(format!(
                "workflow.generated_paths: '{pattern}' names an empty command"
            )));
        }
        resolved.insert(pattern, command.to_string());
    }
    Ok(resolved)
}
