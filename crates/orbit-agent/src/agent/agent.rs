use orbit_common::OrbitError;
use orbit_types::identity::ReasoningEffort;
use std::collections::HashMap;

use crate::providers::registry::{ProviderRegistry, resolve_runtime};
use crate::runtime::AgentRuntime;
use crate::types::{AgentConfig, AgentInvocationSpec, AgentRequest};

impl AgentConfig {
    /// Construct an `AgentConfig` from a CLI binary name, detecting the
    /// provider automatically.  Codex defaults to `workspace-write` sandbox
    /// and no approval-policy override; use `AgentConfig::from_cli_config`
    /// directly when non-default provider settings are required.
    pub fn cli(command: impl Into<String>) -> Result<Self, OrbitError> {
        Self::from_cli_config(command, None, &HashMap::new())
    }

    pub fn from_cli_config(
        command: impl Into<String>,
        model: Option<&str>,
        config: &HashMap<String, String>,
    ) -> Result<Self, OrbitError> {
        let command = command.into();
        let registry = ProviderRegistry::default();
        let factory = registry.factory_for_cli(&command)?;
        Ok(Self {
            command,
            model: model.map(ToString::to_string),
            reasoning_effort: None,
            provider_key: factory.key(),
            provider_options: factory.options_from_config(config)?,
        })
    }

    pub fn from_provider_and_cli_config(
        provider: &str,
        command: impl Into<String>,
        model: Option<&str>,
        config: &HashMap<String, String>,
    ) -> Result<Self, OrbitError> {
        let command = command.into();
        let registry = ProviderRegistry::default();
        let factory = registry
            .factory_for_provider(provider)
            .or_else(|_| registry.factory_for_cli(&command))?;
        Ok(Self {
            command,
            model: model.map(ToString::to_string),
            reasoning_effort: None,
            provider_key: factory.key(),
            provider_options: factory.options_from_config(config)?,
        })
    }

    pub fn with_model(mut self, model: Option<&str>) -> Self {
        self.model = model.map(ToString::to_string);
        self
    }

    /// Attach effort resolved from a crew after verifying the provider-model
    /// CLI contract that will receive it.
    pub fn with_reasoning_effort(
        mut self,
        reasoning_effort: Option<ReasoningEffort>,
    ) -> Result<Self, OrbitError> {
        if let Some(effort) = reasoning_effort {
            effort.validate_for_provider_model(
                self.provider_options.canonical_provider_name(),
                self.model.as_deref(),
            )?;
        }
        self.reasoning_effort = reasoning_effort;
        Ok(self)
    }
}

pub struct Agent {
    runtime: Box<dyn AgentRuntime>,
}

impl Agent {
    pub fn new(cfg: &AgentConfig) -> Result<Self, OrbitError> {
        let registry = ProviderRegistry::default();
        Ok(Self {
            runtime: resolve_runtime(&registry, cfg)?,
        })
    }

    pub fn invoke(&self, req: AgentRequest) -> Result<AgentInvocationSpec, OrbitError> {
        self.runtime.invoke(req)
    }

    pub fn model_name(&self) -> Option<&str> {
        self.runtime.model_name()
    }

    pub fn supports_continuity(&self) -> bool {
        self.runtime.supports_continuity()
    }

    pub fn conversation_ref(&self, stdout: &[u8]) -> Option<String> {
        self.runtime.conversation_ref(stdout)
    }

    pub fn resume_failed(&self, exit_code: Option<i32>, stdout: &[u8], stderr: &[u8]) -> bool {
        self.runtime.resume_failed(exit_code, stdout, stderr)
    }
}
