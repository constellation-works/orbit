use orbit_common::OrbitError;
use std::collections::HashMap;

use crate::runtime::AgentRuntime;
use crate::types::{AgentConfig, ProviderOptions};

pub trait AgentRuntimeFactory: Send + Sync {
    fn key(&self) -> &'static str;
    fn required_env_vars(&self) -> &'static [&'static str];
    fn options_from_config(
        &self,
        config: &HashMap<String, String>,
    ) -> Result<ProviderOptions, OrbitError>;
    fn build(&self, cfg: &AgentConfig) -> Result<Box<dyn AgentRuntime>, OrbitError>;
}
