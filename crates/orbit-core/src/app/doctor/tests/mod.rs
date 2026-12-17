//! Sibling tests for destructive workspace doctor repairs.

#[cfg(unix)]
mod github_auth;
mod permissions;
mod plugin_enablement;
mod task;
mod worker_token;
