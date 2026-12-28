use orbit_common::OrbitError;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use crate::providers::antigravity::AntigravityFactory;
use crate::providers::claude::ClaudeFactory;
use crate::providers::codex::CodexFactory;
use crate::providers::copilot::CopilotFactory;
use crate::providers::gemini::GeminiFactory;
use crate::providers::grok::GrokFactory;
use crate::providers::muse::MuseFactory;
use crate::providers::ollama::OllamaFactory;
use crate::runtime::{AgentRuntime, AgentRuntimeFactory};
use crate::types::AgentConfig;

pub(crate) struct ProviderRegistry {
    factories: HashMap<&'static str, Arc<dyn AgentRuntimeFactory>>,
}

impl ProviderRegistry {
    pub(crate) fn new() -> Self {
        Self {
            factories: HashMap::new(),
        }
    }

    pub(crate) fn register(
        &mut self,
        factory: Arc<dyn AgentRuntimeFactory>,
    ) -> Option<Arc<dyn AgentRuntimeFactory>> {
        self.factories.insert(factory.key(), factory)
    }

    pub(crate) fn get(&self, key: &str) -> Option<&Arc<dyn AgentRuntimeFactory>> {
        self.factories.get(key)
    }

    pub(crate) fn factory_for_cli(
        &self,
        agent_cli: &str,
    ) -> Result<&Arc<dyn AgentRuntimeFactory>, OrbitError> {
        let key = Self::normalize_cli_key(agent_cli);
        self.factories
            .get(key.as_str())
            .ok_or(OrbitError::UnsupportedAgentProvider(key))
    }

    pub(crate) fn factory_for_provider(
        &self,
        provider: &str,
    ) -> Result<&Arc<dyn AgentRuntimeFactory>, OrbitError> {
        let key = Self::normalize_cli_key(provider);
        self.factories
            .get(key.as_str())
            .ok_or_else(|| OrbitError::UnsupportedAgentProvider(provider.to_string()))
    }

    fn normalize_cli_key(agent_cli: &str) -> String {
        let key = Path::new(agent_cli)
            .file_name()
            .and_then(|value| value.to_str())
            .map(|value| value.to_ascii_lowercase())
            .unwrap_or_else(|| agent_cli.to_ascii_lowercase());
        match key.as_str() {
            "antigravity" => "agy".to_string(),
            _ => key,
        }
    }
}

impl Default for ProviderRegistry {
    fn default() -> Self {
        let mut registry = Self::new();
        let _ = registry.register(Arc::new(CodexFactory));
        let _ = registry.register(Arc::new(ClaudeFactory));
        let _ = registry.register(Arc::new(GeminiFactory));
        let _ = registry.register(Arc::new(AntigravityFactory));
        let _ = registry.register(Arc::new(GrokFactory));
        let _ = registry.register(Arc::new(CopilotFactory));
        let _ = registry.register(Arc::new(OllamaFactory));
        let _ = registry.register(Arc::new(MuseFactory));
        registry
    }
}

pub(crate) fn resolve_runtime(
    registry: &ProviderRegistry,
    cfg: &AgentConfig,
) -> Result<Box<dyn AgentRuntime>, OrbitError> {
    registry
        .get(cfg.provider_key)
        .ok_or_else(|| OrbitError::UnsupportedAgentProvider(cfg.provider_key.to_string()))?
        .build(cfg)
}
