//! Read agy's own quota command on the host, including its keychain login.

use orbit_exec::{
    EnvironmentMode, ExecRequest, NoSandbox, StdinMode, run_process_streaming_stdout,
};
use std::io::Read;
use std::path::PathBuf;

const MAX_BYTES: u64 = 64 * 1024;

/// The actual provider launcher and environment, resolved before dispatch.
pub(super) struct AntigravityUsageRequest {
    pub(super) program: String,
    pub(super) args: Vec<String>,
    pub(super) environment: Vec<(String, String)>,
    pub(super) cwd: Option<PathBuf>,
}

impl AntigravityUsageRequest {
    /// A fixed built-in command, never a model prompt. agy handles its existing
    /// login itself; Orbit neither extracts credentials nor adds new secrets.
    pub(super) fn read(&self, process_env: &orbit_common::EnvSnapshot) -> Option<Vec<u8>> {
        let request = ExecRequest {
            program: self.program.clone(),
            args: quota_command_args(&self.args),
            current_dir: self.cwd.as_ref().map(|cwd| cwd.display().to_string()),
            timeout_ms: Some(5_000),
            stdin_mode: StdinMode::Null,
            environment_mode: EnvironmentMode::ClearAndSet(self.environment.clone()),
            debug: false,
        };
        let (result, body) =
            run_process_streaming_stdout(process_env, &request, &NoSandbox, |stdout| {
                let mut body = Vec::new();
                stdout
                    .take(MAX_BYTES + 1)
                    .read_to_end(&mut body)
                    .map_err(|_| {
                        orbit_common::OrbitError::Execution("read Antigravity usage".to_string())
                    })?;
                Ok(body)
            })
            .ok()?;
        (result.success && body.len() as u64 <= MAX_BYTES).then_some(body)
    }
}

/// Preserve the launcher arguments required to reach the configured provider
/// (such as an interpreter script argument or wrapper prefix) while replacing
/// turn flags. Print mode can start interactive authentication when silent
/// login fails. Never fall back to it on older or signed-out installations.
fn quota_command_args(launcher_args: &[String]) -> Vec<String> {
    let mut args = Vec::with_capacity(launcher_args.len() + 2);
    let mut idx = 0;
    while idx < launcher_args.len() {
        let arg = &launcher_args[idx];
        if arg == "--input-format" || arg == "--output-format" || arg == "--print-timeout" {
            idx += 1;
            if idx < launcher_args.len() && !launcher_args[idx].starts_with('-') {
                idx += 1;
            }
            continue;
        }
        if arg.starts_with("--input-format=")
            || arg.starts_with("--output-format=")
            || arg.starts_with("--print-timeout=")
        {
            idx += 1;
            continue;
        }
        if arg == "--dangerously-skip-permissions" {
            idx += 1;
            continue;
        }
        if matches!(arg.as_str(), "--print" | "--prompt" | "-p") {
            idx += 1;
            if idx < launcher_args.len() && !launcher_args[idx].starts_with('-') {
                idx += 1;
            }
            continue;
        }
        if arg.starts_with("--print=") || arg.starts_with("--prompt=") || arg.starts_with("-p=") {
            idx += 1;
            continue;
        }
        args.push(arg.clone());
        idx += 1;
    }
    args.extend(["usage".to_string(), "--json".to_string()]);
    args
}
