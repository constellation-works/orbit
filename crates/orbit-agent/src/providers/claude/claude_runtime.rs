use orbit_common::OrbitError;
use orbit_common::env_vars;
use std::collections::HashMap;

use crate::providers::claude::claude_cli::{CLAUDE_CLI_FIXED_ENV, ClaudeCliTransport};
use crate::runtime::{AgentRuntime, AgentRuntimeFactory};
use crate::types::{AgentConfig, AgentInvocationSpec, AgentRequest, ProviderOptions};

const RUNTIME_KEY: &str = "claude";

/// `CLAUDE_CONFIG_DIR` is non-secret state-root context: the sandbox grants
/// exactly the directory it names, so dropping it would make the CLI resolve
/// `$HOME/.claude` while the profile granted the override.
const REQUIRED_ENV_VARS: &[&str] = &[env_vars::HOME, env_vars::PATH, env_vars::CLAUDE_CONFIG_DIR];

pub(crate) struct ClaudeRuntime {
    command: String,
    cli: ClaudeCliTransport,
    required_env_vars: &'static [&'static str],
}

pub(crate) struct ClaudeFactory;

impl ClaudeRuntime {
    pub(crate) fn new(
        command: String,
        model: Option<String>,
        reasoning_effort: Option<orbit_types::identity::ReasoningEffort>,
        required_env_vars: &'static [&'static str],
    ) -> Self {
        Self {
            command,
            cli: ClaudeCliTransport::new(model, reasoning_effort),
            required_env_vars,
        }
    }
}

impl AgentRuntimeFactory for ClaudeFactory {
    fn key(&self) -> &'static str {
        RUNTIME_KEY
    }

    fn required_env_vars(&self) -> &'static [&'static str] {
        REQUIRED_ENV_VARS
    }

    fn options_from_config(
        &self,
        _config: &HashMap<String, String>,
    ) -> Result<ProviderOptions, OrbitError> {
        Ok(ProviderOptions::Claude)
    }

    fn build(&self, cfg: &AgentConfig) -> Result<Box<dyn AgentRuntime>, OrbitError> {
        match &cfg.provider_options {
            ProviderOptions::Claude => Ok(Box::new(ClaudeRuntime::new(
                cfg.command.clone(),
                cfg.model.clone(),
                cfg.reasoning_effort,
                self.required_env_vars(),
            ))),
            _ => Err(OrbitError::InvalidInput(format!(
                "provider options '{}' cannot build claude runtime",
                cfg.provider_key
            ))),
        }
    }
}

impl AgentRuntime for ClaudeRuntime {
    fn invoke(&self, req: AgentRequest) -> Result<AgentInvocationSpec, OrbitError> {
        let mut spec = crate::providers::build_invocation_spec(
            self.required_env_vars,
            self.command.clone(),
            self.cli.args(req.conversation_ref.as_deref()),
            self.cli.stdin(&req.envelope_json),
        );
        spec.fixed_env = CLAUDE_CLI_FIXED_ENV;
        Ok(spec)
    }

    fn model_name(&self) -> Option<&str> {
        self.cli.model_name()
    }

    fn supports_continuity(&self) -> bool {
        true
    }

    fn conversation_ref(&self, stdout: &[u8]) -> Option<String> {
        crate::providers::usage_window::stream_session_id(stdout)
    }

    fn resume_failed(&self, exit_code: Option<i32>, stdout: &[u8], _stderr: &[u8]) -> bool {
        if exit_code != Some(0) {
            return true;
        }
        crate::providers::usage_window::top_level_frames(stdout).any(|(_, frame)| {
            frame.get("type").and_then(serde_json::Value::as_str) == Some("result")
                && frame.get("is_error").and_then(serde_json::Value::as_bool) == Some(true)
                && frame
                    .get("structured_output")
                    .is_none_or(serde_json::Value::is_null)
        })
    }
}
