use orbit_common::{EnvSnapshot, env_vars};
use std::ffi::OsStr;

#[test]
fn from_vars_serves_accessors_and_lists_without_the_process_environment() {
    let env = EnvSnapshot::from_vars([
        (env_vars::HOME, "/home/orbit"),
        ("PLUGIN_SECRET", "first"),
        ("PLUGIN_SECRET", "second"),
    ]);

    assert_eq!(env.home(), Some(OsStr::new("/home/orbit")));
    assert_eq!(env.cargo_home(), None);
    assert_eq!(env.var("PLUGIN_SECRET"), Some(OsStr::new("second")));
    assert_eq!(
        env.vars().collect::<Vec<_>>(),
        [
            (OsStr::new("HOME"), OsStr::new("/home/orbit")),
            (OsStr::new("PLUGIN_SECRET"), OsStr::new("second")),
        ]
    );
    assert!(!format!("{env:?}").contains("second"));
}

/// The name is load-bearing outside Rust: rustdoc writes this type's page
/// as `struct.<Name>.html`, and a type named `Env` produced
/// `struct.Env.html`, whose basename matches the agent sandbox's
/// secret-file deny `**/*.env.*`. Inside a macOS worker the deny refused
/// the write and `make clippy` failed at the rustdoc step. Keep the name
/// `EnvSnapshot`, whose page has no `.env.` segment.
#[test]
fn public_type_name_stays_env_snapshot() {
    assert_eq!(
        std::any::type_name::<EnvSnapshot>(),
        "orbit_common::env::EnvSnapshot"
    );
}
