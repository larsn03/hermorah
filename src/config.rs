use crate::hooks::HooksConfig;
use crate::memory::MemoryConfig;
use crate::sandbox::SandboxConfig;
use crate::state;
use serde::{Deserialize, Serialize};
use serde_yaml::{Mapping, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("could not read configuration {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid YAML in {path}: {source}")]
    Yaml {
        path: PathBuf,
        #[source]
        source: serde_yaml::Error,
    },
    #[error("invalid configuration: {0}")]
    Invalid(String),
    #[error("missing environment variable {0}; set it or choose another provider")]
    MissingApiKey(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub providers: BTreeMap<String, ProviderConfig>,
    #[serde(default)]
    pub search: SearchConfig,
    #[serde(default)]
    pub permissions: PermissionConfig,
    #[serde(default)]
    pub agent: AgentConfig,
    #[serde(default)]
    pub ui: UiConfig,
    #[serde(default)]
    pub mcp: McpConfig,
    #[serde(default)]
    pub memory: MemoryConfig,
    #[serde(default)]
    pub hooks: HooksConfig,
    #[serde(default)]
    pub sandbox: SandboxConfig,
    #[serde(default)]
    pub auth: AuthConfig,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthConfig {
    #[serde(default)]
    pub profiles: BTreeMap<String, AccountProfile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountProfile {
    pub provider: String,
    #[serde(default)]
    pub api_key: String,
    #[serde(default)]
    pub api_key_env: String,
    #[serde(default)]
    pub model: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpConfig {
    #[serde(default)]
    pub servers: BTreeMap<String, McpServerConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpServerConfig {
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub cwd: Option<PathBuf>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default = "default_mcp_timeout")]
    pub timeout_seconds: u64,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub description: String,
    #[serde(default, rename = "type")]
    pub kind: Option<String>,
}

impl Default for McpServerConfig {
    fn default() -> Self {
        Self {
            command: None,
            args: Vec::new(),
            env: BTreeMap::new(),
            cwd: None,
            url: None,
            headers: BTreeMap::new(),
            timeout_seconds: default_mcp_timeout(),
            enabled: true,
            description: String::new(),
            kind: None,
        }
    }
}

fn default_mcp_timeout() -> u64 {
    30
}

fn default_true() -> bool {
    true
}

fn default_version() -> u32 {
    1
}

impl Config {
    fn base() -> Self {
        Self {
            version: 1,
            model: String::new(),
            providers: BTreeMap::new(),
            search: SearchConfig::default(),
            permissions: PermissionConfig::default(),
            agent: AgentConfig::default(),
            ui: UiConfig::default(),
            mcp: McpConfig::default(),
            memory: MemoryConfig::default(),
            hooks: HooksConfig::default(),
            sandbox: SandboxConfig::default(),
            auth: AuthConfig::default(),
        }
    }

    /// A small offline provider makes a fresh installation usable without an
    /// API key. It is intentionally named `echo`, not presented as a hosted AI.
    pub fn fresh() -> Self {
        let mut config = Self::base();
        config.model = "echo/demo".into();
        config.providers.insert(
            "echo".into(),
            ProviderConfig {
                kind: ProviderKind::Echo,
                base_url: String::new(),
                api_key: String::new(),
                api_key_env: String::new(),
                models: vec![ModelConfig {
                    id: "demo".into(),
                    context: 128_000,
                    max_output: 8_192,
                }],
            },
        );
        config
    }

    pub fn load(config_path: Option<&Path>, workspace: Option<&Path>) -> Result<Self, ConfigError> {
        let user_path = config_path
            .map(Path::to_path_buf)
            .unwrap_or_else(|| state::state_dir().join("config.yaml"));
        let user = read_yaml(&user_path)?;
        let project = match workspace {
            Some(path) => read_yaml(&path.join(".hermorah/config.yaml"))?,
            None => None,
        };
        let has_file = user.is_some() || project.is_some();
        let base = if has_file {
            Self::base()
        } else {
            Self::default()
        };
        let mut value =
            serde_yaml::to_value(base).map_err(|error| ConfigError::Invalid(error.to_string()))?;
        if let Some(overlay) = user {
            value = merge_yaml(value, overlay);
        }
        if let Some(overlay) = project {
            value = merge_yaml(value, overlay);
        }
        let mut config: Self = serde_yaml::from_value(value)
            .map_err(|error| ConfigError::Invalid(error.to_string()))?;
        config.apply_environment()?;
        config.validate()?;
        Ok(config)
    }

    fn apply_environment(&mut self) -> Result<(), ConfigError> {
        if let Ok(model) = std::env::var("HERMORAH_MODEL") {
            self.model = model;
        }
        if let Ok(url) = std::env::var("HERMORAH_SEARCH_URL") {
            self.search.base_url = url;
        }
        if let Ok(permission) = std::env::var("HERMORAH_DEFAULT_PERMISSION") {
            self.permissions.default = match permission.as_str() {
                "allow" => PermissionDecision::Allow,
                "ask" => PermissionDecision::Ask,
                "deny" => PermissionDecision::Deny,
                _ => {
                    return Err(ConfigError::Invalid(
                        "HERMORAH_DEFAULT_PERMISSION must be allow, ask, or deny".into(),
                    ))
                }
            };
        }
        if let Ok(theme) = std::env::var("HERMORAH_THEME") {
            self.ui.theme = match theme.as_str() {
                "dark" => UiTheme::Dark,
                "light" => UiTheme::Light,
                _ => {
                    return Err(ConfigError::Invalid(
                        "HERMORAH_THEME must be dark or light".into(),
                    ))
                }
            };
        }
        Ok(())
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.version != 1 {
            return Err(ConfigError::Invalid(format!(
                "unsupported config version {}; expected 1",
                self.version
            )));
        }
        if self.model.is_empty() {
            return Err(ConfigError::Invalid("model must be set".into()));
        }
        self.provider_for_model(&self.model)?;
        for (name, provider) in &self.providers {
            if provider.models.is_empty() {
                return Err(ConfigError::Invalid(format!(
                    "provider {name} has no models"
                )));
            }
            if provider.kind != ProviderKind::Echo {
                let url = reqwest::Url::parse(&provider.base_url).map_err(|error| {
                    ConfigError::Invalid(format!("provider {name} has invalid base_url: {error}"))
                })?;
                if !matches!(url.scheme(), "http" | "https") {
                    return Err(ConfigError::Invalid(format!(
                        "provider {name} base_url must use http or https"
                    )));
                }
                if provider.api_key().is_none() {
                    let key_env = provider.credential_env();
                    return Err(ConfigError::MissingApiKey(key_env));
                }
            }
            for model in &provider.models {
                if model.id.is_empty() || model.context == 0 || model.max_output == 0 {
                    return Err(ConfigError::Invalid(format!(
                        "provider {name} contains an invalid model"
                    )));
                }
            }
        }
        let search_url = reqwest::Url::parse(&self.search.base_url).map_err(|error| {
            ConfigError::Invalid(format!("search.base_url is invalid: {error}"))
        })?;
        if !matches!(search_url.scheme(), "http" | "https") {
            return Err(ConfigError::Invalid(
                "search.base_url must use http or https".into(),
            ));
        }
        if self.search.timeout_seconds == 0 || self.search.max_results == 0 {
            return Err(ConfigError::Invalid(
                "search timeout and max_results must be positive".into(),
            ));
        }
        if self.search.safesearch > 2 {
            return Err(ConfigError::Invalid(
                "search.safesearch must be 0, 1, or 2".into(),
            ));
        }
        if self.agent.max_turns == 0 || self.agent.output_char_limit == 0 {
            return Err(ConfigError::Invalid("agent limits must be positive".into()));
        }
        for (name, server) in &self.mcp.servers {
            if name.is_empty()
                || !name.chars().all(|character| {
                    character.is_ascii_alphanumeric() || matches!(character, '_' | '-')
                })
            {
                return Err(ConfigError::Invalid(format!(
                    "MCP server name {name:?} contains unsupported characters"
                )));
            }
            if server.command.is_some() == server.url.is_some() {
                return Err(ConfigError::Invalid(format!(
                    "MCP server {name} must define exactly one of command or url"
                )));
            }
            if server.timeout_seconds == 0 {
                return Err(ConfigError::Invalid(format!(
                    "MCP server {name} timeout must be positive"
                )));
            }
            if let Some(command) = &server.command {
                if command.trim().is_empty() {
                    return Err(ConfigError::Invalid(format!(
                        "MCP server {name} command cannot be empty"
                    )));
                }
            }
            if let Some(url) = &server.url {
                let parsed = reqwest::Url::parse(url).map_err(|error| {
                    ConfigError::Invalid(format!("MCP server {name} has invalid url: {error}"))
                })?;
                if !matches!(parsed.scheme(), "http" | "https") {
                    return Err(ConfigError::Invalid(format!(
                        "MCP server {name} url must use http or https"
                    )));
                }
            }
            if let Some(kind) = &server.kind {
                if !matches!(kind.as_str(), "stdio" | "http" | "streamable-http") {
                    return Err(ConfigError::Invalid(format!(
                        "MCP server {name} has unsupported type {kind}"
                    )));
                }
                let matches_transport = match kind.as_str() {
                    "stdio" => server.command.is_some(),
                    "http" | "streamable-http" => server.url.is_some(),
                    _ => false,
                };
                if !matches_transport {
                    return Err(ConfigError::Invalid(format!(
                        "MCP server {name} type {kind} does not match its command/url"
                    )));
                }
            }
        }
        self.sandbox.validate().map_err(|error| {
            ConfigError::Invalid(format!("sandbox configuration is invalid: {error}"))
        })?;
        for rule in self
            .permissions
            .allow
            .iter()
            .chain(&self.permissions.ask)
            .chain(&self.permissions.deny)
        {
            if rule.trim().is_empty() {
                return Err(ConfigError::Invalid(
                    "permission rules cannot be empty".into(),
                ));
            }
        }
        Ok(())
    }

    pub fn provider_for_model(
        &self,
        model: &str,
    ) -> Result<(&ProviderConfig, &ModelConfig), ConfigError> {
        let (provider_name, model_id) = match model.split_once('/') {
            Some(parts) => parts,
            None => {
                let matches: Vec<_> = self
                    .providers
                    .iter()
                    .filter(|(_, provider)| provider.models.iter().any(|m| m.id == model))
                    .collect();
                if matches.len() == 1 {
                    let (_name, provider) = matches[0];
                    let model_config = provider
                        .models
                        .iter()
                        .find(|m| m.id == model)
                        .expect("matching model");
                    return Ok((provider, model_config));
                }
                return Err(ConfigError::Invalid(format!(
                    "model must be written as provider/model; available: {}",
                    self.available_models().join(", ")
                )));
            }
        };
        let provider = self.providers.get(provider_name).ok_or_else(|| {
            ConfigError::Invalid(format!(
                "unknown provider {provider_name}; available: {}",
                self.providers
                    .keys()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
        })?;
        let model_config = provider
            .models
            .iter()
            .find(|candidate| candidate.id == model_id)
            .ok_or_else(|| {
                ConfigError::Invalid(format!(
                    "unknown model {model}; available: {}",
                    self.available_models().join(", ")
                ))
            })?;
        Ok((provider, model_config))
    }

    pub fn available_models(&self) -> Vec<String> {
        self.providers
            .iter()
            .flat_map(|(name, provider)| {
                provider
                    .models
                    .iter()
                    .map(move |model| format!("{name}/{}", model.id))
            })
            .collect()
    }

    pub fn save_user(&self) -> Result<PathBuf, ConfigError> {
        self.validate()?;
        let path = state::state_dir().join("config.yaml");
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|source| ConfigError::Read {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        let yaml =
            serde_yaml::to_string(self).map_err(|error| ConfigError::Invalid(error.to_string()))?;
        let mut temporary =
            tempfile::NamedTempFile::new_in(path.parent().unwrap_or_else(|| Path::new(".")))
                .map_err(|source| ConfigError::Read {
                    path: path.clone(),
                    source,
                })?;
        use std::io::Write;
        temporary
            .write_all(yaml.as_bytes())
            .map_err(|source| ConfigError::Read {
                path: path.clone(),
                source,
            })?;
        temporary.flush().map_err(|source| ConfigError::Read {
            path: path.clone(),
            source,
        })?;
        temporary
            .persist(&path)
            .map_err(|error| ConfigError::Read {
                path: path.clone(),
                source: error.error,
            })?;
        Ok(path)
    }
}

impl Default for Config {
    fn default() -> Self {
        Self::fresh()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderConfig {
    #[serde(rename = "type")]
    pub kind: ProviderKind,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub api_key: String,
    #[serde(default)]
    pub api_key_env: String,
    #[serde(default)]
    pub models: Vec<ModelConfig>,
}

impl ProviderConfig {
    pub fn api_key(&self) -> Option<String> {
        if !self.api_key.is_empty() {
            return Some(self.api_key.clone());
        }
        let key_env = self.credential_env();
        std::env::var(&key_env).ok()
    }

    pub fn credential_env(&self) -> String {
        if !self.api_key_env.is_empty() {
            return self.api_key_env.clone();
        }
        match self.kind {
            ProviderKind::OpenAI => "OPENAI_API_KEY".into(),
            ProviderKind::Anthropic => "ANTHROPIC_API_KEY".into(),
            ProviderKind::Echo => String::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProviderKind {
    #[serde(rename = "openai")]
    OpenAI,
    #[serde(rename = "anthropic")]
    Anthropic,
    #[serde(rename = "echo")]
    Echo,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelConfig {
    pub id: String,
    #[serde(default = "default_context")]
    pub context: usize,
    #[serde(default = "default_max_output")]
    pub max_output: usize,
}

fn default_context() -> usize {
    128_000
}
fn default_max_output() -> usize {
    8_192
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchConfig {
    #[serde(default = "default_search_provider")]
    pub provider: String,
    #[serde(default = "default_search_url")]
    pub base_url: String,
    #[serde(default = "default_search_timeout")]
    pub timeout_seconds: u64,
    #[serde(default = "default_search_results")]
    pub max_results: usize,
    #[serde(default = "default_safesearch")]
    pub safesearch: u8,
    #[serde(default)]
    pub categories: Option<String>,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub pageno: Option<u32>,
    #[serde(default)]
    pub time_range: Option<String>,
}

fn default_search_provider() -> String {
    "searxng".into()
}
fn default_search_url() -> String {
    "http://localhost:8080".into()
}
fn default_search_timeout() -> u64 {
    10
}
fn default_search_results() -> usize {
    8
}
fn default_safesearch() -> u8 {
    1
}

impl Default for SearchConfig {
    fn default() -> Self {
        Self {
            provider: default_search_provider(),
            base_url: default_search_url(),
            timeout_seconds: default_search_timeout(),
            max_results: default_search_results(),
            safesearch: default_safesearch(),
            categories: None,
            language: None,
            pageno: None,
            time_range: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PermissionConfig {
    #[serde(default)]
    pub mode: PermissionMode,
    #[serde(default)]
    pub default: PermissionDecision,
    #[serde(default)]
    pub allow: Vec<String>,
    #[serde(default)]
    pub ask: Vec<String>,
    #[serde(default)]
    pub deny: Vec<String>,
}

impl Default for PermissionConfig {
    fn default() -> Self {
        Self {
            mode: PermissionMode::Manual,
            default: PermissionDecision::Allow,
            allow: Vec::new(),
            ask: Vec::new(),
            deny: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionMode {
    #[default]
    Manual,
    AcceptEdits,
    Plan,
    Auto,
    DontAsk,
    Bypass,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PermissionDecision {
    #[default]
    Allow,
    Ask,
    Deny,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentConfig {
    #[serde(default = "default_max_turns")]
    pub max_turns: usize,
    #[serde(default = "default_output_limit")]
    pub output_char_limit: usize,
}

fn default_max_turns() -> usize {
    50
}
fn default_output_limit() -> usize {
    30_000
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            max_turns: default_max_turns(),
            output_char_limit: default_output_limit(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiConfig {
    #[serde(default)]
    pub theme: UiTheme,
    /// Optional action-to-key bindings. Actions include quit, paste, undo,
    /// history_previous, history_next, search, editor, toggle_tools, and
    /// toggle_thinking. Key names use forms such as `ctrl+x` and `f2`.
    #[serde(default)]
    pub keybindings: BTreeMap<String, String>,
    /// Render message bodies as plain text instead of styled Markdown.
    #[serde(default)]
    pub plain_text: bool,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            theme: UiTheme::Dark,
            keybindings: BTreeMap::new(),
            plain_text: false,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UiTheme {
    #[default]
    Dark,
    Light,
}

fn read_yaml(path: &Path) -> Result<Option<Value>, ConfigError> {
    if !path.exists() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
        path: path.to_path_buf(),
        source,
    })?;
    let value: Value = serde_yaml::from_str(&text).map_err(|source| ConfigError::Yaml {
        path: path.to_path_buf(),
        source,
    })?;
    if value.is_null() {
        return Ok(Some(Value::Mapping(Mapping::new())));
    }
    Ok(Some(value))
}

fn merge_yaml(base: Value, overlay: Value) -> Value {
    match (base, overlay) {
        (Value::Mapping(mut base), Value::Mapping(overlay)) => {
            for (key, overlay_value) in overlay {
                let value = match base.remove(&key) {
                    Some(base_value) => merge_yaml(base_value, overlay_value),
                    None => overlay_value,
                };
                base.insert(key, value);
            }
            Value::Mapping(base)
        }
        (_, overlay) => overlay,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_and_account_settings_round_trip() {
        let mut config = Config::fresh();
        config.ui.plain_text = true;
        config.ui.keybindings.insert("undo".into(), "ctrl+u".into());
        config.auth.profiles.insert(
            "work".into(),
            AccountProfile {
                provider: "echo".into(),
                api_key: String::new(),
                api_key_env: "EXAMPLE_API_KEY".into(),
                model: "echo/demo".into(),
            },
        );
        let yaml = serde_yaml::to_string(&config).unwrap();
        let restored: Config = serde_yaml::from_str(&yaml).unwrap();
        assert!(restored.ui.plain_text);
        assert_eq!(
            restored.ui.keybindings.get("undo").map(String::as_str),
            Some("ctrl+u")
        );
        assert_eq!(
            restored.auth.profiles.get("work").unwrap().model,
            "echo/demo"
        );
    }

    #[test]
    fn default_config_is_valid_offline() {
        let config = Config::default();
        config.validate().unwrap();
        assert_eq!(config.model, "echo/demo");
    }

    #[test]
    fn direct_api_key_is_supported_without_environment() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.yaml");
        std::fs::write(
            &path,
            "version: 1\nmodel: test/model\nproviders:\n  test:\n    type: openai\n    base_url: http://localhost:8080/v1\n    api_key: direct-key\n    models:\n      - id: model\n",
        )
        .unwrap();
        let config = Config::load(Some(&path), None).unwrap();
        assert_eq!(
            config.providers["test"].api_key(),
            Some("direct-key".to_string())
        );
    }

    #[test]
    fn unknown_fields_are_rejected() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.yaml");
        std::fs::write(&path, "version: 1\nmodel: echo/demo\nunknown: true\n").unwrap();
        // The default echo provider is not merged when a config file exists;
        // include it in the test file to isolate unknown-field validation.
        std::fs::write(
            &path,
            "version: 1\nmodel: echo/demo\nproviders:\n  echo:\n    type: echo\n    models:\n      - id: demo\nunknown: true\n",
        )
        .unwrap();
        assert!(Config::load(Some(&path), None).is_err());
    }

    #[test]
    fn project_config_overrides_user_config() {
        let temp = tempfile::tempdir().unwrap();
        let user = temp.path().join("user.yaml");
        let project = temp.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let provider = "providers:\n  echo:\n    type: echo\n    models:\n      - id: demo\n";
        std::fs::write(&user, format!("model: echo/demo\n{provider}")).unwrap();
        std::fs::create_dir(project.join(".hermorah")).unwrap();
        std::fs::write(
            project.join(".hermorah/config.yaml"),
            "ui:\n  theme: light\n",
        )
        .unwrap();
        let config = Config::load(Some(&user), Some(&project)).unwrap();
        assert_eq!(config.ui.theme, UiTheme::Light);
    }

    #[test]
    fn mcp_configuration_is_validated() {
        let unknown = serde_yaml::from_str::<Config>("mcp:\n  typo: {}\n");
        assert!(unknown.is_err());
        let mismatched = serde_yaml::from_str::<Config>(
            "mcp:\n  servers:\n    demo:\n      command: sh\n      url: http://localhost:8080/mcp\n      type: stdio\n",
        )
        .unwrap();
        assert!(mismatched.validate().is_err());
    }
}
