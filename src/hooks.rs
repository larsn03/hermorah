use crate::types::ToolCall;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;
use std::time::Duration;
use thiserror::Error;
use tokio::process::Command;

#[derive(Debug, Error)]
pub enum HookError {
    #[error("hook I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid hook configuration: {0}")]
    Yaml(#[from] serde_yaml::Error),
    #[error("hook request failed: {0}")]
    Http(#[from] reqwest::Error),
    #[error("hook HTTP status: {0}")]
    Status(String),
    #[error("hook timed out: {0}")]
    Timeout(String),
    #[error("hook {0} must define command or url")]
    MissingTransport(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HookConfig {
    pub event: String,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default = "default_timeout")]
    pub timeout_seconds: u64,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// Hooks are trusted only when explicitly enabled in a user/project hook
    /// file. Set `trusted: false` to skip an entry without editing the file.
    #[serde(default = "default_trusted")]
    pub trusted: bool,
}

fn default_timeout() -> u64 {
    10
}
fn default_enabled() -> bool {
    true
}
fn default_trusted() -> bool {
    true
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HooksConfig {
    #[serde(default)]
    pub hooks: Vec<HookConfig>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookDecision {
    Allow,
    Deny,
    Transform,
}

#[derive(Debug, Clone)]
pub struct HookOutcome {
    pub decision: HookDecision,
    pub arguments: Option<Value>,
    pub message: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct HookRegistry {
    hooks: Vec<HookConfig>,
}

impl HookRegistry {
    pub fn discover(workspace: Option<&Path>) -> Self {
        let mut hooks = Vec::new();
        let mut paths = vec![crate::state::state_dir().join("hooks.yaml")];
        if let Some(workspace) = workspace {
            paths.push(workspace.join(".hermorah/hooks.yaml"));
        }
        for path in paths {
            if let Ok(text) = std::fs::read_to_string(path) {
                if let Ok(config) = serde_yaml::from_str::<HooksConfig>(&text) {
                    hooks.extend(config.hooks);
                }
            }
        }
        Self { hooks }
    }

    pub fn summary(&self) -> String {
        if self.hooks.is_empty() {
            return "No hooks configured.".into();
        }
        self.hooks
            .iter()
            .map(|hook| {
                format!(
                    "{} → {}",
                    hook.event,
                    hook.command
                        .as_deref()
                        .or(hook.url.as_deref())
                        .unwrap_or("missing")
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub async fn run(
        &self,
        event: &str,
        call: &ToolCall,
    ) -> Result<Option<HookOutcome>, HookError> {
        self.run_event(event, &serde_json::json!({"tool": call}))
            .await
    }

    pub async fn run_event(
        &self,
        event: &str,
        payload: &Value,
    ) -> Result<Option<HookOutcome>, HookError> {
        let mut outcome = None;
        for hook in self
            .hooks
            .iter()
            .filter(|hook| hook.enabled && hook.trusted && hook.event == event)
        {
            let mut payload = payload.clone();
            if let Some(object) = payload.as_object_mut() {
                object.insert("event".into(), Value::String(event.into()));
            }
            let body = match (&hook.command, &hook.url) {
                (Some(command), None) => {
                    let mut process = if cfg!(windows) {
                        let mut command_process = Command::new("cmd");
                        command_process.arg("/C").arg(command);
                        command_process
                    } else {
                        let mut command_process = Command::new("sh");
                        command_process.arg("-c").arg(command);
                        command_process
                    };
                    process
                        .stdin(std::process::Stdio::piped())
                        .stdout(std::process::Stdio::piped());
                    let mut child = process.spawn()?;
                    if let Some(mut stdin) = child.stdin.take() {
                        use tokio::io::AsyncWriteExt;
                        stdin.write_all(payload.to_string().as_bytes()).await?;
                    }
                    let output = tokio::time::timeout(
                        Duration::from_secs(hook.timeout_seconds),
                        child.wait_with_output(),
                    )
                    .await
                    .map_err(|_| HookError::Timeout(command.clone()))??;
                    String::from_utf8_lossy(&output.stdout).trim().to_string()
                }
                (None, Some(url)) => {
                    let response = tokio::time::timeout(
                        Duration::from_secs(hook.timeout_seconds),
                        reqwest::Client::new().post(url).json(&payload).send(),
                    )
                    .await
                    .map_err(|_| HookError::Timeout(url.clone()))??;
                    if !response.status().is_success() {
                        return Err(HookError::Status(response.status().to_string()));
                    }
                    response.text().await?
                }
                (Some(_), Some(_)) | (None, None) => {
                    return Err(HookError::MissingTransport(hook.event.clone()));
                }
            };
            let value = if body.trim().is_empty() {
                Value::Null
            } else {
                serde_json::from_str(&body).unwrap_or(Value::String(body))
            };
            let decision = match value.get("decision").and_then(Value::as_str) {
                Some("deny") => HookDecision::Deny,
                Some("transform") => HookDecision::Transform,
                _ => HookDecision::Allow,
            };
            let arguments = value.get("arguments").cloned();
            let message = value
                .get("message")
                .and_then(Value::as_str)
                .map(str::to_string);
            if decision == HookDecision::Deny {
                return Ok(Some(HookOutcome {
                    decision,
                    arguments,
                    message,
                }));
            }
            outcome = Some(HookOutcome {
                decision,
                arguments,
                message,
            });
        }
        Ok(outcome)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn discovers_and_summarizes_hooks() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(temp.path().join(".hermorah")).unwrap();
        std::fs::write(
            temp.path().join(".hermorah/hooks.yaml"),
            "hooks:\n  - event: tool\n    command: 'printf \"{\"decision\":\"deny\"}\"'\n",
        )
        .unwrap();
        // The user-level file is intentionally not required for discovery.
        let registry = HookRegistry::discover(Some(temp.path()));
        assert!(registry.summary().contains("tool"));
    }

    #[tokio::test]
    async fn command_hook_can_deny_a_call() {
        let registry = HookRegistry {
            hooks: vec![HookConfig {
                event: "tool".into(),
                command: Some(
                    "printf '{\"decision\":\"deny\",\"message\":\"blocked by hook\"}'".into(),
                ),
                url: None,
                timeout_seconds: 2,
                enabled: true,
                trusted: true,
            }],
        };
        let call = ToolCall::new("1", "read", json!({"path":"x"}));
        let outcome = registry.run("tool", &call).await.unwrap().unwrap();
        assert_eq!(outcome.decision, HookDecision::Deny);
    }
}
