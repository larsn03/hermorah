use crate::config::{Config, ConfigError};
use crate::mcp::McpRegistry;
use crate::permissions::{evaluate, rule_for_call, GateDecision};
use crate::provider::{builtin_tool_schemas, ProviderClient};
use crate::session::{SessionData, SessionError, SessionStore};
use crate::skills::SkillRegistry;
use crate::tools::{execute_tool, preview_call};
use crate::types::{
    Attachment, Event, Message, PermissionRequest, PermissionResponse, ToolCall, ToolResult,
};
use async_trait::async_trait;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use thiserror::Error;
use tokio::sync::{mpsc::UnboundedSender, Mutex, RwLock};

#[derive(Debug, Error)]
pub enum RuntimeError {
    #[error("configuration error: {0}")]
    Config(#[from] ConfigError),
    #[error("session error: {0}")]
    Session(#[from] SessionError),
}

/// A frontend supplies the interactive part of the permission gate. The agent
/// core remains responsible for policy, persistence, and tool execution.
#[async_trait]
pub trait PermissionDriver: Send + Sync {
    async fn request(&self, request: PermissionRequest) -> PermissionResponse;

    fn interactive(&self) -> bool {
        true
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct NonInteractive;

#[async_trait]
impl PermissionDriver for NonInteractive {
    async fn request(&self, _request: PermissionRequest) -> PermissionResponse {
        PermissionResponse::Deny
    }

    fn interactive(&self) -> bool {
        false
    }
}

/// A small channel-backed driver used by both graphical frontends. There is at
/// most one outstanding permission request in the serialized agent turn.
pub struct ChannelPermissionDriver {
    responses: Mutex<tokio::sync::mpsc::UnboundedReceiver<PermissionResponse>>,
}

impl ChannelPermissionDriver {
    pub fn new() -> (Self, UnboundedSender<PermissionResponse>) {
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        (
            Self {
                responses: Mutex::new(receiver),
            },
            sender,
        )
    }
}

#[async_trait]
impl PermissionDriver for ChannelPermissionDriver {
    async fn request(&self, _request: PermissionRequest) -> PermissionResponse {
        self.responses
            .lock()
            .await
            .recv()
            .await
            .unwrap_or(PermissionResponse::Deny)
    }
}

pub struct AgentRuntime {
    config: RwLock<Config>,
    workspace: Option<PathBuf>,
    store: SessionStore,
    session: SessionData,
    provider: ProviderClient,
    events: UnboundedSender<Event>,
    messages: Mutex<Vec<Message>>,
    turn_lock: Mutex<()>,
    cancelled: AtomicBool,
    next_request_id: AtomicU64,
    plan_mode: bool,
    skills: SkillRegistry,
    mcp: Mutex<McpRegistry>,
}

impl AgentRuntime {
    pub fn start(
        config: Config,
        workspace: Option<PathBuf>,
        store: SessionStore,
        events: UnboundedSender<Event>,
    ) -> Result<Self, RuntimeError> {
        let session = store.start(workspace.as_deref(), &config.model)?;
        Ok(Self::from_session(
            config, workspace, store, session, events, false,
        ))
    }

    pub fn resume(
        mut config: Config,
        workspace: Option<PathBuf>,
        store: SessionStore,
        session_id: &str,
        events: UnboundedSender<Event>,
    ) -> Result<Self, RuntimeError> {
        let session = store.load(session_id)?;
        config.model = session.model.clone();
        let workspace = workspace.or_else(|| session.workspace.clone());
        Ok(Self::from_session(
            config, workspace, store, session, events, false,
        ))
    }

    pub fn planning(
        config: Config,
        workspace: Option<PathBuf>,
        store: SessionStore,
        events: UnboundedSender<Event>,
    ) -> Result<Self, RuntimeError> {
        let session = store.start(workspace.as_deref(), &config.model)?;
        Ok(Self::from_session(
            config, workspace, store, session, events, true,
        ))
    }

    fn from_session(
        config: Config,
        workspace: Option<PathBuf>,
        store: SessionStore,
        session: SessionData,
        events: UnboundedSender<Event>,
        plan_mode: bool,
    ) -> Self {
        let messages = session.messages.clone();
        let skills = SkillRegistry::discover(workspace.as_deref());
        let mcp = McpRegistry::new(config.mcp.clone(), workspace.clone());
        Self {
            config: RwLock::new(config),
            workspace,
            store,
            session,
            provider: ProviderClient::new(),
            events,
            messages: Mutex::new(messages),
            turn_lock: Mutex::new(()),
            cancelled: AtomicBool::new(false),
            next_request_id: AtomicU64::new(1),
            plan_mode,
            skills,
            mcp: Mutex::new(mcp),
        }
    }

    pub fn session_id(&self) -> &str {
        &self.session.session_id
    }

    pub fn workspace(&self) -> Option<&PathBuf> {
        self.workspace.as_ref()
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    pub async fn config(&self) -> Config {
        self.config.read().await.clone()
    }

    pub async fn messages(&self) -> Vec<Message> {
        self.messages.lock().await.clone()
    }

    /// Run one user turn. Provider and tool errors are emitted as events so a
    /// frontend can keep its event loop alive and show the error to the user.
    pub async fn run(&self, input: &str, driver: &dyn PermissionDriver) {
        self.run_with_attachments(input, Vec::new(), driver).await;
    }

    pub async fn run_with_attachments(
        &self,
        input: &str,
        attachments: Vec<Attachment>,
        driver: &dyn PermissionDriver,
    ) {
        let _turn = self.turn_lock.lock().await;
        self.cancelled.store(false, Ordering::SeqCst);
        let mut user = Message::user(input);
        user.attachments = attachments;
        {
            let mut messages = self.messages.lock().await;
            messages.push(user.clone());
        }
        if let Err(error) = self.store.append_message(&self.session, &user) {
            self.emit_error(&format!("could not save user message: {error}"));
            self.finish(false);
            return;
        }

        for _ in 0..self.config.read().await.agent.max_turns {
            if self.cancelled.load(Ordering::SeqCst) {
                self.finish(true);
                return;
            }
            let (provider, model) = {
                let config = self.config.read().await;
                match config.provider_for_model(&config.model) {
                    Ok((provider, model)) => (provider.clone(), model.clone()),
                    Err(error) => {
                        self.emit_error(&error.to_string());
                        self.finish(false);
                        return;
                    }
                }
            };
            let mcp_errors = self.mcp.lock().await.refresh().await;
            for error in mcp_errors {
                self.emit_error(&error);
            }
            let tools = self.available_tools().await;
            let history = self.provider_history().await;
            let output = match self
                .provider
                .chat_with_tools(&provider, &model, &history, &tools, &self.events)
                .await
            {
                Ok(output) => output,
                Err(error) => {
                    self.emit_error(&error.to_string());
                    self.finish(false);
                    return;
                }
            };
            let mut assistant = Message::assistant(output.content, output.tool_calls.clone());
            assistant.reasoning = output.reasoning;
            {
                let mut messages = self.messages.lock().await;
                messages.push(assistant.clone());
            }
            if let Err(error) = self.store.append_message(&self.session, &assistant) {
                self.emit_error(&format!("could not save assistant message: {error}"));
            }
            if output.tool_calls.is_empty() {
                self.finish(false);
                return;
            }
            for call in output.tool_calls {
                if self.cancelled.load(Ordering::SeqCst) {
                    self.finish(true);
                    return;
                }
                let result = self.execute_call(&call, driver).await;
                let tool_message = Message::tool(&call, &result);
                {
                    let mut messages = self.messages.lock().await;
                    messages.push(tool_message.clone());
                }
                if let Err(error) = self.store.append_message(&self.session, &tool_message) {
                    self.emit_error(&format!("could not save tool result: {error}"));
                }
            }
        }
        self.emit_error("agent turn limit reached");
        self.finish(false);
    }

    /// Apply the shared gate and execute one normalized tool call. This is
    /// public so non-interactive callers and tests can use exactly the same
    /// permission path as a full agent turn.
    pub async fn execute_call(&self, call: &ToolCall, driver: &dyn PermissionDriver) -> ToolResult {
        let _ = self.events.send(Event::ToolStarted { call: call.clone() });
        let decision = {
            let config = self.config.read().await;
            evaluate(&config, call, self.workspace.as_deref(), self.plan_mode)
        };
        let decision = match decision {
            Ok(decision) => decision,
            Err(error) => {
                let result = ToolResult::error(call, error.to_string());
                let _ = self.events.send(Event::ToolFinished {
                    result: result.clone(),
                });
                return result;
            }
        };
        let mut result = match decision {
            GateDecision::Allow => self.run_tool(call).await,
            GateDecision::Deny(reason) => ToolResult::error(call, format!("Blocked: {reason}")),
            GateDecision::Ask(reason) => {
                if !driver.interactive() {
                    ToolResult::error(
                        call,
                        format!("Blocked: {reason}; non-interactive callers require an explicit allow rule"),
                    )
                } else {
                    let request_id = self.next_request_id.fetch_add(1, Ordering::SeqCst);
                    let request = PermissionRequest {
                        id: request_id,
                        call: call.clone(),
                        reason,
                        preview: preview_call(call, self.workspace.as_deref()),
                        rule: rule_for_call(call),
                        non_interactive: false,
                    };
                    let _ = self.events.send(Event::PermissionRequested {
                        request: request.clone(),
                    });
                    let response = driver.request(request.clone()).await;
                    if let Err(error) = self.store.append_permission(
                        &self.session,
                        request_id,
                        &request.rule,
                        response,
                    ) {
                        self.emit_error(&format!("could not save permission decision: {error}"));
                    }
                    match response {
                        PermissionResponse::Once => self.run_tool(call).await,
                        PermissionResponse::Deny => {
                            ToolResult::error(call, "Blocked: permission denied by user")
                        }
                        PermissionResponse::Always => {
                            let rule = rule_for_call(call);
                            let mut config = self.config.write().await;
                            if !config.permissions.allow.contains(&rule) {
                                config.permissions.allow.push(rule.clone());
                            }
                            drop(config);
                            let _ = self.events.send(Event::PermissionChanged { rule });
                            self.run_tool(call).await
                        }
                    }
                }
            }
        };
        if !result.success && result.content.is_empty() {
            result.content = "Tool call was blocked.".into();
        }
        let _ = self.events.send(Event::ToolFinished {
            result: result.clone(),
        });
        result
    }

    async fn run_tool(&self, call: &ToolCall) -> ToolResult {
        if matches!(call.name.as_str(), "skill_list" | "skill_read") {
            return self.skills.execute(call);
        }
        if call.name.starts_with("mcp__") {
            return self
                .mcp
                .lock()
                .await
                .call(call)
                .await
                .unwrap_or_else(|| ToolResult::error(call, "MCP tool is not registered"));
        }
        let config = self.config.read().await;
        match execute_tool(call, self.workspace.as_deref(), &config).await {
            Ok(result) => result,
            Err(error) => ToolResult::error(call, error.to_string()),
        }
    }

    async fn available_tools(&self) -> Vec<Value> {
        let mut schemas = builtin_tool_schemas();
        schemas.extend(self.skills.schemas());
        schemas.extend(self.mcp.lock().await.schemas());
        schemas
    }

    async fn provider_history(&self) -> Vec<Message> {
        let mut history = vec![Message::system(self.system_prompt().await)];
        history.extend(self.messages.lock().await.iter().cloned());
        history
    }

    async fn system_prompt(&self) -> String {
        let mut prompt = String::from(
            "You are Hermorah, a practical local AI agent. Use the available tools when they help. \
             Be concise, explain important actions, and never claim that a tool succeeded without a result.",
        );
        if let Some(workspace) = &self.workspace {
            prompt.push_str(&format!(
                "\n\nWorkspace: {}. Project file and shell tools are confined to this directory.",
                workspace.display()
            ));
        } else {
            prompt.push_str(
                "\n\nGeneral chat has no project workspace. Project file and shell tools are unavailable until a workspace is selected.",
            );
        }
        if self.plan_mode {
            prompt.push_str("\n\nPlanning mode is read-only. Do not request write tools; MCP tools are disabled in planning mode.");
        }
        prompt.push_str(&self.skills.system_prompt());
        let mcp_summary = self.mcp.lock().await.summary();
        if !mcp_summary.starts_with("No MCP servers") {
            prompt.push_str("\n\nMCP servers:\n");
            prompt.push_str(&mcp_summary);
        }
        prompt
    }

    pub fn skills_summary(&self) -> String {
        self.skills.summary()
    }

    pub async fn mcp_status(&self) -> String {
        let mut mcp = self.mcp.lock().await;
        let errors = mcp.refresh().await;
        let mut status = mcp.summary();
        if !errors.is_empty() {
            status.push_str("\nErrors:\n");
            status.push_str(&errors.join("\n"));
        }
        status
    }

    fn emit_error(&self, message: &str) {
        let _ = self.events.send(Event::Error {
            message: message.into(),
        });
    }

    fn finish(&self, cancelled: bool) {
        let _ = self.events.send(Event::TurnFinished { cancelled });
    }
}

/// Keep the runtime shareable by a frontend task without exposing its locks.
pub type SharedRuntime = Arc<AgentRuntime>;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn runtime(
        config: Config,
        workspace: Option<PathBuf>,
    ) -> (
        AgentRuntime,
        tokio::sync::mpsc::UnboundedReceiver<Event>,
        tempfile::TempDir,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let store = SessionStore::new(temp.path().join("sessions")).unwrap();
        let (events, receiver) = tokio::sync::mpsc::unbounded_channel();
        let runtime = AgentRuntime::start(config, workspace, store, events).unwrap();
        (runtime, receiver, temp)
    }

    async fn mock_provider() -> (String, tokio::task::JoinHandle<()>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let responses = [
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 177\r\nConnection: close\r\n\r\n{\"choices\":[{\"message\":{\"content\":\"\",\"tool_calls\":[{\"id\":\"call-1\",\"type\":\"function\",\"function\":{\"name\":\"write\",\"arguments\":\"{\\\"path\\\":\\\"note.txt\\\",\\\"content\\\":\\\"hello\\\"}\"}}]}}]}",
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 44\r\nConnection: close\r\n\r\n{\"choices\":[{\"message\":{\"content\":\"done\"}}]}",
            ];
            for response in responses {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut chunk = [0_u8; 1024];
                loop {
                    let count = socket.read(&mut chunk).await.unwrap();
                    if count == 0 {
                        break;
                    }
                    request.extend_from_slice(&chunk[..count]);
                    if request.windows(4).any(|window| window == b"\r\n\r\n") {
                        break;
                    }
                }
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });
        (format!("http://{address}"), task)
    }

    #[tokio::test]
    async fn full_agent_turn_executes_tools_and_finishes() {
        let (base_url, server) = mock_provider().await;
        let key_env = "HERMORAH_TEST_PROVIDER_KEY";
        std::env::set_var(key_env, "test-key");
        let mut config = Config {
            model: "test/model".into(),
            ..Config::default()
        };
        config.providers.clear();
        config.providers.insert(
            "test".into(),
            crate::config::ProviderConfig {
                kind: crate::config::ProviderKind::OpenAI,
                base_url,
                api_key: String::new(),
                api_key_env: key_env.into(),
                models: vec![crate::config::ModelConfig {
                    id: "model".into(),
                    context: 128_000,
                    max_output: 1_024,
                }],
            },
        );
        let temp = tempfile::tempdir().unwrap();
        let (runtime, _events, _store_temp) = runtime(config, Some(temp.path().to_path_buf()));
        runtime.run("hello", &NonInteractive).await;
        std::env::remove_var(key_env);
        server.await.unwrap();
        assert_eq!(
            std::fs::read_to_string(temp.path().join("note.txt")).unwrap(),
            "hello"
        );
    }

    #[tokio::test]
    async fn allowed_call_executes() {
        let temp = tempfile::tempdir().unwrap();
        let (runtime, _, _store_temp) = runtime(Config::default(), Some(temp.path().to_path_buf()));
        let call = ToolCall::new("1", "write", json!({"path":"note.txt","content":"hello"}));
        let result = runtime.execute_call(&call, &NonInteractive).await;
        assert!(result.success);
        assert_eq!(
            std::fs::read_to_string(temp.path().join("note.txt")).unwrap(),
            "hello"
        );
    }

    #[tokio::test]
    async fn denied_call_is_blocked() {
        let mut config = Config::default();
        config.permissions.default = crate::config::PermissionDecision::Deny;
        let temp = tempfile::tempdir().unwrap();
        let (runtime, _, _store_temp) = runtime(config, Some(temp.path().to_path_buf()));
        let call = ToolCall::new("1", "write", json!({"path":"note.txt","content":"hello"}));
        let result = runtime.execute_call(&call, &NonInteractive).await;
        assert!(!result.success);
        assert!(result.content.contains("Blocked"));
    }

    #[tokio::test]
    async fn asked_call_waits_for_confirmation() {
        let mut config = Config::default();
        config.permissions.default = crate::config::PermissionDecision::Ask;
        let temp = tempfile::tempdir().unwrap();
        let (runtime, _, _store_temp) = runtime(config, Some(temp.path().to_path_buf()));
        let (driver, responses) = ChannelPermissionDriver::new();
        responses.send(PermissionResponse::Once).unwrap();
        let call = ToolCall::new("1", "write", json!({"path":"note.txt","content":"hello"}));
        let result = runtime.execute_call(&call, &driver).await;
        assert!(result.success);
    }

    #[tokio::test]
    async fn non_interactive_ask_is_blocked() {
        let mut config = Config::default();
        config.permissions.default = crate::config::PermissionDecision::Ask;
        let temp = tempfile::tempdir().unwrap();
        let (runtime, _, _store_temp) = runtime(config, Some(temp.path().to_path_buf()));
        let call = ToolCall::new("1", "write", json!({"path":"note.txt","content":"hello"}));
        let result = runtime.execute_call(&call, &NonInteractive).await;
        assert!(!result.success);
        assert!(result.content.contains("non-interactive"));
    }

    #[tokio::test]
    async fn path_escape_is_blocked_even_with_allow_fallback() {
        let temp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let (runtime, _, _store_temp) = runtime(Config::default(), Some(temp.path().to_path_buf()));
        let call = ToolCall::new(
            "1",
            "read",
            json!({"path":outside.path().to_string_lossy()}),
        );
        let result = runtime.execute_call(&call, &NonInteractive).await;
        assert!(!result.success);
        assert!(result.content.contains("escapes the workspace"));
    }
}
