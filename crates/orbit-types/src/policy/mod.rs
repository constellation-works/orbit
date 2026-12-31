//! Filesystem policy profile, glob matching, role, and policy-definition contracts; imports `resource` and `timestamp` within `orbit-types` only (I/O-free).

mod dotenv;
mod error;
mod fs_rules;
mod glob;
mod policy_def;
mod role;
mod timestamp;

pub use dotenv::{
    LEGACY_DOTENV_SIDECAR_GLOB, RUSTDOC_ENV_PAGES, is_dotenv_sidecar_glob, is_rustdoc_env_page,
    is_rustdoc_env_page_matching,
};
pub use error::PolicyError;
pub use fs_rules::CompiledFsRules;
pub use glob::{
    compile_glob_regex, join_normal_components, match_glob, normalize_glob_path, render_glob_path,
};
pub use policy_def::{
    DEFAULT_POLICY_NAME, FsCheckResult, FsOperation, FsProfile, PolicyDef, ResolvedFsProfile,
    RuleOverlap, STOCK_DOTENV_SIDECAR_ANNOTATION, UNRESTRICTED_FS_PROFILE, WorkspaceWriteScope,
    modify_deny_overlaps_exception, normalize_policy_rule,
};
pub use role::Role;
pub use timestamp::PolicyTimestamp;
