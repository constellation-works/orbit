//! SBPL profile compilation, credential carve-outs, and filesystem rules.

mod credential;
mod fs_rule;
mod profile;

pub use credential::macos_login_keychain_access;
pub use fs_rule::{
    append_macos_file_mask, append_macos_network_access, append_macos_read_boundary,
    append_macos_subpath_mask,
};
pub use profile::{
    compile_macos_sandbox_profile, compile_macos_scoped_sandbox_profile,
    macos_plugin_implicit_write_paths,
};

#[cfg(feature = "test-support")]
pub use profile::render_macos_profile_with_scratch_root;

/// What the compiled profile decides about `provider` reading the *user* login
/// keychain directory (`$HOME/Library/Keychains`).
///
/// This mirrors the clause order emitted by
/// [`compile_macos_sandbox_profile`], so a caller can explain a failing run
/// without re-deriving SBPL semantics. [ORB-10931]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MacosLoginKeychainAccess {
    /// The profile grants the read: the provider owns credentials there and no
    /// activity rule takes it back.
    Allowed,
    /// The provider keeps the default credential deny — it does not store
    /// credentials in the keychain, so it never receives the carve-out.
    DeniedByDefaultPolicy,
    /// `HOME` did not resolve, so the compiler had no path to re-allow and the
    /// default deny stands.
    HomeUnresolved,
    /// The activity's own negated `read` rule denies the keychain directory.
    /// It is emitted after the carve-out, so last-match-wins gives it priority.
    DeniedByActivityRule {
        /// The rule as authored in the resolved profile, `!`-prefix included.
        rule: String,
    },
}

/// What a plugin backend may reach over the network on macOS (design
/// `docs/design/plugins/2_design.md` §4.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MacosNetworkAccess {
    /// Every socket operation is refused.
    None,
    /// Only endpoints on the loopback interface.
    Loopback,
    /// Whatever the compiled profile already allows.
    Any,
}
