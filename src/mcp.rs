use crate::config::{McpConfig, McpServerConfig};
use crate::types::{ToolCall, ToolResult};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::time::timeout;

/// A small MCP client for the tool-facing part of the Model Context Protocol.
/// Server processes are kept alive between turns so stdio servers do not pay
/// initialization costs for every tool call.
pub struct McpRegistry {
    servers: Vec<McpServer>,
    tools: BTreeMap<String, McpTool>,
}

struct McpServer {
    name: String,
    config: McpServerConfig,
    workspace: Option<PathBuf>,
    connection: Option<McpConnection>,
    tools: Vec<Value>,
}

#[derive(Clone)]
struct McpTool {
    server: usize,
    original_name: String,
    schema: Value,
}

impl McpRegistry {
    pub fn new(config: McpConfig, workspace: Option<PathBuf>) -> Self {
        let servers = config
            .servers
            .into_iter()
            .map(|(name, config)| McpServer {
                name,
                config,
                workspace: workspace.clone(),
                connection: None,
                tools: Vec::new(),
            })
            .collect();
        Self {
            servers,
            tools: BTreeMap::new(),
        }
    }

    /// Refresh tool declarations. A failed server is reported but does not
    /// prevent built-in tools or other MCP servers from being used.
    pub async fn refresh(&mut self) -> Vec<String> {
        let mut errors = Vec::new();
        for server in &mut self.servers {
            if !server.config.enabled {
                continue;
            }
            if let Err(error) = server.refresh().await {
                errors.push(format!("MCP server {} unavailable: {error}", server.name));
            }
        }
        let mut tools = BTreeMap::new();
        for (index, server) in self.servers.iter().enumerate() {
            for schema in &server.tools {
                let Some(original_name) = schema.get("name").and_then(Value::as_str) else {
                    continue;
                };
                let mut name = format!(
                    "mcp__{}__{}",
                    sanitize(&server.name),
                    sanitize(original_name)
                );
                if tools.contains_key(&name) {
                    name = format!("{name}_{index}");
                }
                let description = schema
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("MCP tool");
                let input_schema = schema
                    .get("inputSchema")
                    .cloned()
                    .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
                tools.insert(
                    name.clone(),
                    McpTool {
                        server: index,
                        original_name: original_name.into(),
                        schema: json!({
                            "name": name,
                            "description": format!("{} (MCP server {})", description, server.name),
                            "input_schema": input_schema,
                        }),
                    },
                );
            }
        }
        self.tools = tools;
        errors
    }

    pub fn schemas(&self) -> Vec<Value> {
        self.tools
            .values()
            .map(|tool| tool.schema.clone())
            .collect()
    }

    pub async fn call(&mut self, call: &ToolCall) -> Option<ToolResult> {
        let Some(tool) = self.tools.get(&call.name).cloned() else {
            return Some(ToolResult::error(
                call,
                format!("Unknown MCP tool: {}", call.name),
            ));
        };
        let server = &mut self.servers[tool.server];
        Some(server.call(&tool.original_name, call).await)
    }

    pub fn summary(&self) -> String {
        let mut lines = Vec::new();
        for server in &self.servers {
            let state = if !server.config.enabled {
                "disabled".to_string()
            } else if server.connection.is_some() {
                "connected".to_string()
            } else {
                "not connected".to_string()
            };
            lines.push(format!(
                "{} — {} ({} tools)",
                server.name,
                state,
                server.tools.len()
            ));
        }
        if lines.is_empty() {
            "No MCP servers configured.".into()
        } else {
            lines.join("\n")
        }
    }
}

impl McpServer {
    async fn refresh(&mut self) -> Result<(), String> {
        if self.connection.is_none() {
            self.connection = Some(connect(&self.config, self.workspace.as_deref()).await?);
        }
        let result = self
            .connection
            .as_mut()
            .expect("connection initialized")
            .request("tools/list", json!({}))
            .await;
        if result.is_err() {
            self.connection = None;
        }
        let response = result?;
        let tools = response
            .pointer("/result/tools")
            .and_then(Value::as_array)
            .cloned()
            .ok_or_else(|| "MCP tools/list response has no result.tools array".to_string())?;
        self.tools = tools;
        Ok(())
    }

    async fn call(&mut self, original_name: &str, call: &ToolCall) -> ToolResult {
        if !self.config.enabled {
            return ToolResult::error(call, format!("MCP server {} is disabled", self.name));
        }
        if self.connection.is_none() {
            if let Err(error) = self.connect().await {
                return ToolResult::error(call, error);
            }
        }
        let result = self
            .connection
            .as_mut()
            .expect("connection initialized")
            .request(
                "tools/call",
                json!({"name": original_name, "arguments": call.arguments}),
            )
            .await;
        match result {
            Ok(response) => mcp_tool_result(call, &response),
            Err(error) => {
                self.connection = None;
                ToolResult::error(call, error)
            }
        }
    }

    async fn connect(&mut self) -> Result<(), String> {
        self.connection = Some(connect(&self.config, self.workspace.as_deref()).await?);
        Ok(())
    }
}

enum McpConnection {
    Stdio(Box<StdioConnection>),
    Http(HttpConnection),
}

impl McpConnection {
    async fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        match self {
            Self::Stdio(connection) => connection.request(method, params).await,
            Self::Http(connection) => connection.request(method, params).await,
        }
    }
}

struct StdioConnection {
    _child: Child,
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
    next_id: u64,
    timeout: Duration,
}

impl StdioConnection {
    async fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.next_id += 1;
        let id = self.next_id;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await?;
        let response = timeout(self.timeout, self.read_response(id))
            .await
            .map_err(|_| format!("MCP stdio request {method} timed out"))??;
        Ok(response)
    }

    async fn send(&mut self, message: Value) -> Result<(), String> {
        let mut line = serde_json::to_string(&message).map_err(|error| error.to_string())?;
        line.push('\n');
        self.stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|error| error.to_string())?;
        self.stdin.flush().await.map_err(|error| error.to_string())
    }

    async fn read_response(&mut self, id: u64) -> Result<Value, String> {
        loop {
            let line = self
                .lines
                .next_line()
                .await
                .map_err(|error| error.to_string())?
                .ok_or_else(|| "MCP stdio server closed its output".to_string())?;
            let Ok(response) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            let response_id = response.get("id").and_then(|id| {
                id.as_u64()
                    .or_else(|| id.as_str().and_then(|id| id.parse().ok()))
            });
            if response_id != Some(id) {
                continue;
            }
            if let Some(error) = response.get("error") {
                return Err(error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("MCP JSON-RPC error")
                    .into());
            }
            return Ok(response);
        }
    }
}

struct HttpConnection {
    client: reqwest::Client,
    url: String,
    headers: BTreeMap<String, String>,
    next_id: u64,
    timeout: Duration,
    session_id: Option<String>,
    handshake_done: bool,
}

impl HttpConnection {
    async fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        if !self.handshake_done {
            self.handshake_done = true;
            let initialized = self
                .request_once(
                    "initialize",
                    json!({
                        "protocolVersion": "2024-11-05",
                        "capabilities": {},
                        "clientInfo": {"name": "hermorah", "version": env!("CARGO_PKG_VERSION")}
                    }),
                )
                .await
                .is_ok();
            if initialized {
                // Stateless servers may reject this notification; the actual
                // tools request still provides a useful fallback error.
                let _ = self.send_notification().await;
            }
        }
        self.request_once(method, params).await
    }

    fn post(&self, payload: Value) -> reqwest::RequestBuilder {
        let mut request = self.client.post(&self.url).json(&payload);
        for (name, value) in &self.headers {
            request = request.header(name, expand_env(value));
        }
        if let Some(session_id) = &self.session_id {
            request = request.header("Mcp-Session-Id", session_id);
        }
        request
    }

    async fn send_notification(&self) -> Result<(), String> {
        let response = timeout(
            self.timeout,
            self.post(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
                .send(),
        )
        .await
        .map_err(|_| "MCP HTTP initialized notification timed out".to_string())?
        .map_err(|error| error.to_string())?;
        if response.status().is_success() {
            Ok(())
        } else {
            Err(format!(
                "MCP HTTP initialized notification: {}",
                response.status()
            ))
        }
    }

    async fn request_once(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.next_id += 1;
        let id = self.next_id;
        let payload = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let response = timeout(self.timeout, self.post(payload).send())
            .await
            .map_err(|_| format!("MCP HTTP request {method} timed out"))?
            .map_err(|error| error.to_string())?;
        let status = response.status();
        if let Some(session_id) = response
            .headers()
            .get("mcp-session-id")
            .and_then(|value| value.to_str().ok())
        {
            self.session_id = Some(session_id.to_string());
        }
        let body = response.text().await.map_err(|error| error.to_string())?;
        if !status.is_success() {
            return Err(format!("MCP HTTP {status}: {body}"));
        }
        let response = parse_http_body(&body)?;
        if let Some(error) = response.get("error") {
            return Err(error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("MCP JSON-RPC error")
                .into());
        }
        Ok(response)
    }
}

async fn connect(
    config: &McpServerConfig,
    workspace: Option<&Path>,
) -> Result<McpConnection, String> {
    let timeout_duration = Duration::from_secs(config.timeout_seconds);
    if let Some(url) = &config.url {
        let headers = config
            .headers
            .iter()
            .map(|(name, value)| (name.clone(), expand_env(value)))
            .collect();
        return Ok(McpConnection::Http(HttpConnection {
            client: reqwest::Client::new(),
            url: url.clone(),
            headers,
            next_id: 0,
            timeout: timeout_duration,
            session_id: None,
            handshake_done: false,
        }));
    }
    let command = config
        .command
        .as_deref()
        .ok_or_else(|| "MCP server has neither command nor url".to_string())?;
    let command = expand_home(command);
    let mut process = Command::new(command);
    process
        .args(config.args.iter().map(|argument| expand_home(argument)))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    for (name, value) in &config.env {
        process.env(name, expand_env(value));
    }
    if let Some(cwd) = &config.cwd {
        let cwd = if cwd.is_absolute() {
            cwd.clone()
        } else if let Some(workspace) = workspace {
            workspace.join(cwd)
        } else {
            std::env::current_dir()
                .map_err(|error| error.to_string())?
                .join(cwd)
        };
        process.current_dir(cwd);
    }
    let mut child = process.spawn().map_err(|error| error.to_string())?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| "could not open MCP server stdin".to_string())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "could not open MCP server stdout".to_string())?;
    let mut connection = StdioConnection {
        _child: child,
        stdin,
        lines: BufReader::new(stdout).lines(),
        next_id: 0,
        timeout: timeout_duration,
    };
    connection
        .request(
            "initialize",
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {"name": "hermorah", "version": "0.1.0"}
            }),
        )
        .await?;
    connection
        .send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
        .await?;
    Ok(McpConnection::Stdio(Box::new(connection)))
}

fn parse_http_body(body: &str) -> Result<Value, String> {
    if let Ok(value) = serde_json::from_str(body) {
        return Ok(value);
    }
    // Streamable HTTP servers may return an SSE response even when the
    // request itself is not a long-lived stream.
    for line in body.lines() {
        if let Some(data) = line.strip_prefix("data:") {
            if let Ok(value) = serde_json::from_str(data.trim()) {
                return Ok(value);
            }
        }
    }
    Err(format!("invalid MCP HTTP response: {body}"))
}

fn mcp_tool_result(call: &ToolCall, response: &Value) -> ToolResult {
    let result = response.get("result").cloned().unwrap_or_default();
    let is_error = result
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut content = String::new();
    if let Some(blocks) = result.get("content").and_then(Value::as_array) {
        for block in blocks {
            match block.get("type").and_then(Value::as_str) {
                Some("text") => {
                    if let Some(text) = block.get("text").and_then(Value::as_str) {
                        content.push_str(text);
                        content.push('\n');
                    }
                }
                Some("image") => content.push_str("[MCP image content]\n"),
                _ => {
                    content.push_str(&block.to_string());
                    content.push('\n');
                }
            }
        }
    }
    if content.is_empty() {
        if let Some(structured) = result.get("structuredContent") {
            content = structured.to_string();
        } else {
            content = result.to_string();
        }
    }
    ToolResult::new(call, !is_error, content.trim_end().to_string())
}

fn sanitize(value: &str) -> String {
    value
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '_' {
                character
            } else {
                '_'
            }
        })
        .collect()
}

fn expand_home(value: &str) -> PathBuf {
    let Some(rest) = value.strip_prefix("~/") else {
        return PathBuf::from(value);
    };
    dirs::home_dir()
        .map(|home| home.join(rest))
        .unwrap_or_else(|| PathBuf::from(value))
}

fn expand_env(value: &str) -> String {
    let mut output = value.to_string();
    for (name, value) in std::env::vars() {
        output = output.replace(&format!("${{{name}}}"), &value);
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_json_and_sse_http_responses() {
        let expected = json!({"jsonrpc":"2.0", "id":1, "result":{}});
        assert_eq!(parse_http_body(&expected.to_string()).unwrap(), expected);
        assert_eq!(
            parse_http_body(&format!("event: message\ndata: {}\n", expected)).unwrap(),
            expected
        );
    }

    #[test]
    fn converts_mcp_tool_results() {
        let call = ToolCall::new("call-1", "mcp__demo__echo", json!({}));
        let response = json!({"result":{"content":[{"type":"text","text":"hello"}]}});
        let result = mcp_tool_result(&call, &response);
        assert!(result.success);
        assert_eq!(result.content, "hello");
    }

    #[test]
    fn sanitizes_provider_tool_names() {
        assert_eq!(sanitize("read-file"), "read_file");
        assert_eq!(sanitize("a.b"), "a_b");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stdio_server_supports_initialize_list_and_call() {
        let temp = tempfile::tempdir().unwrap();
        let script = temp.path().join("mcp-server.sh");
        std::fs::write(
            &script,
            r#"while IFS= read -r line; do
  case "$line" in
    *'"initialize"'*) printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{}}' ;;
    *'"tools/list"'*) printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"echo","description":"Echo text","inputSchema":{"type":"object","properties":{"text":{"type":"string"}}}}]}}' ;;
    *'"tools/call"'*) printf '%s\n' '{"jsonrpc":"2.0","id":3,"result":{"content":[{"type":"text","text":"from mcp"}]}}' ;;
  esac
done
"#,
        )
        .unwrap();
        let server = McpServerConfig {
            command: Some("sh".into()),
            args: vec![script.to_string_lossy().into_owned()],
            ..Default::default()
        };
        let mut servers = BTreeMap::new();
        servers.insert("demo".into(), server);
        let mut registry = McpRegistry::new(McpConfig { servers }, None);
        let errors = registry.refresh().await;
        assert!(errors.is_empty(), "{errors:?}");
        assert!(registry
            .schemas()
            .iter()
            .any(|schema| schema["name"] == "mcp__demo__echo"));
        let call = ToolCall::new("call-1", "mcp__demo__echo", json!({"text": "hello"}));
        let result = registry.call(&call).await.unwrap();
        assert!(result.success);
        assert_eq!(result.content, "from mcp");
    }

    #[tokio::test]
    async fn http_server_supports_handshake_session_and_tool_calls() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        async fn read_request(stream: &mut tokio::net::TcpStream) -> Value {
            let mut data = Vec::new();
            let mut buffer = [0_u8; 1024];
            let header_end = loop {
                let count = stream.read(&mut buffer).await.unwrap();
                assert!(count > 0, "client closed before HTTP headers");
                data.extend_from_slice(&buffer[..count]);
                if let Some(position) = data.windows(4).position(|part| part == b"\r\n\r\n") {
                    break position;
                }
            };
            let headers = String::from_utf8_lossy(&data[..header_end]);
            let content_length = headers
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())?
                })
                .unwrap();
            let body_start = header_end + 4;
            while data.len() < body_start + content_length {
                let count = stream.read(&mut buffer).await.unwrap();
                assert!(count > 0, "client closed before HTTP body");
                data.extend_from_slice(&buffer[..count]);
            }
            serde_json::from_slice(&data[body_start..body_start + content_length]).unwrap()
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let mut methods = Vec::new();
            for _ in 0..4 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let request = read_request(&mut stream).await;
                let method = request["method"].as_str().unwrap().to_string();
                methods.push(method.clone());
                if method == "notifications/initialized" {
                    stream
                        .write_all(b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .await
                        .unwrap();
                    continue;
                }
                let result = match method.as_str() {
                    "initialize" => json!({}),
                    "tools/list" => json!({"tools": [{
                        "name": "echo",
                        "description": "Echo text",
                        "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}}
                    }]}),
                    "tools/call" => json!({"content": [{"type": "text", "text": "from http"}]}),
                    other => panic!("unexpected MCP method: {other}"),
                };
                let body =
                    json!({"jsonrpc": "2.0", "id": request["id"], "result": result}).to_string();
                let mut headers = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
                    body.len()
                );
                if method == "initialize" {
                    headers.push_str("Mcp-Session-Id: test-session\r\n");
                }
                headers.push_str("\r\n");
                stream.write_all(headers.as_bytes()).await.unwrap();
                stream.write_all(body.as_bytes()).await.unwrap();
            }
            methods
        });
        let server_config = McpServerConfig {
            url: Some(format!("http://{address}")),
            ..Default::default()
        };
        let mut servers = BTreeMap::new();
        servers.insert("demo".into(), server_config);
        let mut registry = McpRegistry::new(McpConfig { servers }, None);
        let errors = registry.refresh().await;
        assert!(errors.is_empty(), "{errors:?}");
        let call = ToolCall::new("call-1", "mcp__demo__echo", json!({"text": "hello"}));
        let result = registry.call(&call).await.unwrap();
        assert!(result.success);
        assert_eq!(result.content, "from http");
        assert_eq!(
            server.await.unwrap(),
            vec![
                "initialize",
                "notifications/initialized",
                "tools/list",
                "tools/call"
            ]
        );
    }
}
