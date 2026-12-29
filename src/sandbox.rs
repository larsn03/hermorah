use crate::permissions::resolve_path;
use crate::types::ToolCall;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use thiserror::Error;
use tokio::process::Command;

#[derive(Debug, Error)]
pub enum SandboxError {
    #[error("sandbox I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("sandbox denied {tool}: {reason}")]
    Denied { tool: String, reason: String },
    #[error("unsupported sandbox backend {0}")]
    Unsupported(String),
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub network: bool,
    #[serde(default)]
    pub backend: Option<String>,
    #[serde(default)]
    pub image: Option<String>,
    #[serde(default)]
    pub writable: Vec<PathBuf>,
    #[serde(default)]
    pub readonly: Vec<PathBuf>,
}

impl SandboxConfig {
    pub fn validate(&self) -> Result<(), SandboxError> {
        if let Some(backend) = &self.backend {
            if !matches!(
                backend.as_str(),
                "bwrap" | "docker" | "seatbelt" | "wsl2" | "none"
            ) {
                return Err(SandboxError::Unsupported(backend.clone()));
            }
        }
        Ok(())
    }
}

pub fn authorize_call(
    call: &ToolCall,
    workspace: Option<&Path>,
    config: &SandboxConfig,
) -> Result<(), SandboxError> {
    if !config.enabled {
        return Ok(());
    }
    if !config.network && matches!(call.name.as_str(), "web_search" | "web_fetch") {
        return Err(SandboxError::Denied {
            tool: call.name.clone(),
            reason: "network access is disabled".into(),
        });
    }
    if matches!(call.name.as_str(), "write" | "edit") {
        let raw = call
            .arguments
            .get("path")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        let Some(workspace) = workspace else {
            return Err(SandboxError::Denied {
                tool: call.name.clone(),
                reason: "workspace is required".into(),
            });
        };
        let path = resolve_path(workspace, raw).map_err(|error| SandboxError::Denied {
            tool: call.name.clone(),
            reason: error.to_string(),
        })?;
        let allowed = config.writable.iter().any(|root| path.starts_with(root))
            || path.starts_with(workspace);
        if !allowed {
            return Err(SandboxError::Denied {
                tool: call.name.clone(),
                reason: "path is not writable".into(),
            });
        }
    }
    if call.name == "bash" && !config.network {
        let command = call
            .arguments
            .get("command")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        if ["curl", "wget", "git fetch", "git pull", "git clone"]
            .iter()
            .any(|needle| command.contains(needle))
        {
            return Err(SandboxError::Denied {
                tool: call.name.clone(),
                reason: "network access is disabled".into(),
            });
        }
    }
    Ok(())
}

/// Build a shell command with an optional external isolation backend. Policy
/// checks above still apply when no backend is installed.
pub fn command(
    command_text: &str,
    workspace: &Path,
    config: &SandboxConfig,
) -> Result<Command, SandboxError> {
    if !config.enabled || config.backend.as_deref().unwrap_or("none") == "none" {
        return Ok(shell_command(command_text));
    }
    let backend = config.backend.as_deref().unwrap_or("none");
    let mut command = match backend {
        "bwrap" if cfg!(target_os = "linux") => {
            let mut command = Command::new("bwrap");
            command.arg("--unshare-all");
            command
                .arg("--dev")
                .arg("/dev")
                .arg("--proc")
                .arg("/proc")
                .arg("--tmpfs")
                .arg("/tmp");
            if config.network {
                command.arg("--share-net");
            }
            command.arg("--bind").arg(workspace).arg(workspace);
            for root in &config.writable {
                command.arg("--bind").arg(root).arg(root);
            }
            for root in &config.readonly {
                command.arg("--ro-bind").arg(root).arg(root);
            }
            command.arg("sh").arg("-c").arg(command_text);
            command
        }
        "docker" => {
            let image = config
                .image
                .as_deref()
                .ok_or_else(|| SandboxError::Unsupported("docker requires image".into()))?;
            let mut command = Command::new("docker");
            command.arg("run").arg("--rm").arg("-i");
            if config.network {
                command.arg("--network").arg("host");
            } else {
                command.arg("--network").arg("none");
            }
            command
                .arg("-v")
                .arg(format!("{}:{}", workspace.display(), workspace.display()));
            command
                .arg("-w")
                .arg(workspace)
                .arg(image)
                .arg("sh")
                .arg("-c")
                .arg(command_text);
            command
        }
        "seatbelt" if cfg!(target_os = "macos") => {
            let profile =
                "(version 2)\n(allow default)\n(deny network*)\n(deny file-write*)\n".to_string();
            let path =
                std::env::temp_dir().join(format!("hermorah-sandbox-{}.sb", uuid::Uuid::new_v4()));
            std::fs::write(&path, profile)?;
            let mut command = Command::new("seatbelt");
            command
                .arg("exec")
                .arg("-p")
                .arg(&path)
                .arg("sh")
                .arg("-c")
                .arg(command_text);
            command
        }
        "wsl2" if cfg!(target_os = "windows") => {
            let mut command = Command::new("wsl");
            command.arg("--").arg("sh").arg("-c").arg(command_text);
            command
        }
        other => return Err(SandboxError::Unsupported(other.into())),
    };
    command.current_dir(workspace).kill_on_drop(true);
    Ok(command)
}

fn shell_command(command_text: &str) -> Command {
    #[cfg(windows)]
    {
        let mut command = Command::new("cmd");
        command.arg("/C").arg(command_text);
        command
    }
    #[cfg(not(windows))]
    {
        let mut command = Command::new("sh");
        command.arg("-c").arg(command_text);
        command
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn disabled_sandbox_preserves_normal_commands() {
        let temp = tempfile::tempdir().unwrap();
        let config = SandboxConfig::default();
        authorize_call(
            &ToolCall::new("1", "web_fetch", json!({"url":"https://example.com"})),
            Some(temp.path()),
            &config,
        )
        .unwrap();
        assert!(command("printf ok", temp.path(), &config).is_ok());
    }

    #[test]
    fn enabled_sandbox_denies_network_tools() {
        let config = SandboxConfig {
            enabled: true,
            ..SandboxConfig::default()
        };
        let error = authorize_call(
            &ToolCall::new("1", "web_fetch", json!({"url":"https://example.com"})),
            None,
            &config,
        )
        .unwrap_err();
        assert!(error.to_string().contains("network"));
    }
}
