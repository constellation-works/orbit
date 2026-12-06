use orbit_types::identity::ReasoningEffort;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderOptions {
    Claude,
    Codex {
        sandbox: String,
        approval_policy: Option<String>,
        writable_dirs: Vec<String>,
        /// Codex's `allow_login_shell`; `None` keeps Codex's default (login
        /// shells allowed and used) [ORB-15204].
        allow_login_shell: Option<bool>,
    },
    Gemini,
    Antigravity,
    Grok,
    Copilot,
    Ollama,
    Muse,
}

impl ProviderOptions {
    /// The canonical provider identity used for cross-provider validation
    /// (e.g. [`ReasoningEffort::validate_for_provider_model`]), independent
    /// of `AgentConfig::provider_key` — the registry dispatch key, which is
    /// derived from the CLI executable name and can diverge from it (the
    /// Antigravity executable is `agy`, but its canonical identity is
    /// `antigravity`).
    pub(crate) fn canonical_provider_name(&self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex { .. } => "codex",
            Self::Gemini => "gemini",
            Self::Antigravity => "antigravity",
            Self::Grok => "grok",
            Self::Copilot => "copilot",
            Self::Ollama => "ollama",
            Self::Muse => "muse",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentConfig {
    pub command: String,
    pub model: Option<String>,
    pub reasoning_effort: Option<ReasoningEffort>,
    pub provider_key: &'static str,
    pub provider_options: ProviderOptions,
}
