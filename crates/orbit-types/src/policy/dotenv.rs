//! The shipped deny for environment sidecars, with rustdoc Env page names
//! excluded from that deny alone.

/// The original stock rule, still used as written by customized policies.
pub const LEGACY_DOTENV_SIDECAR_GLOB: &str = "**/*.env.*";

/// Resolved form of the built-in deny. Authored globs reject parent components,
/// so an authored glob cannot be mistaken for this rule. The compiler removes
/// the suffix before giving the glob to a filesystem matcher.
pub(super) const STOCK_DOTENV_SIDECAR_DENY: &str = "!**/*.env.*/../:rustdoc-env";

/// Exact basenames of the rustdoc pages covered by the stock exclusion.
pub const RUSTDOC_ENV_PAGES: &[&str] = &[
    "attr.Env.html",
    "derive.Env.html",
    "enum.Env.html",
    "fn.Env.html",
    "macro.Env.html",
    "macro.env.html",
    "struct.Env.html",
    "trait.Env.html",
    "type.Env.html",
    "union.Env.html",
];

/// The original glob for a resolved stock deny, with any workspace anchor.
pub fn dotenv_sidecar_glob(rule_body: &str) -> Option<&str> {
    let glob = rule_body.strip_suffix("/../:rustdoc-env")?;
    (glob == LEGACY_DOTENV_SIDECAR_GLOB || glob.ends_with("/**/*.env.*")).then_some(glob)
}

/// Whether one basename is excluded from the stock dotenv sidecar deny.
pub fn is_rustdoc_env_page(basename: &str) -> bool {
    RUSTDOC_ENV_PAGES.iter().any(|name| {
        if cfg!(any(target_os = "macos", windows)) {
            name.eq_ignore_ascii_case(basename)
        } else {
            *name == basename
        }
    })
}
