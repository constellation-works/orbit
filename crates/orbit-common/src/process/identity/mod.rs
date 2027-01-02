//! Process-start identity, process state, and liveness probes.

#[cfg(target_os = "macos")]
mod darwin;
#[cfg(target_os = "linux")]
mod linux;
mod probe;
mod state;
mod token;

#[cfg(target_os = "macos")]
use darwin::darwin_start_seconds;

#[cfg(target_os = "macos")]
pub(super) use darwin::darwin_list_pgrp_pids;
#[cfg(target_os = "macos")]
pub(crate) use darwin::darwin_start_time;
#[cfg(target_os = "macos")]
pub use darwin::{DarwinBsdInfo, darwin_bsd_info};
#[cfg(target_os = "linux")]
pub(super) use linux::linux_probe_process_group_liveness_with;
#[cfg(all(test, target_os = "linux"))]
pub(super) use linux::linux_process_group_liveness_with;
#[cfg(target_os = "linux")]
pub use linux::{
    LinuxProcessStat, linux_process_stat, linux_process_state, parse_linux_process_stat,
};
pub use probe::{
    probe_process_group_liveness, probe_process_liveness, probe_process_stopped, process_is_alive,
};
#[cfg(unix)]
pub(super) use state::SignalPresence;
pub use state::{KernelLiveness, PidNamespaceScope, ProbeOutcome, ProcessLiveness};
#[cfg(all(test, target_os = "macos"))]
pub(super) use token::darwin_lstart_utc;
pub(crate) use token::self_start_identity_probe_blocker;
#[cfg(unix)]
pub use token::token_is_from_another_boot;
#[cfg(all(test, target_os = "linux"))]
pub(super) use token::with_identity_proc_root;
pub use token::{
    STABLE_TOKEN_PREFIX, STABLE_TOKEN_PREFIX_V1, STABLE_TOKEN_PREFIX_V3, current_pid_namespace,
    is_stable_token, pid_namespace_scope, probe_process_start_identity,
    probe_process_start_identity_for_token, process_start_identity_token, stable_tokens_match,
    token_pid_namespace, token_start_identity,
};
