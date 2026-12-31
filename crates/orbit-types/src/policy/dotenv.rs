//! The shipped deny for environment sidecars, with rustdoc Env page names
//! excluded from that deny alone.

/// The original stock rule, still used as written by customized policies.
pub const LEGACY_DOTENV_SIDECAR_GLOB: &str = "**/*.env.*";

/// Exact basenames of the rustdoc pages covered by the stock exclusion.
pub const RUSTDOC_ENV_PAGES: &[&str] = &[
    "attr.Env.html",
    "derive.Env.html",
    "enum.Env.html",
    "enum.Env.js",
    "fn.Env.html",
    "macro.Env.html",
    "macro.env.html",
    "struct.Env.html",
    "struct.Env.js",
    "trait.Env.html",
    "trait.Env.js",
    "type.Env.html",
    "union.Env.html",
    "union.Env.js",
];

/// Whether `rule_body` (without any leading `!`) is the `**/*.env.*` sidecar
/// glob, either workspace-relative or anchored under a root.
pub fn is_dotenv_sidecar_glob(rule_body: &str) -> bool {
    rule_body == LEGACY_DOTENV_SIDECAR_GLOB || rule_body.ends_with("/**/*.env.*")
}

/// Whether `basename` is excluded from the stock dotenv sidecar deny.
///
/// When `case_insensitive` is true (macOS Seatbelt and Windows), ASCII case is
/// folded; when false (Linux), the match is exact.
pub fn is_rustdoc_env_page_matching(basename: &str, case_insensitive: bool) -> bool {
    RUSTDOC_ENV_PAGES.iter().any(|name| {
        if case_insensitive {
            name.eq_ignore_ascii_case(basename)
        } else {
            *name == basename
        }
    })
}

/// Whether one basename is excluded from the stock dotenv sidecar deny under
/// the current host platform's filename case rules.
pub fn is_rustdoc_env_page(basename: &str) -> bool {
    is_rustdoc_env_page_matching(basename, cfg!(any(target_os = "macos", windows)))
}

/// Final path segment of a slash-separated path.
pub(super) fn path_basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}
