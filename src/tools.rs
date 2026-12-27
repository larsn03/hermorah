use crate::config::Config;
use crate::permissions::{resolve_path, PermissionError};
use crate::types::{ToolCall, ToolResult};
use futures_util::StreamExt;
use regex::Regex;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;
use thiserror::Error;
use tokio::process::Command as TokioCommand;
use walkdir::WalkDir;

#[derive(Debug, Error)]
pub enum ToolError {
    #[error("invalid arguments for {tool}: {message}")]
    InvalidArguments { tool: String, message: String },
    #[error("workspace is required for the {0} tool")]
    WorkspaceRequired(String),
    #[error("permission check failed: {0}")]
    Permission(#[from] PermissionError),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("HTTP request failed: {0}")]
    Http(#[from] reqwest::Error),
    #[error("search error: {0}")]
    Search(String),
    #[error("command timed out: {0}")]
    Timeout(String),
    #[error("invalid regular expression: {0}")]
    Regex(#[from] regex::Error),
}

pub async fn execute_tool(
    call: &ToolCall,
    workspace: Option<&Path>,
    config: &Config,
) -> Result<ToolResult, ToolError> {
    let limit = config.agent.output_char_limit;
    match call.name.as_str() {
        "read" => read_tool(call, workspace, limit),
        "write" => write_tool(call, workspace),
        "edit" => edit_tool(call, workspace),
        "bash" => bash_tool(call, workspace, limit).await,
        "glob" => glob_tool(call, workspace),
        "grep" => grep_tool(call, workspace, limit),
        "web_search" => web_search_tool(call, config, limit).await,
        "web_fetch" => web_fetch_tool(call, limit).await,
        "todo" => todo_tool(call),
        other => Err(ToolError::InvalidArguments {
            tool: other.into(),
            message: "unknown tool".into(),
        }),
    }
}

fn required_str<'a>(call: &'a ToolCall, key: &str) -> Result<&'a str, ToolError> {
    call.arguments
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| ToolError::InvalidArguments {
            tool: call.name.clone(),
            message: format!("{key} must be a non-empty string"),
        })
}

fn optional_usize(call: &ToolCall, key: &str) -> Option<usize> {
    call.arguments
        .get(key)
        .and_then(Value::as_u64)
        .map(|v| v as usize)
}

fn workspace_for<'a>(call: &ToolCall, workspace: Option<&'a Path>) -> Result<&'a Path, ToolError> {
    workspace.ok_or_else(|| ToolError::WorkspaceRequired(call.name.clone()))
}

fn read_tool(
    call: &ToolCall,
    workspace: Option<&Path>,
    limit: usize,
) -> Result<ToolResult, ToolError> {
    let workspace = workspace_for(call, workspace)?;
    let path = resolve_path(workspace, required_str(call, "path")?)?;
    let text = match std::fs::read(&path) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(error) => return Err(ToolError::Io(error)),
    };
    let offset = optional_usize(call, "offset").unwrap_or(0);
    let text = if offset == 0 {
        text
    } else {
        text.lines().skip(offset).collect::<Vec<_>>().join("\n")
    };
    Ok(ToolResult::new(call, true, limit_text(&text, limit)))
}

fn write_tool(call: &ToolCall, workspace: Option<&Path>) -> Result<ToolResult, ToolError> {
    let workspace = workspace_for(call, workspace)?;
    let path = resolve_path(workspace, required_str(call, "path")?)?;
    let content = call
        .arguments
        .get("content")
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::InvalidArguments {
            tool: call.name.clone(),
            message: "content must be a string".into(),
        })?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, content)?;
    Ok(ToolResult::new(
        call,
        true,
        format!("Wrote {} bytes to {}", content.len(), path.display()),
    ))
}

fn edit_tool(call: &ToolCall, workspace: Option<&Path>) -> Result<ToolResult, ToolError> {
    let workspace = workspace_for(call, workspace)?;
    let path = resolve_path(workspace, required_str(call, "path")?)?;
    let old = required_str(call, "old_string")?;
    let new = call
        .arguments
        .get("new_string")
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::InvalidArguments {
            tool: call.name.clone(),
            message: "new_string must be a string".into(),
        })?;
    let text = std::fs::read_to_string(&path)?;
    let count = text.matches(old).count();
    if count == 0 {
        return Err(ToolError::InvalidArguments {
            tool: call.name.clone(),
            message: "old_string was not found".into(),
        });
    }
    let replace_all = call
        .arguments
        .get("replace_all")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if count > 1 && !replace_all {
        return Err(ToolError::InvalidArguments {
            tool: call.name.clone(),
            message: "old_string occurs more than once; set replace_all true".into(),
        });
    }
    let updated = if replace_all {
        text.replace(old, new)
    } else {
        text.replacen(old, new, 1)
    };
    std::fs::write(&path, updated)?;
    let mut result = ToolResult::new(call, true, format!("Updated {}", path.display()));
    result.diff = Some(format!("-{old}\n+{new}"));
    Ok(result)
}

fn shell_command(command_text: &str) -> TokioCommand {
    #[cfg(windows)]
    {
        let mut command = TokioCommand::new("cmd");
        command.arg("/C").arg(command_text);
        command
    }
    #[cfg(not(windows))]
    {
        let mut command = TokioCommand::new("sh");
        command.arg("-c").arg(command_text);
        command
    }
}

async fn bash_tool(
    call: &ToolCall,
    workspace: Option<&Path>,
    limit: usize,
) -> Result<ToolResult, ToolError> {
    let workspace = workspace_for(call, workspace)?;
    let command_text = required_str(call, "command")?;
    let timeout_seconds = optional_usize(call, "timeout_seconds")
        .unwrap_or(10)
        .clamp(1, 60) as u64;
    let mut command = shell_command(command_text);
    command.current_dir(workspace).kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(timeout_seconds), command.output())
        .await
        .map_err(|_| ToolError::Timeout(command_text.into()))??;
    let mut content = String::new();
    content.push_str(&String::from_utf8_lossy(&output.stdout));
    if !output.stderr.is_empty() {
        content.push_str("\n[stderr]\n");
        content.push_str(&String::from_utf8_lossy(&output.stderr));
    }
    if !output.status.success() {
        content.push_str(&format!("\n[exit code: {}]", output.status));
    }
    Ok(ToolResult::new(
        call,
        output.status.success(),
        limit_text(&content, limit),
    ))
}

fn glob_tool(call: &ToolCall, workspace: Option<&Path>) -> Result<ToolResult, ToolError> {
    let workspace = workspace_for(call, workspace)?.canonicalize()?;
    let pattern = required_str(call, "pattern")?;
    let pattern_path = if Path::new(pattern).is_absolute() {
        PathBuf::from(pattern)
    } else {
        workspace.join(pattern)
    };
    let paths = glob::glob(&pattern_path.to_string_lossy()).map_err(|error| {
        ToolError::InvalidArguments {
            tool: call.name.clone(),
            message: error.to_string(),
        }
    })?;
    let mut matches = Vec::new();
    for entry in paths {
        let Ok(path) = entry else { continue };
        let Ok(path) = path.canonicalize() else {
            continue;
        };
        if path.starts_with(&workspace) {
            matches.push(path);
            if matches.len() >= 200 {
                break;
            }
        }
    }
    matches.sort();
    let content = if matches.is_empty() {
        "No matches.".into()
    } else {
        matches
            .iter()
            .map(|path| {
                path.strip_prefix(&workspace)
                    .unwrap_or(path.as_path())
                    .display()
                    .to_string()
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    Ok(ToolResult::new(call, true, content))
}

fn grep_tool(
    call: &ToolCall,
    workspace: Option<&Path>,
    limit: usize,
) -> Result<ToolResult, ToolError> {
    let workspace = workspace_for(call, workspace)?.canonicalize()?;
    let query = required_str(call, "query")?;
    let regex = Regex::new(query)?;
    let root = match call.arguments.get("path").and_then(Value::as_str) {
        Some(path) => resolve_path(&workspace, path)?,
        None => workspace.clone(),
    };
    let mut lines = Vec::new();
    let mut files = 0;
    for entry in WalkDir::new(root).into_iter().filter_map(Result::ok) {
        if !entry.file_type().is_file() {
            continue;
        }
        files += 1;
        if files > 500 {
            break;
        }
        let Ok(bytes) = std::fs::read(entry.path()) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        for (index, line) in text.lines().enumerate() {
            if regex.is_match(line) {
                lines.push(format!("{}:{}:{}", entry.path().display(), index + 1, line));
                if lines.len() >= 200 {
                    break;
                }
            }
        }
        if lines.len() >= 200 {
            break;
        }
    }
    let content = if lines.is_empty() {
        "No matches.".into()
    } else {
        lines.join("\n")
    };
    Ok(ToolResult::new(call, true, limit_text(&content, limit)))
}

#[derive(Debug, serde::Deserialize)]
struct SearchResponse {
    #[serde(default)]
    results: Vec<SearchResult>,
}

#[derive(Debug, serde::Deserialize)]
struct SearchResult {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    content: Option<String>,
}

async fn web_search_tool(
    call: &ToolCall,
    config: &Config,
    limit: usize,
) -> Result<ToolResult, ToolError> {
    if config.search.provider != "searxng" {
        return Err(ToolError::Search(format!(
            "unsupported search provider {}; expected searxng",
            config.search.provider
        )));
    }
    let query = required_str(call, "query")?;
    let endpoint = format!("{}/search", config.search.base_url.trim_end_matches('/'));
    let mut params = vec![
        ("q", query.to_string()),
        ("format", "json".into()),
        ("safesearch", config.search.safesearch.to_string()),
    ];
    if let Some(value) = &config.search.categories {
        params.push(("categories", value.clone()));
    }
    if let Some(value) = &config.search.language {
        params.push(("language", value.clone()));
    }
    if let Some(value) = config.search.pageno {
        params.push(("pageno", value.to_string()));
    }
    if let Some(value) = &config.search.time_range {
        params.push(("time_range", value.clone()));
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(config.search.timeout_seconds))
        .build()?;
    let response = client.get(endpoint).query(&params).send().await?;
    let status = response.status();
    if status == reqwest::StatusCode::FORBIDDEN {
        return Err(ToolError::Search(
            "SearXNG returned 403 Forbidden. Enable `format: json` in the instance's search settings."
                .into(),
        ));
    }
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        return Err(ToolError::Search(format!(
            "SearXNG returned {status}: {body}"
        )));
    }
    let search: SearchResponse = response.json().await.map_err(|error| {
        ToolError::Search(format!(
            "could not parse SearXNG JSON response: {error}. Enable `format: json` in the instance's search settings."
        ))
    })?;
    let mut lines = Vec::new();
    for (index, result) in search
        .results
        .iter()
        .take(config.search.max_results)
        .enumerate()
    {
        let title = result
            .title
            .clone()
            .unwrap_or_else(|| "Untitled result".into());
        let url = result.url.clone().unwrap_or_default();
        let content = result.content.clone().unwrap_or_default();
        lines.push(format!("{}. {}\n{}\n{}", index + 1, title, url, content));
    }
    let content = if lines.is_empty() {
        "No search results.".into()
    } else {
        lines.join("\n\n")
    };
    Ok(ToolResult::new(call, true, limit_text(&content, limit)))
}

async fn web_fetch_tool(call: &ToolCall, limit: usize) -> Result<ToolResult, ToolError> {
    let url = required_str(call, "url")?;
    let parsed = reqwest::Url::parse(url).map_err(|error| ToolError::InvalidArguments {
        tool: call.name.clone(),
        message: format!("invalid URL: {error}"),
    })?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(ToolError::InvalidArguments {
            tool: call.name.clone(),
            message: "URL must use http or https".into(),
        });
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()?;
    let response = client.get(parsed).send().await?;
    let status = response.status();
    if !status.is_success() {
        return Err(ToolError::Search(format!("web fetch returned {status}")));
    }
    let is_html = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.contains("html"))
        .unwrap_or(false);
    let max_bytes = (limit.saturating_mul(4)).max(1_024);
    let mut bytes = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        let remaining = max_bytes.saturating_sub(bytes.len());
        let take = chunk.len().min(remaining);
        bytes.extend_from_slice(&chunk[..take]);
        if bytes.len() >= max_bytes {
            break;
        }
    }
    let text = if is_html {
        html2text::from_read(bytes.as_slice(), 100)
            .map_err(|error| ToolError::Search(format!("could not read HTML: {error}")))?
    } else {
        String::from_utf8_lossy(&bytes).into_owned()
    };
    Ok(ToolResult::new(call, true, limit_text(&text, limit)))
}

fn todo_tool(call: &ToolCall) -> Result<ToolResult, ToolError> {
    let todos = call
        .arguments
        .get("todos")
        .and_then(Value::as_array)
        .ok_or_else(|| ToolError::InvalidArguments {
            tool: call.name.clone(),
            message: "todos must be an array".into(),
        })?;
    let mut lines = Vec::new();
    for todo in todos {
        let content = todo.get("content").and_then(Value::as_str).ok_or_else(|| {
            ToolError::InvalidArguments {
                tool: call.name.clone(),
                message: "each todo needs a content string".into(),
            }
        })?;
        let status = todo
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("pending");
        lines.push(format!("[{status}] {content}"));
    }
    Ok(ToolResult::new(call, true, lines.join("\n")))
}

pub fn preview_call(call: &ToolCall, workspace: Option<&Path>) -> Option<String> {
    match call.name.as_str() {
        "bash" => Some(
            required_str(call, "command")
                .unwrap_or("<missing command>")
                .into(),
        ),
        "read" => {
            let path =
                workspace.and_then(|ws| resolve_path(ws, required_str(call, "path").ok()?).ok())?;
            let text = std::fs::read(&path).ok()?;
            Some(limit_text(&String::from_utf8_lossy(&text), 2_000))
        }
        "write" => Some(format!(
            "{}\n\n{}",
            required_str(call, "path").ok()?,
            call.arguments
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or_default()
        )),
        "edit" => Some(format!(
            "{}\n-{}\n+{}",
            required_str(call, "path").ok()?,
            required_str(call, "old_string").ok()?,
            call.arguments
                .get("new_string")
                .and_then(Value::as_str)
                .unwrap_or_default()
        )),
        "web_fetch" => Some(required_str(call, "url").ok()?.into()),
        _ => serde_json::to_string_pretty(&call.arguments).ok(),
    }
}

pub fn limit_text(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.into();
    }
    let truncated: String = text.chars().take(limit).collect();
    format!("{truncated}\n… [output truncated; limit {limit} characters]")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn file_tools_stay_inside_workspace() {
        let temp = tempfile::tempdir().unwrap();
        let config = Config::default();
        let write = ToolCall::new(
            "1",
            "write",
            json!({"path": "note.txt", "content": "hello"}),
        );
        execute_tool(&write, Some(temp.path()), &config)
            .await
            .unwrap();
        let read = ToolCall::new("2", "read", json!({"path": "note.txt"}));
        let result = execute_tool(&read, Some(temp.path()), &config)
            .await
            .unwrap();
        assert_eq!(result.content, "hello");
        let edit = ToolCall::new(
            "3",
            "edit",
            json!({"path": "note.txt", "old_string": "hello", "new_string": "world"}),
        );
        execute_tool(&edit, Some(temp.path()), &config)
            .await
            .unwrap();
        let read = ToolCall::new("4", "read", json!({"path": "note.txt"}));
        assert_eq!(
            execute_tool(&read, Some(temp.path()), &config)
                .await
                .unwrap()
                .content,
            "world"
        );
    }

    #[tokio::test]
    async fn bash_output_is_bounded() {
        let temp = tempfile::tempdir().unwrap();
        let mut config = Config::default();
        config.agent.output_char_limit = 20;
        let call = ToolCall::new(
            "1",
            "bash",
            json!({"command": "printf 12345678901234567890123456789"}),
        );
        let result = execute_tool(&call, Some(temp.path()), &config)
            .await
            .unwrap();
        assert!(result.content.contains("output truncated"));
    }

    async fn mock_server(response: &'static str) -> (String, tokio::task::JoinHandle<()>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buffer = [0_u8; 4096];
            let _ = socket.read(&mut buffer).await.unwrap();
            socket.write_all(response.as_bytes()).await.unwrap();
        });
        (format!("http://{address}"), task)
    }

    #[tokio::test]
    async fn searxng_json_results_are_normalized() {
        let (base_url, server) = mock_server(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{\"results\":[{\"title\":\"Example\",\"url\":\"https://example.com\",\"content\":\"A result\"}]}",
        )
        .await;
        let mut config = Config::default();
        config.search.base_url = base_url;
        let call = ToolCall::new("search", "web_search", json!({"query": "example"}));
        let result = execute_tool(&call, None, &config).await.unwrap();
        assert!(result.success);
        assert!(result.content.contains("Example"));
        assert!(result.content.contains("https://example.com"));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn searxng_403_has_a_configuration_hint() {
        let (base_url, server) =
            mock_server("HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await;
        let mut config = Config::default();
        config.search.base_url = base_url;
        let call = ToolCall::new("search", "web_search", json!({"query": "example"}));
        let error = execute_tool(&call, None, &config).await.unwrap_err();
        assert!(error.to_string().contains("403 Forbidden"));
        assert!(error.to_string().contains("format: json"));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn general_chat_has_no_project_tools() {
        let call = ToolCall::new("1", "read", json!({"path": "note.txt"}));
        let config = Config::default();
        assert!(matches!(
            execute_tool(&call, None, &config).await,
            Err(ToolError::WorkspaceRequired(_))
        ));
    }
}
