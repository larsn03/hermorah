use crate::config::{AccountProfile, Config, McpServerConfig};
use crate::diagnostics;
use crate::session::SessionStore;
use crate::state;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use uuid::Uuid;
use walkdir::WalkDir;

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PackageManifest {
    #[serde(default)]
    packages: BTreeMap<String, PackageRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PackageRecord {
    source: String,
    #[serde(default)]
    version: Option<String>,
}

/// Execute reserved management commands. The returned text is deliberately
/// plain output; protocol-oriented headless/RPC modes do not use this function.
pub async fn run(
    command: &str,
    args: &[String],
    config: &mut Config,
    store: &SessionStore,
    workspace: Option<&Path>,
) -> Result<String, Box<dyn std::error::Error>> {
    match command {
        "sessions" => sessions(args, store),
        "packages" | "package" => packages(args),
        "providers" | "provider" => providers(args, config).await,
        "auth" => accounts(args, config),
        "mcp" => mcp(args, config),
        "worktree" | "worktrees" => worktrees(args, workspace),
        other => Err(format!("unknown management command {other}").into()),
    }
}

fn sessions(args: &[String], store: &SessionStore) -> Result<String, Box<dyn std::error::Error>> {
    let Some(action) = args.first().map(String::as_str) else {
        return Ok(session_usage());
    };
    match action {
        "list" => {
            let sessions = store.list()?;
            if sessions.is_empty() {
                return Ok("No saved sessions.".into());
            }
            Ok(sessions
                .iter()
                .map(|session| {
                    format!(
                        "{}  {}  {}  {}",
                        session.session_id,
                        session.name.as_deref().unwrap_or("-"),
                        session
                            .workspace
                            .as_deref()
                            .map(Path::display)
                            .map(|path| path.to_string())
                            .unwrap_or_else(|| "general".into()),
                        session.updated_at
                    )
                })
                .collect::<Vec<_>>()
                .join("\n"))
        }
        "show" => {
            let data = store.load(required(args, 1, "session id")?)?;
            Ok(serde_json::to_string_pretty(&data.messages)?)
        }
        "rename" => {
            let id = required(args, 1, "session id")?;
            let name = args
                .get(2..)
                .map(|parts| parts.join(" "))
                .filter(|name| !name.is_empty())
                .ok_or("usage: sessions rename ID NAME")?;
            let data = store.rename(id, &name)?;
            Ok(format!("Renamed session {} to {}.", data.session_id, name))
        }
        "fork" => {
            let id = required(args, 1, "session id")?;
            let branch = args.get(2).map(String::as_str);
            let data = store.fork(id, None, branch)?;
            Ok(format!("Forked session {} as {}.", id, data.session_id))
        }
        "clone" => {
            let id = required(args, 1, "session id")?;
            let data = store.clone_session(id)?;
            Ok(format!("Cloned session {} as {}.", id, data.session_id))
        }
        "delete" => {
            let id = required(args, 1, "session id")?;
            store.delete(id)?;
            Ok(format!("Deleted session {id}."))
        }
        "export" => {
            let id = required(args, 1, "session id")?;
            let format = args.get(2).map(String::as_str).unwrap_or("jsonl");
            let output = args.get(3).map(PathBuf::from);
            let text = match format {
                "jsonl" => store.export_jsonl(id)?,
                "html" => store.export_html(id)?,
                other => return Err(format!("unknown export format {other}").into()),
            };
            if let Some(path) = output {
                std::fs::write(&path, text)?;
                Ok(format!("Exported session {id} to {}.", path.display()))
            } else {
                Ok(text)
            }
        }
        "import" => {
            let path = required(args, 1, "JSONL file")?;
            let id = args
                .get(2)
                .cloned()
                .unwrap_or_else(|| Uuid::new_v4().to_string());
            let text = std::fs::read_to_string(path)?;
            let data = store.import_jsonl(&id, &text)?;
            Ok(format!("Imported session {}.", data.session_id))
        }
        "tree" => {
            let sessions = store.list()?;
            if sessions.is_empty() {
                return Ok("No saved sessions.".into());
            }
            Ok(sessions
                .iter()
                .map(|session| {
                    format!(
                        "{} parent={} branch={} status={}",
                        session.session_id,
                        session.parent_id.as_deref().unwrap_or("-"),
                        session.branch.as_deref().unwrap_or("-"),
                        session.status.as_deref().unwrap_or("active")
                    )
                })
                .collect::<Vec<_>>()
                .join("\n"))
        }
        _ => Ok(session_usage()),
    }
}

fn session_usage() -> String {
    "Usage: sessions list|show ID|rename ID NAME|fork ID [BRANCH]|clone ID|delete ID|export ID [jsonl|html] [FILE]|import FILE [ID]|tree".into()
}

fn packages(args: &[String]) -> Result<String, Box<dyn std::error::Error>> {
    let Some(action) = args.first().map(String::as_str) else {
        return Ok("Usage: packages list|install NAME SOURCE|remove NAME|update NAME".into());
    };
    let manifest_path = state::state_dir().join("packages.yaml");
    let mut manifest = if manifest_path.exists() {
        serde_yaml::from_str::<PackageManifest>(&std::fs::read_to_string(&manifest_path)?)?
    } else {
        PackageManifest::default()
    };
    match action {
        "list" => {
            if manifest.packages.is_empty() {
                return Ok("No packages installed.".into());
            }
            Ok(manifest
                .packages
                .iter()
                .map(|(name, record)| {
                    format!(
                        "{name}  {}  {}",
                        record.source,
                        record.version.as_deref().unwrap_or("-")
                    )
                })
                .collect::<Vec<_>>()
                .join("\n"))
        }
        "install" => {
            let name = required(args, 1, "package name")?;
            let source = required(args, 2, "local package directory")?;
            install_package(&mut manifest, name, source)?;
            save_manifest(&manifest_path, &manifest)?;
            Ok(format!("Installed package {name}."))
        }
        "remove" => {
            let name = required(args, 1, "package name")?;
            if manifest.packages.remove(name).is_none() {
                return Err(format!("package not installed: {name}").into());
            }
            let directory = state::state_dir().join("skills").join(name);
            if directory.exists() {
                std::fs::remove_dir_all(directory)?;
            }
            save_manifest(&manifest_path, &manifest)?;
            Ok(format!("Removed package {name}."))
        }
        "update" => {
            let name = required(args, 1, "package name")?;
            let source = manifest
                .packages
                .get(name)
                .ok_or_else(|| format!("package not installed: {name}"))?
                .source
                .clone();
            install_package(&mut manifest, name, &source)?;
            save_manifest(&manifest_path, &manifest)?;
            Ok(format!("Updated package {name}."))
        }
        _ => Ok("Usage: packages list|install NAME SOURCE|remove NAME|update NAME".into()),
    }
}

fn install_package(
    manifest: &mut PackageManifest,
    name: &str,
    source: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let source_path = PathBuf::from(source);
    if !source_path.is_dir() {
        return Err(format!("package source is not a directory: {source}").into());
    }
    if !source_path.join("SKILL.md").exists() {
        return Err(format!("package {name} does not contain SKILL.md").into());
    }
    let destination = state::state_dir().join("skills").join(name);
    if destination.exists() {
        std::fs::remove_dir_all(&destination)?;
    }
    for entry in WalkDir::new(&source_path) {
        let entry = entry?;
        let target = destination.join(entry.path().strip_prefix(&source_path)?);
        if entry.file_type().is_dir() {
            std::fs::create_dir_all(&target)?;
        } else {
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::copy(entry.path(), target)?;
        }
    }
    manifest.packages.insert(
        name.into(),
        PackageRecord {
            source: source.into(),
            version: None,
        },
    );
    Ok(())
}

fn save_manifest(
    path: &Path,
    manifest: &PackageManifest,
) -> Result<(), Box<dyn std::error::Error>> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let yaml = serde_yaml::to_string(manifest)?;
    let mut temporary =
        tempfile::NamedTempFile::new_in(path.parent().unwrap_or_else(|| Path::new(".")))?;
    use std::io::Write;
    temporary.write_all(yaml.as_bytes())?;
    temporary.persist(path)?;
    Ok(())
}

async fn providers(
    args: &[String],
    config: &mut Config,
) -> Result<String, Box<dyn std::error::Error>> {
    let Some(action) = args.first().map(String::as_str) else {
        return Ok(
            "Usage: providers list|check|login PROVIDER KEY|logout PROVIDER|use PROVIDER/MODEL"
                .into(),
        );
    };
    match action {
        "list" => {
            if config.providers.is_empty() {
                return Ok("No providers configured.".into());
            }
            Ok(config
                .providers
                .iter()
                .map(|(name, provider)| {
                    format!(
                        "{name}  {:?}  {}  models={}",
                        provider.kind,
                        provider.base_url,
                        provider
                            .models
                            .iter()
                            .map(|model| model.id.as_str())
                            .collect::<Vec<_>>()
                            .join(",")
                    )
                })
                .collect::<Vec<_>>()
                .join("\n"))
        }
        "check" => Ok(diagnostics::run(config).await.render()),
        "login" => {
            let name = required(args, 1, "provider name")?;
            let key = required(args, 2, "API key")?;
            let provider = config
                .providers
                .get_mut(name)
                .ok_or_else(|| format!("unknown provider {name}"))?;
            if let Some(environment) = key.strip_prefix("env:") {
                provider.api_key.clear();
                provider.api_key_env = environment.into();
            } else {
                provider.api_key = key.into();
            }
            config.save_user()?;
            Ok(format!("Saved credentials for provider {name}."))
        }
        "logout" => {
            let name = required(args, 1, "provider name")?;
            if config.providers.remove(name).is_none() {
                return Err(format!("unknown provider {name}").into());
            }
            if config.model.starts_with(&format!("{name}/")) {
                config.model = config
                    .available_models()
                    .first()
                    .cloned()
                    .unwrap_or_default();
            }
            config.save_user()?;
            Ok(format!("Removed provider {name}."))
        }
        "use" => {
            let model = required(args, 1, "provider/model")?;
            config.provider_for_model(model)?;
            config.model = model.into();
            config.save_user()?;
            Ok(format!("Selected model {model}."))
        }
        _ => Ok(
            "Usage: providers list|check|login PROVIDER KEY|logout PROVIDER|use PROVIDER/MODEL"
                .into(),
        ),
    }
}

fn accounts(args: &[String], config: &mut Config) -> Result<String, Box<dyn std::error::Error>> {
    let Some(action) = args.first().map(String::as_str) else {
        return Ok(
            "Usage: auth list|login PROFILE PROVIDER KEY [MODEL]|use PROFILE|logout PROFILE".into(),
        );
    };
    match action {
        "list" => {
            if config.auth.profiles.is_empty() {
                return Ok("No account profiles configured.".into());
            }
            Ok(config
                .auth
                .profiles
                .iter()
                .map(|(name, profile)| {
                    format!(
                        "{name}  provider={}  model={}",
                        profile.provider, profile.model
                    )
                })
                .collect::<Vec<_>>()
                .join("\n"))
        }
        "login" => {
            let name = required(args, 1, "profile name")?;
            let provider_name = required(args, 2, "provider name")?;
            let key = required(args, 3, "API key or env:NAME")?;
            let provider = config
                .providers
                .get(provider_name)
                .ok_or_else(|| format!("unknown provider {provider_name}"))?
                .clone();
            let model = args.get(4).cloned().unwrap_or_else(|| {
                provider
                    .models
                    .first()
                    .map(|model| format!("{provider_name}/{}", model.id))
                    .unwrap_or_default()
            });
            config.provider_for_model(&model)?;
            let (api_key, api_key_env) = if let Some(environment) = key.strip_prefix("env:") {
                (String::new(), environment.to_string())
            } else {
                (key.to_string(), String::new())
            };
            config.auth.profiles.insert(
                name.to_string(),
                AccountProfile {
                    provider: provider_name.into(),
                    api_key,
                    api_key_env,
                    model,
                },
            );
            config.save_user()?;
            Ok(format!("Saved account profile {name}."))
        }
        "use" => {
            let name = required(args, 1, "profile name")?;
            let profile = config
                .auth
                .profiles
                .get(name)
                .cloned()
                .ok_or_else(|| format!("unknown account profile {name}"))?;
            config.provider_for_model(&profile.model)?;
            let provider = config
                .providers
                .get_mut(&profile.provider)
                .ok_or_else(|| format!("unknown provider {}", profile.provider))?;
            provider.api_key = profile.api_key;
            provider.api_key_env = profile.api_key_env;
            config.model = profile.model;
            config.save_user()?;
            Ok(format!(
                "Selected account profile {name} and model {}.",
                config.model
            ))
        }
        "logout" => {
            let name = required(args, 1, "profile name")?;
            if config.auth.profiles.remove(name).is_none() {
                return Err(format!("unknown account profile {name}").into());
            }
            config.save_user()?;
            Ok(format!("Removed account profile {name}."))
        }
        _ => Ok(
            "Usage: auth list|login PROFILE PROVIDER KEY [MODEL]|use PROFILE|logout PROFILE".into(),
        ),
    }
}

fn mcp(args: &[String], config: &mut Config) -> Result<String, Box<dyn std::error::Error>> {
    let Some(action) = args.first().map(String::as_str) else {
        return Ok("Usage: mcp list|add NAME COMMAND [ARGS...]|add-http NAME URL|remove NAME|enable NAME|disable NAME|login NAME TOKEN|logout NAME".into());
    };
    match action {
        "list" => {
            if config.mcp.servers.is_empty() {
                return Ok("No MCP servers configured.".into());
            }
            Ok(config
                .mcp
                .servers
                .iter()
                .map(|(name, server)| format!("{name}  {}  enabled={}", server.command.as_deref().or(server.url.as_deref()).unwrap_or("-"), server.enabled))
                .collect::<Vec<_>>()
                .join("\n"))
        }
        "add" => {
            let name = required(args, 1, "server name")?;
            let command = required(args, 2, "command")?;
            config.mcp.servers.insert(name.into(), McpServerConfig {
                command: Some(command.into()),
                args: args.get(3..).unwrap_or(&[]).to_vec(),
                ..McpServerConfig::default()
            });
            config.validate()?;
            config.save_user()?;
            Ok(format!("Added MCP server {name}."))
        }
        "add-http" => {
            let name = required(args, 1, "server name")?;
            let url = required(args, 2, "URL")?;
            config.mcp.servers.insert(name.into(), McpServerConfig {
                url: Some(url.into()),
                kind: Some("http".into()),
                ..McpServerConfig::default()
            });
            config.validate()?;
            config.save_user()?;
            Ok(format!("Added MCP server {name}."))
        }
        "remove" => {
            let name = required(args, 1, "server name")?;
            if config.mcp.servers.remove(name).is_none() {
                return Err(format!("unknown MCP server {name}").into());
            }
            config.save_user()?;
            Ok(format!("Removed MCP server {name}."))
        }
        "enable" | "disable" => {
            let name = required(args, 1, "server name")?;
            let enabled = {
                let server = config.mcp.servers.get_mut(name).ok_or_else(|| format!("unknown MCP server {name}"))?;
                server.enabled = action == "enable";
                server.enabled
            };
            config.save_user()?;
            Ok(format!("{} MCP server {name}.", if enabled { "Enabled" } else { "Disabled" }))
        }
        "login" => {
            let name = required(args, 1, "server name")?;
            let token = required(args, 2, "token")?;
            let server = config.mcp.servers.get_mut(name).ok_or_else(|| format!("unknown MCP server {name}"))?;
            server.headers.insert("Authorization".into(), format!("Bearer {token}"));
            config.save_user()?;
            Ok(format!("Saved MCP credentials for {name}."))
        }
        "logout" => {
            let name = required(args, 1, "server name")?;
            let server = config.mcp.servers.get_mut(name).ok_or_else(|| format!("unknown MCP server {name}"))?;
            server.headers.remove("Authorization");
            config.save_user()?;
            Ok(format!("Removed MCP credentials for {name}."))
        }
        _ => Ok("Usage: mcp list|add NAME COMMAND [ARGS...]|add-http NAME URL|remove NAME|enable NAME|disable NAME|login NAME TOKEN|logout NAME".into()),
    }
}

fn worktrees(
    args: &[String],
    workspace: Option<&Path>,
) -> Result<String, Box<dyn std::error::Error>> {
    let Some(action) = args.first().map(String::as_str) else {
        return Ok("Usage: worktree list|add PATH [BRANCH]|remove PATH".into());
    };
    let directory = workspace
        .map(Path::to_path_buf)
        .unwrap_or(std::env::current_dir()?);
    let output = match action {
        "list" => git_output(&directory, &["worktree", "list", "--porcelain"])?,
        "add" => {
            let path = required(args, 1, "worktree path")?;
            let mut git_args = vec!["worktree", "add"];
            if let Some(branch) = args.get(2) {
                if branch_exists(&directory, branch) {
                    git_args.push(path);
                    git_args.push(branch);
                } else {
                    git_args.extend(["-b", branch, path]);
                }
            } else {
                git_args.push(path);
            }
            git_output(&directory, &git_args)?
        }
        "remove" => {
            let path = required(args, 1, "worktree path")?;
            git_output(&directory, &["worktree", "remove", path])?
        }
        _ => return Ok("Usage: worktree list|add PATH [BRANCH]|remove PATH".into()),
    };
    if output.trim().is_empty() {
        Ok(format!("Completed git worktree {action}."))
    } else {
        Ok(output)
    }
}

fn branch_exists(directory: &Path, branch: &str) -> bool {
    let reference = format!("refs/heads/{branch}");
    std::process::Command::new("git")
        .args(["show-ref", "--verify", "--quiet", &reference])
        .current_dir(directory)
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

fn git_output(directory: &Path, args: &[&str]) -> Result<String, Box<dyn std::error::Error>> {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(directory)
        .output()?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr)
            .trim()
            .to_string()
            .into());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn required<'a>(
    args: &'a [String],
    index: usize,
    name: &str,
) -> Result<&'a str, Box<dyn std::error::Error>> {
    args.get(index)
        .map(String::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("missing {name}").into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_manifest_round_trips() {
        let temp = tempfile::tempdir().unwrap();
        let manifest = PackageManifest {
            packages: BTreeMap::from([(
                "demo".into(),
                PackageRecord {
                    source: "/tmp/demo".into(),
                    version: None,
                },
            )]),
        };
        let path = temp.path().join("packages.yaml");
        save_manifest(&path, &manifest).unwrap();
        let loaded: PackageManifest =
            serde_yaml::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert!(loaded.packages.contains_key("demo"));
    }
}
